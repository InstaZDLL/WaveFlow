//! Simultaneous audio outputs: the main output's audio played on other
//! devices too.
//!
//! The audio itself is `waveflow_core::playback::fan_out`'s: the main
//! output's callback copies each period into a history, and each added
//! output's callback reads it a little behind, at its own rate and on its
//! own clock. This module is what the core leaves out: the devices, and
//! which of them are open.
//!
//! - **The switch is the session's.** A launch and a profile switch leave it
//!   off, whatever was selected: music never goes to another device, a voice
//!   chat's input for one, unless it was asked for since.
//! - **Nothing here can hold the main output or the decoder.** The copy is a
//!   write that never waits; the devices are opened and closed by a thread of
//!   their own, which everything else only wakes.
//! - **An added output that goes away is closed and tried again**, on its
//!   own device only: it never falls back to another one.
//! - **While the main output owns its device** (exclusive mode, DoP) nothing
//!   is copied and every added output is closed: a DoP word is not audio, and
//!   an exclusive stream is promised that nothing reads it but the device.
//!
//! [`ExtraOutputs`] holds what is asked for; the worker thread makes the
//! devices match it ([`ExtraOutputs::reconcile`]), again each time it is
//! woken, so a change that lands while it works is simply seen next.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use waveflow_core::playback::channels::ChannelLayout;
use waveflow_core::playback::fan_out::config::plan;
use waveflow_core::playback::fan_out::{
    self, Blocked, Choices, FollowerSource, Handoff, OutputChoice, Tap, TapWriter, Wanted,
    MAX_DELAY_MS, MAX_OUTPUTS,
};

mod stream;

use stream::ExtraStream;

/// The event every window follows, carrying a [`Snapshot`].
pub const EVENT: &str = "player:extra-outputs";

/// Whether this build can open a second device at all.
///
/// Linux waits: under a sound server the hardware PCMs are the server's, and
/// the one PCM that reaches it always plays on the default device.
pub const SUPPORTED: bool = cfg!(any(target_os = "windows", target_os = "macos"));

/// How often a device that could not be opened is tried again.
const RETRY: Duration = Duration::from_secs(5);

/// How often the worker logs how each open output follows the main one.
const LOG_EVERY: Duration = Duration::from_secs(60);

/// How long an open that may take a device for itself waits for the added
/// outputs to close.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// What an added output is doing, as the interface shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputState {
    /// Not selected, or the switch is off, or something blocks them all.
    Off,
    /// Selected, and about to be opened.
    Starting,
    Playing,
    /// Its device is not there, or would not open. Tried again every
    /// [`RETRY`].
    Missing,
    /// It is the device the main output plays on.
    SameAsMain,
}

/// One device the user selected or adjusted.
#[derive(Debug, Clone, Serialize)]
pub struct OutputView {
    pub id: String,
    pub name: String,
    pub selected: bool,
    pub volume: u8,
    pub delay_ms: u32,
    pub state: OutputState,
}

/// Everything the interface shows of the feature.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub supported: bool,
    pub enabled: bool,
    pub blocked: Option<Blocked>,
    pub max_outputs: usize,
    pub max_delay_ms: u32,
    pub outputs: Vec<OutputView>,
}

/// A main output's stream, as the added outputs see it.
#[derive(Clone)]
struct MainLink {
    id: u64,
    /// Where its callback is handed the history to write.
    copy: Arc<Handoff<TapWriter>>,
    sample_rate: u32,
    layout: ChannelLayout,
    /// The device it opened, when its backend could name it.
    device: Option<String>,
}

/// A main output's stream that has not reported itself open yet.
pub struct PendingMain {
    id: u64,
    copy: Arc<Handoff<TapWriter>>,
}

/// What a main output's callback holds: the history it copies to, when the
/// added outputs want one.
pub struct MainCopy(fan_out::Receiver<TapWriter>);

impl MainCopy {
    /// The history to copy this period to. Audio-thread code: one atomic
    /// load while nothing changes.
    pub fn writer(&mut self) -> Option<&mut TapWriter> {
        self.0.adopt();
        self.0.get()
    }
}

struct Inner {
    profile_id: Option<i64>,
    enabled: bool,
    choices: Choices,
    blocked: Option<Blocked>,
    /// An open that may take a device for itself is under way.
    exclusive_pending: bool,
    main: Option<MainLink>,
    /// What the worker last made of each selected device.
    states: Vec<(String, OutputState)>,
    /// Wakes the worker, once there is one.
    wake: Option<Sender<()>>,
}

/// See the [module](self).
pub struct ExtraOutputs {
    inner: Mutex<Inner>,
    /// What the sleep timer's fade leaves of the copy, as `f32` bits.
    fade_bits: AtomicU32,
    /// Streams the worker holds open, for [`Self::before_exclusive_open`].
    open: AtomicUsize,
    link_ids: AtomicU64,
    /// [`SUPPORTED`], but for a test, which runs the rules on every system.
    supported: bool,
    /// Whether devices are really opened: not where they are not supported,
    /// and not in a test, which must not reach a sound card.
    opens_devices: bool,
    /// Where the events go. Set once, by the engine, before anything opens;
    /// without it (a test) nothing is announced.
    app: OnceLock<AppHandle>,
    /// Orders the events: of two changes at once, the snapshot sent last is
    /// the one taken last.
    emit: Mutex<()>,
}

/// The history the worker gave a main output to write.
struct Copied {
    main_id: u64,
    tap: Arc<Tap>,
    to: Arc<Handoff<TapWriter>>,
}

impl ExtraOutputs {
    pub fn new() -> Arc<Self> {
        Self::with(SUPPORTED, SUPPORTED && cfg!(not(test)))
    }

    fn with(supported: bool, opens_devices: bool) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                profile_id: None,
                enabled: false,
                choices: Choices::default(),
                blocked: None,
                exclusive_pending: false,
                main: None,
                states: Vec::new(),
                wake: None,
            }),
            fade_bits: AtomicU32::new(1.0_f32.to_bits()),
            open: AtomicUsize::new(0),
            link_ids: AtomicU64::new(0),
            supported,
            opens_devices,
            app: OnceLock::new(),
            emit: Mutex::new(()),
        })
    }

    /// The app whose windows are told of every change.
    pub fn attach(&self, app: AppHandle) {
        let _ = self.app.set(app);
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Plain values, each written whole: a panic leaves nothing torn.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The gain of the copy before the normalization: nothing while the
    /// main volume is at zero, which is how the player is muted, and
    /// otherwise what the sleep timer's fade leaves. The volume itself is
    /// not in it: each added output has its own.
    pub fn copy_level(&self, main_volume: f32) -> f32 {
        if main_volume == 0.0 {
            0.0
        } else {
            f32::from_bits(self.fade_bits.load(Ordering::Relaxed))
        }
    }

    /// The sleep timer's fade, from 1 down to 0, on every added output.
    pub fn set_fade(&self, level: f32) {
        self.fade_bits
            .store(level.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        let live = inner.enabled && inner.blocked.is_none() && !inner.exclusive_pending;
        let outputs = inner
            .choices
            .all()
            .iter()
            .map(|choice| OutputView {
                id: choice.id.clone(),
                name: choice.name.clone(),
                selected: choice.selected,
                volume: choice.volume,
                delay_ms: choice.delay_ms,
                state: match inner.states.iter().find(|(id, _)| *id == choice.id) {
                    _ if !choice.selected || !live => OutputState::Off,
                    Some((_, state)) => *state,
                    None => OutputState::Starting,
                },
            })
            .collect();
        Snapshot {
            supported: self.supported,
            enabled: inner.enabled,
            blocked: inner.blocked,
            max_outputs: MAX_OUTPUTS,
            max_delay_ms: MAX_DELAY_MS,
            outputs,
        }
    }

    /// Tell every window where things stand.
    pub fn announce(&self) {
        let Some(app) = self.app.get() else {
            return;
        };
        let _turn = self.emit.lock().unwrap_or_else(|e| e.into_inner());
        let _ = app.emit(EVENT, self.snapshot());
    }

    /// The devices of the profile that is active now. Another profile than
    /// the last one closes every added output and leaves the switch off; the
    /// same one changes nothing, so a window that reads the player's state
    /// again does not turn it off.
    pub fn load_profile(self: &Arc<Self>, profile_id: i64, choices: Choices) {
        {
            let mut inner = self.lock();
            if inner.profile_id == Some(profile_id) {
                return;
            }
            inner.profile_id = Some(profile_id);
            inner.enabled = false;
            inner.choices = choices;
        }
        self.wake();
        self.announce();
    }

    /// The devices as they were just saved, and the switch if it moves with
    /// them.
    pub fn apply(self: &Arc<Self>, choices: Option<Choices>, enabled: Option<bool>) {
        {
            let mut inner = self.lock();
            if let Some(choices) = choices {
                inner.choices = choices;
            }
            if let Some(enabled) = enabled {
                inner.enabled = enabled && self.supported;
            }
            // Nothing selected is nothing to keep on.
            if inner.choices.selected().next().is_none() {
                inner.enabled = false;
            }
        }
        self.wake();
        self.announce();
    }

    /// A main output is about to open its stream: its place among the
    /// links, and what its callback takes with it.
    pub fn new_main(&self) -> (PendingMain, MainCopy) {
        let (copy, receiver) = Handoff::new();
        let id = self.link_ids.fetch_add(1, Ordering::Relaxed) + 1;
        (PendingMain { id, copy }, MainCopy(receiver))
    }

    /// That stream is open and playing. Returns what [`Self::main_closed`]
    /// is told when it ends.
    pub fn main_opened(
        self: &Arc<Self>,
        pending: PendingMain,
        sample_rate: u32,
        layout: ChannelLayout,
        device: Option<String>,
    ) -> u64 {
        let id = pending.id;
        self.lock().main = Some(MainLink {
            id,
            copy: pending.copy,
            sample_rate,
            layout,
            device,
        });
        self.wake();
        id
    }

    /// That stream is gone. Nothing changes if another one has opened since:
    /// a rebuild opens the next before it closes the last.
    pub fn main_closed(self: &Arc<Self>, id: u64) {
        {
            let mut inner = self.lock();
            if inner.main.as_ref().map(|main| main.id) != Some(id) {
                return;
            }
            inner.main = None;
        }
        self.wake();
    }

    /// The main output is about to be opened in a way that may take its
    /// device for itself: the added outputs close first, and this waits for
    /// them, up to [`CLOSE_WAIT`].
    pub fn before_exclusive_open(self: &Arc<Self>) {
        self.lock().exclusive_pending = true;
        self.wake();
        let deadline = Instant::now() + CLOSE_WAIT;
        while self.open.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// How an open of the main output ended: `None` when it failed, else
    /// whether it owns its device and whether it carries DoP.
    pub fn main_mode(self: &Arc<Self>, opened: Option<(bool, bool)>) {
        let changed = {
            let mut inner = self.lock();
            let was = (inner.blocked, inner.exclusive_pending);
            inner.exclusive_pending = false;
            if let Some((exclusive, dop)) = opened {
                inner.blocked = if dop {
                    Some(Blocked::Dop)
                } else if exclusive {
                    Some(Blocked::Exclusive)
                } else {
                    None
                };
            }
            was != (inner.blocked, false)
        };
        if changed {
            self.wake();
            self.announce();
        }
    }

    /// Wake the worker, starting it the first time there is something for
    /// it to do: until the switch has been on once, there is not.
    fn wake(self: &Arc<Self>) {
        let mut inner = self.lock();
        if let Some(wake) = &inner.wake {
            // Full means it is already due to look.
            let _ = wake.try_send(());
            return;
        }
        if !inner.enabled || !self.opens_devices {
            return;
        }
        let (wake, woken) = bounded(1);
        let (hub, again) = (self.clone(), wake.clone());
        let spawned = std::thread::Builder::new()
            .name("waveflow-extra-outputs".into())
            .spawn(move || hub.work(&woken, &again));
        match spawned {
            Ok(_) => inner.wake = Some(wake),
            Err(err) => tracing::warn!(%err, "simultaneous outputs: no worker thread"),
        }
    }

    /// The worker: make the devices match what is asked, then sleep until
    /// woken, or until it is time to try a missing device again.
    fn work(&self, woken: &Receiver<()>, wake: &Sender<()>) {
        let mut open: Vec<ExtraStream> = Vec::new();
        let mut copied: Option<Copied> = None;
        let mut logged = Instant::now();
        loop {
            let retry = self.reconcile(&mut open, &mut copied, wake);
            if !open.is_empty() && logged.elapsed() >= LOG_EVERY {
                open.iter().for_each(ExtraStream::log);
                logged = Instant::now();
            }
            // Asleep until woken while nothing is open; else up now and
            // then, to try a missing device again or to log.
            let next = if retry {
                woken.recv_timeout(RETRY)
            } else if open.is_empty() {
                woken.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                woken.recv_timeout(LOG_EVERY)
            };
            if next == Err(RecvTimeoutError::Disconnected) {
                break;
            }
        }
        open.drain(..).for_each(ExtraStream::stop);
        self.open.store(0, Ordering::Release);
    }

    /// One pass of the worker. Returns whether a device is missing, which
    /// is tried again later.
    fn reconcile(
        &self,
        open: &mut Vec<ExtraStream>,
        copied: &mut Option<Copied>,
        wake: &Sender<()>,
    ) -> bool {
        let (wanted, main) = {
            let inner = self.lock();
            let blocked = inner
                .blocked
                .or(inner.exclusive_pending.then_some(Blocked::Exclusive));
            let main_device = inner.main.as_ref().and_then(|main| main.device.as_deref());
            let wanted: Vec<(OutputChoice, Wanted)> =
                plan(inner.enabled, blocked, main_device, &inner.choices)
                    .into_iter()
                    .map(|(choice, wanted)| (choice.clone(), wanted))
                    .collect();
            (wanted, inner.main.clone())
        };

        // Close first: what is no longer wanted, and what stopped by itself.
        for stream in std::mem::take(open) {
            let keep = wanted
                .iter()
                .any(|(choice, wanted)| choice.id == stream.id && *wanted == Wanted::Open);
            if keep && !stream.failed() {
                open.push(stream);
                continue;
            }
            if keep {
                tracing::warn!(device = %stream.id, "simultaneous outputs: device lost");
            } else {
                tracing::info!(device = %stream.id, "simultaneous outputs: device closed");
            }
            stream.stop();
        }
        self.open.store(open.len(), Ordering::Release);

        let mut states = Vec::with_capacity(wanted.len());
        for (choice, wanted) in &wanted {
            let state = match wanted {
                Wanted::SameAsMain => OutputState::SameAsMain,
                Wanted::Open => {
                    if let Some(stream) = open.iter().find(|stream| stream.id == choice.id) {
                        stream.set(choice.gain(), choice.delay_ms);
                        OutputState::Playing
                    } else {
                        match ExtraStream::open(&choice.id, choice.gain(), choice.delay_ms, wake) {
                            Ok(stream) => {
                                tracing::info!(
                                    device = %stream.id,
                                    sample_rate = stream.sample_rate,
                                    channels = stream.layout.channels(),
                                    "simultaneous outputs: device opened"
                                );
                                open.push(stream);
                                OutputState::Playing
                            }
                            Err(err) => {
                                // Every few seconds while it is away: not a
                                // line each time.
                                tracing::debug!(device = %choice.id, %err, "simultaneous outputs: device not opened");
                                OutputState::Missing
                            }
                        }
                    }
                }
            };
            states.push((choice.id.clone(), state));
        }
        self.open.store(open.len(), Ordering::Release);

        // The history: one per main output, and only while someone reads it.
        let wanted_from = main.as_ref().filter(|_| !open.is_empty());
        if copied.as_ref().map(|copied| copied.main_id) != wanted_from.map(|main| main.id) {
            if let Some(old) = copied.take() {
                old.to.offer(None);
            }
            *copied = wanted_from.map(|main| {
                let tap = Tap::new(main.sample_rate, main.layout.clone());
                main.copy.offer(Some(TapWriter::new(tap.clone())));
                Copied {
                    main_id: main.id,
                    tap,
                    to: main.copy.clone(),
                }
            });
        }
        for stream in open.iter_mut() {
            let from = copied.as_ref().map(|copied| copied.main_id);
            if stream.source_of == from {
                stream.source.collect();
                continue;
            }
            stream.source.offer(copied.as_ref().map(|copied| {
                FollowerSource::new(copied.tap.clone(), stream.sample_rate, &stream.layout)
            }));
            stream.source_of = from;
        }
        if let Some(copied) = copied.as_ref() {
            copied.to.collect();
        }

        let missing = states
            .iter()
            .any(|(_, state)| *state == OutputState::Missing);
        let changed = {
            let mut inner = self.lock();
            let changed = inner.states != states;
            inner.states = states;
            changed
        };
        if changed {
            self.announce();
        }
        missing
    }
}

#[cfg(test)]
mod tests;
