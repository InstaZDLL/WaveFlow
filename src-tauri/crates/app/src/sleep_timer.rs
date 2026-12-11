//! The sleep timer, kept by the backend.
//!
//! Two modes, as the player bar offers them:
//!
//! - **In N minutes**: at the deadline the volume fades to silence over
//!   [`FADE`], playback pauses, and the volume the fade started from is put
//!   back so the next session starts at the user's level.
//! - **At the end of this track**: the engine's `pause_after_current_track`
//!   flag, which the analytics worker consumes instead of advancing; the
//!   timer only has to forget it was armed then ([`track_end_reached`]).
//!
//! It used to live in the player bar, a 1 s interval and a fade driven by
//! the page. That page can be gone while the music plays — the main
//! window's webview is let go in the tray when the user asks for it
//! (`main_window`) — and a timer that dies with it would let the music play
//! all night. So the deadline and the fade are here, and every webview only
//! shows [`Status`], read once with [`status`] and followed on
//! `sleep-timer:changed`.
//!
//! Volatile by design, as before: nothing is stored, and a restart forgets
//! it.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::audio::{AudioCmd, AudioEngine};

/// The fade from the current volume to silence before the pause.
const FADE: Duration = Duration::from_secs(5);
/// Steps of the fade: 50 × 100 ms, smooth enough to hear as one slope.
const FADE_STEPS: u32 = 50;

/// The event every webview follows.
pub const EVENT: &str = "sleep-timer:changed";

/// What the interface shows. `remaining_ms` is counted from the moment the
/// status was read; a view counts it down itself between two events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Status {
    Off,
    Duration {
        #[serde(rename = "remainingMs")]
        remaining_ms: u64,
        #[serde(rename = "totalMs")]
        total_ms: u64,
    },
    EndOfTrack,
    /// The deadline passed and the volume is on its way down.
    Fading,
}

#[derive(Debug, Clone, Copy)]
enum Mode {
    Off,
    Duration { deadline: Instant, total: Duration },
    EndOfTrack,
    Fading,
}

struct Timer {
    mode: Mode,
    /// Bumped by every change, so a task that slept through one stands
    /// down instead of acting on a timer that is no longer the one it
    /// waited for.
    generation: u64,
}

static TIMER: Mutex<Timer> = Mutex::new(Timer {
    mode: Mode::Off,
    generation: 0,
});

fn timer() -> std::sync::MutexGuard<'static, Timer> {
    TIMER.lock().unwrap_or_else(|e| e.into_inner())
}

fn status_of(mode: Mode, now: Instant) -> Status {
    match mode {
        Mode::Off => Status::Off,
        Mode::Duration { deadline, total } => Status::Duration {
            remaining_ms: deadline.saturating_duration_since(now).as_millis() as u64,
            total_ms: total.as_millis() as u64,
        },
        Mode::EndOfTrack => Status::EndOfTrack,
        Mode::Fading => Status::Fading,
    }
}

/// The timer as the interface shows it.
pub fn status() -> Status {
    status_of(timer().mode, Instant::now())
}

/// Announce the timer, under its lock: two changes racing each other are
/// announced in the order they were made, so a view never ends on the
/// older one. `emit` only queues the event for each webview.
fn publish(app: &AppHandle) {
    let timer = timer();
    let _ = app.emit(EVENT, status_of(timer.mode, Instant::now()));
}

/// The engine's `pause_after_current_track` flag. Always written with the
/// timer's lock held, which [`track_end_reached`] also takes to read it, so
/// the mode and the flag never tell two different stories.
fn pause_after_track_flag(app: &AppHandle) -> Option<Arc<AudioEngine>> {
    app.try_state::<Arc<AudioEngine>>()
        .map(|engine| engine.inner().clone())
}

fn set_pause_after_track(engine: Option<&Arc<AudioEngine>>, armed: bool) {
    if let Some(engine) = engine {
        engine
            .shared()
            .pause_after_current_track
            .store(armed, Ordering::Release);
    }
}

/// Stop in `minutes`. Replaces whatever was armed.
pub fn set_duration(app: &AppHandle, minutes: f64) {
    let total = Duration::from_millis((minutes.max(0.0) * 60_000.0).round().max(1.0) as u64);
    let engine = pause_after_track_flag(app);
    let deadline = Instant::now() + total;
    let generation = {
        let mut timer = timer();
        timer.generation += 1;
        timer.mode = Mode::Duration { deadline, total };
        // From end-of-track to a duration: the next natural end must advance.
        set_pause_after_track(engine.as_ref(), false);
        timer.generation
    };
    publish(app);

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // The deadline the views count down to, not `total` from whenever
        // this task first runs.
        tokio::time::sleep_until(deadline.into()).await;
        {
            let mut timer = timer();
            if timer.generation != generation {
                return;
            }
            timer.mode = Mode::Fading;
        }
        publish(&app);
        fade_out_and_pause(&app, generation).await;
    });
}

/// Pause when the current track ends. Replaces whatever was armed.
pub fn set_end_of_track(app: &AppHandle) {
    let engine = pause_after_track_flag(app);
    {
        let mut timer = timer();
        timer.generation += 1;
        timer.mode = Mode::EndOfTrack;
        set_pause_after_track(engine.as_ref(), true);
    }
    publish(app);
}

/// Disarm. A fade under way stops and the volume comes back.
pub fn cancel(app: &AppHandle) {
    let engine = pause_after_track_flag(app);
    {
        let mut timer = timer();
        timer.generation += 1;
        timer.mode = Mode::Off;
        set_pause_after_track(engine.as_ref(), false);
    }
    publish(app);
}

/// The analytics worker consumed `pause_after_current_track`: the track
/// ended and nothing followed it. The end-of-track timer is spent — unless
/// the flag is armed again, by an arming that landed between the worker's
/// consuming it and this call, which stays armed and shown.
pub fn track_end_reached(app: &AppHandle) {
    let engine = pause_after_track_flag(app);
    let changed = {
        let mut timer = timer();
        let rearmed = engine.as_ref().is_some_and(|engine| {
            engine
                .shared()
                .pause_after_current_track
                .load(Ordering::Acquire)
        });
        if matches!(timer.mode, Mode::EndOfTrack) && !rearmed {
            timer.generation += 1;
            timer.mode = Mode::Off;
            true
        } else {
            false
        }
    };
    if changed {
        publish(app);
    }
}

/// The volume at `step` of the fade, from `start` down to silence.
fn fade_volume(start: f32, step: u32) -> f32 {
    let left = FADE_STEPS.saturating_sub(step) as f32 / FADE_STEPS as f32;
    (start * left).clamp(0.0, 1.0)
}

/// Set the engine's volume for the fade without storing it: the stored
/// level is the one the fade restores. Announced, so the sliders follow.
/// Returns the level the engine now holds, as it reads it back.
fn apply_volume(app: &AppHandle, engine: &AudioEngine, volume: f32) -> f32 {
    if engine.send(AudioCmd::SetVolume(volume)).is_ok() {
        engine.shared().set_volume(volume);
        let _ = app.emit(
            "player:volume-changed",
            crate::commands::player::VolumeChangedPayload { volume },
        );
    }
    engine.shared().volume()
}

/// Whether the volume was set by someone else since the fade last set it:
/// the user moved a slider, or the media keys did.
fn volume_taken_over(engine: &AudioEngine, last: f32) -> bool {
    (engine.shared().volume() - last).abs() > 1e-4
}

async fn fade_out_and_pause(app: &AppHandle, generation: u64) {
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        return;
    };
    let engine = engine.inner().clone();
    let start = engine.shared().volume();
    let step_time = FADE / FADE_STEPS;
    // The level the fade last set; `None` once the user set one of their
    // own, which the fade then leaves alone, and does not restore over.
    let mut last = Some(start);
    for step in 1..=FADE_STEPS {
        tokio::time::sleep(step_time).await;
        // Checked and acted on under the timer's lock, so a cancel lands
        // either before the step, which then does nothing, or after it.
        let timer = timer();
        if timer.generation != generation {
            break;
        }
        if let Some(level) = last {
            last = if volume_taken_over(&engine, level) {
                None
            } else {
                Some(apply_volume(app, &engine, fade_volume(start, step)))
            };
        }
        if step == FADE_STEPS {
            // Silent, the last step: the same pause the tray and the media
            // keys send, which an open music video or a WaveSync host
            // takes over.
            crate::player_actions::pause(app);
        }
    }
    // Back to where the user had it, paused or cancelled alike: a cancel
    // mid-fade must not leave the music half as loud. A level the user set
    // during the fade is theirs and stays.
    if last.is_some_and(|level| !volume_taken_over(&engine, level)) {
        apply_volume(app, &engine, start);
    }
    let finished = {
        let mut timer = timer();
        if timer.generation == generation {
            timer.generation += 1;
            timer.mode = Mode::Off;
            true
        } else {
            false
        }
    };
    if finished {
        publish(app);
        tracing::info!("sleep timer: faded out and paused");
    }
}

#[cfg(test)]
mod tests;
