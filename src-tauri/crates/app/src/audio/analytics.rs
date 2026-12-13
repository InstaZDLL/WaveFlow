//! Analytics + auto-advance task.
//!
//! Runs inside the tokio runtime (spawned from [`AudioEngine::new`])
//! and consumes messages sent by the decoder thread whenever a track
//! ends. Responsibilities:
//!
//! 1. Write a `play_event` row for the completed track (for the
//!    upcoming "Récemment joués" / stats views).
//! 2. Advance the persistent queue cursor per the current repeat /
//!    shuffle settings.
//! 3. Self-send an `AudioCmd::LoadAndPlay` back to the decoder thread
//!    so playback continues without a frontend round-trip.
//!
//! Keeping this logic in a tokio task (rather than the decoder thread
//! itself) means the real-time audio path never blocks on SQLite.

use crossbeam_channel::Sender as CrossbeamSender;
use tauri::{AppHandle, Manager};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::{
    audio::engine::{AudioCmd, LoadIntent},
    audio::AudioEngine,
    commands::player::{emit_queue_changed, emit_track_changed},
    queue::{self, Direction, QueueTrack},
    state::AppState,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// One-way messages the decoder thread sends on a tokio unbounded
/// channel. Synchronous `send` is fine because `UnboundedSender::send`
/// is non-blocking and doesn't need a runtime handle.
#[derive(Debug, Clone)]
pub enum AnalyticsMsg {
    /// A track just finished decoding naturally (EOF reached).
    /// Writes a `play_event` row AND triggers auto-advance to the
    /// next track in the queue.
    TrackEnded {
        track_id: i64,
        completed: bool,
        listened_ms: u64,
        source_type: String,
        source_id: Option<i64>,
        /// Ordering token for the auto-advance this message triggers,
        /// claimed by the decoder when the track ended (#622).
        ///
        /// It cannot be claimed on the receiving side: this message crosses
        /// a channel and the task then writes the `play_event`, reads the
        /// repeat mode, advances the queue and looks the gain up before
        /// sending anything. An intent claimed there would rank the
        /// auto-advance above a Next the user pressed in between.
        intent: LoadIntent,
        /// The intent of the load the track that ended played under
        /// ([`SharedPlayback::last_load_intent`](super::state::SharedPlayback::last_load_intent),
        /// which a gapless or crossfade hand-off keeps): a load published
        /// since, by a step whose intent came before this end's (a Next or
        /// the start of a queue waiting for its stream ticket), replaces
        /// what ended, and the queue is not moved a second time.
        loaded: u64,
    },
    /// A track was interrupted by the user (Next, jump, new load)
    /// BUT had been listened to long enough to count as a "real"
    /// play (≥ 15 s). Writes a `play_event` row, does NOT trigger
    /// auto-advance — that path is reserved for natural ends.
    TrackListened {
        track_id: i64,
        listened_ms: u64,
        source_type: String,
        source_id: Option<i64>,
    },
    /// Answered once every message sent before it has been handled. The
    /// channel is FIFO and the task handles one message at a time, so the
    /// notification means the writes those messages asked for have been
    /// attempted: done, or failed and logged (no pool, a failed insert).
    /// Sent by the exit path, which would otherwise end the process with
    /// the last play still in the channel, and which could not retry a
    /// failed write anyway.
    Flush(Arc<tokio::sync::Notify>),
    /// Sent by the decoder when it's approaching the end of the
    /// current track and crossfade is enabled. Triggers a
    /// `peek_next` and a `SetNextTrack` reply so the decoder can
    /// open the second decoder before the fade window starts
    /// ([`super::next_track::send_next`]), sent again on every queue
    /// change until the transition ([`super::next_track::revise`]).
    PrefetchNext,
    /// Sent by the decoder some time before it asks for the next track
    /// ([`Self::PrefetchNext`]), whatever the transition: read the head of the
    /// queue's next track, so a disk gone to sleep is awake by the time the
    /// decoder opens it ([`super::next_track::wake`]).
    WakeNext,
    /// Sent by the decoder when a library track starts playing with
    /// AutoMix on: work out from its beats when to ask for the next track
    /// (`SharedPlayback::automix`'s cue), early enough for a fade placed
    /// on its last beats.
    AutoMixCue { track_id: i64, duration_ms: u64 },
    /// A finite non-library stream reached EOF (`track_id < 0`). No
    /// `play_event` — there is no library row — but if a remote play
    /// queue is active this drives its auto-advance. Radio is infinite
    /// and does not reach here on its own; a dropped radio connection
    /// can, and is ignored when no remote queue is active.
    RemoteTrackEnded {
        track_id: i64,
        /// Same as [`Self::TrackEnded::intent`]: the remote auto-advance
        /// this drives has to be ordered from the moment the track ended.
        intent: LoadIntent,
    },
    /// The decoder is done with a podcast episode, however that came about:
    /// where it was left, for its row. No `play_event`: an episode is not a track.
    /// Sent before the [`Self::RemoteTrackEnded`] of the same end, so the step that
    /// follows finds the row already played. Holds no address, and is printed.
    EpisodeLeft {
        profile_id: i64,
        home: crate::podcast::playback::EpisodeHome,
        position_ms: u64,
        duration_ms: u64,
        finished: bool,
    },
    /// Sent by the decoder right after the crossfade swap has
    /// happened and the second decoder is now the primary. Writes a
    /// `play_event` for the just-faded-out track AND advances the
    /// queue cursor (without firing a new LoadAndPlay — the new
    /// track is already playing).
    CrossfadeStarted {
        finished_track_id: i64,
        finished_listened_ms: u64,
        finished_source_type: String,
        finished_source_id: Option<i64>,
        /// The track the decoder went on to.
        next_track_id: i64,
    },
}

/// Top-level task body. Loops forever, exiting only when the sender
/// side is dropped (engine teardown).
pub async fn analytics_task(
    mut rx: UnboundedReceiver<AnalyticsMsg>,
    cmd_tx: CrossbeamSender<AudioCmd>,
    app: AppHandle,
) {
    while let Some(msg) = rx.recv().await {
        if let Err(err) = handle_message(&msg, &cmd_tx, &app).await {
            tracing::warn!(?err, ?msg, "analytics task error");
        }
    }
    tracing::debug!("analytics task exiting");
}

/// Handle one message. Errors are returned to the caller so they can
/// be logged but never crash the task.
async fn handle_message(
    msg: &AnalyticsMsg,
    cmd_tx: &CrossbeamSender<AudioCmd>,
    app: &AppHandle,
) -> Result<(), String> {
    if let AnalyticsMsg::Flush(done) = msg {
        done.notify_one();
        return Ok(());
    }

    let state = app.state::<AppState>();

    if let AnalyticsMsg::EpisodeLeft {
        profile_id,
        home,
        position_ms,
        duration_ms,
        finished,
    } = msg
    {
        crate::podcast::playback::record_left(
            app,
            *profile_id,
            home,
            *position_ms,
            *duration_ms,
            *finished,
        )
        .await;
        return Ok(());
    }

    // A remote-queue track has no library row: it writes no play_event and
    // needs no profile pool. Handle it before acquiring the pool so a
    // missing or momentarily-unavailable profile can't strand remote
    // auto-advance (a plain radio stream ending here is a no-op).
    if let AnalyticsMsg::RemoteTrackEnded { intent, .. } = msg {
        // The sleep timer's "end of this track" holds here as it does for
        // the library queue below: the track has ended, nothing follows.
        // Consumed whatever the source, as the library branch consumes it.
        let pause_after = app.try_state::<Arc<AudioEngine>>().is_some_and(|engine| {
            engine
                .shared()
                .pause_after_current_track
                .swap(false, Ordering::AcqRel)
        });
        if pause_after {
            tracing::info!("sleep-timer end-of-track armed: skipping the auto-advance");
            crate::sleep_timer::track_end_reached(app);
            return Ok(());
        }
        // A guest's track the WaveSync host played: the shared queue moves on.
        if crate::wavesync::host_turn(app, crate::wavesync::Turn::Ended, *intent).await {
            return Ok(());
        }
        // An episode: the next one of its channel that has not been heard.
        if state.podcast_playback.is_active() {
            if let Err(err) = crate::podcast::playback::advance(
                app,
                crate::podcast::playback::Step::Ended,
                *intent,
            )
            .await
            {
                tracing::warn!(%err, "episode auto-advance failed");
            }
            return Ok(());
        }
        // A file played without importing it: its own queue moves on.
        if state.external_playback.is_active() {
            if let Err(err) = crate::external_playback::advance(app, Direction::Next, *intent).await
            {
                tracing::warn!(%err, "file auto-advance failed");
            }
            return Ok(());
        }
        #[cfg(feature = "sync_v2")]
        if state.remote_playback.is_active() {
            if let Err(err) = crate::remote::playback::advance(app, Direction::Next, *intent).await
            {
                tracing::warn!(%err, "remote auto-advance failed");
            }
        }
        return Ok(());
    }

    let (pool, profile_id) = state
        .require_profile_snapshot()
        .await
        .map_err(|e| format!("profile pool: {e}"))?;

    // Both variants write a play_event row. Only `TrackEnded` also
    // triggers auto-advance — `TrackListened` is the user-skipped
    // case where we still credit the listen but don't touch the
    // queue cursor.
    match msg {
        AnalyticsMsg::TrackEnded {
            track_id,
            completed,
            listened_ms,
            source_type,
            source_id,
            intent,
            loaded,
        } => {
            insert_play_event(
                &pool,
                *track_id,
                *listened_ms,
                *completed,
                source_type,
                *source_id,
            )
            .await;

            // Sleep-timer "end of current track" mode arms a flag
            // on SharedPlayback. Honour it BEFORE the auto-advance
            // step: skipping the queue::advance + LoadAndPlay leaves
            // the queue cursor where it is, and the sleep timer
            // (`crate::sleep_timer`) is told its arm is spent.
            // swap()'ing the flag means each arm is honoured
            // exactly once — the user can re-arm without it
            // sticking around forever.
            let engine = app.try_state::<std::sync::Arc<crate::audio::AudioEngine>>();
            let pause_after = engine
                .as_deref()
                .map(|e| {
                    e.shared
                        .pause_after_current_track
                        .swap(false, std::sync::atomic::Ordering::AcqRel)
                })
                .unwrap_or(false);
            if pause_after {
                tracing::info!("sleep-timer end-of-track armed: skipping auto-advance");
                crate::sleep_timer::track_end_reached(app);
            } else {
                // Auto-advance.
                // No engine means no claim to make and no one to send to:
                // the auto-advance simply does not happen.
                let Some(engine) = engine.as_deref() else {
                    tracing::debug!("auto-advance with no engine in state; skipping it");
                    return Ok(());
                };
                // Hosting WaveSync: a guest's track may come before the next
                // row of the queue.
                if crate::wavesync::host_turn(app, crate::wavesync::Turn::Ended, *intent).await {
                    return Ok(());
                }
                // Peeked, and under the publish lock from here: the cursor
                // moves only once this auto-advance has claimed the
                // dispatch (#632), and the index it commits has to belong
                // to the queue it was read from. A track that ends while
                // the user is picking something else must not leave the
                // queue pointing at its successor.
                // A next track that plays from the server and whose ticket
                // was not minted ahead: minted now, before the lock.
                crate::commands::player::mint_ahead(
                    &state,
                    &pool,
                    profile_id,
                    queue::peek_step(&pool, Direction::Next, queue::read_repeat_mode(&pool).await),
                )
                .await;
                let _publish = engine.lock_publish().await;
                // A load published since the one that ended: a step (Next, a
                // jump, a replay, the start of a queue) that waited for its
                // ticket while the track ended replaced it, and its intent,
                // claimed before this end's, does not stop this one. A step
                // holds the publish lock from its claim to its send, so one
                // under way has published by now, or given up; the start of
                // a queue publishes when it replaces the queue. The
                // listen is credited above; the queue is not moved a second
                // time. Judged on the load, not on the queue: the same track
                // twice in a row, or replayed, is a new load, and a row
                // removed under the cursor (MPD's `delete`) loads nothing,
                // so its end still advances.
                if overtaken_since_end(engine.shared(), *loaded) {
                    tracing::debug!("auto-advance overtaken by a newer load; skipping it");
                    return Ok(());
                }
                let repeat = queue::read_repeat_mode(&pool).await;
                // A track that ends the queue: autoplay grows it here, as
                // the Next button would, so playback goes on into it. Taken
                // back out if this advance loses its claim.
                let topped_up = crate::autoplay::top_up_or_log(&pool, repeat, "auto-advance").await;
                // Any return below that gives up takes the batch back out.
                let next = match queue::peek_step(&pool, Direction::Next, repeat).await {
                    Ok(next) => next,
                    Err(e) => {
                        crate::autoplay::undo_if_added(topped_up, &pool).await;
                        return Err(format!("advance: {e}"));
                    }
                };
                if let Some((index, track)) = next {
                    let path = crate::commands::player::path_now(&pool, profile_id, &track).await;
                    let replay_gain =
                        crate::commands::player::fetch_replay_gain(&pool, track.id).await;
                    if !engine.claim_dispatch(*intent) {
                        tracing::debug!("auto-advance superseded by a newer selection");
                        crate::autoplay::undo_if_added(topped_up, &pool).await;
                        return Ok(());
                    }
                    // Into the picks autoplay added, a track plays as the
                    // Next button and the prefetch load it, not as part of
                    // the session that just ended.
                    let (source_type, source_id) = if topped_up.is_some_and(|b| b.covers(index))
                        || crate::autoplay::reaches_picks(&pool, index, source_type).await
                    {
                        ("manual".to_string(), None)
                    } else {
                        (source_type.clone(), *source_id)
                    };
                    if let Err(e) = queue::commit_index(&pool, index).await {
                        crate::autoplay::undo_if_added(topped_up, &pool).await;
                        return Err(format!("cursor: {e}"));
                    }
                    emit_track_changed(app, &state.paths, &track, Some(profile_id));
                    emit_queue_changed(app);
                    crate::audio::engine::replaced().load_sent(intent.get());
                    let _ = cmd_tx.send(AudioCmd::LoadAndPlay {
                        intent: *intent,
                        path,
                        start_ms: 0,
                        track_id: track.id,
                        duration_ms: track.duration_ms.max(0) as u64,
                        source_type,
                        source_id,
                        replay_gain,
                    });
                } else {
                    crate::autoplay::undo_if_added(topped_up, &pool).await;
                }
            }
        }
        AnalyticsMsg::TrackListened {
            track_id,
            listened_ms,
            source_type,
            source_id,
        } => {
            // User skipped but listened long enough — credit the
            // play without advancing the queue (the user already
            // picked what's next by clicking).
            insert_play_event(
                &pool,
                *track_id,
                *listened_ms,
                false,
                source_type,
                *source_id,
            )
            .await;
        }
        // Handled before the pool acquisition above (no play_event, no
        // pool needed).
        AnalyticsMsg::RemoteTrackEnded { .. }
        | AnalyticsMsg::EpisodeLeft { .. }
        | AnalyticsMsg::Flush(_) => {}
        AnalyticsMsg::PrefetchNext => {
            // WaveSync: a guest prepares the session's next entry; a host
            // the guest's track that comes next, or the row after one.
            if crate::wavesync::guest_prepare_next(app)
                || crate::wavesync::host_prepare_next(app).await
            {
                return Ok(());
            }
            // Only a library track hands over to the library queue. A
            // remote track or a file played without importing it plays
            // under a negative id and advances its own queue at its end;
            // answering its prefetch from the library queue would fade or
            // hand off into a track of that queue instead.
            let engine = app.state::<Arc<AudioEngine>>();
            if engine.shared().current_track_id.load(Ordering::Acquire) <= 0 {
                return Ok(());
            }
            // Look up what would be played next without bumping the
            // cursor (the cursor is bumped only when the crossfade
            // actually starts, via CrossfadeStarted).
            // Under the publish lock, like every other writer of the queue
            // a producer may be replacing, and through to the answer: the
            // queue it is read from is the queue no step is rewriting, and
            // a queue change made after it sends the answer again
            // (`next_track::revise`). The repeat mode too, which a repeat
            // change writes under the same lock.
            let _publish = engine.lock_publish().await;
            let repeat = queue::read_repeat_mode(&pool).await;
            // The last track of the queue is playing: with autoplay on,
            // grow the queue now rather than at its end, so the gapless
            // hand-off or the crossfade reaches the first added track.
            // No dispatch is claimed here, so there is nothing to lose
            // and the batch is announced at once.
            if crate::autoplay::top_up_or_log(&pool, repeat, "prefetch")
                .await
                .is_some()
            {
                emit_queue_changed(app);
            }
            super::next_track::send_next(&pool, profile_id, engine.shared(), repeat, |cmd| {
                let _ = cmd_tx.send(cmd);
            })
            .await
            .map_err(|e| format!("next track: {e}"))?;
            // A next track that plays from the server and whose copy is not
            // whole yet was not offered: this fetches it, and offers it then.
            #[cfg(feature = "sync_v2")]
            super::next_track::prewarm_soon(app);
        }
        AnalyticsMsg::WakeNext => {
            // A library track's next one, as for the prefetch above: any
            // other track advances a queue of its own.
            let engine = app.state::<Arc<AudioEngine>>();
            if engine.shared().current_track_id.load(Ordering::Acquire) <= 0 {
                return Ok(());
            }
            let repeat = queue::read_repeat_mode(&pool).await;
            if let Ok(Some(next)) = queue::peek_next(&pool, repeat).await {
                // A next track that plays from the server: its copy fetched
                // now if it is not whole yet, its server asked again, so a
                // server gone since the track started is known (and its file
                // offered) before the decoder asks for the next track.
                #[cfg(feature = "sync_v2")]
                super::next_track::prewarm_soon(app);
                super::next_track::wake(next.file_path);
            }
        }
        AnalyticsMsg::AutoMixCue {
            track_id,
            duration_ms,
        } => {
            let engine = app.state::<Arc<AudioEngine>>();
            let shared = engine.shared();
            let cap_ms = u64::from(shared.crossfade_ms.load(Ordering::Relaxed));
            let beats = super::next_track::stored_beats(&pool, *track_id).await;
            let earliest = beats.as_deref().and_then(|beats| {
                waveflow_core::automix::earliest_fade_start_ms(
                    waveflow_core::automix::TrackBeats {
                        beats,
                        duration_ms: *duration_ms,
                    },
                    cap_ms,
                )
            });
            // No cue for a track without a usable grid, nor an old one
            // left for its id: the next track is asked for at the usual
            // moment, and the plan will fall back.
            match earliest {
                Some(at) => shared.automix.set_cue(
                    *track_id,
                    at.saturating_sub(super::next_track::AUTOMIX_PREFETCH_LEAD_MS),
                ),
                None => shared.automix.clear_cue(*track_id),
            }
        }
        AnalyticsMsg::CrossfadeStarted {
            finished_track_id,
            finished_listened_ms,
            finished_source_type,
            finished_source_id,
            next_track_id,
        } => {
            // Credit the just-finished track (treated as completed
            // since the crossfade window only starts at the tail). A track
            // without a library row (WaveSync's) has no play to credit.
            if *finished_track_id > 0 {
                insert_play_event(
                    &pool,
                    *finished_track_id,
                    *finished_listened_ms,
                    true,
                    finished_source_type,
                    *finished_source_id,
                )
                .await;
            }
            // WaveSync: a hand-off into or out of a guest's track is the
            // session's, and a guest's own hand-offs move no library queue.
            match crate::wavesync::host_handed_off(app, *finished_track_id, *next_track_id) {
                crate::wavesync::HandOff::Handled => return Ok(()),
                crate::wavesync::HandOff::Library => {}
                crate::wavesync::HandOff::NotMine if *finished_track_id <= 0 => return Ok(()),
                crate::wavesync::HandOff::NotMine => {}
            }

            // Bump the cursor so the QueuePanel reflects the new
            // current track. The decoder is already playing it — do
            // NOT send LoadAndPlay.
            let repeat = queue::read_repeat_mode(&pool).await;
            let advanced: Option<QueueTrack> = queue::advance(&pool, Direction::Next, repeat)
                .await
                .map_err(|e| format!("advance after crossfade: {e}"))?;
            if let Some(track) = advanced {
                emit_track_changed(app, &state.paths, &track, Some(profile_id));
                emit_queue_changed(app);
            }
        }
    }

    Ok(())
}

/// Insert a row into `play_event`. Best-effort: errors are logged
/// and swallowed so analytics never blocks playback.
/// A tempo as `track_analysis` stores it: the BPM and how far to trust it.
pub(crate) type StoredTempo = (Option<f64>, Option<f64>);

/// The dynamic crossfade window for a transition, or 0 to keep the
/// user's static one.
///
/// Both tempos must be trusted ([`waveflow_core::mood::is_trusted`]): a
/// tempo read an octave out made a 170 BPM track look 85 BPM away from
/// its 170 BPM neighbour and cut the fade to its shortest. Rows from
/// before tempo confidence existed are not trusted either; the sweep
/// re-measures them. The tiers themselves are unchanged.
pub(crate) fn dynamic_crossfade_ms(
    base_ms: u32,
    current: Option<StoredTempo>,
    next: Option<StoredTempo>,
) -> u32 {
    let trusted = |tempo: Option<StoredTempo>| match tempo {
        Some((Some(bpm), confidence))
            if bpm > 0.0 && waveflow_core::mood::is_trusted(confidence) =>
        {
            Some(bpm)
        }
        _ => None,
    };
    let (Some(a), Some(b)) = (trusted(current), trusted(next)) else {
        return 0;
    };
    let diff = (a - b).abs();
    // Tiers chosen by ear — fade length scales with how much the rhythms
    // would fight during the overlap. The 1500 ms floor keeps it musical
    // (not a perceived cut) when the user has a long base crossfade
    // configured.
    let factor = if diff <= 8.0 {
        1.0
    } else if diff <= 20.0 {
        0.75
    } else if diff <= 40.0 {
        0.5
    } else {
        0.3
    };
    let scaled = (base_ms as f64 * factor).round() as u32;
    scaled.max(1500.min(base_ms))
}

pub(crate) async fn insert_play_event(
    pool: &sqlx::SqlitePool,
    track_id: i64,
    listened_ms: u64,
    completed: bool,
    source_type: &str,
    source_id: Option<i64>,
) {
    let now = chrono::Utc::now().timestamp_millis();
    tracing::info!(
        track_id,
        listened_ms,
        completed,
        source_type,
        source_id,
        "insert play_event"
    );
    // The snapshot columns are filled from the track itself, in the same
    // statement, so the history can find its way home if the track row is
    // later deleted (issue #367). Taking them here rather than at delete
    // time is what makes it work: by the time a folder is removed, the
    // row we would have read is already gone.
    if let Err(e) = sqlx::query(
        "INSERT INTO play_event
            (track_id, played_at, listened_ms, completed, skipped,
             source_type, source_id,
             snapshot_hash, snapshot_path, snapshot_artist, snapshot_title)
         SELECT ?, ?, ?, ?, 0, ?, ?,
                t.file_hash, t.file_path, ar.name, t.title
           FROM track t
           LEFT JOIN artist ar ON ar.id = t.primary_artist
          WHERE t.id = ?",
    )
    .bind(track_id)
    .bind(now)
    .bind(listened_ms as i64)
    .bind(if completed { 1 } else { 0 })
    .bind(source_type)
    .bind(source_id)
    .bind(track_id)
    .execute(pool)
    .await
    {
        tracing::warn!(?e, "failed to insert play_event");
        return;
    }

    // Last.fm scrobble enqueue. We check eligibility *before* hitting
    // the queue so a session of 12 s previews never floods the
    // `scrobble_queue` table with rows the worker would then have to
    // discard. The worker itself is responsible for actually POSTing
    // to Last.fm — keeping the analytics task off the network.
    let duration_ms: Option<i64> =
        match sqlx::query_scalar("SELECT duration_ms FROM track WHERE id = ?")
            .bind(track_id)
            .fetch_optional(pool)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(?e, "scrobble eligibility lookup failed");
                return;
            }
        };
    let Some(duration_ms) = duration_ms else {
        return;
    };
    if crate::scrobbler::is_eligible(duration_ms, listened_ms as i64) {
        if let Err(e) = crate::scrobbler::enqueue(
            pool,
            crate::scrobbler::LASTFM,
            track_id,
            now,
            listened_ms as i64,
        )
        .await
        {
            tracing::warn!(?e, track_id, "failed to enqueue scrobble");
        }
        if crate::scrobbler::listenbrainz_connected(pool).await {
            if let Err(e) = crate::scrobbler::enqueue(
                pool,
                crate::scrobbler::LISTENBRAINZ,
                track_id,
                now,
                listened_ms as i64,
            )
            .await
            {
                tracing::warn!(?e, track_id, "failed to enqueue listen");
            }
        }
    }
}

/// Whether a load was published after `loaded`, the load of the track that
/// ended: its end then no longer decides what plays next. Published, not
/// only claimed: a step that claimed and gave up (its cursor write failed)
/// replaced nothing, and the track that ended still advances.
fn overtaken_since_end(shared: &crate::audio::state::SharedPlayback, loaded: u64) -> bool {
    shared.published_load_intent.load(Ordering::Acquire) > loaded
}

#[cfg(test)]
mod dynamic_crossfade_tests;

#[cfg(test)]
mod ended_cursor_tests;
