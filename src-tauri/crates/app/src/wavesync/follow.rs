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
use crate::audio::engine::{AudioCmd, DetachedOrigin};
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

/// A load of the same entry that did not start is tried again after this.
const RETRY: Duration = Duration::from_secs(3);

/// The host's track as this machine plays it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Loaded {
    entry: EntryId,
    track_id: i64,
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
            Some(Look {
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
                    side.follow.took_over = true;
                })
                .is_none()
            {
                return;
            }
        }

        let shared = engine.shared();
        let player_track = shared.current_track_id.load(Ordering::Acquire);
        let state = shared.state();
        let ours = look.loaded.filter(|l| l.track_id == player_track);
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
        let decision = if ended_here && host_at + clock::DRIFT_MS >= local.position_ms {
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
                    load(app, generation, entry, local, position_ms).await;
                } else if ours.is_some() && local.playing {
                    // The host plays something this machine cannot read (a
                    // track on a share, DSD): the previous one stops.
                    let _ = engine.send(AudioCmd::Stop);
                }
            }
            Follow::Seek { position_ms } => {
                if !look.settling {
                    let _ = engine.seek(position_ms);
                    settle(&ws, generation);
                }
            }
            Follow::Resume { position_ms } => {
                if !look.settling {
                    if local.position_ms.abs_diff(position_ms) > clock::DRIFT_MS {
                        let _ = engine.seek(position_ms);
                    }
                    let _ = engine.send(AudioCmd::Resume);
                    settle(&ws, generation);
                }
            }
            Follow::Pause { .. } => {
                let _ = engine.send(AudioCmd::Pause);
            }
            Follow::Stop => {
                if ours.is_some() {
                    let _ = engine.send(AudioCmd::Stop);
                }
                ws.with_guest(generation, |side| side.follow.loaded = None);
            }
        }
        tokio::time::sleep(TICK).await;
    }
}

fn settle(ws: &WaveSync, generation: u64) {
    ws.with_guest(generation, |side| {
        side.follow.settle_until = Some(Instant::now() + SETTLE);
    });
}

/// This machine's own playback steps aside for the host's; its resume point
/// was written just before, so leaving brings it back.
fn take_over(app: &AppHandle) {
    let engine = app.state::<Arc<AudioEngine>>();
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
        });
        side.follow.last_load = Some((entry.id, Instant::now()));
        side.follow.settle_until = Some(Instant::now() + SETTLE);
    });
    if recorded.is_none() {
        return;
    }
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
        artist: (!entry.artists.is_empty()).then(|| entry.artists.join(", ")),
        artwork_url: None,
        fallback_url: None,
        discard_on_failure: false,
        replay_gain,
    });
    if let Err(err) = sent {
        tracing::warn!(%err, "wavesync: the host's track was not sent to the decoder");
    }
}

/// The joined session is over: the host's track stops, and the player bar
/// shows this library's own track again.
pub(super) fn stop(app: &AppHandle, follow: &FollowState) {
    if let Some(port) = &follow.port {
        stream::close(port);
    }
    let Some(loaded) = follow.loaded else {
        return;
    };
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        return;
    };
    if engine.shared().current_track_id.load(Ordering::Acquire) != loaded.track_id {
        return;
    }
    let _ = engine.send(AudioCmd::Stop);
    let app = app.clone();
    let stopped = loaded.track_id;
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let Ok((pool, profile_id)) = state.require_profile_snapshot().await else {
            return;
        };
        let track = crate::queue::current_track(&pool).await;
        // Something else may have started meanwhile: then it is what the
        // player bar shows, not the queue's track.
        let engine = app.state::<Arc<AudioEngine>>();
        let now = engine.shared().current_track_id.load(Ordering::Acquire);
        if now != stopped && now != 0 {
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
