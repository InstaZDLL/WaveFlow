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
/// The longest duration, as the menus offer it; a longer ask is held to it.
const MAX_MINUTES: f64 = 720.0;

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
    /// Bumped by every arming, cancel and end, so a task that slept through
    /// one stands down instead of acting on a timer that is no longer the
    /// one it waited for. The move to `Fading` keeps it: the fade is that
    /// same timer's.
    generation: u64,
    /// The task sleeping until a duration's deadline, aborted when the
    /// timer changes so a replaced one does not linger for hours. Taken out
    /// when the deadline comes: a fade under way is never aborted, since it
    /// has a volume to put back.
    sleeper: Option<tauri::async_runtime::JoinHandle<()>>,
    /// Fades under way, and the level the first of them started from: a
    /// fade starting while an older one has not yet put its level back
    /// starts from that level, not from the older fade's lowered one.
    fades: u32,
    /// That level, and the count of the user's volume writes when it was
    /// taken: a level the user set since is newer, and a fade starting then
    /// starts from it instead.
    fading_from: Option<(f32, u64)>,
}

static TIMER: Mutex<Timer> = Mutex::new(Timer {
    mode: Mode::Off,
    generation: 0,
    sleeper: None,
    fades: 0,
    fading_from: None,
});

fn timer() -> std::sync::MutexGuard<'static, Timer> {
    TIMER.lock().unwrap_or_else(|e| e.into_inner())
}

impl Timer {
    /// A new state of the timer: a new generation, and the sleeping task
    /// of the one it replaces stopped.
    fn change(&mut self, mode: Mode) -> u64 {
        self.generation += 1;
        self.mode = mode;
        if let Some(sleeper) = self.sleeper.take() {
            sleeper.abort();
        }
        self.generation
    }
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

/// Run `write` unless a fade holds the engine's volume, under the timer's
/// lock, which every fade step takes too: a page reading the player's state
/// meanwhile must not put the stored level back under it.
pub fn unless_fading(write: impl FnOnce()) {
    let timer = timer();
    if timer.fades == 0 && !matches!(timer.mode, Mode::Fading) {
        write();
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

/// How long `minutes` asks for, held to `0..=MAX_MINUTES` (at least 1 ms;
/// not a number counts as none).
fn duration_of(minutes: f64) -> Duration {
    let minutes = if minutes.is_finite() {
        minutes.clamp(0.0, MAX_MINUTES)
    } else {
        0.0
    };
    Duration::from_millis((minutes * 60_000.0).round().max(1.0) as u64)
}

/// Stop in `minutes`. Replaces whatever was armed.
pub fn set_duration(app: &AppHandle, minutes: f64) {
    let total = duration_of(minutes);
    let engine = pause_after_track_flag(app);
    let deadline = Instant::now() + total;
    {
        let mut state = timer();
        let generation = state.change(Mode::Duration { deadline, total });
        // From end-of-track to a duration: the next natural end must advance.
        set_pause_after_track(engine.as_ref(), false);
        // Spawned and kept in the same hold of the lock as the change: the
        // task's first act after its sleep is to take this lock, so no
        // change can come between and abort a task already fading.
        let app = app.clone();
        state.sleeper = Some(tauri::async_runtime::spawn(async move {
            // The deadline the views count down to, not `total` from
            // whenever this task first runs.
            tokio::time::sleep_until(deadline.into()).await;
            {
                let mut timer = timer();
                if timer.generation != generation {
                    return;
                }
                timer.mode = Mode::Fading;
                // The fade is not aborted: it has a volume to put back.
                timer.sleeper = None;
            }
            publish(&app);
            fade_out_and_pause(&app, generation).await;
        }));
    }
    publish(app);
}

/// Pause when the current track ends. Replaces whatever was armed.
pub fn set_end_of_track(app: &AppHandle) {
    let engine = pause_after_track_flag(app);
    {
        let mut timer = timer();
        timer.change(Mode::EndOfTrack);
        set_pause_after_track(engine.as_ref(), true);
    }
    publish(app);
}

/// Disarm. A fade under way stops and the volume comes back.
pub fn cancel(app: &AppHandle) {
    let engine = pause_after_track_flag(app);
    {
        let mut timer = timer();
        timer.change(Mode::Off);
        set_pause_after_track(engine.as_ref(), false);
    }
    publish(app);
}

/// The analytics worker consumed `pause_after_current_track`: the track
/// ended and nothing followed it. The end-of-track timer is spent — unless
/// the flag is armed again, by an arming that landed between the worker's
/// consuming it and this call, which stays armed and shown.
pub fn track_end_reached(app: &AppHandle) {
    // A guest following a WaveSync host stopped advancing on its own, but
    // the host plays on and the guest would follow it to the next track:
    // the pause goes to the host, as the player bar's pause would.
    crate::wavesync::forward_if_following(app, crate::wavesync::Control::Pause);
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
            timer.change(Mode::Off);
            true
        } else {
            false
        }
    };
    if changed {
        publish(app);
    }
}

/// What is left of the level at `step` of the fade, from 1 down to 0.
fn fade_level(step: u32) -> f32 {
    FADE_STEPS.saturating_sub(step) as f32 / FADE_STEPS as f32
}

/// The volume at `step` of the fade, from `start` down to silence.
fn fade_volume(start: f32, step: u32) -> f32 {
    (start * fade_level(step)).clamp(0.0, 1.0)
}

/// Give the simultaneous outputs their level back once the fade is over.
///
/// After a pause, only once the pause is heard: they play what the main
/// output played a moment ago, so a level put back at once would let the
/// last of the music through at full level before the pause reaches them.
/// The output raises `paused_output` when it takes the pause, and its fade
/// of 5 ms is over a period later. A pause that never comes (a music video
/// or a WaveSync host took it over) is not waited for past a second.
async fn restore_extra_outputs(engine: Arc<AudioEngine>, paused: bool) {
    if paused {
        let waited = Instant::now();
        while !engine.shared().paused_output.load(Ordering::Acquire)
            && waited.elapsed() < Duration::from_secs(1)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Under the timer's lock, like every step: a fade that began meanwhile
    // has set its own level, which stays.
    let timer = timer();
    if timer.fades == 0 {
        engine.shared().extra_outputs.set_fade(1.0);
    }
}

/// Set the engine's volume for the fade without storing it: the stored
/// level is the one the fade restores. Announced, so the sliders follow.
/// Called with the user's volume writes locked (`player_actions`).
fn apply_volume(app: &AppHandle, engine: &AudioEngine, volume: f32) {
    if engine.send(AudioCmd::SetVolume(volume)).is_ok() {
        engine.shared().set_volume(volume);
        announce_volume(app, volume);
    }
}

fn announce_volume(app: &AppHandle, volume: f32) {
    let _ = app.emit(
        "player:volume-changed",
        crate::commands::player::VolumeChangedPayload { volume },
    );
}

async fn fade_out_and_pause(app: &AppHandle, generation: u64) {
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        return;
    };
    let engine = engine.inner().clone();
    // The level to come back to, and how many levels the user had set by
    // then: one more, and the volume is theirs again.
    let (start, user_writes) = {
        let mut timer = timer();
        let writes = crate::player_actions::volume_writes();
        timer.fades += 1;
        let start = match timer.fading_from {
            Some((level, at)) if at == *writes => level,
            _ => {
                let level = engine.shared().volume();
                timer.fading_from = Some((level, *writes));
                level
            }
        };
        (start, *writes)
    };
    let step_time = FADE / FADE_STEPS;
    let mut paused = false;
    for step in 1..=FADE_STEPS {
        tokio::time::sleep(step_time).await;
        // Checked and acted on under the timer's lock, so a cancel lands
        // either before the step, which then does nothing, or after it; and
        // under the volume writes' lock, so a level the user sets lands
        // either before the step, which then leaves it, or after it.
        let timer = timer();
        if timer.generation != generation {
            break;
        }
        {
            let writes = crate::player_actions::volume_writes();
            if *writes == user_writes {
                apply_volume(app, &engine, fade_volume(start, step));
                // The simultaneous outputs have volumes of their own, which
                // the main one does not move: the fade lowers them itself.
                engine.shared().extra_outputs.set_fade(fade_level(step));
            } else {
                engine.shared().extra_outputs.set_fade(1.0);
            }
        }
        if step == FADE_STEPS {
            // Silent, the last step: the same pause the tray and the media
            // keys send, which an open music video or a WaveSync host
            // takes over.
            crate::player_actions::pause(app);
            paused = true;
        }
    }
    // Back to where the user had it, paused or cancelled alike: a cancel
    // mid-fade must not leave the music half as loud. A level the user set
    // during the fade is theirs and stays.
    let mut state = timer();
    let writes = crate::player_actions::volume_writes();
    state.fades -= 1;
    if state.fades == 0 {
        state.fading_from = None;
    }
    if *writes == user_writes {
        if paused {
            // Through the decoder only, after the pause in its queue: the
            // output applies the shared volume to what is left in the ring,
            // and setting it now would play those last milliseconds at the
            // full level before the pause silences them.
            if engine.send(AudioCmd::SetVolume(start)).is_ok() {
                announce_volume(app, start);
            }
        } else {
            apply_volume(app, &engine, start);
        }
    }
    drop(writes);
    drop(state);
    // On its own: it waits for the pause to be heard, and nothing here
    // waits for it.
    tauri::async_runtime::spawn(restore_extra_outputs(engine.clone(), paused));
    let finished = {
        let mut timer = timer();
        if timer.generation == generation {
            timer.change(Mode::Off);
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
