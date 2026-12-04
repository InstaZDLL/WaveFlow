//! A guest's change of track (RFC-010 lot 5): the next entry prepared
//! before the one playing ends, and the host's way of going from one to the
//! next.
//!
//! The decoder already starts a track the moment the one before it ends, or
//! fades into it, when it was handed the next one in time
//! (`AudioCmd::SetNextTrack`, asked for with `PrefetchNext`). The library
//! queue answers that for a library track; here a guest answers it with the
//! entry after the one it plays in the session's queue, read from the host
//! like any entry (its own file when it is one of its tracks). The host's
//! anchor then moves to that entry when the host's player makes the same
//! change, and finds the guest already on it.
//!
//! For the change to sound alike and land at the same moment, a guest's
//! player takes the host's transition for the length of the session: its
//! gapless switch, its crossfade length, smart crossfade and AutoMix, and,
//! for each change, what the host's player prepared (the length worked out
//! for the pair, the same-album flag, AutoMix's fade on the outgoing
//! track's beats). Its own settings come back when it leaves.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use tauri::{AppHandle, Manager};
use waveflow_core::playback::replay_gain::TrackGain;
use waveflow_core::wavesync::{Entry, EntryId, NextTransition, Transition};

use super::{stream, Session, WaveSync};
use crate::audio::engine::AudioCmd;
use crate::audio::state::SharedPlayback;
use crate::audio::AudioEngine;

/// The next entry as the guest's decoder was handed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Prepared {
    /// The local track it follows.
    pub after_track: i64,
    pub entry: EntryId,
    pub track_id: i64,
    pub hint: Option<NextTransition>,
}

/// Take the host's way of changing tracks, in place of this machine's own
/// settings, which are left untouched (the decoder reads
/// `SharedPlayback::followed` while it is on).
pub(super) fn apply(shared: &SharedPlayback, transition: &Transition) {
    let followed = &shared.followed;
    followed
        .gapless
        .store(transition.gapless, Ordering::Release);
    followed
        .crossfade_ms
        .store(transition.crossfade_ms, Ordering::Release);
    followed.smart.store(transition.smart, Ordering::Release);
    followed
        .automix
        .store(transition.automix, Ordering::Release);
    followed.on.store(true, Ordering::Release);
}

/// This machine's own way of changing tracks again.
pub(super) fn release(shared: &SharedPlayback) {
    shared.followed.on.store(false, Ordering::Release);
}

/// What to hand the decoder now, worked out under the session's lock.
enum Plan {
    Nothing,
    Clear { after: i64 },
    Set(Box<Offer>),
}

struct Offer {
    prepared: Prepared,
    entry: Entry,
    path: PathBuf,
}

/// On a guest, hand the decoder the entry after the one it plays, if it
/// asked for it or the host's transition needs it early (an AutoMix fade
/// starts before the usual moment). `false` when this machine follows no
/// session. Safe to call often: an unchanged answer is not sent again.
pub fn guest_prepare_next(app: &AppHandle) -> bool {
    let Some(ws) = app.try_state::<WaveSync>() else {
        return false;
    };
    let engine = app.state::<Arc<AudioEngine>>();
    let shared = engine.shared();
    let playing = shared.current_track_id.load(Ordering::Acquire);
    let wanted = shared.next_wanted.load(Ordering::Acquire);
    // Held until the command is sent: two calls send in the order they
    // decided, so a clear decided first never lands after a newer offer
    // that the cache then keeps from being sent again. `send` only queues.
    let mut inner = ws.lock();
    let plan = {
        let Some(Session::Guest(side)) = inner.session.as_mut() else {
            return false;
        };
        let Some(replica) = side.replica.as_ref() else {
            return false;
        };
        let state = replica.state();
        let follow = &mut side.follow;
        // The entry this machine plays, as the decoder knows it.
        let Some(current) = follow.loaded.filter(|l| l.track_id == playing) else {
            return true;
        };
        // The entry playing left the queue (the host went past a guest's
        // track, which then leaves it): what was handed stays handed.
        let Some(index) = state.index_of(current.entry) else {
            return true;
        };
        let hint = state.transition().next.filter(|n| n.after == current.entry);
        // The host's next entry when it settled it (shuffle and repeat
        // decide it; with repeat-one it is the entry playing), nothing when
        // it said it goes to nothing the session shows; until it says, the
        // one after in the queue.
        let next = match hint {
            Some(h) => h.entry.and_then(|e| state.index_of(e)),
            None => Some(index + 1),
        }
        .and_then(|i| state.queue().get(i))
        .filter(|e| state.readable(e.id).is_some() && e.size > 0)
        .cloned();
        let early = hint.is_some_and(|h| h.automix_fade.is_some());
        match next {
            None => match follow.prepared.take() {
                Some(p) if p.after_track == playing => Plan::Clear { after: playing },
                _ => Plan::Nothing,
            },
            Some(entry) if wanted || early || follow.prepared.is_some() => {
                // The host's hint coming and going (it is published while
                // its own decoder holds a next track) is no reason to hand
                // the same entry again; a new or changed hint is.
                let same = follow.prepared.filter(|p| {
                    p.after_track == playing
                        && p.entry == entry.id
                        && (hint.is_none() || p.hint == hint)
                });
                if same.is_some() {
                    Plan::Nothing
                } else {
                    let path = side
                        .own
                        .get(&entry.id)
                        .map(|o| o.path.clone())
                        .or_else(|| stream::locator(&entry).map(PathBuf::from));
                    match path {
                        None => Plan::Nothing,
                        Some(path) => {
                            let prepared = Prepared {
                                after_track: playing,
                                entry: entry.id,
                                track_id: crate::commands::player::next_radio_track_id(),
                                hint,
                            };
                            side.follow.prepared = Some(prepared);
                            side.follow.handed.push((
                                prepared.track_id,
                                prepared.entry,
                                entry.duration_ms,
                            ));
                            if side.follow.handed.len() > 8 {
                                side.follow.handed.remove(0);
                            }
                            Plan::Set(Box::new(Offer {
                                prepared,
                                entry,
                                path,
                            }))
                        }
                    }
                }
            }
            Some(_) => Plan::Nothing,
        }
    };
    match plan {
        Plan::Nothing => {}
        Plan::Clear { after } => {
            let _ = engine.send(AudioCmd::ClearNextTrack { after });
        }
        Plan::Set(offer) => {
            let Offer {
                prepared,
                entry,
                path,
            } = *offer;
            let gain = entry.gain.unwrap_or_default();
            let hint = prepared.hint;
            tracing::debug!(
                after = prepared.after_track,
                next = prepared.track_id,
                entry = %prepared.entry,
                hinted = hint.is_some(),
                hint_crossfade_ms = hint.map_or(0, |h| h.crossfade_ms),
                automix_fade = hint.and_then(|h| h.automix_fade).is_some(),
                crossfade_ms = engine.shared().transition_crossfade_ms(),
                gapless = engine.shared().transition_gapless(),
                automix = engine.shared().transition_automix(),
                "wavesync: next entry handed to the decoder"
            );
            let _ = engine.send(AudioCmd::SetNextTrack {
                after: prepared.after_track,
                path,
                track_id: prepared.track_id,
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
                same_album: hint.is_some_and(|h| h.same_album),
                crossfade_ms: hint.map_or(0, |h| h.crossfade_ms),
                automix_fade: hint.and_then(|h| h.automix_fade),
            });
        }
    }
    drop(inner);
    true
}
