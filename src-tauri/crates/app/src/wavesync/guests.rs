//! The guests' tracks in the host's play queue (RFC-010 lot 4).
//!
//! The host's play queue is the session's, and a guest adds to it with the
//! ordinary gestures (_Add to queue_, _Play next_). Those tracks are not rows
//! of the host's library, so they cannot be rows of its `queue_item` table:
//! they are kept here, in memory, each placed after a row of the host's queue
//! (`after_row`), and [`super::mirror`] publishes the queue with them in
//! their place. The host's player plays them like any other track when their
//! turn comes, their bytes read by range from their owner over the owner's
//! connection, and the host relays those bytes to the other guests.
//!
//! The turns are taken here ([`host_turn`]): the end of a track, Next and
//! Previous ask first whether a guest's track comes now, and only otherwise
//! does the library queue move. While one plays, the library cursor stays on
//! the row it follows, so the library moves on from there afterwards. The
//! decoder is never offered the row after it for a gapless start
//! ([`next_is_a_guests`]).
//!
//! A track the host's queue leaves behind (its row removed, the queue
//! replaced by an album, the host jumped past it) plays next: a guest's
//! contribution is never lost to a gesture of the host's.
//!
//! The tracks before the host's first row (`after_row` 0) come first: those
//! added while its queue was empty, and, in a session handed over to this
//! machine (lot 7), the track that was playing and the others' tracks before
//! this machine's own first one. While one of them plays, the others stay
//! there, and the row under the library cursor, not played yet, comes after
//! them ([`host_turn`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::{AppHandle, Manager};
use waveflow_core::playback::replay_gain::TrackGain;
use waveflow_core::wavesync::{Entry, EntryId, ParticipantId, ParticipantState, Position};

use super::{stream, Session, WaveSync};
use crate::audio::engine::{AudioCmd, DetachedOrigin, LoadIntent};
use crate::audio::AudioEngine;
use crate::queue::Direction;
use crate::state::AppState;

/// A guest's track, and the host's queue row it follows.
#[derive(Debug, Clone)]
pub(super) struct GuestItem {
    pub entry: Entry,
    pub after_row: i64,
}

/// The guest's track the host's player is on.
#[derive(Debug, Clone, Copy)]
pub(super) struct Playing {
    pub entry: EntryId,
    pub track_id: i64,
    pub after_row: i64,
    /// When it was sent to the decoder: until the decoder takes it, the
    /// player still names the track before it.
    pub started: std::time::Instant,
}

/// The host side's guest tracks and what it knows of its own queue.
#[derive(Default)]
pub(super) struct GuestTracks {
    /// Not played yet, in the order they were added; the playing one stays
    /// here until it is over.
    pub items: Vec<GuestItem>,
    pub playing: Option<Playing>,
    /// The host's queue as the mirror last read it: the row under the
    /// cursor, the last row, and every row's index.
    pub current_row: Option<i64>,
    pub last_row: Option<i64>,
    pub row_index: HashMap<i64, usize>,
    /// Which read of the queue `row_index` was built from.
    pub indexed_read: u64,
    /// What the host's decoder was handed to play after the track playing,
    /// when the session decided it (lot 5).
    pub pending_next: Option<PendingNext>,
    /// The track a guest's track was handed after, when that track was
    /// taken out of the queue before it played: the mirror's next pass
    /// hands the decoder another next track (and takes this), and a
    /// hand-off to it before then is the session's.
    pub withdrawn_after: Option<i64>,
    /// This machine's own tracks among the items: in a session handed over
    /// to it (lot 7), the track of its own that was playing stays one of
    /// them until it ends. The mirror serves their files and covers.
    pub own_files: HashMap<EntryId, OwnFile>,
}

/// One of this machine's tracks among the items (lot 7).
#[derive(Debug, Clone)]
pub(super) struct OwnFile {
    pub track_id: i64,
    pub file: stream::ServedFile,
    pub cover: Option<PathBuf>,
}

/// A next track the session prepared for the host's decoder: a guest's
/// track (`entry`), or the library row after a guest's track (`None`, at the
/// queue `position`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingNext {
    pub after_track: i64,
    pub entry: Option<EntryId>,
    pub track_id: i64,
    pub row: i64,
    pub position: Option<i64>,
}

/// What became of a crossfade or gapless hand-off on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandOff {
    /// Not the session's: the library queue moves on as usual.
    NotMine,
    /// A guest's track took over: the library cursor stays where it is.
    Handled,
    /// The library row after a guest's track took over: the library queue
    /// moves on from the row that track followed, as usual.
    Library,
}

/// What the decoder must not be offered: the library row after the one
/// playing, while a guest's track comes first. Read by
/// `audio::next_track::send_next`, which has no handle on the session.
static NEXT_IS_A_GUESTS: AtomicBool = AtomicBool::new(false);

/// The track the library queue last handed the host's decoder to follow
/// another (`(after, next)`, `next` 0 for none): which of the session's
/// entries comes next, with shuffle and repeat as the queue has them.
static NEXT_OFFERED: std::sync::Mutex<NextOffered> = std::sync::Mutex::new(NextOffered {
    after: 0,
    next: None,
});

/// What the library queue handed the decoder after the track `after`: the
/// next track and its queue position, or nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NextOffered {
    pub after: i64,
    pub next: Option<(i64, i64)>,
}

/// Note what the library queue handed the decoder after `after`: the next
/// track and the queue position it comes from, or `None` for nothing.
pub fn note_next_offered(after: i64, next: Option<(i64, i64)>) {
    *NEXT_OFFERED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = NextOffered { after, next };
}

pub(super) fn next_offered() -> NextOffered {
    *NEXT_OFFERED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether the track after the one playing is a guest's, or a guest's plays.
pub fn next_is_a_guests() -> bool {
    NEXT_IS_A_GUESTS.load(Ordering::Acquire)
}

pub(super) fn set_next_is_a_guests(value: bool) {
    NEXT_IS_A_GUESTS.store(value, Ordering::Release);
}

impl GuestTracks {
    /// Whether a track before the host's first row plays: the row under the
    /// cursor has not played yet.
    fn leading(&self) -> bool {
        self.playing.is_some_and(|p| p.after_row == 0)
    }

    /// Place `entries` in the queue: at its end, or right after what plays.
    pub fn insert(&mut self, entries: Vec<Entry>, position: Position) {
        let current = if self.leading() && position == Position::Next {
            // Right after what plays, before the host's first row.
            Some(0)
        } else {
            self.current_row.or(self.last_row)
        };
        let Some(current) = current else {
            // An empty queue: they wait for the first row.
            self.items
                .extend(entries.into_iter().map(|entry| GuestItem {
                    entry,
                    after_row: 0,
                }));
            return;
        };
        let (anchor, at) = match position {
            Position::Next => {
                let at = match self.playing {
                    Some(p) if p.after_row == current => self
                        .items
                        .iter()
                        .position(|i| i.entry.id == p.entry)
                        .map_or(self.items.len(), |i| i + 1),
                    _ => self
                        .items
                        .iter()
                        .position(|i| i.after_row == current)
                        .unwrap_or(self.items.len()),
                };
                (current, at)
            }
            Position::End | Position::After(_) => {
                (self.last_row.unwrap_or(current), self.items.len())
            }
        };
        let new: Vec<GuestItem> = entries
            .into_iter()
            .map(|entry| GuestItem {
                entry,
                after_row: anchor,
            })
            .collect();
        self.items.splice(at..at, new);
    }

    /// After the host's queue was read again: a track whose row is gone, or
    /// behind the cursor, plays next. Those before the host's first row stay
    /// there while one of them plays.
    pub fn reanchor(&mut self) {
        let Some(current) = self.current_row else {
            return;
        };
        let here = self.row_index.get(&current).copied().unwrap_or(0);
        let playing = self.playing.map(|p| p.entry);
        let leading = self.leading();
        for item in &mut self.items {
            if Some(item.entry.id) == playing || (leading && item.after_row == 0) {
                continue;
            }
            let behind = match self.row_index.get(&item.after_row) {
                Some(index) => *index < here,
                None => true,
            };
            if behind {
                item.after_row = current;
            }
        }
    }

    /// The next guest's track after `row` that can play.
    pub fn first_after_row(
        &self,
        row: i64,
        present: impl Fn(ParticipantId) -> bool,
    ) -> Option<&GuestItem> {
        let playing = self.playing.map(|p| p.entry);
        self.items
            .iter()
            .find(|i| i.after_row == row && Some(i.entry.id) != playing && present(i.entry.owner))
    }

    /// The guest's track after `entry`, in the same place, that can play.
    pub fn after_entry(
        &self,
        entry: EntryId,
        row: i64,
        present: impl Fn(ParticipantId) -> bool,
    ) -> Option<&GuestItem> {
        let from = self.items.iter().position(|i| i.entry.id == entry)?;
        self.items[from + 1..]
            .iter()
            .find(|i| i.after_row == row && present(i.entry.owner))
    }

    /// The guest's track before `entry`, in the same place, that can play.
    pub fn before_entry(
        &self,
        entry: EntryId,
        row: i64,
        present: impl Fn(ParticipantId) -> bool,
    ) -> Option<&GuestItem> {
        let to = self.items.iter().position(|i| i.entry.id == entry)?;
        self.items[..to]
            .iter()
            .rev()
            .find(|i| i.after_row == row && present(i.entry.owner))
    }

    /// Take `entry` out; whether it was there.
    pub fn remove(&mut self, entry: EntryId) -> Option<GuestItem> {
        let at = self.items.iter().position(|i| i.entry.id == entry)?;
        stream::unroute(entry);
        self.own_files.remove(&entry);
        self.withdraw(|e| e == entry);
        Some(self.items.remove(at))
    }

    /// Forget the next track handed to the decoder if it is one of these.
    fn withdraw(&mut self, gone: impl Fn(EntryId) -> bool) {
        if let Some(p) = self.pending_next.filter(|p| p.entry.is_some_and(&gone)) {
            self.pending_next = None;
            self.withdrawn_after = Some(p.after_track);
        }
    }

    /// Take out what `owner` had still to play, the playing one excepted.
    pub fn drop_owner(&mut self, owner: ParticipantId) {
        let playing = self.playing.map(|p| p.entry);
        let mut gone = Vec::new();
        self.items.retain(|i| {
            let keep = i.entry.owner != owner || Some(i.entry.id) == playing;
            if !keep {
                stream::unroute(i.entry.id);
                gone.push(i.entry.id);
            }
            keep
        });
        self.own_files.retain(|entry, _| !gone.contains(entry));
        self.withdraw(|e| gone.contains(&e));
    }

    pub fn clear(&mut self) {
        for item in self.items.drain(..) {
            stream::unroute(item.entry.id);
        }
        self.own_files.clear();
        self.playing = None;
    }
}

/// What asks for the next turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// The track playing ended on its own.
    Ended,
    Next,
    Previous,
}

/// What a turn decided, taken under the lock and carried out after it.
enum Plan {
    /// Not the session's to decide: the library queue moves as usual.
    Library,
    /// Play this guest's track, after the library cursor moves to `row`.
    Play { entry: Box<Entry>, row: i64 },
    /// The guest's tracks here are over: the library moves on from the row
    /// they followed.
    StepLibrary,
    /// Back to the row the guest's track followed.
    JumpTo { row: i64 },
}

/// On the host, take a turn of the shared queue if it is the session's to
/// take: `true` when it did (a guest's track started, or the library moved on
/// after one), `false` when the library queue should move as it would
/// without a session.
pub async fn host_turn(app: &AppHandle, turn: Turn, intent: LoadIntent) -> bool {
    host_turn_on(app, turn, intent, None).await
}

/// [`host_turn`] for a guest's track the mirror found stuck: taken only if
/// `track_id` is still what the player is on, and still idle.
pub(super) async fn host_turn_if_stalled(app: &AppHandle, track_id: i64) -> bool {
    let engine = app.state::<Arc<AudioEngine>>();
    let shared = engine.shared();
    if shared.current_track_id.load(Ordering::Acquire) != track_id
        || shared.state() != crate::audio::state::PlayerState::Idle
    {
        return false;
    }
    let intent = engine.next_load_intent();
    host_turn_on(app, Turn::Ended, intent, Some(track_id)).await
}

async fn host_turn_on(
    app: &AppHandle,
    turn: Turn,
    intent: LoadIntent,
    stalled: Option<i64>,
) -> bool {
    let Some(ws) = app.try_state::<WaveSync>() else {
        return false;
    };
    let engine = app.state::<Arc<AudioEngine>>();
    let player_track = engine.shared().current_track_id.load(Ordering::Acquire);
    let (generation, plan, leaving) = {
        let mut inner = ws.lock();
        let generation = inner.generation;
        let Some(Session::Host(side)) = inner.session.as_mut() else {
            return false;
        };
        let state = side.host.state();
        let present = |p: ParticipantId| {
            state
                .participant(p)
                .is_some_and(|p| p.state != ParticipantState::Away)
        };
        let guests = &side.guests;
        let on_guest = guests.playing.filter(|p| p.track_id == player_track);
        if stalled.is_some() && on_guest.map(|p| p.track_id) != stalled {
            return false;
        }
        let plan = match (turn, on_guest) {
            (Turn::Ended | Turn::Next, Some(p)) => {
                match (
                    guests.after_entry(p.entry, p.after_row, present),
                    guests.current_row,
                ) {
                    (Some(next), _) => Plan::Play {
                        entry: Box::new(next.entry.clone()),
                        row: p.after_row,
                    },
                    // Before the host's first row: that row, under the
                    // cursor, has not played yet, and comes now.
                    (None, Some(row)) if p.after_row == 0 => Plan::JumpTo { row },
                    (None, _) => Plan::StepLibrary,
                }
            }
            (Turn::Ended | Turn::Next, None) => {
                // With nothing in the host's queue, its guests' tracks wait at
                // its start (row 0).
                let row = guests.current_row.unwrap_or(0);
                match guests.first_after_row(row, present).map(|i| (i, row)) {
                    Some((item, row)) => Plan::Play {
                        entry: Box::new(item.entry.clone()),
                        row,
                    },
                    None => Plan::Library,
                }
            }
            (Turn::Previous, Some(p)) => match guests.before_entry(p.entry, p.after_row, present) {
                Some(prev) => Plan::Play {
                    entry: Box::new(prev.entry.clone()),
                    row: p.after_row,
                },
                None => Plan::JumpTo { row: p.after_row },
            },
            (Turn::Previous, None) => Plan::Library,
        };
        // The guest's track being left is over once the turn is taken: by
        // `play` once its load has the dispatch, here for the library's moves.
        let leaving = on_guest.map(|p| Leaving {
            playing: p,
            played: turn != Turn::Previous,
        });
        // A jump back to the host's row settles it only once it is made:
        // without that row (gone, or a queue that is empty), the guest's
        // track goes on and stays the session's.
        if let (Some(l), Plan::StepLibrary) = (leaving, &plan) {
            l.apply(&mut side.guests);
        }
        tracing::debug!(
            ?turn,
            player_track,
            playing = ?side.guests.playing.map(|p| p.track_id),
            plan = match &plan {
                Plan::Library => "library",
                Plan::Play { .. } => "guest",
                Plan::StepLibrary => "step",
                Plan::JumpTo { .. } => "jump",
            },
            "wavesync: host turn"
        );
        (generation, plan, leaving)
    };
    match plan {
        Plan::Library => false,
        Plan::Play { entry, row } => {
            match play(app, generation, *entry, row, intent, leaving).await {
                // A newer choice won the dispatch: this turn is taken all the same,
                // and nothing else loads in its place.
                Sent::Yes | Sent::Superseded => true,
                Sent::Failed => false,
            }
        }
        Plan::StepLibrary => {
            if turn == Turn::Ended {
                // Nothing else will move the queue at the end of a detached
                // track: the library's own Next does, from the row it followed.
                // Boxed: the step asks this function first, which makes the two
                // futures each other's part.
                let _ = Box::pin(crate::player_actions::step(
                    app,
                    Direction::Next,
                    "wavesync",
                ))
                .await;
                true
            } else {
                // Next from the caller's own library path.
                false
            }
        }
        Plan::JumpTo { row } => {
            if jump_to_row(app, row, intent).await == crate::player_actions::Moved::Track {
                if let Some(l) = leaving {
                    ws.with_host(generation, |side| l.apply(&mut side.guests));
                }
            }
            true
        }
    }
}

/// On the host, hand the decoder what comes after the track playing when it
/// is the session's to say: a guest's track, or the row after one. `false`
/// when the library queue answers as usual.
pub async fn host_prepare_next(app: &AppHandle) -> bool {
    let Some(ws) = app.try_state::<WaveSync>() else {
        return false;
    };
    let engine = app.state::<Arc<AudioEngine>>();
    let player_track = engine.shared().current_track_id.load(Ordering::Acquire);
    if player_track == 0 {
        return false;
    }
    {
        // The decoder already went on to what the session handed it, and
        // the hand-off is not settled yet: nothing to hand now.
        let inner = ws.lock();
        if let Some(Session::Host(side)) = inner.session.as_ref() {
            if side
                .guests
                .pending_next
                .is_some_and(|p| p.track_id == player_track)
            {
                return true;
            }
        }
    }
    enum Next {
        Guest {
            entry: Box<Entry>,
            row: i64,
        },
        RowAfter {
            row: i64,
        },
        /// Nothing ahead: the turn plays the row under the cursor.
        Turn,
    }
    let (generation, next) = {
        let inner = ws.lock();
        let Some(Session::Host(side)) = inner.session.as_ref() else {
            return false;
        };
        let generation = inner.generation;
        let state = side.host.state();
        let present = |p: ParticipantId| {
            state
                .participant(p)
                .is_some_and(|p| p.state != ParticipantState::Away)
        };
        let guests = &side.guests;
        let next = match guests.playing.filter(|p| p.track_id == player_track) {
            Some(p) => match guests.after_entry(p.entry, p.after_row, present) {
                Some(next) => Next::Guest {
                    entry: Box::new(next.entry.clone()),
                    row: p.after_row,
                },
                // Before the host's first row: the turn plays the row under
                // the cursor when this track ends, nothing is handed ahead.
                None if p.after_row == 0 => Next::Turn,
                None => Next::RowAfter { row: p.after_row },
            },
            None => {
                let row = guests.current_row.unwrap_or(0);
                match guests.first_after_row(row, present) {
                    Some(item) => Next::Guest {
                        entry: Box::new(item.entry.clone()),
                        row,
                    },
                    None => return false,
                }
            }
        };
        (generation, next)
    };
    let state = app.state::<AppState>();
    let Ok((pool, profile_id)) = state.require_profile_snapshot().await else {
        return true;
    };
    let _publish = engine.lock_publish().await;
    match next {
        Next::Guest { entry, row } => {
            let Some(locator) = stream::locator(&entry) else {
                return true;
            };
            // Already handed: nothing to send again. A session that ended
            // meanwhile hands nothing.
            let fresh = ws.with_host(generation, |side| {
                // Chosen before the awaits above: taken out meanwhile (its
                // route with it), it is not handed, and the choice is made
                // again on what the queue holds now.
                if !side.guests.items.iter().any(|i| i.entry.id == entry.id) {
                    return Err(());
                }
                let same = side
                    .guests
                    .pending_next
                    .is_some_and(|p| p.after_track == player_track && p.entry == Some(entry.id));
                if same {
                    return Ok(None);
                }
                let track_id = crate::commands::player::next_radio_track_id();
                side.guests.pending_next = Some(PendingNext {
                    after_track: player_track,
                    entry: Some(entry.id),
                    track_id,
                    row,
                    position: None,
                });
                Ok(Some(track_id))
            });
            let track_id = match fresh {
                Some(Ok(Some(track_id))) => track_id,
                Some(Err(())) => {
                    crate::audio::next_track::revise_soon(app);
                    return true;
                }
                _ => return true,
            };
            tracing::debug!(
                after = player_track,
                next = track_id,
                "wavesync: a guest's track handed to the decoder"
            );
            let gain = entry.gain.unwrap_or_default();
            let _ = engine.send(AudioCmd::SetNextTrack {
                after: player_track,
                path: PathBuf::from(locator),
                track_id,
                duration_ms: entry.duration_ms,
                source_type: crate::audio::decoder::FILE_SOURCE_TYPE.to_string(),
                source_id: None,
                replay_gain: TrackGain {
                    gain_db: gain.track_gain_db.map(f64::from),
                    peak: gain.track_peak.map(f64::from),
                    peak_unverified: false,
                    album_gain_db: gain.album_gain_db.map(f64::from),
                    album_peak: gain.album_peak.map(f64::from),
                },
                same_album: false,
                crossfade_ms: 0,
                automix_fade: None,
            });
        }
        Next::Turn => {
            // A guest's track handed after this one is withdrawn from the
            // decoder, still offered or taken out of the queue since:
            // nothing replaces it.
            // Each taken back only if it is after this very track: what
            // was decided before the publish lock may be stale by now.
            let ours = ws.with_host(generation, |side| {
                let guests = &mut side.guests;
                let offered = guests
                    .pending_next
                    .is_some_and(|p| p.after_track == player_track);
                if offered {
                    guests.pending_next = None;
                }
                let withdrawn = guests.withdrawn_after == Some(player_track);
                if withdrawn {
                    guests.withdrawn_after = None;
                }
                offered || withdrawn
            });
            if ours == Some(true) {
                let _ = engine.send(AudioCmd::ClearNextTrack {
                    after: player_track,
                });
            }
            return true;
        }
        Next::RowAfter { row } => {
            let repeat = crate::queue::read_repeat_mode(&pool).await;
            let Ok(Some((position, track))) =
                crate::queue::peek_step(&pool, Direction::Next, repeat).await
            else {
                tracing::debug!(
                    after = player_track,
                    "wavesync: no row after the guest's track"
                );
                // Only an offer made after this very track is withdrawn.
                let ours = ws.with_host(generation, |side| {
                    if side
                        .guests
                        .pending_next
                        .is_some_and(|p| p.after_track == player_track)
                    {
                        side.guests.pending_next = None;
                    }
                });
                if ours.is_some() {
                    let _ = engine.send(AudioCmd::ClearNextTrack {
                        after: player_track,
                    });
                }
                return true;
            };
            tracing::debug!(
                after = player_track,
                next = track.id,
                "wavesync: the row after a guest's track"
            );
            let fresh = ws.with_host(generation, |side| {
                let same = side.guests.pending_next.is_some_and(|p| {
                    p.after_track == player_track && p.track_id == track.id && p.entry.is_none()
                });
                side.guests.pending_next = Some(PendingNext {
                    after_track: player_track,
                    entry: None,
                    track_id: track.id,
                    row,
                    position: Some(position),
                });
                !same
            });
            if fresh != Some(true) {
                return true;
            }
            let replay_gain = crate::commands::player::fetch_replay_gain(&pool, track.id).await;
            // A row the user set to play from the server, from the whole
            // copy fetched ahead for it; its file when that copy is not on
            // disk, since this answer is not sent again once it is.
            let path = crate::commands::player::plan_next_path(&pool, profile_id, &track)
                .await
                .ready()
                .unwrap_or_else(|| track.as_path());
            let _ = engine.send(AudioCmd::SetNextTrack {
                after: player_track,
                path,
                track_id: track.id,
                duration_ms: track.duration_ms.max(0) as u64,
                source_type: "manual".into(),
                source_id: None,
                replay_gain,
                same_album: false,
                crossfade_ms: 0,
                automix_fade: None,
            });
        }
    }
    true
}

/// On the host, after the decoder handed off from `finished` to `taken`:
/// settle the session's side of it.
pub fn host_handed_off(app: &AppHandle, finished: i64, taken: i64) -> HandOff {
    let Some(ws) = app.try_state::<WaveSync>() else {
        return HandOff::NotMine;
    };
    // The hand-off is the session's only when the decoder took the track
    // the session handed it after `finished`: a next track handed by
    // anything else since leaves the session's one unplayed.
    let outcome = ws.with_host_now(|side| {
        let guests = &mut side.guests;
        if guests
            .pending_next
            .is_some_and(|p| p.after_track == finished && p.track_id != taken)
        {
            guests.pending_next = None;
        }
        let Some(pending) = guests.pending_next.filter(|p| p.after_track == finished) else {
            // The decoder went on to a guest's track taken out meanwhile:
            // the session's, and it ends like any guest's track.
            if guests.withdrawn_after == Some(finished) {
                guests.withdrawn_after = None;
                return (HandOff::Handled, None);
            }
            return (HandOff::NotMine, None);
        };
        guests.pending_next = None;
        // The guest's track that ended is over.
        if let Some(p) = guests.playing.filter(|p| p.track_id == finished) {
            guests.remove(p.entry);
            guests.playing = None;
        }
        tracing::debug!(
            finished,
            now = pending.track_id,
            guest = pending.entry.is_some(),
            "wavesync: hand-off"
        );
        let outcome = match pending.entry {
            Some(entry) => {
                guests.playing = Some(Playing {
                    entry,
                    track_id: pending.track_id,
                    after_row: pending.row,
                    started: std::time::Instant::now(),
                });
                // What it went on to, for the player bar and the media card:
                // the decoder announces only what it loads.
                let shown = guests
                    .items
                    .iter()
                    .find(|i| i.entry.id == entry)
                    .map(|i| i.entry.clone());
                let went_on = shown.map(|entry| {
                    let cover = super::announce::host_cover(side, &entry);
                    let path = stream::locator(&entry);
                    (pending.track_id, entry, path, cover)
                });
                (HandOff::Handled, went_on)
            }
            None => (HandOff::Library, None),
        };
        side.wake_mirror();
        outcome
    });
    let (outcome, went_on) = outcome.unwrap_or((HandOff::NotMine, None));
    if let Some((track_id, entry, path, cover)) = went_on {
        super::announce::went_on(app, track_id, &entry, path, cover);
    }
    outcome
}

/// The guest's track a turn leaves, and whether it counts as played.
#[derive(Debug, Clone, Copy)]
pub(super) struct Leaving {
    playing: Playing,
    played: bool,
}

impl Leaving {
    fn apply(self, guests: &mut GuestTracks) {
        if guests
            .playing
            .is_some_and(|p| p.entry == self.playing.entry)
        {
            guests.playing = None;
        }
        if self.played {
            guests.remove(self.playing.entry);
        }
    }
}

/// What became of a load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sent {
    Yes,
    /// A newer load claimed the dispatch first: it is what plays.
    Superseded,
    /// Nothing was sent (the session, the profile or the track is gone).
    Failed,
}

/// Where row `row` of the host's queue is now, read from the queue itself:
/// the mirror's index may be a moment old. A missing row counts 0 like the
/// first one: ask [`row_exists`] first.
async fn index_of_row(pool: &sqlx::SqlitePool, row: i64) -> Option<i64> {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM queue_item q JOIN track t ON t.id = q.track_id \
         WHERE q.position < (SELECT position FROM queue_item WHERE id = ?) \
         AND EXISTS (SELECT 1 FROM queue_item WHERE id = ?)",
    )
    .bind(row)
    .bind(row)
    .fetch_one(pool)
    .await
    .ok()
}

/// Whether row `row` is still in the host's queue.
async fn row_exists(pool: &sqlx::SqlitePool, row: i64) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM queue_item WHERE id = ?")
        .bind(row)
        .fetch_one(pool)
        .await
        .is_ok_and(|n| n > 0)
}

/// Play a guest's track on the host, after moving the library cursor to the
/// row it follows (so that the library moves on from there afterwards).
/// `leaving` is the guest's track the turn leaves, settled once this load
/// has the dispatch.
pub(super) async fn play(
    app: &AppHandle,
    generation: u64,
    entry: Entry,
    row: i64,
    intent: LoadIntent,
    leaving: Option<Leaving>,
) -> Sent {
    let Some(locator) = stream::locator(&entry) else {
        return Sent::Failed;
    };
    let engine = app.state::<Arc<AudioEngine>>();
    let state = app.state::<AppState>();
    let track_id = crate::commands::player::next_radio_track_id();
    let Ok(pool) = state.require_profile_pool().await else {
        return Sent::Failed;
    };
    let _publish = engine.lock_publish().await;
    // Resolved in the queue as it stands under the lock, which every
    // producer that changes it holds too.
    let index = if row_exists(&pool, row).await {
        index_of_row(&pool, row).await
    } else {
        None
    };
    // Still in the queue: its owner may have taken it out meanwhile.
    let still_there = app.state::<WaveSync>().with_host(generation, |side| {
        side.guests.items.iter().any(|i| i.entry.id == entry.id)
    });
    if still_there != Some(true) {
        return Sent::Failed;
    }
    if !engine.claim_dispatch(intent) {
        return Sent::Superseded;
    }
    if let Some(index) = index {
        if let Err(err) = crate::queue::commit_index(&pool, index).await {
            tracing::warn!(%err, "wavesync: the queue cursor was not moved");
            return Sent::Failed;
        }
    }
    let recorded = app.state::<WaveSync>().with_host(generation, |side| {
        // Taken out while the cursor was written: nothing to play.
        if !side.guests.items.iter().any(|i| i.entry.id == entry.id) {
            return None;
        }
        if let Some(leaving) = leaving {
            leaving.apply(&mut side.guests);
        }
        side.guests.playing = Some(Playing {
            entry: entry.id,
            track_id,
            after_row: row,
            started: std::time::Instant::now(),
        });
        side.wake_mirror();
        Some(super::announce::host_cover(side, &entry))
    });
    let Some(Some(cover)) = recorded else {
        return Sent::Failed;
    };
    state.remote_playback.clear();
    state.external_playback.clear();
    state.podcast_playback.clear();
    let gain = entry.gain.unwrap_or_default();
    let sent = engine.send(AudioCmd::LoadRemoteFileAndPlay {
        intent,
        // Read from its owner: no library row here, no history, no server.
        origin: DetachedOrigin::File,
        path: PathBuf::from(locator),
        start_ms: 0,
        track_id,
        duration_ms: entry.duration_ms,
        title: Some(entry.title.clone()),
        artist: super::announce::artists(&entry),
        artwork_url: cover.as_ref().map(|p| p.display().to_string()),
        fallback_url: None,
        discard_on_failure: false,
        replay_gain: TrackGain {
            gain_db: gain.track_gain_db.map(f64::from),
            peak: gain.track_peak.map(f64::from),
            peak_unverified: false,
            album_gain_db: gain.album_gain_db.map(f64::from),
            album_peak: gain.album_peak.map(f64::from),
        },
    });
    crate::commands::player::emit_queue_changed(app);
    match sent {
        Ok(()) => {
            super::announce::media_card(app, &entry, cover.as_deref(), track_id);
            super::announce::after_load(app, generation, &entry, cover.as_deref(), track_id);
            Sent::Yes
        }
        Err(err) => {
            tracing::warn!(%err, "wavesync: a guest's track was not sent to the decoder");
            Sent::Failed
        }
    }
}

/// Back to the host's own row `row`, wherever it is in the queue at the
/// jump, under the turn's `intent`.
async fn jump_to_row(
    app: &AppHandle,
    row: i64,
    intent: LoadIntent,
) -> crate::player_actions::Moved {
    let state = app.state::<AppState>();
    let Ok((pool, profile_id)) = state.require_profile_snapshot().await else {
        return crate::player_actions::Moved::Nothing;
    };
    crate::player_actions::play_row_with(app, &pool, profile_id, row, "wavesync", intent).await
}

/// Play the guest's track `entry` now, on the host's own gesture or a
/// guest's request: `None` when it is not a guest's track, else whether it
/// started.
pub(super) async fn play_now(app: &AppHandle, entry: EntryId, intent: LoadIntent) -> Option<bool> {
    let player_track = app
        .state::<Arc<AudioEngine>>()
        .shared()
        .current_track_id
        .load(Ordering::Acquire);
    let found = {
        let ws = app.state::<WaveSync>();
        let inner = ws.lock();
        let generation = inner.generation;
        match inner.session.as_ref() {
            Some(Session::Host(side)) => side
                .guests
                .items
                .iter()
                .find(|i| i.entry.id == entry)
                .map(|i| {
                    let leaving = side
                        .guests
                        .playing
                        .filter(|p| p.track_id == player_track && p.entry != entry)
                        .map(|p| Leaving {
                            playing: p,
                            played: true,
                        });
                    (generation, i.entry.clone(), i.after_row, leaving)
                }),
            _ => None,
        }
    };
    let (generation, entry, row, leaving) = found?;
    Some(play(app, generation, entry, row, intent, leaving).await != Sent::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use waveflow_core::wavesync::Gain;

    fn entry(n: u8, owner: u32) -> Entry {
        Entry {
            id: EntryId::from_bytes([n; 16]),
            owner: ParticipantId(owner),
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
            gain: Some(Gain::default()),
        }
    }

    /// Rows 10, 20, 30, the cursor on 20.
    fn tracks() -> GuestTracks {
        GuestTracks {
            current_row: Some(20),
            last_row: Some(30),
            row_index: [(10, 0), (20, 1), (30, 2)].into_iter().collect(),
            ..GuestTracks::default()
        }
    }

    fn order(t: &GuestTracks) -> Vec<(u8, i64)> {
        t.items
            .iter()
            .map(|i| (i.entry.id.as_bytes()[0], i.after_row))
            .collect()
    }

    #[test]
    fn add_to_queue_goes_last_and_play_next_after_what_plays() {
        let mut t = tracks();
        t.insert(vec![entry(1, 2)], Position::End);
        t.insert(vec![entry(2, 2)], Position::Next);
        t.insert(vec![entry(3, 2)], Position::Next);
        // Play next lands before the ones already waiting after the row
        // that plays, most recent first, as in the host's own queue.
        assert_eq!(order(&t), vec![(1, 30), (3, 20), (2, 20)]);

        // While a guest's track plays, Play next comes right after it.
        t.playing = Some(Playing {
            entry: EntryId::from_bytes([3; 16]),
            track_id: -1,
            after_row: 20,
            started: std::time::Instant::now(),
        });
        t.insert(vec![entry(4, 2)], Position::Next);
        assert_eq!(order(&t), vec![(1, 30), (3, 20), (4, 20), (2, 20)]);
    }

    #[test]
    fn a_track_left_behind_plays_next() {
        let mut t = tracks();
        t.insert(vec![entry(1, 2)], Position::Next);
        t.insert(vec![entry(2, 2)], Position::End);
        // The host started an album: none of the old rows is left.
        t.row_index = [(40, 0), (41, 1)].into_iter().collect();
        t.current_row = Some(40);
        t.last_row = Some(41);
        t.reanchor();
        assert_eq!(order(&t), vec![(1, 40), (2, 40)]);
    }

    #[test]
    fn the_turns_skip_an_absent_owner_and_stay_in_place() {
        let mut t = tracks();
        t.insert(vec![entry(1, 2), entry(2, 3), entry(3, 2)], Position::Next);
        let present = |p: ParticipantId| p != ParticipantId(3);
        let first = t.first_after_row(20, present).unwrap().entry.id;
        assert_eq!(first, EntryId::from_bytes([1; 16]));
        let next = t.after_entry(first, 20, present).unwrap().entry.id;
        assert_eq!(next, EntryId::from_bytes([3; 16]));
        assert!(t.after_entry(next, 20, present).is_none());
        assert!(t.first_after_row(10, present).is_none());
        // Previous steps back over the absent owner's track too.
        let prev = t.before_entry(next, 20, present).unwrap().entry.id;
        assert_eq!(prev, first);
        assert!(t.before_entry(first, 20, present).is_none());
        let back = t.before_entry(next, 20, |_| true).unwrap().entry.id;
        assert_eq!(back, EntryId::from_bytes([2; 16]));

        // An owner who leaves takes along what it had still to play.
        t.drop_owner(ParticipantId(2));
        assert_eq!(order(&t), vec![(2, 20)]);
    }
}
