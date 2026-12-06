//! Handing a session over (RFC-010 lot 7): the host offers it to a guest,
//! the guest opens a listener of its own and says where, the host hands it
//! the session and leaves, and the other guests come back to it as they
//! would after a dropped connection.
//!
//! The guest that takes the session hosts it from its replica
//! ([`Host::take_over`]), at the same sequence, with the tokens the old
//! host kept, so the others come back with theirs. Its play queue becomes
//! the session's: its own tracks still to come are written as its library
//! queue (what was there is replaced), the others' tracks are placed among
//! them as on any host ([`super::guests`]), and the track its player holds
//! goes on as the first of them, from what it already received; the old
//! host's tracks still to come left with it.
//!
//! Until a guest is back here it is away, and its tracks are skipped. A
//! guest that was away when the session was handed over does not find it:
//! it looks for the old host, which is gone.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use tauri::{AppHandle, Manager};
use waveflow_core::lan::cert::Fingerprint;
use waveflow_core::wavesync::wire::{GuestMessage, HandedToken, Place};
use waveflow_core::wavesync::{
    Anchor, Entry, EntryId, Host, ParticipantId, SessionState, Snapshot,
};

use super::guest::GuestSide;
use super::guests::{GuestItem, OwnFile, Playing};
use super::host::HostSide;
use super::{refuse_offline, text, EndReason, Inner, Session, WaveSync};
use crate::audio::state::PlayerState;
use crate::audio::AudioEngine;
use crate::error::{AppError, AppResult, ShownKind};
use crate::state::AppState;

/// Most addresses a new host's place names, as an invitation does.
const MAX_PLACES: usize = 4;

/// What the old host hands over with the session.
pub(super) struct Handed {
    pub next_participant: u32,
    pub approval: bool,
    pub tokens: Vec<HandedToken>,
    pub revoked: Vec<EntryId>,
}

/// A guest's answer to the host's offer, by the offer's number, while it is
/// being given.
pub(super) enum Offered {
    /// The host asks; the panel shows the offer.
    Asked(u64),
    /// Accepted: the listener is opening.
    Preparing(u64),
    /// Listening, and the host told where.
    Ready(u64, Box<super::host::Opened>),
}

impl Offered {
    /// The host's number for the offer.
    pub(super) fn offer(&self) -> u64 {
        match self {
            Self::Asked(offer) | Self::Preparing(offer) | Self::Ready(offer, _) => *offer,
        }
    }

    /// What the panel says of it.
    pub(super) fn shown(&self) -> &'static str {
        match self {
            Self::Asked(_) => "offered",
            Self::Preparing(_) | Self::Ready(..) => "preparing",
        }
    }
}

/// The certificate and the addresses `place` names, when it can be read: a
/// fingerprint, a port, and at least one address, at most [`MAX_PLACES`].
/// The old host's word, inside its own pinned connection; a guest still
/// checks every address against its own rule when it connects.
pub(super) fn read_place(place: &Place) -> Option<(Fingerprint, Vec<SocketAddr>)> {
    let pin = place.fingerprint.parse().ok()?;
    if place.port == 0 {
        return None;
    }
    let addresses: Vec<SocketAddr> = place
        .addresses
        .iter()
        .take(MAX_PLACES)
        .map(|ip| SocketAddr::from((*ip, place.port)))
        .collect();
    if addresses.is_empty() {
        return None;
    }
    Some((pin, addresses))
}

/// The session's queue as the guest that takes it over plays it.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Layout {
    /// The track its player holds, carried over: it plays on, first.
    pub playing: Option<Entry>,
    /// Its own tracks after that one, in order: its library queue.
    pub rows: Vec<EntryId>,
    /// The others' tracks after that one, each with how many of `rows` come
    /// before it (0: before the first, right after the one playing).
    pub items: Vec<(Entry, usize)>,
}

/// Lay out `state`'s queue for `me`, whose player holds `playing`, from
/// there on (or from the session's cursor when it holds none of it). What
/// plays for the others and not here is over; a track of `me`'s that it no
/// longer has (`owned`) is left out, and so is one whose owner left.
pub(super) fn layout(
    state: &SessionState,
    me: ParticipantId,
    playing: Option<EntryId>,
    owned: impl Fn(EntryId) -> bool,
) -> Layout {
    let queue = state.queue();
    let from = playing
        .and_then(|p| state.index_of(p))
        .unwrap_or(state.cursor());
    let mut layout = Layout::default();
    for entry in queue.get(from..).unwrap_or(&[]) {
        if Some(entry.id) == playing {
            layout.playing = Some(entry.clone());
        } else if Some(entry.id) == state.anchor().entry {
            continue;
        } else if entry.owner == me {
            if owned(entry.id) {
                layout.rows.push(entry.id);
            }
        } else if state.participant(entry.owner).is_some() {
            layout.items.push((entry.clone(), layout.rows.len()));
        }
    }
    layout
}

/// This machine's player when the session is handed to it.
#[derive(Clone, Copy)]
struct Player {
    track: i64,
    /// It holds a track (neither idle nor at the end of one).
    holds: bool,
    position_ms: u64,
    playing: bool,
}

/// What the new host still has to do once the lock is released.
struct Taken {
    generation: u64,
    incoming: tokio::sync::mpsc::Receiver<waveflow_core::lan::listener::Incoming>,
    rows: Vec<(EntryId, super::entries::OwnTrack)>,
    items: Vec<(Entry, usize)>,
}

/// The file `own` serves, as it was when it was added.
fn served(own: &super::entries::OwnTrack) -> super::stream::ServedFile {
    super::stream::ServedFile {
        path: own.path.clone(),
        size: own.size,
        modified: own.modified,
    }
}

/// The joined session `generation` is this machine's to host from now on:
/// the ops that made it the host came first, `handed` came last. Its guest
/// side becomes a host side under the lock; its library queue is then
/// written, the others' tracks placed in it, and the mirror started.
pub(super) async fn take_over(app: &AppHandle, generation: u64, handed: Handed) {
    let ws = app.state::<WaveSync>();
    let engine = app.state::<Arc<AudioEngine>>();
    let shared = engine.shared();
    let player_state = shared.state();
    // Where the player is, for the session's clock restarted here: loading
    // counts as playing, as the mirror counts it.
    let player = Player {
        track: shared.current_track_id.load(Ordering::Acquire),
        holds: !matches!(player_state, PlayerState::Idle | PlayerState::Ended),
        position_ms: shared.current_position_ms(),
        playing: matches!(player_state, PlayerState::Playing | PlayerState::Loading),
    };
    let taken = {
        let mut inner = ws.lock();
        if inner.generation != generation {
            return;
        }
        if !matches!(&inner.session, Some(Session::Guest(side)) if side.ready_to_host()) {
            return;
        }
        let Some(Session::Guest(guest)) = inner.session.take() else {
            return;
        };
        let taken = install(app, &mut inner, *guest, handed, player);
        if taken.is_none() {
            inner.generation += 1;
            inner.last_end = Some(EndReason::Diverged);
        }
        taken
    };
    let Some(taken) = taken else {
        tracing::warn!("wavesync: the session handed over could not be taken");
        ws.emit(app);
        return;
    };
    let generation = taken.generation;
    tracing::info!("wavesync: hosting the session handed over");
    ws.emit(app);

    let Some(row_ids) = write_queue(app, generation, &taken.rows).await else {
        // Only this session: one started after it ended is left alone.
        ws.end_if(app, generation, EndReason::Diverged);
        return;
    };
    let placed = ws.with_host(generation, |side| {
        for ((entry, own), row) in taken.rows.iter().zip(&row_ids) {
            side.mirrored.adopt(
                *row,
                *entry,
                served(own),
                own.cover.as_ref().map(|c| c.path.clone()),
            );
        }
        for (entry, before) in taken.items {
            // Its owner may have come back and left while the queue was
            // written: its tracks went with it.
            if side.host.state().participant(entry.owner).is_none() {
                continue;
            }
            let after_row = match before {
                0 => 0,
                n => row_ids.get(n - 1).copied().unwrap_or(0),
            };
            side.guests.items.push(GuestItem { entry, after_row });
        }
    });
    if placed.is_some() {
        // The guests coming back wait in the listener's channel until the
        // queue is in place, so no control of theirs meets it half made.
        tauri::async_runtime::spawn(super::host::accept_loop(
            app.clone(),
            generation,
            taken.incoming,
        ));
        super::mirror::spawn(app, generation);
        ws.emit(app);
    }
}

/// The listener, the session to host and this machine's number, out of
/// the guest side that was handed the session.
fn host_from(
    guest: &mut GuestSide,
    handed: &Handed,
) -> Option<(Box<super::host::Opened>, Host, ParticipantId)> {
    let me = guest.me?;
    let replica = guest.replica.as_ref()?;
    let snapshot = Snapshot {
        seq: replica.seq(),
        state: replica.state().clone(),
    };
    let host = Host::take_over(
        snapshot,
        me,
        handed.next_participant,
        handed.revoked.iter().copied(),
    )
    .ok()?;
    Some((guest.take_opened()?, host, me))
}

/// The guest side `guest` becomes the host side of the session it was
/// handed; `None`, its playback of the session stopped as at a session's
/// end, when its replica cannot be hosted from.
fn install(
    app: &AppHandle,
    inner: &mut Inner,
    mut guest: GuestSide,
    handed: Handed,
    player: Player,
) -> Option<Taken> {
    let Some((mut opened, mut host, me)) = host_from(&mut guest, &handed) else {
        super::follow::stop(app, &guest.follow);
        return None;
    };
    // The entry the player holds: the one the session loaded, or the next
    // one the decoder already went on to.
    let follow = &guest.follow;
    let playing = follow
        .loaded
        .filter(|l| l.track_id == player.track)
        .map(|l| l.entry)
        .or_else(|| {
            follow
                .handed
                .iter()
                .find(|(id, _, _)| *id == player.track)
                .map(|(_, entry, _)| *entry)
        })
        .filter(|_| player.holds && player.track != 0);
    let layout = layout(host.state(), me, playing, |e| guest.own.contains_key(&e));
    // Everyone else is away until they come back here.
    let others: Vec<ParticipantId> = host
        .state()
        .participants()
        .iter()
        .map(|p| p.id)
        .filter(|p| *p != me)
        .collect();
    for participant in others {
        host.connection_lost(participant);
    }
    guest.release_for_hosting(app);

    inner.generation += 1;
    inner.last_end = None;
    let covers =
        super::covers::CoverStore::new(&app.state::<AppState>().paths.cache_root, inner.generation);
    // Found from now on: the session is hosted here.
    let my_name = host
        .state()
        .participant(me)
        .map(|p| p.name.clone())
        .unwrap_or_default();
    opened.advertise(host.state().name(), &my_name);
    let (mut side, incoming) = HostSide::new(host, *opened, handed.approval, covers);
    // The anchor the old host left counts on its clock, and this side's
    // starts now: what plays is anchored again on it before any guest comes
    // back (each finds it first in what it missed), so none of them reads
    // the old anchor on the new clock and goes back to where it was taken.
    let now_ms = side.now_ms();
    side.host.restart_clock(Anchor {
        entry: playing,
        position_ms: player.position_ms,
        at_ms: now_ms,
        playing: player.playing,
    });
    side.keep_tokens(&handed.tokens);
    side.ever_joined = true;
    if let Some(entry) = layout.playing {
        if let Some(own) = guest.own.get(&entry.id) {
            side.guests.own_files.insert(
                entry.id,
                OwnFile {
                    track_id: own.track_id,
                    file: served(own),
                    cover: own.cover.as_ref().map(|c| c.path.clone()),
                },
            );
        }
        side.guests.playing = Some(Playing {
            entry: entry.id,
            track_id: player.track,
            after_row: 0,
            started: Instant::now(),
        });
        side.guests.items.push(GuestItem {
            entry,
            after_row: 0,
        });
        // The library queue must not hand the decoder its own next track
        // after this one: the session's turn says what comes.
        super::guests::set_next_is_a_guests(true);
    }
    let rows = layout
        .rows
        .iter()
        .filter_map(|id| guest.own.get(id).map(|own| (*id, own.clone())))
        .collect();
    inner.session = Some(Session::Host(Box::new(side)));
    super::hold_time(app);
    Some(Taken {
        generation: inner.generation,
        incoming,
        rows,
        items: layout.items,
    })
}

/// Write this machine's own tracks still to come as its library queue, the
/// cursor on the first: the queue rows, in order, or `None` when it could
/// not be written, or when the session `generation` ended meanwhile (the
/// queue is then left as it is).
async fn write_queue(
    app: &AppHandle,
    generation: u64,
    rows: &[(EntryId, super::entries::OwnTrack)],
) -> Option<Vec<i64>> {
    let state = app.state::<AppState>();
    let pool = state.require_profile_pool().await.ok()?;
    let engine = app.state::<Arc<AudioEngine>>();
    let ids: Vec<i64> = rows.iter().map(|(_, own)| own.track_id).collect();
    // Under the lock every producer that changes the queue holds. A leave,
    // or a profile switch (which ends the session first), while it was
    // waited for: the queue is this machine's own again.
    let _publish = engine.lock_publish().await;
    if app.state::<WaveSync>().lock().generation != generation {
        return None;
    }
    let written = if ids.is_empty() {
        crate::queue::clear(&pool).await
    } else {
        crate::queue::fill_queue(
            &pool,
            "manual",
            None,
            &ids,
            0,
            false,
            crate::queue::UserQueue::Drop,
        )
        .await
    };
    if let Err(err) = written {
        tracing::warn!(%err, "wavesync: the queue handed over was not written");
        return None;
    }
    // Written: the views read it again whatever follows.
    crate::commands::player::emit_queue_changed(app);
    sqlx::query_scalar("SELECT id FROM queue_item ORDER BY position")
        .fetch_all(&*pool)
        .await
        .map_err(|err| tracing::warn!(%err, "wavesync: the queue handed over was not read back"))
        .ok()
}

fn offer_gone() -> AppError {
    AppError::shown(
        ShownKind::WavesyncHandOverEnded,
        "The offer to host the session no longer stands.",
    )
}

impl WaveSync {
    /// Answer the host's offer to host the session: decline it, or open a
    /// listener here and tell the host where it is. The session changes
    /// hands only when the host then hands it over.
    pub async fn answer_hand_over(&self, app: &AppHandle, accept: bool) -> AppResult<()> {
        let (generation, offer) = {
            let mut inner = self.lock();
            let generation = inner.generation;
            let Some(Session::Guest(side)) = inner.session.as_mut() else {
                return Err(offer_gone());
            };
            let Some(Offered::Asked(offer)) = side.hand_over else {
                return Err(offer_gone());
            };
            if !accept {
                side.decline_hand_over();
                drop(inner);
                self.emit(app);
                return Ok(());
            }
            if side.replica.is_none() || side.me.is_none() {
                return Err(offer_gone());
            }
            side.hand_over = Some(Offered::Preparing(offer));
            (generation, offer)
        };
        self.emit(app);
        let opened = async {
            refuse_offline()?;
            let opened = super::host::open(app).await?;
            if !opened.reachable() {
                return Err(AppError::shown(
                    ShownKind::WavesyncStartFailed,
                    "The session could not start on this network.",
                ));
            }
            Ok(opened)
        }
        .await;
        let opened = match opened {
            Ok(opened) => opened,
            Err(err) => {
                self.with_guest(generation, |side| {
                    // Only the offer this listener was for.
                    if matches!(side.hand_over, Some(Offered::Preparing(o)) if o == offer) {
                        side.decline_hand_over();
                    }
                });
                self.emit(app);
                return Err(err);
            }
        };
        let place = opened.place();
        // The listener goes with the closure when the offer ended meanwhile.
        let sent = self.with_guest(generation, move |side| {
            if !matches!(side.hand_over, Some(Offered::Preparing(o)) if o == offer) {
                return false;
            }
            side.hand_over = Some(Offered::Ready(offer, Box::new(opened)));
            side.send(text(&GuestMessage::HandOverReady { offer, place }));
            true
        });
        self.emit(app);
        if sent == Some(true) {
            tracing::info!("wavesync: ready to host the session offered");
            Ok(())
        } else {
            Err(offer_gone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waveflow_core::wavesync::{Action, Position};

    fn entry(n: u8) -> Entry {
        Entry {
            id: EntryId::from_bytes([n; 16]),
            owner: ParticipantId(0),
            title: format!("T{n}"),
            artists: vec![],
            album: None,
            duration_ms: 1_000,
            codec: "flac".into(),
            sample_rate: 44_100,
            channels: 2,
            size: 10,
            full_hash: None,
            cover: None,
            gain: None,
        }
    }

    fn id(n: u8) -> EntryId {
        EntryId::from_bytes([n; 16])
    }

    /// Host 1, guests 2 (who takes over) and 3; the queue, in order: the
    /// host's 1, guest 3's 2, the host's 3, guest 2's 4, guest 3's 5, guest
    /// 2's 6, the host's 7; playing 1, then handed over to 2.
    fn handed() -> SessionState {
        let mut host = Host::new("Friday", "Alex", 0).unwrap();
        let me = host.host_id();
        let (x, _) = host.admit("Sam").unwrap();
        let (g, _) = host.admit("Kim").unwrap();
        for (n, from) in [(1, me), (2, g), (3, me), (4, x), (5, g), (6, x), (7, me)] {
            host.handle(
                from,
                Action::Add {
                    entries: vec![entry(n)],
                    position: Position::End,
                },
                0,
            )
            .unwrap();
        }
        host.handle(me, Action::Play { entry: None }, 0).unwrap();
        host.hand_over(x).unwrap();
        host.state().clone()
    }

    #[test]
    fn the_new_host_plays_on_and_the_others_tracks_keep_their_place() {
        let state = handed();
        let me = ParticipantId(2);
        // Its player holds the old host's track, which finishes here.
        let laid = layout(&state, me, Some(id(1)), |_| true);
        assert_eq!(laid.playing.map(|e| e.id), Some(id(1)));
        assert_eq!(laid.rows, vec![id(4), id(6)]);
        let items: Vec<(EntryId, usize)> = laid.items.iter().map(|(e, n)| (e.id, *n)).collect();
        // Guest 3's 2 before the new host's first row, its 5 after the 4.
        // The old host's 3 and 7 left with it.
        assert_eq!(items, vec![(id(2), 0), (id(5), 1)]);
    }

    #[test]
    fn a_track_the_new_host_does_not_hold_is_over_for_it() {
        let state = handed();
        let me = ParticipantId(2);
        let laid = layout(&state, me, None, |e| e != id(6));
        assert_eq!(
            laid.playing, None,
            "the old host's track is not played here"
        );
        // A track of its own it no longer has is left out.
        assert_eq!(laid.rows, vec![id(4)]);
        assert_eq!(laid.items.len(), 2);
    }

    #[test]
    fn a_place_is_read_only_whole() {
        let place = Place {
            fingerprint: "ab".repeat(32),
            port: 4056,
            addresses: (1..=6)
                .map(|n| std::net::Ipv4Addr::new(192, 168, 1, n))
                .collect(),
        };
        let (pin, addresses) = read_place(&place).unwrap();
        assert_eq!(pin.to_string(), "ab".repeat(32));
        assert_eq!(addresses.len(), MAX_PLACES);
        assert_eq!(addresses[0], "192.168.1.1:4056".parse().unwrap());
        for bad in [
            Place {
                fingerprint: "zz".into(),
                ..place.clone()
            },
            Place {
                port: 0,
                ..place.clone()
            },
            Place {
                addresses: vec![],
                ..place
            },
        ] {
            assert!(read_place(&bad).is_none(), "{bad:?}");
        }
    }
}
