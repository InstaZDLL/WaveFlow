//! A guest hearing the host: its player follows the host's anchor (RFC-010
//! decision 4, level 1).
//!
//! A task per joined session looks, a few times a second, at what the host
//! plays (the replica's anchor, read on the host's clock as the round trips
//! estimate it) and at what this machine's player does, and lets
//! [`clock::follow`] decide: load the host's track at the host's position,
//! seek, pause, resume, stop, or leave it alone. The track is the host's
//! file, streamed by range ([`super::stream`]); it plays as a file played
//! without importing it, with a negative id, so it writes no history here,
//! and its end advances nothing: the host's next anchor does.
//!
//! When the host lets this machine in, its own playback stops, its resume
//! point is written first, and its queue is not touched; when it leaves,
//! the host's track stops and the player bar shows this library's own
//! track again, where it was, for Play to pick up.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use waveflow_core::playback::replay_gain::TrackGain;
use waveflow_core::wavesync::clock::{self, Follow, Local, Sample};
use waveflow_core::wavesync::wire::GuestMessage;
use waveflow_core::wavesync::{Anchor, Entry, EntryId};

use super::{stream, text, WaveSync};
use crate::audio::engine::{AudioCmd, DetachedOrigin, LoadIntent};
use crate::audio::state::PlayerState;
use crate::audio::AudioEngine;
use crate::state::AppState;

/// How often the player is compared with the host.
const TICK: Duration = Duration::from_millis(200);

/// How often the host's clock is probed.
const PING_EVERY: Duration = Duration::from_secs(2);

/// Clock probes kept: the fastest half of them is believed.
const SAMPLES_KEPT: usize = 12;

/// After a load or a seek, the player is left to settle this long before it
/// is moved again: a stream that is still opening reports a position that
/// is not moving yet.
const SETTLE: Duration = Duration::from_millis(1_500);

/// How close to its end a track may be while the other side has already
/// changed, on top of the crossfade, before the guest is moved by hand.
const CHANGE_WINDOW_MS: u64 = 2_500;

/// After a change of track this machine's decoder made on its own: no seek
/// meanwhile (lot 5).
const SETTLE_AFTER_CHANGE: Duration = Duration::from_secs(4);

/// A load of the same entry that did not start is tried again after this.
const RETRY: Duration = Duration::from_secs(3);

/// The host's track as this machine plays it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Loaded {
    pub entry: EntryId,
    pub track_id: i64,
    /// Its length, kept here: a guest's track leaves the queue the moment
    /// the host goes past it, while this machine may still be ending it.
    pub duration_ms: u64,
}

/// What a joined session's follower keeps.
pub(super) struct FollowState {
    started: Instant,
    samples: Vec<Sample>,
    pub loaded: Option<Loaded>,
    took_over: bool,
    settle_until: Option<Instant>,
    last_load: Option<(EntryId, Instant)>,
    pub port: Option<Arc<stream::ReadPort>>,
    /// The next entry, as the decoder was handed it (lot 5).
    pub prepared: Option<super::next::Prepared>,
    /// Every track id handed to the decoder for the coming change, with its
    /// entry: the decoder may go on with an earlier one than the last sent
    /// (a replacement it did not take), and that one is ours too.
    pub handed: Vec<(i64, EntryId, u64)>,
    /// The intent of the session's last load: while no newer one is claimed,
    /// what the decoder plays or is about to play is the session's, even
    /// before it publishes the track's id.
    intent: Option<LoadIntent>,
}

impl FollowState {
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
            samples: Vec::new(),
            loaded: None,
            took_over: false,
            settle_until: None,
            last_load: None,
            port: None,
            prepared: None,
            handed: Vec::new(),
            intent: None,
        }
    }

    pub(super) fn local_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// A pong for the probe sent at `sent_ms`.
    pub(super) fn pong(&mut self, sent_ms: u64, host_ms: u64) {
        self.samples.push(Sample {
            sent_ms,
            host_ms,
            received_ms: self.local_ms(),
        });
        if self.samples.len() > SAMPLES_KEPT {
            self.samples.remove(0);
        }
    }

    /// The session has a new host (lot 7): its clock is another, estimated
    /// again from the first round trips to it.
    pub(super) fn new_clock(&mut self) {
        self.samples.clear();
    }

    fn offset(&self) -> Option<i64> {
        clock::estimate_offset(&self.samples)
    }
}

/// What one look at the session gives.
struct Look {
    anchor: Anchor,
    host_now: u64,
    /// The entry under the anchor, when it may be read, and this machine's
    /// own file of it when it is one of its tracks.
    entry: Option<(Entry, Option<PathBuf>)>,
    loaded: Option<Loaded>,
    take_over: bool,
    settling: bool,
    retry_wait: bool,
    transition: waveflow_core::wavesync::Transition,
    /// Where the entry this machine plays stands against the anchor's: one
    /// before it (the host changed track first), one after it (this
    /// machine did), with the length of the anchor's entry.
    neighbour: Neighbour,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Neighbour {
    Same,
    /// This machine is still on the entry before the anchor's, which is
    /// this long.
    Behind {
        local_duration_ms: u64,
    },
    /// This machine already plays the entry after the anchor's, which is
    /// this long.
    Ahead {
        anchor_duration_ms: u64,
    },
    Other,
}

/// Follow the host for the joined session `generation`, until it ends.
pub(super) fn spawn(app: &AppHandle, generation: u64) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move { run(&app, generation).await });
}

async fn run(app: &AppHandle, generation: u64) {
    let ws = app.state::<WaveSync>();
    let engine = app.state::<Arc<AudioEngine>>();
    let mut pinged: Option<Instant> = None;
    loop {
        if !pinged.is_some_and(|t| t.elapsed() < PING_EVERY) {
            pinged = Some(Instant::now());
            let sent = ws.with_guest(generation, |side| {
                let sent_ms = side.follow.local_ms();
                side.send(text(&GuestMessage::Ping { sent_ms }));
            });
            if sent.is_none() {
                return;
            }
        }
        let look = ws.with_guest(generation, |side| {
            let replica = side.replica.as_ref()?;
            let offset = side.follow.offset()?;
            let state = replica.state();
            let anchor = state.anchor();
            let entry = anchor
                .entry
                .and_then(|e| state.readable(e))
                .filter(|e| e.size > 0)
                .cloned()
                // One of this machine's own tracks plays from its own file.
                .map(|e| {
                    let local = side.own.get(&e.id).map(|o| o.path.clone());
                    (e, local)
                });
            let now = Instant::now();
            let follow = &side.follow;
            let neighbour = match (follow.loaded, anchor.entry) {
                (Some(mine), Some(theirs)) if mine.entry == theirs => Neighbour::Same,
                // The anchor moved to the entry this machine has ready next:
                // the entry it plays may already have left the queue (a
                // guest's track does when the host goes past it).
                (Some(mine), Some(theirs))
                    if follow.prepared.is_some_and(|p| p.entry == theirs) =>
                {
                    Neighbour::Behind {
                        local_duration_ms: mine.duration_ms,
                    }
                }
                (Some(mine), Some(theirs)) => {
                    match (state.index_of(mine.entry), state.index_of(theirs)) {
                        (Some(m), Some(t)) if m + 1 == t => Neighbour::Behind {
                            local_duration_ms: state.queue()[m].duration_ms,
                        },
                        (Some(m), Some(t)) if m == t + 1 => Neighbour::Ahead {
                            anchor_duration_ms: state.queue()[t].duration_ms,
                        },
                        _ => Neighbour::Other,
                    }
                }
                _ => Neighbour::Other,
            };
            Some(Look {
                transition: state.transition(),
                neighbour,
                anchor,
                host_now: clock::host_now(follow.local_ms(), offset),
                entry,
                loaded: follow.loaded,
                take_over: !follow.took_over,
                settling: follow.settle_until.is_some_and(|t| now < t),
                retry_wait: follow
                    .last_load
                    .is_some_and(|(e, at)| Some(e) == anchor.entry && at.elapsed() < RETRY),
            })
        });
        let look = match look {
            None => return,
            Some(None) => {
                tokio::time::sleep(TICK).await;
                continue;
            }
            Some(Some(look)) => look,
        };
        if look.take_over {
            // Written first, off the lock; what follows applies only if the
            // session is still the one that asked.
            crate::startup::resume_point::write_resume_point(app).await;
            if ws
                .with_guest(generation, |side| {
                    take_over(app);
                    // The session's time, in place of this machine's speed
                    // and transposition, until `stop` gives them back.
                    super::hold_time(app);
                    side.follow.took_over = true;
                })
                .is_none()
            {
                return;
            }
        }

        let shared = engine.shared();
        // The host's way of changing tracks, under the lock `stop` releases
        // it under and only for this session: a tick still on its way when
        // the session ends must not put it back after.
        if ws
            .with_guest(generation, |_| super::next::apply(shared, &look.transition))
            .is_none()
        {
            return;
        }
        // The next entry ready. Handed after the lock, but keyed to the
        // entry playing, so a late one finds nothing to follow.
        super::next::guest_prepare_next(app);
        // The covers around the entry playing, asked of the host.
        super::covers::want(app, generation);
        let player_track = shared.current_track_id.load(Ordering::Acquire);
        let state = shared.state();
        // The decoder went on to the entry it was handed: that one plays now.
        let promoted = ws.with_guest(generation, |side| {
            let mut went_on = None;
            let follow = &mut side.follow;
            let known = follow.loaded.is_some_and(|l| l.track_id == player_track);
            if let Some(&(track_id, entry, duration_ms)) = follow
                .handed
                .iter()
                .find(|(id, _, _)| *id == player_track)
                .filter(|_| !known)
            {
                tracing::debug!(
                    track_id,
                    position_ms = app
                        .state::<Arc<AudioEngine>>()
                        .shared()
                        .current_position_ms(),
                    "wavesync: the decoder went on to the next entry"
                );
                follow.prepared = None;
                follow.handed.clear();
                follow.loaded = Some(Loaded {
                    entry,
                    track_id,
                    duration_ms,
                });
                follow.last_load = Some((entry, Instant::now()));
                // Both players changed at their own end of the track: left
                // alone while the host's clock restarts and its anchor
                // settles, rather than seeking on an anchor taken mid-change.
                follow.settle_until = Some(Instant::now() + SETTLE_AFTER_CHANGE);
                went_on = Some((track_id, entry));
            }
            let loaded = follow.loaded;
            // What it went on to, for the player bar and the media card: the
            // decoder announces only what it loads.
            let went_on = went_on.and_then(|(track_id, entry)| {
                let replica = side.replica.as_ref()?;
                let state = replica.state();
                let entry = state.queue().get(state.index_of(entry)?)?.clone();
                let path = match side.own.get(&entry.id) {
                    Some(own) => Some(own.path.display().to_string()),
                    None => super::stream::locator(&entry),
                };
                let cover = super::announce::guest_cover(side, &entry);
                Some((track_id, entry, path, cover))
            });
            (loaded, went_on)
        });
        let (promoted, went_on) = promoted.unzip();
        if let Some((track_id, entry, path, cover)) = went_on.flatten() {
            super::announce::went_on(app, track_id, &entry, path, cover);
        }
        let loaded = promoted.flatten().or(look.loaded);
        if loaded.map(|l| l.entry) != look.loaded.map(|l| l.entry) {
            // The decoder changed track just now, before the anchor may
            // have: placed against it at the next look, never reloaded.
            tokio::time::sleep(TICK).await;
            continue;
        }
        let neighbour = look.neighbour;
        let ours = loaded.filter(|l| l.track_id == player_track);
        // A load that failed leaves the player idle on our id: it is not
        // playing the entry, and the next look loads it again.
        let local = Local {
            entry: ours
                .filter(|_| !matches!(state, PlayerState::Idle))
                .map(|l| l.entry),
            position_ms: shared.current_position_ms(),
            playing: state == PlayerState::Playing,
            buffering: state == PlayerState::Loading,
        };
        // The host's track ran out here first (it started a little ahead):
        // the host's next anchor moves on, and nothing is replayed meanwhile.
        // If the host went back in it instead (a restart), it is loaded again.
        let ended_here =
            state == PlayerState::Ended && ours.is_some_and(|l| Some(l.entry) == look.anchor.entry);
        let host_at = look.anchor.position_at(look.host_now);
        // A change of track under way on one side and not yet on the other:
        // the decoder makes it here at its own end, gapless or faded as the
        // host does, and the anchor catches up.
        // Only while the host plays: a host paused near the end stops this
        // machine as anywhere else.
        let window_ms = u64::from(look.transition.crossfade_ms) + CHANGE_WINDOW_MS;
        let changing = look.anchor.playing
            && match neighbour {
                Neighbour::Behind { local_duration_ms } => {
                    ours.is_some()
                        && local.playing
                        && local_duration_ms.saturating_sub(local.position_ms) < window_ms
                }
                // This machine already went on: the host's end is near, or this
                // machine is still at the start of the next one.
                Neighbour::Ahead { anchor_duration_ms } => {
                    anchor_duration_ms.saturating_sub(host_at) < window_ms
                        || local.position_ms < window_ms
                }
                _ => false,
            };
        let decision = if changing || (ended_here && host_at + clock::DRIFT_MS >= local.position_ms)
        {
            Follow::InSync
        } else if ended_here {
            clock::follow(
                &look.anchor,
                look.host_now,
                &Local {
                    entry: None,
                    ..local
                },
            )
        } else {
            clock::follow(&look.anchor, look.host_now, &local)
        };
        match decision {
            Follow::InSync => {}
            Follow::Load {
                position_ms,
                playing,
                ..
            } => {
                if !playing {
                    // The host paused on a track this machine is not on: it
                    // is loaded when the host plays it.
                    if ours.is_some() && local.playing {
                        let _ = engine.send(AudioCmd::Pause);
                    }
                } else if let Some((entry, local)) = look.entry.filter(|_| !look.retry_wait) {
                    tracing::debug!(
                        entry = %entry.id,
                        ?neighbour,
                        local_entry = ?local.as_ref().map(|_| ()),
                        "wavesync: loading the host's entry"
                    );
                    load(app, generation, entry, local, position_ms).await;
                } else if ours.is_some() && local.playing {
                    // The host plays something this machine cannot read (a
                    // track on a share, DSD): the previous one stops.
                    let _ = engine.send(AudioCmd::Stop);
                }
            }
            // Each sent under the session's lock and only for this session:
            // a tick that ends after the session must not move the player
            // this machine took back meanwhile.
            Follow::Seek { position_ms } => {
                if !look.settling {
                    ws.with_guest(generation, |side| {
                        let _ = engine.seek(position_ms);
                        side.follow.settle_until = Some(Instant::now() + SETTLE);
                    });
                }
            }
            Follow::Resume { position_ms } => {
                // While the clock settles the position is not trusted, but
                // the host playing again is.
                let seek =
                    !look.settling && local.position_ms.abs_diff(position_ms) > clock::DRIFT_MS;
                ws.with_guest(generation, |side| {
                    if seek {
                        let _ = engine.seek(position_ms);
                        side.follow.settle_until = Some(Instant::now() + SETTLE);
                    }
                    let _ = engine.send(AudioCmd::Resume);
                });
            }
            Follow::Pause { .. } => {
                ws.with_guest(generation, |_| {
                    let _ = engine.send(AudioCmd::Pause);
                });
            }
            Follow::Stop => {
                ws.with_guest(generation, |side| {
                    if ours.is_some() {
                        let _ = engine.send(AudioCmd::Stop);
                    }
                    side.follow.loaded = None;
                });
            }
        }
        tokio::time::sleep(TICK).await;
    }
}

/// This machine's own playback steps aside for the host's; its resume point
/// was written just before, so leaving brings it back.
fn take_over(app: &AppHandle) {
    let engine = app.state::<Arc<AudioEngine>>();
    // A load of this machine's own still on its way (a ticket awaited)
    // starts nothing once the session has taken the player: the decoder
    // drops a load older than the newest claimed.
    engine.claim_dispatch(engine.next_load_intent());
    if !matches!(
        engine.shared().state(),
        PlayerState::Idle | PlayerState::Ended
    ) {
        let _ = engine.send(AudioCmd::Stop);
    }
    let state = app.state::<AppState>();
    state.remote_playback.clear();
    state.external_playback.clear();
    state.podcast_playback.clear();
}

/// Open the host's `entry` at `start_ms`, as the newest load.
async fn load(
    app: &AppHandle,
    generation: u64,
    entry: Entry,
    local: Option<PathBuf>,
    start_ms: u64,
) {
    let Some(path) = local.or_else(|| stream::locator(&entry).map(PathBuf::from)) else {
        return;
    };
    let engine = app.state::<Arc<AudioEngine>>();
    let intent = engine.next_load_intent();
    let track_id = crate::commands::player::next_radio_track_id();
    let _publish = engine.lock_publish().await;
    if !engine.claim_dispatch(intent) {
        return;
    }
    let recorded = app.state::<WaveSync>().with_guest(generation, |side| {
        side.follow.loaded = Some(Loaded {
            entry: entry.id,
            track_id,
            duration_ms: entry.duration_ms,
        });
        side.follow.last_load = Some((entry.id, Instant::now()));
        side.follow.intent = Some(intent);
        side.follow.settle_until = Some(Instant::now() + SETTLE);
        super::announce::guest_cover(side, &entry)
    });
    let Some(cover) = recorded else {
        return;
    };
    let state = app.state::<AppState>();
    state.remote_playback.clear();
    state.external_playback.clear();
    state.podcast_playback.clear();
    let gain = entry.gain.unwrap_or_default();
    let replay_gain = TrackGain {
        gain_db: gain.track_gain_db.map(f64::from),
        peak: gain.track_peak.map(f64::from),
        peak_unverified: false,
        album_gain_db: gain.album_gain_db.map(f64::from),
        album_peak: gain.album_peak.map(f64::from),
    };
    let sent = engine.send(AudioCmd::LoadRemoteFileAndPlay {
        intent,
        // Played as a file without a library row: no history, no server.
        origin: DetachedOrigin::File,
        path,
        start_ms: start_ms.min(entry.duration_ms),
        track_id,
        duration_ms: entry.duration_ms,
        title: Some(entry.title.clone()),
        artist: super::announce::artists(&entry),
        artwork_url: cover.as_ref().map(|p| p.display().to_string()),
        fallback_url: None,
        discard_on_failure: false,
        replay_gain,
    });
    match sent {
        Ok(()) => {
            super::announce::media_card(app, &entry, cover.as_deref(), track_id);
            super::announce::after_load(app, generation, &entry, cover.as_deref(), track_id);
        }
        Err(err) => {
            tracing::warn!(%err, "wavesync: the host's track was not sent to the decoder");
        }
    }
}

/// Whether the decoder's `playing` track is one of the session's: the entry
/// loaded, or one handed to the decoder to go on to.
fn plays_the_sessions(follow: &FollowState, playing: i64) -> bool {
    playing != 0
        && (follow.loaded.is_some_and(|l| l.track_id == playing)
            || follow.handed.iter().any(|(id, _, _)| *id == playing))
}

/// The joined session is over: the host's track stops, and the player bar
/// shows this library's own track again.
pub(super) fn stop(app: &AppHandle, follow: &FollowState) {
    if let Some(port) = &follow.port {
        stream::close(port);
    }
    // This machine's own way of changing tracks, speed and transposition
    // come back.
    if let Some(engine) = app.try_state::<Arc<AudioEngine>>() {
        super::next::release(engine.shared());
    }
    super::release_time(app);
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        return;
    };
    // The session's track playing, whichever it is: the one loaded, or one
    // the decoder went on to (a gapless or faded change) before a tick
    // noticed it, or the one its last load is bringing, or none since the
    // host stopped, while nothing of this machine's own has been claimed.
    let playing = engine.shared().current_track_id.load(Ordering::Acquire);
    let last_is_ours = follow
        .intent
        .is_some_and(|intent| !engine.load_intent_superseded(intent));
    if !last_is_ours && !plays_the_sessions(follow, playing) {
        return;
    }
    // A load of the session's still on its way is dropped by the decoder,
    // and one that may still be sent is refused its claim: the session is
    // over for both.
    let cut = engine.next_load_intent();
    engine.claim_dispatch(cut);
    let _ = engine.send(AudioCmd::Stop);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let Ok((pool, profile_id)) = state.require_profile_snapshot().await else {
            return;
        };
        let track = crate::queue::current_track(&pool).await;
        // Something else may have started meanwhile: then it is what the
        // player bar shows, not the queue's track.
        let engine = app.state::<Arc<AudioEngine>>();
        if engine.load_intent_superseded(cut) {
            return;
        }
        if let Ok(Some(track)) = track {
            crate::commands::player::emit_track_changed(
                &app,
                &state.paths,
                &track,
                Some(profile_id),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Leaving just after a gapless or faded change: the decoder plays the
    /// entry it was handed, which no tick has made the loaded one yet. It is
    /// still the session's, and it is stopped.
    #[test]
    fn a_track_the_decoder_went_on_to_is_the_sessions() {
        let mut follow = FollowState::new();
        assert!(!plays_the_sessions(&follow, 0));
        follow.loaded = Some(Loaded {
            entry: EntryId::from_bytes([1; 16]),
            track_id: -10,
            duration_ms: 1_000,
        });
        follow
            .handed
            .push((-11, EntryId::from_bytes([2; 16]), 1_000));
        assert!(plays_the_sessions(&follow, -10), "the entry loaded");
        assert!(plays_the_sessions(&follow, -11), "the entry handed");
        assert!(!plays_the_sessions(&follow, 42), "this library's own track");
    }
}
