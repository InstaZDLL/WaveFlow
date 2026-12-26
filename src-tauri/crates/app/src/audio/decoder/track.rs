//! Decoding one PCM track into the ring: the play loop with its crossfade
//! and gapless hand-off, and the per-buffer gain, clamp and push.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use rtrb::{CopyToUninit, Producer};
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc::UnboundedSender;
use waveflow_core::playback::stream::ActiveStream;

use super::super::analytics::AnalyticsMsg;
use super::super::crossfade::{MixWindow, AUTOMIX_ENTER_US};
use super::super::engine::AudioCmd;
use super::super::output::ring_reserve;
use super::super::state::{PlayerState, SharedPlayback};
use super::control::{
    drain_commands, drain_ring_silent, finished_from, queued_samples, reset_clock,
    reset_resampler_for_seek, shutdown_outcome, ControlFlow, TailDrain, TAIL_POLL,
};
use super::read_retry::{Declick, ReadRetry, RetryStep, RETRY_POLL};
use super::{
    transition_state, FinishedTrack, PlaybackEnd, PositionPayload, TrackEndedPayload,
    EVENT_POSITION, EVENT_TRACK_ENDED, POSITION_EMIT_INTERVAL,
};

/// Result of [`push_samples`]. `Ok` means all samples were written;
/// any other variant signals that the outer loop should stop pushing
/// and react (propagate shutdown, end the track, apply a seek, or
/// hand off to a new load via `pending_cmd`).
pub(super) enum PushOutcome {
    Ok,
    Stop,
    Shutdown,
    Seek(u64),
    LoadNext,
}

/// Decode tracks until either an interruption or a track ends naturally.
/// Honors crossfade: if `shared.crossfade_ms > 0` and there's a pending
/// next track (delivered by `AudioCmd::SetNextTrack`), this function
/// transparently mixes the two streams over the fade window, swaps the
/// secondary into primary on EOF, sends `AnalyticsMsg::CrossfadeStarted`
/// for the just-finished primary, and continues decoding the swapped
/// stream.
///
/// Returns `(PlaybackEnd, listened_ms_of_final_track, FinishedTrack)`.
///
/// `stream` is opened by the caller (file: [`ActiveStream::open`], live
/// HTTP: [`ActiveStream::open_from_source`] over an
/// [`super::super::http_source::HttpMediaSource`]). Hoisting the open out lets
/// the same playback loop drive both file-backed tracks and Web Radio
/// streams without re-deriving "is this a path or a URL" inside the
/// hot loop. A `stream` with `duration_ms == 0` is the canonical
/// live-stream marker — the prefetch + end-of-track guards branch on
/// it to suppress crossfade and auto-advance.
///
/// Yes, this takes a lot of parameters — but each one is load-bearing
/// (initial track context + the I/O + sync handles the decoder loop
/// needs) and folding them into a struct just to satisfy a lint would
/// obscure the call site without changing what the function does.
#[allow(clippy::too_many_arguments)]
pub(super) fn play_track(
    initial_stream: ActiveStream,
    initial_start_ms: u64,
    producer: &mut Producer<f32>,
    shared: &SharedPlayback,
    cmd_rx: &Receiver<AudioCmd>,
    app: &AppHandle,
    pending_cmd: &mut Option<AudioCmd>,
    analytics_tx: &UnboundedSender<AnalyticsMsg>,
) -> Result<(PlaybackEnd, u64, FinishedTrack), String> {
    let dst_sample_rate = shared.sample_rate.load(Ordering::Relaxed);
    let dst_channels = shared.channels.load(Ordering::Relaxed) as usize;
    if dst_sample_rate == 0 || dst_channels == 0 {
        return Err("cpal output not initialized (sample_rate=0)".into());
    }
    // The speakers of this output. It cannot change under a track: a rebuilt
    // output hands over a new producer, which ends the track (#639).
    let dst_layout = shared.output_layout();

    let mut stream = initial_stream;
    // Inherit the active playback speed so the lazy resampler init
    // inside decode_next builds against the correct effective input
    // rate from the very first packet. Without this, a track that
    // starts while speed != 1.0 would briefly resample at 1.0× and
    // then trigger a rebuild on the next speed_dirty cycle.
    stream.set_time_shift(shared.time_shift());
    // How far before the asked position the primary's last seek landed:
    // the clock counts from the position asked for, the audio from the
    // packet that holds it. AutoMix places its fade on the track's own
    // time and takes this off the clock.
    let mut primary_slip_ms: u64 = 0;
    if initial_start_ms > 0 {
        // As any seek of the track playing ([`seek_or_its_file`]): a load
        // that resumes at a place (an output rebuild, the resume point at
        // launch) on a server stream that refuses the seek goes to its
        // library file, by time. Nothing has been read yet, so no series of
        // read retries is under way to forget.
        match seek_or_its_file(&mut stream, shared, &mut None, initial_start_ms) {
            Some(landed) => primary_slip_ms = initial_start_ms.saturating_sub(landed),
            // Neither went there: the stream is where it was opened, at its
            // start, and the clock says so rather than the place asked for.
            None => {
                reset_clock(shared, 0);
                let _ = app.emit(EVENT_POSITION, PositionPayload { ms: 0 });
            }
        }
    }

    tracing::info!(
        dst_sample_rate,
        dst_channels,
        track_id = stream.track_id,
        is_live = stream.duration_ms == 0,
        "decoding start"
    );

    // Crossfade locals — reset on every track swap.
    let mut pending_next: Option<ActiveStream> = None;
    let mut next_requested = false;
    let mut mix_active = false;
    let mut mix_window = MixWindow::fixed(0);
    // Whether the incoming track's resampler delay has been taken off its
    // start (AutoMix): known once its first packet is decoded.
    let mut incoming_delay_taken = false;
    // Whether the analytics task has been asked for this primary's AutoMix
    // cue.
    let mut automix_cue_sent = false;
    // Whether the next track's disk has been woken for this primary
    // (`AnalyticsMsg::WakeNext`).
    let mut wake_sent = false;
    // Track time of the incoming stream the fade has played so far,
    // summed chunk by chunk at the speed each chunk was mixed at — a
    // speed change during the fade would otherwise re-scale all of it.
    let mut faded_track_ms: f64 = 0.0;
    // EOF flags persist across iterations so we don't keep poking
    // an exhausted stream — flipped back to false on a track swap.
    let mut primary_at_eof = false;
    let mut secondary_at_eof = false;

    let mut interleaved_scratch: Vec<f32> = Vec::with_capacity(8192);
    // Persistent decoded-sample buffers in mix mode: each iteration
    // tops them up via `decode_next`, mixes the min of both, then
    // drains the consumed prefix. Without this, two streams with
    // different source rates produce different frame counts per
    // packet, the surplus gets discarded, and the shorter stream
    // appears to play fast (~9 % at 48k vs 44.1k boundaries).
    let mut primary_resampled: Vec<f32> = Vec::with_capacity(8192);
    let mut secondary_resampled: Vec<f32> = Vec::with_capacity(8192);
    let mut mix_scratch: Vec<f32> = Vec::with_capacity(8192);
    // EQ processor — owns the filters' state, of the six bands or of
    // the parametric chain, whichever plays. The settings live on
    // `shared.eq`; this struct just caches
    // coefficients and runs the per-sample filter chain. Cheap to
    // construct (no heap until the first packet) so creating it per
    // play_track is fine.
    let mut eq_processor = super::super::eq::EqProcessor::new();
    // Balance and stereo width, after the EQ. Keeps the gains the last
    // buffer ended on so a moved slider ramps instead of stepping.
    let mut stereo_processor = super::super::stereo::StereoProcessor::new(&dst_layout);
    // Spectrum analyzer (FFT for the visualizer). Lives across both
    // the single-stream and crossfade-mix push paths; we feed it the
    // post-EQ buffer that's about to land in the ring. Cheap when the
    // visualizer toggle is off — feed() short-circuits on the atomic.
    let mut spectrum_analyzer = super::super::spectrum::SpectrumAnalyzer::new();
    let mut last_position_emit = Instant::now();
    // Minimum frames each side should hold before mixing — keeps
    // both buffers topped up so a slow decoder doesn't starve the mix.
    const CROSSFADE_MIN_FRAMES: usize = 1024;

    // A track starting has not asked for its next one, and mixes nothing.
    shared.next_wanted.store(false, Ordering::Release);
    shared.mixing.store(false, Ordering::Release);
    transition_state(shared, app, PlayerState::Playing, Some(stream.track_id));

    let mut ended_naturally = false;
    // The end of the track being played out of the ring (#932).
    let mut tail_drain: Option<TailDrain> = None;
    // A read that failed for a moment, and the next try at opening the file
    // again (`read_retry`).
    let mut read_retry: Option<ReadRetry> = None;
    // The last series that got the file open again, per side (the track
    // playing, the one fading in), kept for a read that fails again at the
    // same place (`ReadRetry::start`).
    let mut spent_retry: [Option<ReadRetry>; 2] = [None, None];
    let mut declick = Declick::new(dst_channels);
    // A speed changed during a wait for the file, taken at once (the ring
    // drained, the place recorded) and finished once the file is back: the
    // resampler rebuilt and the file sought by the branch below.
    let mut speed_owed = false;
    // The count of server accounts that left when the next track held ready
    // was last checked against it.
    let mut account_changes_seen = super::account_changes();

    'pkt: loop {
        // An account left: a copy of its track held ready for the
        // transition gives way to the library file. Not under a fade, which
        // keeps the stream it started with.
        let account_changes = super::account_changes();
        if account_changes != account_changes_seen && !mix_active {
            account_changes_seen = account_changes;
            super::next_of_an_account_that_left(&mut pending_next, shared);
        }
        match drain_commands(
            cmd_rx,
            producer,
            shared,
            app,
            stream.track_id,
            pending_cmd,
            &mut pending_next,
        ) {
            ControlFlow::Continue => {}
            ControlFlow::Break => break 'pkt,
            ControlFlow::Shutdown => {
                return shutdown_outcome(&stream, shared, app, pending_cmd);
            }
            ControlFlow::LoadNext => {
                return Ok((
                    PlaybackEnd::Interrupted,
                    shared.session_listened_ms(),
                    finished_from(&stream),
                ));
            }
            ControlFlow::Seek(ms) => {
                if mix_active {
                    // Cancel the in-progress crossfade — the user
                    // jumping inside the current track means we should
                    // restart from the new position with no fade.
                    pending_next = None;
                    mix_active = false;
                    shared.mixing.store(false, Ordering::Release);
                    next_requested = false;
                    // A wait for the track fading in goes with it, before
                    // a revision of the queue can put another in its place.
                    if read_retry.as_ref().is_some_and(|retry| retry.incoming) {
                        read_retry = None;
                    }
                    spent_retry[1] = None;
                }
                // Clear every already-resampled buffer + EOF flag so
                // a stale block from before the seek can't be pushed
                // into the ring after we re-fill it. PushOutcome::Seek
                // (deeper in the loop) does the same — keep the two
                // branches symmetric so a seek behaves identically
                // whether the user triggered it via Tauri command or
                // an A-B wrap.
                primary_resampled.clear();
                secondary_resampled.clear();
                primary_at_eof = false;
                secondary_at_eof = false;
                // While the file is away, the seek reads nothing through the
                // reader that failed (it could hang as the share does): the
                // place is where the reopened file carries on from, and the
                // clock goes back there, not to where the read failed.
                let landed = match read_retry.as_mut().filter(|retry| !retry.incoming) {
                    Some(retry) => {
                        retry.heard_until_ms = None;
                        stream.seek_when_reopened_ms(ms)
                    }
                    None => match seek_or_its_file(&mut stream, shared, &mut spent_retry[0], ms) {
                        Some(landed) => landed,
                        None => {
                            // Neither the stream nor its file went there: the
                            // track plays on where it is, and the clock with it.
                            let _ = app.emit(
                                EVENT_POSITION,
                                PositionPayload {
                                    ms: shared.current_position_ms(),
                                },
                            );
                            last_position_emit = Instant::now();
                            continue;
                        }
                    },
                };
                primary_slip_ms = ms.saturating_sub(landed);
                reset_clock(shared, ms);
                spectrum_analyzer.discard_pending();
                reset_resampler_for_seek(&mut stream, shared, dst_sample_rate, dst_channels);
                stream.reset_decoder();
                drain_ring_silent(producer, shared);
                // A seek while the file is away: the clock is the seek's
                // now, and the file, once back, carries on from there.
                declick.forget();
                // Back from the end, the next track's disk may sleep again.
                wake_sent = false;
                let _ = app.emit(EVENT_POSITION, PositionPayload { ms });
                last_position_emit = Instant::now();
                continue;
            }
        }

        // A read failed for a moment: wait for the next try at opening the
        // file again, serving the commands above all along. Nothing is
        // decoded meanwhile, the transitions included.
        if let Some(mut retry) = read_retry.take() {
            // The track fading in went with a seek that ended the fade.
            if retry.incoming && pending_next.is_none() {
                continue;
            }
            // A speed changed during the wait is taken now, as the branch
            // below takes it when nothing waits: the ring drained, the clock
            // rebased where it stands. Left to the reopen, the ring played
            // on at the old speed while the clock counted it at the new one,
            // and the place the branch seeks to after the reopen was off by
            // that difference (400 ms of audio played from 1x to 2x skipped
            // 400 ms). The place is recorded, read through no reader: the
            // reopen lands there and the branch finishes the change.
            if !retry.incoming
                && !mix_active
                && stream.duration_ms > 0
                && shared.speed_dirty.swap(false, Ordering::AcqRel)
            {
                speed_owed = true;
                let ms = shared.current_position_ms();
                primary_resampled.clear();
                primary_at_eof = false;
                tail_drain = None;
                primary_slip_ms = ms.saturating_sub(stream.seek_when_reopened_ms(ms));
                shared.rebase_clock(ms);
                shared.seek_generation.fetch_add(1, Ordering::Release);
                spectrum_analyzer.discard_pending();
                drain_ring_silent(producer, shared);
                retry.heard_until_ms = None;
                declick.forget();
                let _ = app.emit(EVENT_POSITION, PositionPayload { ms });
                last_position_emit = Instant::now();
            }
            let queued = queued_samples(producer);
            // Where the track stands at the end of what was decoded, read
            // once, while the ring holds audio at the speed it was made at
            // (a speed changed since emptied the ring, above, and records
            // its own place).
            let heard_until = *retry
                .heard_until_ms
                .get_or_insert_with(|| shared.decoded_position_ms(queued));
            if declick.wants_fade_out(queued, dst_sample_rate) {
                let ramp = declick.fade_out(dst_sample_rate, heard_until);
                push_what_fits(&ramp, producer);
            }
            let source = if retry.incoming {
                pending_next
                    .as_mut()
                    .expect("an incoming retry is dropped with its stream")
            } else {
                &mut stream
            };
            match retry.poll(source, Instant::now()) {
                RetryStep::Waiting => {
                    read_retry = Some(retry);
                    // The ring plays on for up to a second: the position
                    // follows it, as it does while the end of a track
                    // plays out, and stays still once the ring is empty.
                    if last_position_emit.elapsed() >= POSITION_EMIT_INTERVAL
                        && shared.state() == PlayerState::Playing
                    {
                        let _ = app.emit(
                            EVENT_POSITION,
                            PositionPayload {
                                ms: shared.current_position_ms(),
                            },
                        );
                        last_position_emit = Instant::now();
                    }
                    std::thread::sleep(RETRY_POLL);
                }
                RetryStep::Back => {
                    let side = usize::from(retry.incoming);
                    spent_retry[side] = Some(retry.succeeded(source));
                    if std::mem::take(&mut speed_owed) {
                        shared.speed_dirty.store(true, Ordering::Release);
                    }
                    if let Some(at) = declick.resume(dst_sample_rate) {
                        // Back to where the audio stopped: the ramp out
                        // played, and was counted, but was not the track.
                        // What is left of it in the ring is a lead-in.
                        let heard = shared.session_listened_ms();
                        shared.restart_clock(at, queued_samples(producer), true);
                        shared.listened_carry_ms.store(heard, Ordering::Relaxed);
                    }
                }
                // After the last try the track fails as it did before any:
                // with the read's error.
                RetryStep::GaveUp => return Err(retry.error),
            }
            continue;
        }

        // Speed or pitch change pending? Rebuild every active stream's
        // resampler at the new effective input rate, drain the ring
        // so we don't bleed old-speed audio for a second, and flush
        // local already-resampled buffers. `set_playback_speed`
        // already rebased the position counters so the progress bar
        // stays continuous.
        //
        // The pitch settings have no flag: compared with what the stream
        // was built for, a change comes through whoever made it, and one
        // that leaves the audio as it was costs no drained ring. The DoP
        // path has no stream to compare, and leaves them for the next one.
        //
        // The speed stays out of the comparison, its flag is what says it
        // moved. The profile restore writes it raw, ahead of the rebase that
        // only `set_playback_speed` does, and the position that comes out of
        // the clock then is the old samples at the new speed: going back
        // there would land anywhere in the track.
        let speed_changed = shared.speed_dirty.swap(false, Ordering::AcqRel);
        let mut shift = shared.time_shift();
        if !speed_changed {
            shift.speed = stream.playback_speed;
        }
        if speed_changed || !stream.time_shift().same_audio(&shift) {
            stream.set_time_shift(shift);
            if let Err(err) = stream.rebuild_resampler(shift.speed, dst_sample_rate, dst_channels) {
                tracing::warn!(?err, "resampler rebuild on speed change failed");
            }
            if let Some(next) = pending_next.as_mut() {
                next.set_time_shift(shift);
                if let Err(err) = next.rebuild_resampler(shift.speed, dst_sample_rate, dst_channels)
                {
                    tracing::warn!(?err, "secondary resampler rebuild on speed change failed");
                }
            }
            // What the ring and the resampled buffers hold is the audio right
            // after what has been handed to the device, which plays out what
            // it holds. The clock stays there, so the file goes back there:
            // decoding on from where it had got to skipped that audio, up to
            // a ring's worth per change, and left the clock
            // behind what played, lyrics with it. Not during a fade, which
            // the swap at its end puts right, nor on a live stream, which has
            // nowhere to go back to.
            if !mix_active && stream.duration_ms > 0 {
                let ms = shared.written_position_ms();
                // The seek before anything is dropped: one that goes nowhere
                // (a server stream and its file both refusing it) leaves
                // what is queued to play out, at the speed it was resampled
                // for, and decoding to go on from where it had got to.
                // Dropped all the same, that audio was skipped and the clock
                // left behind by as much.
                let Some(landed) = seek_or_its_file(&mut stream, shared, &mut spent_retry[0], ms)
                else {
                    continue;
                };
                primary_resampled.clear();
                secondary_resampled.clear();
                primary_at_eof = false;
                tail_drain = None;
                primary_slip_ms = ms.saturating_sub(landed);
                shared.rebase_clock(ms);
                shared.seek_generation.fetch_add(1, Ordering::Release);
                spectrum_analyzer.discard_pending();
                stream.reset_decoder();
                drain_ring_silent(producer, shared);
                // The heard position, which the rebase left where it was:
                // `ms` is the device's latency ahead of it.
                let _ = app.emit(
                    EVENT_POSITION,
                    PositionPayload {
                        ms: shared.current_position_ms(),
                    },
                );
                last_position_emit = Instant::now();
                continue;
            }
            primary_resampled.clear();
            secondary_resampled.clear();
            drain_ring_silent(producer, shared);
        } else if stream.time_shift() != shift {
            stream.set_time_shift(shift);
            if let Some(next) = pending_next.as_mut() {
                next.set_time_shift(shift);
            }
        }

        // A-B repeat: when an A-B loop is armed and we've reached B,
        // seek back to A. Skipped during a crossfade — the loop is a
        // single-track concern and would fight the cross-track mix.
        if !mix_active {
            if let Some((a_ms, b_ms)) = shared.ab_loop_armed() {
                let pos = shared.written_position_ms();
                if pos >= b_ms {
                    // Cleared like the two seek arms: B can be reached
                    // while the end of the track plays out, with the file
                    // already at EOF, and keeping that flag ended the
                    // track instead of looping it (#932).
                    primary_resampled.clear();
                    primary_at_eof = false;
                    tail_drain = None;
                    let Some(landed) =
                        seek_or_its_file(&mut stream, shared, &mut spent_retry[0], a_ms)
                    else {
                        // The loop cannot go back to A: it is dropped rather
                        // than tried again at every packet past B, and the
                        // track plays on. Told to the views, as the command
                        // that disarms it does: they would go on showing a
                        // loop, and the next press would clear it instead of
                        // setting a new A.
                        crate::commands::player::clear_ab_loop(app, shared);
                        continue;
                    };
                    primary_slip_ms = a_ms.saturating_sub(landed);
                    reset_clock(shared, a_ms);
                    spectrum_analyzer.discard_pending();
                    reset_resampler_for_seek(&mut stream, shared, dst_sample_rate, dst_channels);
                    stream.reset_decoder();
                    drain_ring_silent(producer, shared);
                    let _ = app.emit(EVENT_POSITION, PositionPayload { ms: a_ms });
                    last_position_emit = Instant::now();
                    continue;
                }
            }
        }

        // Crossfade / gapless trigger evaluation, only when not
        // already mixing. Crossfade wins when both are enabled
        // (the fade implicitly subsumes the gap).
        //
        // Sleep-timer "end of current track" mode (`pause_after_current_track`)
        // is handled here by suppressing the prefetch + the swap entirely
        // when armed: we want the primary stream to play to its natural
        // EOF and break out of `play_track` so the analytics worker hits
        // the `TrackEnded` branch (which checks the same flag and skips
        // auto-advance). Without this guard, gapless / crossfade would
        // start playing the next track BEFORE the analytics worker ever
        // sees `TrackEnded` — which is exactly the user-reported bug
        // ("sleep timer EOT still plays the next song").
        let sleep_armed = shared.pause_after_current_track.load(Ordering::Relaxed);
        // The next track's disk, woken some time before the earliest the
        // next track can be asked for (the crossfade's length and AutoMix's
        // lead, or AutoMix's cue when it has placed one, which can come long
        // before: a last beat well before the end), so that opening it then
        // does not wait on a disk spinning up (`next_track::wake`). Whatever
        // the transition: a plain advance opens it too.
        if !wake_sent && !mix_active && !sleep_armed && stream.duration_ms > 0 {
            let pos = shared.decoded_position_ms(queued_samples(producer));
            let lead = super::super::next_track::WAKE_LEAD_MS;
            let ahead = lead
                + u64::from(shared.transition_crossfade_ms())
                + super::super::next_track::AUTOMIX_PREFETCH_LEAD_MS;
            // Under the same conditions as the AutoMix cue below.
            let cue_near = shared.transition_automix()
                && (stream.track_id > 0 || shared.followed.on.load(Ordering::Relaxed))
                && shared
                    .automix
                    .prefetch_at_ms(stream.track_id)
                    .is_some_and(|at| pos.saturating_add(lead) >= at);
            if stream.duration_ms.saturating_sub(pos) <= ahead || cue_near {
                let _ = analytics_tx.send(AnalyticsMsg::WakeNext);
                wake_sent = true;
            }
        }
        if !mix_active && !sleep_armed && stream.duration_ms > 0 {
            // Dynamic crossfade override (set by analytics PrefetchNext
            // when both this and the next track have a known BPM).
            // Falls back to the static `crossfade_ms` when 0.
            let override_ms = shared.pending_next_crossfade_ms.load(Ordering::Relaxed) as u64;
            let cf_ms = if override_ms > 0 {
                override_ms
            } else {
                u64::from(shared.transition_crossfade_ms())
            };
            if cf_ms > 0 {
                // AutoMix plans within the crossfade length, so it only
                // acts while one is set. A library track only: the plan
                // is made from its analysis row.
                // A WaveSync guest's track has no row, and plays the
                // host's plan.
                let automix_on = shared.transition_automix()
                    && (stream.track_id > 0 || shared.followed.on.load(Ordering::Relaxed));
                if automix_on && !automix_cue_sent {
                    let _ = analytics_tx.send(AnalyticsMsg::AutoMixCue {
                        track_id: stream.track_id,
                        duration_ms: stream.duration_ms,
                    });
                    automix_cue_sent = true;
                }
                // Effective fade window — never longer than half the
                // track, so a 30 s clip with crossfade=12 s doesn't
                // start mixing at the 18 s mark.
                let effective_ms = cf_ms.min(stream.duration_ms / 2);
                // Timed on what the decoder has reached, not on what was
                // heard (#932): the mix written now is heard a ring later,
                // so on the heard clock the fade started that much late
                // and a fade shorter than the ring never started at all.
                let pos = shared.decoded_position_ms(queued_samples(producer));
                let remaining = stream.duration_ms.saturating_sub(pos);

                // Pre-fetch ~500 ms before the window starts so the
                // file open + first packet decode have time to complete.
                // AutoMix asks at its cue instead when that comes first:
                // its fade can start before the usual window does.
                let automix_cue_reached = automix_on
                    && shared
                        .automix
                        .prefetch_at_ms(stream.track_id)
                        .is_some_and(|at| pos >= at);
                if !next_requested
                    && pending_next.is_none()
                    && (remaining <= effective_ms + 500 || automix_cue_reached)
                {
                    let _ = analytics_tx.send(AnalyticsMsg::PrefetchNext);
                    shared.next_wanted.store(true, Ordering::Release);
                    next_requested = true;
                }

                // Smart crossfade: when the prefetched track is from
                // the same album as the current one, suppress the
                // mix and fall through to the gapless EOF swap below.
                // The hint comes from analytics — set right before
                // SetNextTrack lands — so we only consult it once
                // pending_next is populated. AutoMix keeps the same
                // rule: an album plays through without a fade.
                let smart_skip = pending_next.is_some()
                    && (shared.transition_smart() || automix_on)
                    && shared.pending_next_same_album.load(Ordering::Relaxed);

                // AutoMix: a plan for this pair places the fade on the
                // beats, and the plain trigger below waits for it.
                let plan = if automix_on && !smart_skip {
                    pending_next
                        .as_ref()
                        .and_then(|next| shared.automix.plan_for(stream.track_id, next.track_id))
                } else {
                    None
                };
                if let Some((fade_start_us, fade_end_us)) = plan {
                    let now_us = pos.saturating_sub(primary_slip_ms) * 1000;
                    // An armed A-B loop keeps the track: the mix, which no
                    // loop interrupts, would play through B into the next
                    // one, or end the track before a B past the fade. The
                    // plan waits; one the loop outlasts is missed, and the
                    // plain fade takes the transition.
                    let looping = shared.ab_loop_armed().is_some();
                    if !looping && now_us + AUTOMIX_ENTER_US >= fade_start_us {
                        match MixWindow::automix(
                            fade_start_us,
                            fade_end_us,
                            now_us,
                            dst_sample_rate,
                            shared.playback_speed(),
                            stream.output_delay_frames(),
                        ) {
                            Some(window) => {
                                tracing::info!(
                                    track_id = stream.track_id,
                                    fade_start_us,
                                    fade_end_us,
                                    now_us,
                                    "automix: mixing on the beats"
                                );
                                mix_active = true;
                                shared.mixing.store(true, Ordering::Release);
                                mix_window = window;
                                incoming_delay_taken = false;
                                faded_track_ms = 0.0;
                                shared.pending_next_crossfade_ms.store(0, Ordering::Release);
                            }
                            None => {
                                // Already past the planned start (a seek
                                // over it): the plain fade takes this one.
                                tracing::info!(
                                    track_id = stream.track_id,
                                    fade_start_us,
                                    now_us,
                                    "automix: plan missed, plain crossfade"
                                );
                                shared.automix.clear_plan();
                            }
                        }
                    }
                } else if !smart_skip && pending_next.is_some() && remaining <= effective_ms {
                    mix_active = true;
                    shared.mixing.store(true, Ordering::Release);
                    faded_track_ms = 0.0;
                    mix_window = MixWindow::over_track_time(
                        effective_ms,
                        dst_sample_rate,
                        shared.playback_speed(),
                    );
                    // One-shot — consume the dynamic override so the
                    // next prefetch starts from a clean slate.
                    shared.pending_next_crossfade_ms.store(0, Ordering::Release);
                }
            } else if shared.transition_gapless() {
                // Gapless mode: prefetch the next track ~500 ms before
                // EOF so its decoder is warm and ready. The actual swap
                // happens in the EOF branch below — no fade, no overlap,
                // just an immediate baton hand-off the moment the
                // primary buffer drains.
                //
                // On the decoder's clock (#932). On the heard one, a ring
                // behind, 500 ms before the end was reached only after the
                // decoder had hit EOF: the hand-off never ran, and the
                // advance that replaced it cut the last second.
                let pos = shared.decoded_position_ms(queued_samples(producer));
                let remaining = stream.duration_ms.saturating_sub(pos);
                if !next_requested && pending_next.is_none() && remaining <= 500 {
                    let _ = analytics_tx.send(AnalyticsMsg::PrefetchNext);
                    shared.next_wanted.store(true, Ordering::Release);
                    next_requested = true;
                }
            }
        }

        if mix_active {
            // Top up the primary buffer (one packet per iteration is
            // enough — the resampler may yield fewer frames than the
            // packet held, so we keep going until we hit the minimum
            // or EOF).
            while !primary_at_eof && primary_resampled.len() / dst_channels < CROSSFADE_MIN_FRAMES {
                let prev_len = primary_resampled.len();
                stream.set_output_gain(replay_gain_of(shared, &stream));
                let decoded = stream.decode_next(
                    &mut primary_resampled,
                    &mut interleaved_scratch,
                    dst_sample_rate,
                    &dst_layout,
                );
                apply_replay_gain(&mut primary_resampled[prev_len..], shared, &stream);
                match decoded {
                    Ok(at_eof) => primary_at_eof = at_eof,
                    Err(err) => {
                        let stands_in = super::stands_for_a_file(&stream);
                        match ReadRetry::start(
                            &stream,
                            err,
                            false,
                            &mut spent_retry[0],
                            Instant::now(),
                        ) {
                            Ok(retry) => {
                                read_retry = Some(retry);
                                continue 'pkt;
                            }
                            // The outgoing track of a fade, from a server
                            // stream that broke: it ends here, and the fade
                            // goes on into the incoming one. Not a read let
                            // go of for a newer command, which is given up.
                            Err(error) if stands_in && !super::was_released(&error) => {
                                primary_at_eof = true;
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
            }
            let secondary = pending_next
                .as_mut()
                .expect("mix_active requires pending_next");
            // Only a mix of two mono tracks has no side to widen.
            // A mix uses as many channels as the wider of its two tracks.
            let mix_source_channels = stream.src_channels.max(secondary.src_channels);
            while !secondary_at_eof
                && secondary_resampled.len() / dst_channels < CROSSFADE_MIN_FRAMES
            {
                let prev_len = secondary_resampled.len();
                secondary.set_output_gain(replay_gain_of(shared, secondary));
                let decoded = secondary.decode_next(
                    &mut secondary_resampled,
                    &mut interleaved_scratch,
                    dst_sample_rate,
                    &dst_layout,
                );
                apply_replay_gain(&mut secondary_resampled[prev_len..], shared, secondary);
                match decoded {
                    Ok(at_eof) => secondary_at_eof = at_eof,
                    Err(err) => {
                        read_retry = Some(ReadRetry::start(
                            secondary,
                            err,
                            true,
                            &mut spent_retry[1],
                            Instant::now(),
                        )?);
                        continue 'pkt;
                    }
                }
                // Its resampler exists from its first packet on, and puts
                // its delay ahead of the track's first sample: start it
                // that much earlier so the sample lands where planned.
                // Nothing to move for the plain fade, which starts the
                // incoming track on its first frame.
                if !incoming_delay_taken {
                    mix_window.start_incoming_earlier(secondary.output_delay_frames());
                    incoming_delay_taken = true;
                }
            }

            // Once the primary stream EOFs we must keep mixing — but
            // with a primary contribution of zero — for the remainder
            // of the fade window. Otherwise the swap-on-EOF path
            // collapses g_in from < 1 straight to "100% secondary at
            // full amplitude" mid-fade and produces an audible step.
            // Common when the outgoing track's true sample count
            // doesn't quite match the duration the fade was timed
            // against (DSD files in particular: the data chunk is
            // block-aligned, not duration-aligned).
            let (primary_consumed, secondary_consumed) = mix_window.mix(
                &primary_resampled,
                &secondary_resampled,
                primary_at_eof,
                secondary_at_eof,
                dst_channels,
                &mut mix_scratch,
            );
            let mix_frames = mix_scratch.len() / dst_channels;

            if mix_frames > 0 {
                // Drain only what each buffer actually contributed: the
                // primary buffer may be empty in the EOF tail, and the
                // incoming one gives nothing before its first frame.
                primary_resampled.drain(..primary_consumed * dst_channels);
                secondary_resampled.drain(..secondary_consumed * dst_channels);
                // How far into the incoming track the fade has got: what
                // was taken from it, not the silence after its end.
                faded_track_ms += secondary_consumed as f64 * 1000.0
                    / f64::from(dst_sample_rate.max(1))
                    * f64::from(shared.playback_speed());

                eq_processor.process(
                    &mut mix_scratch,
                    dst_channels,
                    dst_sample_rate as f32,
                    &shared.eq,
                );

                stereo_processor.process(
                    &mut mix_scratch,
                    &shared.stereo,
                    shared.mono_enabled.load(Ordering::Relaxed),
                    mix_source_channels,
                );
                spectrum_analyzer.feed(
                    &mix_scratch,
                    dst_channels,
                    dst_sample_rate as f32,
                    queued_samples(producer),
                    shared,
                    app,
                );
                declick.fade_in(&mut mix_scratch);
                clamp_to_unity(&mut mix_scratch);
                match push_samples(
                    &mix_scratch,
                    producer,
                    cmd_rx,
                    shared,
                    app,
                    stream.track_id,
                    pending_cmd,
                    &mut pending_next,
                ) {
                    PushOutcome::Ok => declick.pushed(&mix_scratch),
                    PushOutcome::Stop => break 'pkt,
                    PushOutcome::Shutdown => {
                        return shutdown_outcome(&stream, shared, app, pending_cmd);
                    }
                    PushOutcome::LoadNext => {
                        return Ok((
                            PlaybackEnd::Interrupted,
                            shared.session_listened_ms(),
                            finished_from(&stream),
                        ));
                    }
                    PushOutcome::Seek(ms) => {
                        pending_next = None;
                        // The track fading in goes, and its series with it
                        // (no wait can be under way while pushing).
                        spent_retry[1] = None;
                        mix_active = false;
                        shared.mixing.store(false, Ordering::Release);
                        next_requested = false;
                        primary_at_eof = false;
                        secondary_at_eof = false;
                        primary_resampled.clear();
                        secondary_resampled.clear();
                        let Some(landed) =
                            seek_or_its_file(&mut stream, shared, &mut spent_retry[0], ms)
                        else {
                            // Neither the stream nor its file went there: the
                            // track plays on where it is, and the clock with it.
                            let _ = app.emit(
                                EVENT_POSITION,
                                PositionPayload {
                                    ms: shared.current_position_ms(),
                                },
                            );
                            last_position_emit = Instant::now();
                            continue;
                        };
                        primary_slip_ms = ms.saturating_sub(landed);
                        wake_sent = false;
                        reset_clock(shared, ms);
                        spectrum_analyzer.discard_pending();
                        reset_resampler_for_seek(
                            &mut stream,
                            shared,
                            dst_sample_rate,
                            dst_channels,
                        );
                        stream.reset_decoder();
                        drain_ring_silent(producer, shared);
                        let _ = app.emit(EVENT_POSITION, PositionPayload { ms });
                        last_position_emit = Instant::now();
                        continue;
                    }
                }
            }

            // Swap once the fade window has fully elapsed. Don't
            // swap on primary-drained alone — that path used to
            // collapse the mix to "100% secondary at full amplitude"
            // mid-fade, audible as a 0.5 s pop on DSD→anything
            // transitions where the outgoing data ended a few hundred
            // ms before the announced duration. Now the EOF tail is
            // mixed with primary=0 instead, so g_in keeps ramping
            // smoothly to 1 before the swap.
            //
            // dead_loop guards against an infinite spin when both
            // sides are EOF'd and there's nothing left to write.
            let window_done = mix_window.done();
            let dead_loop = mix_frames == 0 && primary_at_eof && secondary_at_eof;
            if window_done || dead_loop {
                let listened = shared.session_listened_ms();
                let _ = analytics_tx.send(AnalyticsMsg::CrossfadeStarted {
                    finished_track_id: stream.track_id,
                    finished_listened_ms: listened,
                    finished_source_type: stream.source_type.clone(),
                    finished_source_id: stream.source_id,
                    next_track_id: pending_next.as_ref().map_or(0, |s| s.track_id),
                });

                // The new track has been playing under the fade for
                // `faded_track_ms`; taken before the reset below.
                let faded_ms = faded_track_ms as u64;
                faded_track_ms = 0.0;
                stream = pending_next.take().expect("pending_next set during mix");
                // Move the secondary's leftover decoded samples into
                // the primary buffer so they aren't re-decoded /
                // dropped — without this we'd hear a tiny gap right
                // after the swap.
                primary_resampled = std::mem::take(&mut secondary_resampled);
                primary_at_eof = secondary_at_eof;
                secondary_at_eof = false;
                next_requested = false;
                mix_active = false;
                shared.mixing.store(false, Ordering::Release);
                // The new primary plays from its first sample, and has not
                // been asked about yet.
                primary_slip_ms = 0;
                automix_cue_sent = false;
                wake_sent = false;
                // The track fading in is now the one playing: its series
                // goes with it, at the same place.
                spent_retry = [
                    spent_retry[1].take().map(|mut spent| {
                        spent.incoming = false;
                        spent
                    }),
                    None,
                ];
                shared.next_wanted.store(false, Ordering::Release);

                // The fade is already `faded_ms` into the new track, but
                // the end of it is still in the ring: the clock starts
                // there and reaches `faded_ms` once the output has played
                // what is queued.
                shared.hand_off_clock(faded_ms, queued_samples(producer), false);
                // What an output rebuild puts back is now this track, from
                // where its clock stands (#1103).
                shared.record_handed_off_load(&stream, faded_ms);
                shared
                    .current_track_id
                    .store(stream.track_id, Ordering::Release);
                shared.seek_generation.fetch_add(1, Ordering::Release);

                let _ = app.emit(
                    EVENT_POSITION,
                    PositionPayload {
                        ms: shared.current_position_ms(),
                    },
                );
                last_position_emit = Instant::now();
                continue;
            }
        } else {
            // Refill only when buffer empty — `primary_resampled`
            // may already hold leftover frames moved over from the
            // secondary stream during a recent crossfade swap.
            if primary_resampled.is_empty() && !primary_at_eof {
                let prev_len = primary_resampled.len();
                stream.set_output_gain(replay_gain_of(shared, &stream));
                let decoded = stream.decode_next(
                    &mut primary_resampled,
                    &mut interleaved_scratch,
                    dst_sample_rate,
                    &dst_layout,
                );
                apply_replay_gain(&mut primary_resampled[prev_len..], shared, &stream);
                match decoded {
                    Ok(at_eof) => primary_at_eof = at_eof,
                    Err(err) => {
                        match ReadRetry::start(
                            &stream,
                            err,
                            false,
                            &mut spent_retry[0],
                            Instant::now(),
                        ) {
                            Ok(retry) => read_retry = Some(retry),
                            // Let go of for a newer command (a Stop, the
                            // next load): given up as it is, no file opened
                            // in its place while that command waits.
                            Err(error) if super::was_released(&error) => return Err(error),
                            Err(error) => {
                                // A server stream that broke where its reader
                                // could not carry on in the library file at
                                // the same byte: the file, opened afresh at
                                // the end of what the ring holds. What this
                                // read decoded goes; the ring plays on.
                                //
                                // The clock counts from the place a seek
                                // asked for, `primary_slip_ms` past the one
                                // the stream landed on: the file is sought
                                // to the media time, the clock less that
                                // slip, or it would skip as much audio.
                                let at = shared.decoded_position_ms(queued_samples(producer));
                                let dsd_taps = shared.dsd_taps.load(Ordering::Acquire) as usize;
                                let Some((file, landed)) = super::library_file_in_place(
                                    &stream,
                                    dsd_taps,
                                    at.saturating_sub(primary_slip_ms),
                                ) else {
                                    return Err(error);
                                };
                                stream = file;
                                stream.set_time_shift(shared.time_shift());
                                primary_resampled.clear();
                                primary_slip_ms = at.saturating_sub(landed);
                                spent_retry[0] = None;
                            }
                        }
                        continue 'pkt;
                    }
                }
            }
            if primary_resampled.is_empty() && primary_at_eof {
                // Gapless hand-off: if a next track was pre-fetched
                // while crossfade was disabled, swap to it in-place
                // instead of returning to the analytics → LoadAndPlay
                // path (which adds a few hundred ms of decoder
                // spin-up gap). Mirrors the crossfade swap block but
                // skips the fade math entirely. Keeps the same
                // `CrossfadeStarted` analytics message so the queue
                // cursor advances and play_event gets credited
                // exactly the same way.
                //
                // Skip the swap when the sleep-timer EOT mode is
                // armed — even though we suppressed the prefetch in
                // the trigger block above, a fast user can arm the
                // timer between prefetch and EOF, so we re-check
                // here as a safety net. Falling through to the
                // natural EOF path lets the analytics worker hit
                // the `TrackEnded` branch that pauses cleanly.
                let sleep_armed_eof = shared.pause_after_current_track.load(Ordering::Relaxed);
                // Asked again here, at the hand-off itself: an account that
                // left since the top of this turn of the loop does not have
                // its copy become the track playing.
                super::next_of_an_account_that_left(&mut pending_next, shared);
                if pending_next.is_some() && !sleep_armed_eof {
                    let listened = shared.session_listened_ms();
                    let _ = analytics_tx.send(AnalyticsMsg::CrossfadeStarted {
                        finished_track_id: stream.track_id,
                        finished_listened_ms: listened,
                        finished_source_type: stream.source_type.clone(),
                        finished_source_id: stream.source_id,
                        next_track_id: pending_next.as_ref().map_or(0, |s| s.track_id),
                    });

                    stream = pending_next.take().expect("pending_next set");
                    primary_resampled.clear();
                    primary_at_eof = false;
                    secondary_at_eof = false;
                    next_requested = false;
                    mix_active = false;
                    shared.mixing.store(false, Ordering::Release);
                    primary_slip_ms = 0;
                    automix_cue_sent = false;
                    wake_sent = false;
                    spent_retry = [None, None];
                    shared.next_wanted.store(false, Ordering::Release);

                    // What is still in the ring is the end of the track
                    // that just finished: the new one starts at 0 only
                    // once the output has played it.
                    shared.hand_off_clock(0, queued_samples(producer), true);
                    // As at the end of a fade: a rebuild resumes this
                    // track now, not the one the session started on (#1103).
                    shared.record_handed_off_load(&stream, 0);
                    shared
                        .current_track_id
                        .store(stream.track_id, Ordering::Release);
                    shared.seek_generation.fetch_add(1, Ordering::Release);

                    let _ = app.emit(EVENT_POSITION, PositionPayload { ms: 0 });
                    last_position_emit = Instant::now();
                    continue;
                }
                // A natural end, and the ring still holds up to a second
                // of the track (#932). Declared now, the end let the
                // advance that follows drain it unheard: every track lost
                // its last second. Wait for the output to play it. The top
                // of the loop keeps serving commands meanwhile (a pause, a
                // seek, another track) and the gapless trigger, whose next
                // track can still arrive and take over in the swap above.
                if TailDrain::still_playing(
                    &mut tail_drain,
                    queued_samples(producer),
                    shared.paused_output.load(Ordering::Relaxed),
                    Instant::now(),
                ) {
                    if last_position_emit.elapsed() >= POSITION_EMIT_INTERVAL
                        && shared.state() == PlayerState::Playing
                    {
                        let _ = app.emit(
                            EVENT_POSITION,
                            PositionPayload {
                                ms: shared.current_position_ms(),
                            },
                        );
                        last_position_emit = Instant::now();
                    }
                    std::thread::sleep(TAIL_POLL);
                    continue;
                }
                // A command already waiting — another track, a stop — is
                // served first, at the top of the loop. A live station
                // released for it (`live::release_starved_reader`) reads as
                // ended, and declaring that end would put a track-ended and
                // an advance ahead of what the user just asked for.
                if !cmd_rx.is_empty() {
                    continue;
                }
                ended_naturally = true;
                break 'pkt;
            }
            // Producing audio again: whatever end was being waited for
            // (before a seek) is no longer the one in the ring.
            tail_drain = None;
            eq_processor.process(
                &mut primary_resampled,
                dst_channels,
                dst_sample_rate as f32,
                &shared.eq,
            );
            stereo_processor.process(
                &mut primary_resampled,
                &shared.stereo,
                shared.mono_enabled.load(Ordering::Relaxed),
                stream.src_channels,
            );
            spectrum_analyzer.feed(
                &primary_resampled,
                dst_channels,
                dst_sample_rate as f32,
                queued_samples(producer),
                shared,
                app,
            );
            declick.fade_in(&mut primary_resampled);
            clamp_to_unity(&mut primary_resampled);
            match push_samples(
                &primary_resampled,
                producer,
                cmd_rx,
                shared,
                app,
                stream.track_id,
                pending_cmd,
                &mut pending_next,
            ) {
                PushOutcome::Ok => {
                    declick.pushed(&primary_resampled);
                    primary_resampled.clear();
                }
                PushOutcome::Stop => break 'pkt,
                PushOutcome::Shutdown => {
                    return shutdown_outcome(&stream, shared, app, pending_cmd);
                }
                PushOutcome::LoadNext => {
                    return Ok((
                        PlaybackEnd::Interrupted,
                        shared.session_listened_ms(),
                        finished_from(&stream),
                    ));
                }
                PushOutcome::Seek(ms) => {
                    primary_resampled.clear();
                    primary_at_eof = false;
                    let Some(landed) =
                        seek_or_its_file(&mut stream, shared, &mut spent_retry[0], ms)
                    else {
                        // Neither the stream nor its file went there: the
                        // track plays on where it is, and the clock with it.
                        let _ = app.emit(
                            EVENT_POSITION,
                            PositionPayload {
                                ms: shared.current_position_ms(),
                            },
                        );
                        last_position_emit = Instant::now();
                        continue;
                    };
                    primary_slip_ms = ms.saturating_sub(landed);
                    wake_sent = false;
                    reset_clock(shared, ms);
                    spectrum_analyzer.discard_pending();
                    reset_resampler_for_seek(&mut stream, shared, dst_sample_rate, dst_channels);
                    stream.reset_decoder();
                    drain_ring_silent(producer, shared);
                    let _ = app.emit(EVENT_POSITION, PositionPayload { ms });
                    last_position_emit = Instant::now();
                    continue;
                }
            }
        }

        if last_position_emit.elapsed() >= POSITION_EMIT_INTERVAL
            && shared.state() == PlayerState::Playing
        {
            let _ = app.emit(
                EVENT_POSITION,
                PositionPayload {
                    ms: shared.current_position_ms(),
                },
            );
            last_position_emit = Instant::now();
        }
    }

    stream.resampler.flush();
    let listened_ms = shared.session_listened_ms();
    let finished = finished_from(&stream);
    if ended_naturally {
        let completed = listened_ms + 2000 >= stream.duration_ms && stream.duration_ms > 0;
        let _ = app.emit(
            EVENT_TRACK_ENDED,
            TrackEndedPayload {
                track_id: stream.track_id,
                completed,
                listened_ms,
            },
        );
        transition_state(shared, app, PlayerState::Ended, Some(stream.track_id));
        Ok((PlaybackEnd::Natural, listened_ms, finished))
    } else {
        Ok((PlaybackEnd::Interrupted, listened_ms, finished))
    }
}

/// Multiply the trailing `len_before..` slice of a freshly-decoded
/// buffer by the gain this track works out to, gated on the live
/// `replaygain_enabled` toggle. Done here (rather than in the cpal
/// callback) so each stream gets its own gain even during the
/// crossfade dual-decoder mix, where two tracks with different gains
/// are summed before reaching the ring.
///
/// The scalar is derived per buffer rather than cached on the stream:
/// it depends on the pre-amp and clipping settings as well as the
/// track, so baking it in at load time would leave the pre-amp slider
/// doing nothing until the next track. One `powf` per decoded buffer
/// is nothing next to the decode that produced it.
///
/// Takes the whole stream rather than just its [`TrackGain`] so the
/// gain and the listening context can only ever come from the *same*
/// track: during a crossfade two streams are being gained in the same
/// loop, and a pair of arguments would let one track's record context
/// be applied to the other one's gain.
#[inline]
/// Seek `stream` to `ms`, and where decoding resumes; `None` when the track
/// stays where it is.
///
/// A seek the stream refuses (a server that takes no range for a transcode,
/// whose file cannot take over at the same byte) leaves it reading where it
/// was: moving the clock to `ms` over it would show a place nothing plays
/// at. So the library file of a server-first stream takes its place, opened
/// afresh and sought there by time, with `spent`, its series of read
/// retries, forgotten; and when that file does not open or cannot be sought
/// there either, `None`: the caller leaves the clock alone and publishes no
/// position, since the stream plays on from where it was. Any other stream
/// keeps the best effort a seek always had: `ms`, the place asked for,
/// since nothing better is known (a file that is away is opened again
/// there). One treatment for every seek of the track playing — the command,
/// the A-B wrap, a speed change, and the ones met while pushing to a full
/// ring or under a fade.
fn seek_or_its_file(
    stream: &mut ActiveStream,
    shared: &SharedPlayback,
    spent: &mut Option<ReadRetry>,
    ms: u64,
) -> Option<u64> {
    if let Some(landed) = stream.try_seek_ms(ms) {
        return Some(landed);
    }
    if !super::stands_for_a_file(stream) {
        return Some(ms);
    }
    let dsd_taps = shared.dsd_taps.load(Ordering::Acquire) as usize;
    let (mut file, landed) = super::library_file_in_place(stream, dsd_taps, ms)?;
    file.set_time_shift(shared.time_shift());
    *stream = file;
    *spent = None;
    Some(landed)
}

fn apply_replay_gain(buf: &mut [f32], shared: &SharedPlayback, stream: &ActiveStream) {
    let gain = replay_gain_of(shared, stream);
    if gain == 1.0 {
        return;
    }
    for s in buf.iter_mut() {
        *s *= gain;
    }
}

/// The gain [`apply_replay_gain`] multiplies this stream's buffers by.
#[inline]
fn replay_gain_of(shared: &SharedPlayback, stream: &ActiveStream) -> f32 {
    // Here and not in `apply_replay_gain`, since a stretched stream takes its
    // gain from this too. An episode comes back at unity: see the method.
    shared.replay_gain_linear(stream.replay_gain, &stream.source_type)
}

/// Final safety clamp before samples reach the SPSC ring (and the cpal
/// callback / WASAPI-exclusive thread that drain it). Decoded PCM is
/// already within `[-1.0, 1.0]`, so for an untouched stream this is the
/// identity and bit-perfect output is preserved — it only bites when a
/// gain stage (ReplayGain, normalize, EQ peaking, or a speed-resample
/// overshoot the stretcher's limiter did not already take down) pushes a peak past unity, where the un-clamped value would
/// hard-clip and distort the DAC. Runs on the decoder thread, never in
/// the hot callback.
#[inline]
fn clamp_to_unity(buf: &mut [f32]) {
    for s in buf.iter_mut() {
        *s = s.clamp(-1.0, 1.0);
    }
}

/// Push what of `samples` the ring has room for, without waiting: the ramp
/// out of a wait for the file ([`Declick::fade_out`]), written when the ring
/// is nearly empty.
fn push_what_fits(samples: &[f32], producer: &mut Producer<f32>) {
    let slots = samples.len().min(producer.slots());
    let Ok(mut chunk) = producer.write_chunk_uninit(slots) else {
        return;
    };
    let (first, second) = chunk.as_mut_slices();
    let split = first.len();
    samples[..split].copy_to_uninit(first);
    samples[split..slots].copy_to_uninit(second);
    // SAFETY: every one of the `slots` values was just written by
    // `copy_to_uninit`, which is `commit_all`'s contract.
    unsafe { chunk.commit_all() };
}

/// Push all samples into the producer, sleeping briefly when the ring
/// is full. Commands are polled between retries so pause/stop/seek
/// still respond promptly even when the buffer is saturated.
///
/// "Full" is [`ring_reserve`] slots short of the ring's capacity, so that
/// what waits in the ring is a length of time whatever the channel count.
///
/// rtrb 0.3's `write_chunk_uninit` gives us the `n` slots we ask for once
/// we know they are free; we submit what fits, sleep, and loop.
/// `CopyToUninit` handles the actual `MaybeUninit<f32>` → `f32` copy without
/// `unsafe` code.
pub(super) fn push_samples(
    samples: &[f32],
    producer: &mut Producer<f32>,
    cmd_rx: &Receiver<AudioCmd>,
    shared: &SharedPlayback,
    app: &AppHandle,
    track_id: i64,
    pending_cmd: &mut Option<AudioCmd>,
    pending_next: &mut Option<ActiveStream>,
) -> PushOutcome {
    let reserve = ring_reserve(usize::from(shared.channels.load(Ordering::Relaxed)));
    let mut written = 0;
    while written < samples.len() {
        let remaining = &samples[written..];
        let available = producer.slots().saturating_sub(reserve);
        if available == 0 {
            // Ring full. Yield briefly and poll commands so
            // pause/stop/seek aren't blocked by a saturated
            // buffer.
            match drain_commands(
                cmd_rx,
                producer,
                shared,
                app,
                track_id,
                pending_cmd,
                pending_next,
            ) {
                ControlFlow::Shutdown => return PushOutcome::Shutdown,
                ControlFlow::Break => return PushOutcome::Stop,
                ControlFlow::Seek(ms) => return PushOutcome::Seek(ms),
                ControlFlow::LoadNext => return PushOutcome::LoadNext,
                ControlFlow::Continue => {}
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let slots = remaining.len().min(available);
        let chunk = match producer.write_chunk_uninit(slots) {
            Ok(chunk) => chunk,
            // Only this thread adds to the ring, so what was free stays free.
            Err(_) => unreachable!("available slots vanished under us"),
        };

        let slice = &remaining[..slots];
        // rtrb's WriteChunkUninit exposes two contiguous regions
        // (the ring may wrap between them). We copy into each region
        // separately, then commit the whole chunk.
        let mut chunk = chunk;
        {
            let (first, second) = chunk.as_mut_slices();
            let split = first.len();
            slice[..split].copy_to_uninit(first);
            if split < slice.len() {
                slice[split..].copy_to_uninit(second);
            }
        }
        // SAFETY: we just wrote exactly `slots` f32 values via
        // `copy_to_uninit` into the full chunk. Every `MaybeUninit<f32>`
        // slot is now initialized, satisfying `commit_all`'s contract.
        unsafe { chunk.commit_all() };
        written += slots;
    }
    PushOutcome::Ok
}
