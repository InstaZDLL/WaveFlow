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
//!   chat's input for one, unless the switch was turned on since. Ticking a
//!   device does not turn it on.
//! - **Nothing here can hold the main output or the decoder.** The copy is a
//!   write that never waits; the devices are opened and closed by a thread of
//!   their own, which everything else only wakes.
//! - **Turning them off does not wait for that thread**, which can be in
//!   the middle of opening a slow device: the caller itself silences the
//!   copy and the open outputs ([`ExtraOutputs::settle`]), and the devices
//!   close when the thread gets to them.
//! - **An added output that goes away is closed and tried again**, on its
//!   own device only: it never falls back to another one.
//! - **While the main output owns its device** (exclusive mode, DoP) nothing
//!   is copied and every added output is closed: a DoP word is not audio, and
//!   an exclusive stream is promised that nothing reads it but the device.
//!
//! [`ExtraOutputs`] holds what is asked for; the worker thread makes the
//! devices match it ([`ExtraOutputs::reconcile`]), again each time it is
//! woken, so a change that lands while it works is simply seen next. A pass
//! opens one device at most, and last: the outputs that are open have their
//! history and their volume before the worker waits on a driver, and the
//! next device is opened by a pass that has read the selection again.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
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

use stream::{Controls, ExtraStream};

/// The event every window follows, carrying a [`Snapshot`].
pub const EVENT: &str = "player:extra-outputs";

/// Whether this build can open a second device at all.
///
/// Linux waits: under a sound server the hardware PCMs are the server's, and
/// the one PCM that reaches it always plays on the default device.
pub const SUPPORTED: bool = cfg!(any(target_os = "windows", target_os = "macos"));

/// How long a device that would not open, or whose stream failed, is left
/// alone before it is tried again. Per device, and whatever wakes the
/// worker meanwhile: a device that fails as soon as it plays must not be
/// opened in a loop.
const RETRY: Duration = Duration::from_secs(5);

/// How a pass opens the device `id` with a delay in milliseconds: the
/// worker's is [`ExtraStream::open`], a test's opens no sound card.
type Opener<'a> = &'a mut dyn FnMut(&str, u32) -> Result<ExtraStream, String>;

/// What one pass of the worker found.
struct Pass {
    /// A device is missing, and is tried again later.
    missing: bool,
    /// It opened a device, or tried to: the next pass is due at once, for
    /// that output's history and volume and for the next device.
    again: bool,
}

/// How often the worker looks at its open outputs for one that failed. A
/// stream's error callback only raises a flag: on some backends it runs on
/// the audio thread, where nothing is sent or woken.
const POLL: Duration = Duration::from_secs(1);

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
    /// The volume and delay of each output the worker holds open, so a
    /// change is heard without waiting for it.
    controls: Vec<(String, Arc<Controls>)>,
    /// Wakes the worker, once there is one.
    wake: Option<Sender<()>>,
}

/// See the [module](self).
pub struct ExtraOutputs {
    inner: Mutex<Inner>,
    /// What the sleep timer's fade leaves of the copy, as `f32` bits.
    fade_bits: AtomicU32,
    /// The switch is on and nothing blocks the outputs. Off, the copy is
    /// silence from the next period, whatever the worker is doing.
    live: AtomicBool,
    /// Streams the worker holds open or is opening, for
    /// [`Self::before_exclusive_open`].
    open: AtomicUsize,
    /// The main output's own latency while it is copied, in microseconds,
    /// for the log: with an added output's distance and latency, it is the
    /// third term of what is heard between the two.
    main_latency_us: AtomicU32,
    link_ids: AtomicU64,
    /// How many times the outputs were turned off without waiting for a
    /// turn ([`Self::turn_off`], [`Self::profile_left`]): an order to turn
    /// them on that was given before the last of them does not turn them on
    /// after it ([`Self::apply_for`]). An off that takes its turn like the
    /// other changes (a reset, the last device unticked) is not counted: it
    /// is already in order with them, and counting it would undo a turn-on
    /// asked for after it. Moved under the lock of `inner`.
    offs: AtomicU64,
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
    /// How many times the windows were told of a change.
    #[cfg(test)]
    announced: AtomicUsize,
}

/// The history the worker gave a main output to write.
struct Copied {
    main_id: u64,
    tap: Arc<Tap>,
    to: Arc<Handoff<TapWriter>>,
}

impl ExtraOutputs {
    pub fn new() -> Arc<Self> {
        Self::with(SUPPORTED || cfg!(test), SUPPORTED && cfg!(not(test)))
    }

    /// The rules with nothing opened, for a test: supported, and no worker.
    #[cfg(test)]
    pub(crate) fn for_test() -> Arc<Self> {
        Self::with(true, false)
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
                controls: Vec::new(),
                wake: None,
            }),
            fade_bits: AtomicU32::new(1.0_f32.to_bits()),
            live: AtomicBool::new(false),
            open: AtomicUsize::new(0),
            main_latency_us: AtomicU32::new(0),
            link_ids: AtomicU64::new(0),
            offs: AtomicU64::new(0),
            supported,
            opens_devices,
            app: OnceLock::new(),
            emit: Mutex::new(()),
            #[cfg(test)]
            announced: AtomicUsize::new(0),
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

    /// Whether the outputs are to play: the switch is on and nothing blocks
    /// them.
    fn is_live(inner: &Inner) -> bool {
        inner.enabled && inner.blocked.is_none() && !inner.exclusive_pending
    }

    /// Make what is heard match `inner` at once, called by whoever changed
    /// it and before the lock is let go: the copy is silenced or not, and
    /// each open output gets its volume and delay, or silence if it is no
    /// longer to play. The worker closes and opens devices afterwards, in
    /// its own time.
    fn settle(&self, inner: &Inner) {
        let live = Self::is_live(inner);
        self.live.store(live, Ordering::Release);
        for (id, controls) in &inner.controls {
            match inner
                .choices
                .get(id)
                .filter(|choice| live && choice.selected)
            {
                Some(choice) => controls.set(choice.gain(), choice.delay_ms),
                None => controls.silence(),
            }
        }
    }

    /// The gain of the copy before the normalization: nothing while the
    /// outputs are off or blocked, nor while the main volume is at zero,
    /// which is how the player is muted; otherwise what the sleep timer's
    /// fade leaves. The volume itself is not in it: each added output has
    /// its own.
    ///
    /// Audio-thread code: two atomic loads.
    pub fn copy_level(&self, main_volume: f32) -> f32 {
        if main_volume == 0.0 || !self.live.load(Ordering::Acquire) {
            0.0
        } else {
            f32::from_bits(self.fade_bits.load(Ordering::Relaxed))
        }
    }

    /// The latency of the main output that is being copied. Audio-thread
    /// code: one store.
    pub fn note_main_latency(&self, latency_us: u32) {
        self.main_latency_us.store(latency_us, Ordering::Relaxed);
    }

    /// The sleep timer's fade, from 1 down to 0, on every added output.
    pub fn set_fade(&self, level: f32) {
        self.fade_bits
            .store(level.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        let live = Self::is_live(&inner);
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
        #[cfg(test)]
        self.announced.fetch_add(1, Ordering::Relaxed);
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
            self.settle(&inner);
        }
        self.wake();
        self.announce();
    }

    /// The devices of profile `profile_id` could not be read. If they are
    /// the ones held already, nothing changes. Otherwise the outputs go off
    /// with no device, and no profile is taken as loaded, so that the next
    /// restore reads them again: held as loaded, a row that could not be
    /// read once would leave the list empty for the whole session.
    pub fn load_failed(self: &Arc<Self>, profile_id: i64) {
        {
            let mut inner = self.lock();
            if inner.profile_id == Some(profile_id) {
                return;
            }
            inner.profile_id = None;
            inner.enabled = false;
            inner.choices = Choices::default();
            self.settle(&inner);
        }
        self.wake();
        self.announce();
    }

    /// The active profile is being left: its outputs go silent now and
    /// close, before the next profile is there to play anything. Whichever
    /// profile comes next, the one just left included, is loaded with the
    /// switch off.
    ///
    /// A switch calls it twice: as it begins, and again in the swap itself,
    /// under the profile's write lock. Between the two the profile being
    /// left is still the active one, and an order to turn its outputs on is
    /// still taken; after the second, none is.
    pub fn profile_left(self: &Arc<Self>) {
        {
            let mut inner = self.lock();
            inner.profile_id = None;
            inner.enabled = false;
            self.offs.fetch_add(1, Ordering::AcqRel);
            self.settle(&inner);
        }
        self.wake();
        self.announce();
    }

    /// The count an order to turn the outputs on reads as it is given, and
    /// hands to [`Self::apply_for`].
    pub fn offs(&self) -> u64 {
        self.offs.load(Ordering::Acquire)
    }

    /// Turn the outputs off, now: silence from the next period, whatever
    /// else is on its way. An order to turn them on that was given before
    /// this one, and is still reading its devices, no longer turns them on.
    pub fn turn_off(self: &Arc<Self>) {
        {
            let mut inner = self.lock();
            inner.enabled = false;
            self.offs.fetch_add(1, Ordering::AcqRel);
            self.settle(&inner);
        }
        self.wake();
        self.announce();
    }

    /// The devices of profile `profile_id` as they were just read from its
    /// row or saved into it, and the switch if it moves with them. They are
    /// the ones held from here on: a restore of that profile has nothing to
    /// load, and does not turn the switch off.
    ///
    /// `offs_seen` is [`Self::offs`] as the order was given: turning the
    /// outputs on does nothing if they were turned off since, however long
    /// the order waited for its devices.
    pub fn apply_for(
        self: &Arc<Self>,
        profile_id: i64,
        choices: Choices,
        enabled: Option<bool>,
        offs_seen: u64,
    ) {
        {
            let mut inner = self.lock();
            inner.profile_id = Some(profile_id);
            inner.choices = choices;
            let overtaken = self.offs.load(Ordering::Acquire) != offs_seen;
            self.switch(&mut inner, enabled.filter(|on| !on || !overtaken));
        }
        self.wake();
        self.announce();
    }

    /// Move the switch if asked, keep it off without a device, and have it
    /// heard.
    fn switch(&self, inner: &mut Inner, enabled: Option<bool>) {
        if let Some(enabled) = enabled {
            inner.enabled = enabled && self.supported;
        }
        // Nothing selected is nothing to keep on.
        if inner.choices.selected().next().is_none() {
            inner.enabled = false;
        }
        self.settle(inner);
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
        {
            let mut inner = self.lock();
            inner.exclusive_pending = true;
            self.settle(&inner);
        }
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
            self.settle(&inner);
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
        let hub = self.clone();
        let spawned = std::thread::Builder::new()
            .name("waveflow-extra-outputs".into())
            .spawn(move || hub.work(&woken));
        match spawned {
            Ok(_) => inner.wake = Some(wake),
            Err(err) => tracing::warn!(%err, "simultaneous outputs: no worker thread"),
        }
    }

    /// The worker: make the devices match what is asked, then sleep until
    /// woken. While an output is open or a device is missing it also gets
    /// up every [`POLL`], to see a stream that failed and to try a device
    /// again once its [`RETRY`] is over.
    fn work(&self, woken: &Receiver<()>) {
        let mut open: Vec<ExtraStream> = Vec::new();
        let mut copied: Option<Copied> = None;
        let mut not_before: Vec<(String, Instant)> = Vec::new();
        let mut logged = Instant::now();
        let mut opener = |id: &str, delay_ms: u32| ExtraStream::open(id, delay_ms);
        loop {
            let pass = self.reconcile(&mut open, &mut copied, &mut not_before, &mut opener);
            if pass.again {
                // At most once per device that is asked for and not open:
                // each such pass leaves one of them open, or not to be tried
                // again for a while.
                continue;
            }
            let missing = pass.missing;
            if !open.is_empty() && logged.elapsed() >= LOG_EVERY {
                tracing::info!(
                    latency_us = self.main_latency_us.load(Ordering::Relaxed),
                    "simultaneous outputs: the main output"
                );
                open.iter().for_each(ExtraStream::log);
                logged = Instant::now();
            }
            let next = if open.is_empty() && !missing {
                woken.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                woken.recv_timeout(POLL)
            };
            if next == Err(RecvTimeoutError::Disconnected) {
                break;
            }
        }
        open.drain(..).for_each(ExtraStream::stop);
        self.open.store(0, Ordering::Release);
    }

    /// One pass of the worker: close what is no longer asked for, give the
    /// open outputs their history and their volume, then open one device at
    /// most. `not_before` is when each device that failed may be tried
    /// again.
    ///
    /// Opening comes last and one device at a time, because an open blocks
    /// for as long as its driver takes: the outputs that are open are served
    /// first, and the next device is opened by a pass that has read again
    /// what is asked for, so one that was unticked meanwhile is not opened.
    /// What still waits behind an open is a main output replaced during it,
    /// whose history the open outputs get when it returns.
    fn reconcile(
        &self,
        open: &mut Vec<ExtraStream>,
        copied: &mut Option<Copied>,
        not_before: &mut Vec<(String, Instant)>,
        opener: Opener<'_>,
    ) -> Pass {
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
        let to_open = |id: &str| {
            wanted
                .iter()
                .any(|(choice, wanted)| choice.id == id && *wanted == Wanted::Open)
        };
        // A device that is no longer asked for starts afresh the next time.
        not_before.retain(|(id, _)| to_open(id));

        // Close first: what is no longer wanted, and what stopped by itself.
        for stream in std::mem::take(open) {
            let keep = to_open(&stream.id);
            if keep && !stream.failed() {
                open.push(stream);
                continue;
            }
            if keep {
                tracing::warn!(device = %stream.id, "simultaneous outputs: device lost");
                // Counted from here, where the failure is seen, and the
                // only wait on record for it.
                not_before.retain(|(id, _)| *id != stream.id);
                not_before.push((stream.id.clone(), Instant::now() + RETRY));
            } else {
                tracing::info!(device = %stream.id, "simultaneous outputs: device closed");
            }
            stream.stop();
        }
        self.open.store(open.len(), Ordering::Release);

        // What each device is doing, and which ones are to be opened.
        let now = Instant::now();
        let mut to_try = Vec::new();
        let mut states = Vec::with_capacity(wanted.len());
        for (choice, wanted) in &wanted {
            let state = match wanted {
                Wanted::SameAsMain => OutputState::SameAsMain,
                Wanted::Open if open.iter().any(|stream| stream.id == choice.id) => {
                    OutputState::Playing
                }
                Wanted::Open => {
                    let failed = not_before
                        .iter()
                        .find(|(id, _)| *id == choice.id)
                        .map(|(_, until)| *until);
                    if !failed.is_some_and(|until| now < until) {
                        to_try.push(choice);
                    }
                    // Missing for as long as it has failed and not opened
                    // since, the pass that tries it again included: shown
                    // as starting each time, a device that is away would
                    // go from one word to the other every few seconds.
                    if failed.is_some() {
                        OutputState::Missing
                    } else {
                        OutputState::Starting
                    }
                }
            };
            states.push((choice.id.clone(), state));
        }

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
            inner.controls = open
                .iter()
                .map(|stream| (stream.id.clone(), stream.controls()))
                .collect();
            // What this pass read may be older than what is asked by now:
            // the outputs it opened or adjusted get the current word.
            self.settle(&inner);
            changed
        };
        if changed {
            self.announce();
        }
        // The one that has waited longest: a device that never failed, else
        // the one whose last failure is the oldest. In the order they are
        // listed, two devices that take longer to fail than their wait
        // lasts would be tried in turn for ever, and a third never.
        let next = to_try.into_iter().min_by_key(|choice| {
            not_before
                .iter()
                .find(|(id, _)| *id == choice.id)
                .map(|(_, until)| *until)
        });
        let again = next.is_some_and(|choice| self.open_one(choice, open, not_before, opener));
        Pass { missing, again }
    }

    /// Open the device of `choice`, unless the outputs are no longer to
    /// play. Returns whether it tried: the pass that follows shows how it
    /// went, and gives an output that opened its history and its volume.
    fn open_one(
        &self,
        choice: &OutputChoice,
        open: &mut Vec<ExtraStream>,
        not_before: &mut Vec<(String, Instant)>,
        opener: Opener<'_>,
    ) -> bool {
        // Asked again now, since the last open may have taken seconds: the
        // switch went off, or an exclusive open is waiting for these to
        // close. Counted before it opens, for the same wait.
        if !Self::is_live(&self.lock()) {
            return false;
        }
        self.open.fetch_add(1, Ordering::AcqRel);
        // Silent until the next pass gives it the volume asked for by then.
        match opener(&choice.id, choice.delay_ms) {
            Ok(stream) => {
                tracing::info!(
                    device = %stream.id,
                    sample_rate = stream.sample_rate,
                    channels = stream.layout.channels(),
                    "simultaneous outputs: device opened"
                );
                // What it waited for after an earlier failure is over with:
                // left on record, it would order its next one.
                not_before.retain(|(id, _)| *id != choice.id);
                open.push(stream);
            }
            Err(err) => {
                self.open.fetch_sub(1, Ordering::AcqRel);
                not_before.retain(|(id, _)| *id != choice.id);
                // Counted from the failure, not from the start of an open
                // that may have taken longer than the wait itself.
                not_before.push((choice.id.clone(), Instant::now() + RETRY));
                // Every few seconds while it is away: not a line each time.
                tracing::debug!(device = %choice.id, %err, "simultaneous outputs: device not opened");
            }
        }
        true
    }
}

#[cfg(test)]
mod tests;
