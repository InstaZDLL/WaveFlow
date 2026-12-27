//! The per-period stage every PCM output shares, between the ring and the
//! device: the micro-fades, the volume ramp and the estimate of how much
//! of what was handed to the device has not been heard yet.
//!
//! Pure state carried from one period to the next, owned by the thread
//! that feeds the device (the cpal callback, or an exclusive backend's
//! render loop): no atomics, no allocation, no lock. The caller reads the
//! flags and the gain from `SharedPlayback` into a [`Cue`] and publishes
//! what [`Rendered`] reports.
//!
//! **Why fades.** A pause, a seek, a skip, a track change and a stop used
//! to cut the signal from one sample to the next: whatever value the
//! waveform had, the next one was zero. On a full-scale 1 kHz sine that is
//! a step of 0.84 where the sine itself never moves by more than 0.13 —
//! a click. The cut now plays out over [`FADE`]: the ring keeps being
//! popped under a falling gain, and only then does the output go silent
//! (pause) or empty the ring (drain). Whatever follows silence fades in
//! over the same length.
//!
//! What is not faded: a crossfade, an AutoMix transition or a gapless
//! hand-off never raises either flag, so the ring keeps playing at full
//! gain through them; and DoP, whose loops never come here — a gain on a
//! DoP word is noise.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rtrb::Consumer;
use waveflow_core::playback::fan_out::tap::PeriodWrite;

/// Length of a micro-fade, in and out: long enough that the step becomes
/// a slope the ear does not hear as a click, short enough that a pause
/// still feels instant.
pub const FADE: Duration = Duration::from_millis(5);

/// Ceiling on the output latency an output may report. A Bluetooth link
/// sits around 150-250 ms; a figure beyond this is a backend misreading
/// its clock, and taking it would hold the position back for that long.
pub const MAX_OUTPUT_LATENCY: Duration = Duration::from_millis(500);

/// Weight of a new latency reading against the running estimate, per
/// period. Readings jitter by up to a period from one callback to the
/// next; at 10 ms periods this settles in about a tenth of a second.
const LATENCY_SMOOTHING: f32 = 0.1;

/// How many runs of audio or of silence the device queue keeps apart. A
/// period adds at most a few (audio, then the silence of a pause or an
/// underrun); only audio and silence alternating faster than the latency
/// drains could fill it.
const QUEUED_RUNS: usize = 32;

/// What the device is being asked to do this period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Play the ring.
    Play,
    /// `paused_output`: stop taking from the ring, keeping what it holds
    /// for the resume — after fading out what the fade needs of it.
    Pause,
    /// `drain_silent`: throw the ring away — after fading out what the
    /// fade needs of it.
    Drain,
}

/// One period's instructions, read from the shared state by the caller.
#[derive(Debug, Clone, Copy)]
pub struct Cue {
    pub mode: Mode,
    /// Volume × the normalize attenuation, to be reached by the end of
    /// the period.
    pub gain: f32,
}

/// Where a period is copied for the outputs that follow this one
/// (`audio::extra_outputs`), and at what gain.
///
/// The copy is the period as the ring and the fades made it, without this
/// output's volume: a follower has its own. Silence is copied as silence, so
/// a pause, a drain and an underrun are in it too.
pub struct Copy<'a, 'tap> {
    pub to: &'a mut PeriodWrite<'tap>,
    /// To be reached by the end of the period, like [`Cue::gain`].
    pub gain: f32,
}

/// What one period did, for the caller to publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rendered {
    /// Samples to add to `samples_played`: everything popped and played,
    /// except during a drain. A drain follows a clock restart (a seek, a
    /// load) or ends the track (a stop), so what its fade plays belongs
    /// to a position the clock has already left.
    pub credited: u64,
    /// Samples of audio estimated to be in the device, handed over and
    /// not heard yet.
    pub in_flight: u64,
}

/// The state carried from one period to the next. One per open output.
pub struct PeriodRenderer {
    channels: usize,
    sample_rate: u32,
    /// Where the fade stands, in frames: 0 is silent, `fade_frames` is
    /// open. Counted rather than accumulated, so a fade lasts exactly its
    /// length and ends exactly at silence.
    fade: u32,
    /// [`FADE`] at this output's rate.
    fade_frames: u32,
    /// The gain the last period ended on, which the next one ramps from.
    /// `None` before the first.
    gain: Option<f32>,
    /// The same for the copy, `None` while there is none: a copy that
    /// starts takes its gain at once, as an output that opens does.
    copy_gain: Option<f32>,
    /// The smoothed output latency, in frames. `None` until the backend
    /// has reported one, which a backend that cannot measure never does.
    latency_frames: Option<f32>,
    /// What has been handed to the device and not heard yet, in order.
    queue: DeviceQueue,
    /// The mode of the last period.
    last_mode: Mode,
    /// The fade restart count the last frame with audio saw.
    restart: u32,
}

/// A run of samples handed to the device, all audio or all silence.
#[derive(Debug, Clone, Copy, Default)]
struct Run {
    audio: bool,
    samples: u64,
}

/// What the device holds of ours, oldest first, as runs of audio and of
/// silence in the order they were handed over: silence queued behind
/// audio leaves the device after it, not before. A fixed array used as a
/// ring, so the callback never allocates.
#[derive(Debug, Clone, Default)]
struct DeviceQueue {
    runs: [Run; QUEUED_RUNS],
    head: usize,
    len: usize,
    total: u64,
    audio: u64,
}

impl DeviceQueue {
    /// Hand `samples` more to the device, behind everything it holds.
    fn push(&mut self, audio: bool, samples: u64) {
        if samples == 0 {
            return;
        }
        self.total += samples;
        if audio {
            self.audio += samples;
        }
        if self.len > 0 {
            let last = (self.head + self.len - 1) % QUEUED_RUNS;
            if self.runs[last].audio == audio {
                self.runs[last].samples += samples;
                return;
            }
        }
        if self.len == QUEUED_RUNS {
            // Full: the oldest run is taken as heard. A small error on a
            // pathological alternation, against an allocation here.
            let oldest = self.runs[self.head];
            self.pop_front(oldest.samples);
        }
        self.runs[(self.head + self.len) % QUEUED_RUNS] = Run { audio, samples };
        self.len += 1;
    }

    /// Let the device play out its oldest samples until it holds `keep`.
    fn keep(&mut self, keep: u64) {
        if self.total > keep {
            self.pop_front(self.total - keep);
        }
    }

    fn pop_front(&mut self, mut samples: u64) {
        while samples > 0 && self.len > 0 {
            let run = &mut self.runs[self.head];
            let taken = samples.min(run.samples);
            run.samples -= taken;
            samples -= taken;
            self.total -= taken;
            if run.audio {
                self.audio -= taken;
            }
            if run.samples == 0 {
                self.head = (self.head + 1) % QUEUED_RUNS;
                self.len -= 1;
            }
        }
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

impl PeriodRenderer {
    /// A renderer for an output that has just opened: silent, so the
    /// first audio it is handed fades in.
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        let fade_frames = (u64::from(sample_rate) * FADE.as_millis() as u64 / 1000).max(1);
        Self {
            channels: channels.max(1),
            sample_rate: sample_rate.max(1),
            fade: 0,
            fade_frames: u32::try_from(fade_frames).unwrap_or(u32::MAX),
            gain: None,
            copy_gain: None,
            latency_frames: None,
            queue: DeviceQueue::default(),
            last_mode: Mode::Play,
            restart: 0,
        }
    }

    /// Take the backend's reading of how long a frame handed over now
    /// takes to be heard. Bounded by [`MAX_OUTPUT_LATENCY`], then
    /// smoothed; a period with no reading keeps the estimate it had.
    pub fn note_latency(&mut self, latency: Option<Duration>) {
        let Some(latency) = latency else {
            return;
        };
        let frames =
            (latency.min(MAX_OUTPUT_LATENCY).as_secs_f64() * f64::from(self.sample_rate)) as f32;
        self.latency_frames = Some(match self.latency_frames {
            None => frames,
            Some(prev) => prev + (frames - prev) * LATENCY_SMOOTHING,
        });
    }

    /// Channels of the output this renders for.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// The smoothed output latency.
    pub fn latency(&self) -> Duration {
        let frames = f64::from(self.latency_frames.unwrap_or(0.0));
        Duration::from_nanos((frames * 1e9 / f64::from(self.sample_rate)).round() as u64)
    }

    /// Fill `out` from the ring according to `cue`, writing each value
    /// through `put` (the caller's conversion to the device's format).
    /// `restart` is [`SharedPlayback::fade_restart`](crate::audio::state::SharedPlayback::fade_restart):
    /// a change means the ring now holds another position, which fades in
    /// from silence.
    pub fn render<T>(
        &mut self,
        consumer: &mut Consumer<f32>,
        out: &mut [T],
        cue: Cue,
        restart: &AtomicU32,
        put: impl FnMut(&mut T, f32),
    ) -> Rendered {
        self.render_copied(consumer, out, cue, restart, None, put)
    }

    /// [`Self::render`], with the period copied to `copy` when there is one.
    /// What `out` is handed does not depend on it.
    pub fn render_copied<T>(
        &mut self,
        consumer: &mut Consumer<f32>,
        out: &mut [T],
        cue: Cue,
        restart: &AtomicU32,
        mut copy: Option<Copy<'_, '_>>,
        mut put: impl FnMut(&mut T, f32),
    ) -> Rendered {
        let mut played: u64 = 0;
        // Linear from the last period's gain to this one's, so a volume
        // move is a slope rather than a step at the period boundary, fade
        // or no fade.
        let start = self.gain.unwrap_or(cue.gain);
        let frames = out.len().div_ceil(self.channels).max(1) as f32;
        let ramp = |index: usize| start + (cue.gain - start) * ((index + 1) as f32 / frames);
        // The copy's gain moves the same way, from where its last period
        // left it, but only while the ring plays: a gain raised during a
        // pause or a drain would be heard on the fade out it comes with, so
        // it waits for what plays next.
        let copy_asked = copy.as_ref().map_or(0.0, |copy| copy.gain);
        let copy_start = self.copy_gain.unwrap_or(copy_asked);
        let copy_end = if cue.mode == Mode::Play {
            copy_asked
        } else {
            copy_start
        };
        let copy_ramp =
            |index: usize| copy_start + (copy_end - copy_start) * ((index + 1) as f32 / frames);
        let mut copied = |sample: f32| {
            if let Some(copy) = copy.as_mut() {
                copy.to.push(sample);
            }
        };
        // What follows a drain is another position, whatever the fade had
        // got to: the ring can empty between the drain's last pop and its
        // check, and the decoder refill it at once, so the fade is ended
        // here rather than left to that check.
        if cue.mode == Mode::Play && self.last_mode == Mode::Drain {
            self.fade = 0;
        }
        match cue.mode {
            Mode::Play => {
                for (index, frame) in out.chunks_mut(self.channels).enumerate() {
                    // An empty ring plays nothing this frame, even if the
                    // decoder fills it meanwhile: the next frame sees it
                    // again, and reads the restart count first. Ran dry,
                    // so what comes next fades in.
                    if !self.follow_restart(consumer, restart) {
                        self.fade = 0;
                        frame.iter_mut().for_each(|slot| {
                            put(slot, 0.0);
                            copied(0.0);
                        });
                        self.queue.push(false, frame.len() as u64);
                        continue;
                    }
                    let gain = ramp(index);
                    if self.fade < self.fade_frames {
                        self.fade += 1;
                    }
                    let gain = gain * self.fade_gain();
                    let copy_gain = copy_ramp(index) * self.fade_gain();
                    let mut popped: u64 = 0;
                    let mut dry = false;
                    for slot in frame.iter_mut() {
                        match consumer.pop() {
                            Ok(sample) => {
                                popped += 1;
                                put(slot, sample * gain);
                                copied(sample * copy_gain);
                            }
                            Err(_) => {
                                dry = true;
                                put(slot, 0.0);
                                copied(0.0);
                            }
                        }
                    }
                    played += popped;
                    self.queue.push(true, popped);
                    self.queue.push(false, frame.len() as u64 - popped);
                    // An underrun has already cut the signal; whatever
                    // comes next starts from silence and fades in, rather
                    // than stepping back in.
                    if dry {
                        self.fade = 0;
                    }
                }
            }
            Mode::Pause | Mode::Drain => {
                for (index, frame) in out.chunks_mut(self.channels).enumerate() {
                    if !self.follow_restart(consumer, restart) {
                        self.fade = 0;
                    }
                    if self.fade == 0 {
                        frame.iter_mut().for_each(|slot| {
                            put(slot, 0.0);
                            copied(0.0);
                        });
                        self.queue.push(false, frame.len() as u64);
                        continue;
                    }
                    self.fade -= 1;
                    let gain = ramp(index) * self.fade_gain();
                    let copy_gain = copy_ramp(index) * self.fade_gain();
                    let mut popped: u64 = 0;
                    for slot in frame.iter_mut() {
                        match consumer.pop() {
                            Ok(sample) => {
                                popped += 1;
                                put(slot, sample * gain);
                                copied(sample * copy_gain);
                            }
                            // Nothing left to fade: the ring ran out first.
                            Err(_) => {
                                self.fade = 0;
                                put(slot, 0.0);
                                copied(0.0);
                            }
                        }
                    }
                    played += popped;
                    self.queue.push(true, popped);
                    self.queue.push(false, frame.len() as u64 - popped);
                }
                // Once the fade has played, a drain empties the ring in
                // bulk, which is what the decoder waits on; a pause leaves
                // it for the resume. A fade longer than the period carries
                // on into the next one first. A drain whose ring ran dry
                // mid-fade, last pop included, has nothing left to fade and
                // ends there: the decoder takes the empty ring as the fade
                // played and refills it, and what it brings must fade in
                // from silence, not from where the fade had got to.
                if cue.mode == Mode::Drain && (self.fade == 0 || consumer.is_empty()) {
                    while consumer.pop().is_ok() {}
                    self.fade = 0;
                }
            }
        }
        self.gain = Some(cue.gain);
        self.copy_gain = copy.is_some().then_some(copy_end);
        self.last_mode = cue.mode;
        Rendered {
            credited: if cue.mode == Mode::Drain { 0 } else { played },
            in_flight: self.settle_queue(out.len() as u64),
        }
    }

    /// End the fade if the decoder has moved since the last frame with
    /// audio. A move made on an empty ring runs no drain, and the fade is
    /// still open if the last period took the last sample without running
    /// dry. Read once the ring is seen to hold a sample and before it is
    /// played: the decoder bumps the count before pushing anything of the
    /// new position, and the ring's write index is published with release
    /// and read with acquire, so a sample of the new position is never
    /// seen without its bump, however the two threads interleave.
    ///
    /// Returns whether the ring holds a sample. A frame that finds it empty
    /// pops nothing at all: a sample the decoder pushed after this check
    /// may already be the new position's, and only waits for the next
    /// frame, which reads the count again.
    fn follow_restart(&mut self, consumer: &Consumer<f32>, restart: &AtomicU32) -> bool {
        if consumer.peek().is_err() {
            return false;
        }
        let count = restart.load(Ordering::Acquire);
        if count != self.restart {
            self.restart = count;
            self.fade = 0;
        }
        true
    }

    /// The fade's share of the gain, from 0 to 1.
    fn fade_gain(&self) -> f32 {
        self.fade as f32 / self.fade_frames as f32
    }

    /// Once a period of `period` samples has joined the device queue, let
    /// the device play out what is past the latency plus that period, and
    /// return how much audio it still holds. The latency is read before
    /// the period is handed over and runs to its first frame, so the whole
    /// period is still to be heard behind it. The queue keeps audio and
    /// silence in order, so the audio left before a pause still counts as
    /// heard while it plays out after a quick resume, and the silence
    /// behind it holds the position still only once it reaches the far
    /// end. Full of audio while playing, it runs down to nothing over a
    /// pause and builds back up after one — which is what holds the
    /// position still while the first audio after a pause, a seek or a
    /// load crosses the device. An output that reports no latency holds
    /// nothing back.
    ///
    /// Read between two periods the device has played on from there, so
    /// the position trails what is heard by up to a period, half of one
    /// on average.
    fn settle_queue(&mut self, period: u64) -> u64 {
        let Some(latency) = self.latency_frames else {
            self.queue.clear();
            return 0;
        };
        self.queue
            .keep(latency.round() as u64 * self.channels as u64 + period);
        self.queue.audio
    }
}

#[cfg(test)]
mod tests;
