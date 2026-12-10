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

use std::time::Duration;

use rtrb::Consumer;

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
    /// The smoothed output latency, in frames. `None` until the backend
    /// has reported one, which a backend that cannot measure never does.
    latency_frames: Option<f32>,
    /// See [`Rendered::in_flight`].
    in_flight: u64,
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
            latency_frames: None,
            in_flight: 0,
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

    /// The smoothed output latency.
    pub fn latency(&self) -> Duration {
        let frames = f64::from(self.latency_frames.unwrap_or(0.0));
        Duration::from_nanos((frames * 1e9 / f64::from(self.sample_rate)).round() as u64)
    }

    /// Fill `out` from the ring according to `cue`, writing each value
    /// through `put` (the caller's conversion to the device's format).
    pub fn render<T>(
        &mut self,
        consumer: &mut Consumer<f32>,
        out: &mut [T],
        cue: Cue,
        mut put: impl FnMut(&mut T, f32),
    ) -> Rendered {
        let mut played: u64 = 0;
        // Linear from the last period's gain to this one's, so a volume
        // move is a slope rather than a step at the period boundary, fade
        // or no fade.
        let start = self.gain.unwrap_or(cue.gain);
        let frames = out.len().div_ceil(self.channels).max(1) as f32;
        let ramp = |index: usize| start + (cue.gain - start) * ((index + 1) as f32 / frames);
        match cue.mode {
            Mode::Play => {
                for (index, frame) in out.chunks_mut(self.channels).enumerate() {
                    let gain = ramp(index);
                    if self.fade < self.fade_frames {
                        self.fade += 1;
                    }
                    let gain = gain * self.fade_gain();
                    let mut dry = false;
                    for slot in frame {
                        match consumer.pop() {
                            Ok(sample) => {
                                played += 1;
                                put(slot, sample * gain);
                            }
                            Err(_) => {
                                dry = true;
                                put(slot, 0.0);
                            }
                        }
                    }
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
                    if self.fade == 0 {
                        frame.iter_mut().for_each(|slot| put(slot, 0.0));
                        continue;
                    }
                    self.fade -= 1;
                    let gain = ramp(index) * self.fade_gain();
                    for slot in frame {
                        match consumer.pop() {
                            Ok(sample) => {
                                played += 1;
                                put(slot, sample * gain);
                            }
                            // Nothing left to fade: the ring ran out first.
                            Err(_) => {
                                self.fade = 0;
                                put(slot, 0.0);
                            }
                        }
                    }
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
        self.track_in_flight(played, out.len() as u64);
        Rendered {
            credited: if cue.mode == Mode::Drain { 0 } else { played },
            in_flight: self.in_flight,
        }
    }

    /// The fade's share of the gain, from 0 to 1.
    fn fade_gain(&self) -> f32 {
        self.fade as f32 / self.fade_frames as f32
    }

    /// Follow what the device holds of ours, out of a period of `period`
    /// samples of which `audio` were audio. Each sample of audio handed
    /// over joins it; each sample of silence pushes one out at the other
    /// end. It never holds more than the latency plus the period: the
    /// latency is read before the period is handed over and runs to its
    /// first frame, so once handed over the whole period is still to be
    /// heard behind it. So it stays there while playing, runs down to
    /// nothing over a pause, and builds back up from nothing after one —
    /// which is what holds the position still while the first audio after
    /// a pause, a seek or a load crosses the device. An output that
    /// reports no latency holds nothing back.
    ///
    /// Read between two periods the device has played on from there, so
    /// the position trails what is heard by up to a period, half of one
    /// on average.
    fn track_in_flight(&mut self, audio: u64, period: u64) {
        let Some(latency) = self.latency_frames else {
            self.in_flight = 0;
            return;
        };
        let cap = latency.round() as u64 * self.channels as u64 + period;
        self.in_flight = (self.in_flight + audio)
            .min(cap)
            .saturating_sub(period - audio);
    }
}

#[cfg(test)]
mod tests;
