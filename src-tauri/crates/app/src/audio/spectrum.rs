//! Real-time spectrum analyzer for the visualizer.
//!
//! Lives on the decoder thread, fed with post-EQ samples right before
//! they hit the SPSC ring. Mixes interleaved channels to mono,
//! windows N samples (Hann), runs a real FFT, then buckets the
//! magnitudes into log-spaced bands suitable for a Spotify / Apple-
//! Music-style bar visualizer.
//!
//! **Timed to the output, not to the decoder.** The decoder runs up to a
//! ring's length — about a second — ahead of what is heard, so a frame
//! emitted as soon as it is computed showed every beat a second early.
//! Each frame carries `delay_ms`, how long until its window reaches the
//! output, and the visualizer holds it until then.
//!
//! One frame per ~33 ms of audio (~30 Hz at normal speed), so the Tauri event loop and the renderer don't
//! drown — the visualizer doesn't need full-rate spectra to look
//! smooth (the React side does its own decay/peak hold). The FFT
//! itself runs on the decoder thread, which can afford ~100 µs per
//! frame; the cpal callback is never touched.
//!
//! Allocation policy: every `feed` call works against pre-allocated
//! scratch buffers — no allocations on the hot path. The realfft
//! plan, the FFT scratch, the windowed buffer and the band output
//! all live for the lifetime of `SpectrumAnalyzer`.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};
use tauri::{AppHandle, Emitter};

use super::state::SharedPlayback;

/// Number of frames analysed per FFT pass. 4096 @ 44.1 kHz is a
/// 10.8 Hz bin — at 2048 (21.5 Hz) the twelve bass bands between 30 and
/// 144 Hz were fed by six distinct bins, so they moved in identical
/// pairs (#715). The window is ~93 ms long, but it slides by [`HOP`], so
/// a new frame is still ready every ~23 ms.
const FFT_SIZE: usize = 4096;

/// How far the window slides between two frames. Fixed rather than
/// `FFT_SIZE / 2`: doubling the window must not halve the update rate.
const HOP: usize = 1024;

/// How fast the level reference follows the music, up and down. It rises
/// within a fraction of a second so a loud passage does not pin every bar
/// to the top, and sinks over the length of a passage, not of a beat: at
/// three seconds it was back at the floor a few seconds into a verse or a
/// bridge, which was then scaled up to the height of the chorus before it.
const LEVEL_ATTACK: Duration = Duration::from_millis(250);
const LEVEL_RELEASE: Duration = Duration::from_secs(15);

/// How long each band's power is averaged over, about one frame. One
/// window's estimate of a steady sound wanders on its own from one window
/// to the next (a single bin of noise swings by half its value), and drawn
/// as is it made the whole shape tremble on every frame. A kick holds its
/// energy for about 100 ms, so it comes through the average at nearly its
/// full height. At 60 ms, then 40, the shape was steady but read as slow
/// against the music; 30 ms still settles a band that flickers to half
/// its swing.
const BAND_SMOOTHING: Duration = Duration::from_millis(30);

/// The level reference never drops below this magnitude. Without a floor
/// a fade-out or a silent gap would be scaled up until its noise filled
/// the display; with it, a quietly mastered track gets about 6x the gain
/// the old fixed reference gave it, and no more.
const MIN_LEVEL: f32 = 40.0;

/// Room above the reference: the bars reach the top on the peaks of the
/// music, not on its average.
const HEADROOM: f32 = 1.15;

/// Number of output bands (log-spaced bars sent to the UI).
pub const BAND_COUNT: usize = 48;

/// Lowest frequency the band ladder starts at, in Hz. Below ~30 Hz
/// most rooms / drivers have nothing to say, and the FFT bin density
/// is too coarse to be meaningful anyway.
const MIN_HZ: f32 = 30.0;
/// Upper edge in Hz. Cap at 16 kHz — very few sources have meaningful
/// content above and the bands end up too sparse otherwise.
const MAX_HZ: f32 = 16_000.0;

/// Audio between two emitted spectrum frames (~30 Hz). The UI's
/// `requestAnimationFrame` is the actual visual cadence; the backend
/// just feeds it fast enough to keep the bars feeling alive.
const EMIT_INTERVAL: Duration = Duration::from_millis(33);

const EVENT_NAME: &str = "player:spectrum";

pub struct SpectrumAnalyzer {
    plan: Arc<dyn RealToComplex<f32>>,
    /// Mono-mixed samples accumulating until we have FFT_SIZE.
    /// Reused across calls — never reallocated in the hot path.
    pending: Vec<f32>,
    /// FFT input buffer (windowed copy of `pending`).
    input: Vec<f32>,
    /// FFT output (FFT_SIZE/2+1 complex bins).
    spectrum: Vec<Complex<f32>>,
    /// Pre-computed Hann window coefficients.
    window: Vec<f32>,
    /// Scratch the FFT plan needs to run in-place.
    scratch: Vec<Complex<f32>>,
    /// Output band magnitudes (length = BAND_COUNT).
    bands: Vec<f32>,
    /// Band magnitudes of the current frame before scaling: raw out of the
    /// FFT, then averaged over time by [`smooth_bands`].
    raw: Vec<f32>,
    /// Each band's power averaged over the last frames ([`BAND_SMOOTHING`]).
    power: Vec<f32>,
    /// Running level reference the bands are scaled against (#715).
    level: f32,
    /// Audio slid through the window since the last emitted frame, in
    /// frames. Counted in audio rather than wall time: the decoder fills
    /// the ring in a burst after every load and seek, and a wall-clock
    /// throttle let two or three frames through for that whole first
    /// second, which the output-timed display then showed as a stutter.
    since_emit: usize,
}

impl SpectrumAnalyzer {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let plan = planner.plan_fft_forward(FFT_SIZE);
        let scratch = plan.make_scratch_vec();
        let spectrum = plan.make_output_vec();
        let window = hann_window(FFT_SIZE);
        Self {
            plan,
            pending: Vec::with_capacity(FFT_SIZE * 2),
            input: vec![0.0; FFT_SIZE],
            spectrum,
            window,
            scratch,
            bands: vec![0.0; BAND_COUNT],
            raw: vec![0.0; BAND_COUNT],
            power: vec![0.0; BAND_COUNT],
            level: MIN_LEVEL,
            // The first full window emits at once.
            since_emit: usize::MAX,
        }
    }

    /// Drop the samples waiting for the next window, after a seek. The
    /// ring has just been emptied, so the next frame must be built from
    /// the new position alone; mixing in up to a window of the old one
    /// would also put its middle before anything still to be played. For
    /// the same reason the band average starts afresh with that frame,
    /// the first since the seek. The level reference is kept: it is the
    /// same track, and resetting it would flash the bars to full height.
    pub fn discard_pending(&mut self) {
        self.pending.clear();
        self.since_emit = usize::MAX;
    }

    /// Reset the rolling buffer, the band average and the level reference,
    /// so a new track's first frame owes nothing to the previous one.
    pub fn reset(&mut self) {
        self.pending.clear();
        // A new track starts from the floor, not from the last one's
        // loudness: a quiet track after a loud one would otherwise stay
        // dim for seconds.
        self.level = MIN_LEVEL;
        self.since_emit = usize::MAX;
    }

    /// Feed interleaved samples produced by the decoder, about to be
    /// pushed behind the `queued_samples` the ring already holds. No-ops
    /// fast when the visualizer is disabled or when the throttle window
    /// hasn't elapsed yet.
    pub fn feed(
        &mut self,
        samples: &[f32],
        channels: usize,
        sample_rate: f32,
        queued_samples: u64,
        shared: &SharedPlayback,
        app: &AppHandle,
    ) {
        if !shared.visualizer_enabled.load(Ordering::Relaxed) {
            // Drop any partial buffer the moment the toggle flips off
            // so a re-enable doesn't show stale data from an old track.
            if !self.pending.is_empty() {
                self.pending.clear();
            }
            // Same reason for the level: re-enabled mid-track, the old
            // reference would dim the bars for seconds while it decays.
            self.level = MIN_LEVEL;
            // And the band average starts afresh with the first frame.
            self.since_emit = usize::MAX;
            return;
        }
        if channels == 0 || sample_rate <= 0.0 {
            return;
        }

        // Mono mix. We average the channels per frame so multi-channel
        // sources don't bias toward whichever channel happens to be
        // first in the interleaved stream. Only the ones in use: a stereo
        // track on a 7.1 output would otherwise read 12 dB low, under the
        // level floor in its quieter passages.
        let in_use = channels_in_use(samples, channels) as f32;
        let mut i = 0;
        while i + channels <= samples.len() {
            let mut sum = 0.0f32;
            for ch in 0..channels {
                sum += samples[i + ch];
            }
            self.pending.push(sum / in_use);
            i += channels;
        }

        // Fire as many FFT frames as we have data for, but stop
        // emitting once the throttle says so — we still want to
        // consume the buffer to keep its length bounded.
        let interval = ((sample_rate * EMIT_INTERVAL.as_secs_f32()) as usize).max(1);
        while self.pending.len() >= FFT_SIZE {
            if self.since_emit >= interval {
                // The first frame after a reset has no previous one: it
                // stands for one interval, and the count restarts from it.
                let first = self.since_emit == usize::MAX;
                let audio = if first { interval } else { self.since_emit };
                let elapsed = Duration::from_secs_f32((audio as f32 / sample_rate).min(1.0));
                self.run_one_frame(sample_rate, elapsed, first);
                let payload = SpectrumPayload {
                    bands: self.bands.clone(),
                    delay_ms: delay_ms(
                        queued_samples,
                        samples.len(),
                        self.pending.len(),
                        channels,
                        sample_rate,
                    )
                    .saturating_add(shared.output_latency_ms()),
                };
                let _ = app.emit(EVENT_NAME, payload);
                // The remainder carries over, so frames average one per
                // interval even though the window moves by whole hops.
                self.since_emit = if first {
                    0
                } else {
                    (self.since_emit - interval).min(interval)
                };
            }
            // Slide the window by HOP, so consecutive passes overlap by
            // three quarters. Keeps the visualizer feeling continuous
            // rather than strobing.
            let slid = HOP.min(self.pending.len());
            self.pending.drain(..slid);
            self.since_emit = self.since_emit.saturating_add(slid);
        }
    }

    /// Analyse the window in `pending[..FFT_SIZE]` into `bands`. `first`
    /// is the first frame since a reset, a seek or a re-enable: it has no
    /// previous frame to be averaged with.
    fn run_one_frame(&mut self, sample_rate: f32, elapsed: Duration, first: bool) {
        // Apply the Hann window into the FFT input buffer.
        for (i, dst) in self.input.iter_mut().enumerate() {
            *dst = self.pending[i] * self.window[i];
        }
        // Infallible barring a length mismatch we control, so the
        // result is logged-and-dropped rather than propagated — the
        // decoder thread shouldn't die because the visualizer
        // hiccuped on a degenerate buffer.
        if let Err(err) =
            self.plan
                .process_with_scratch(&mut self.input, &mut self.spectrum, &mut self.scratch)
        {
            tracing::warn!(?err, "spectrum FFT failed");
            return;
        }

        band_magnitudes(&self.spectrum, sample_rate, &mut self.raw);
        smooth_bands(&mut self.power, &mut self.raw, elapsed, first);
        let frame_peak = self.raw.iter().copied().fold(0.0f32, f32::max);
        self.level = follow_level(self.level, frame_peak, elapsed);
        scale_bands(&self.raw, self.level, &mut self.bands);
    }
}

#[derive(Clone, serde::Serialize)]
struct SpectrumPayload {
    bands: Vec<f32>,
    /// How long until the middle of this frame's window is heard.
    delay_ms: u32,
}

/// How long until the middle of the window in `pending[..FFT_SIZE]` is
/// handed to the device, in milliseconds.
///
/// The newest mono sample in `pending` is the last frame of the buffer
/// being fed, which is pushed after everything the ring already holds:
/// it plays `queued + this buffer` frames from now. The window's middle
/// sits `pending_len - FFT_SIZE / 2` frames before it. The device's own
/// latency comes on top ([`SharedPlayback::output_latency_ms`]), added by
/// the caller: tens of milliseconds on a wired output, but 150-250 ms on
/// a Bluetooth one, which put every beat visibly ahead of the sound.
fn delay_ms(
    queued_samples: u64,
    fed_samples: usize,
    pending_len: usize,
    channels: usize,
    sample_rate: f32,
) -> u32 {
    let channels = channels.max(1) as u64;
    let ahead = queued_samples / channels + (fed_samples as u64) / channels;
    let behind = (pending_len as u64).saturating_sub(FFT_SIZE as u64 / 2);
    let frames = ahead.saturating_sub(behind);
    (frames as f64 * 1000.0 / f64::from(sample_rate.max(1.0))).round() as u32
}

/// How many channels of this buffer carry anything, at least one.
fn channels_in_use(samples: &[f32], channels: usize) -> usize {
    (0..channels)
        .filter(|ch| {
            samples[(*ch).min(samples.len())..]
                .iter()
                .step_by(channels)
                .any(|s| *s != 0.0)
        })
        .count()
        .max(1)
}

fn hann_window(n: usize) -> Vec<f32> {
    use std::f32::consts::PI;
    let denom = (n - 1) as f32;
    (0..n)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / denom).cos()))
        .collect()
}

/// Move the level reference toward this frame's loudest band: quickly
/// when it is louder, slowly when it is quieter, never below
/// [`MIN_LEVEL`]. One-pole smoothing, with the coefficient derived from
/// the real time since the previous frame so the feel does not depend on
/// the sample rate or on how the decoder happens to chunk its output.
fn follow_level(level: f32, frame_peak: f32, elapsed: Duration) -> f32 {
    let tau = if frame_peak > level {
        LEVEL_ATTACK
    } else {
        LEVEL_RELEASE
    };
    let alpha = 1.0 - (-elapsed.as_secs_f32() / tau.as_secs_f32()).exp();
    (level + (frame_peak - level) * alpha).max(MIN_LEVEL)
}

/// Average each band's power over the last frames, then hand the band back
/// as a magnitude. One-pole, in power rather than in magnitude so a burst
/// counts for its energy, with the coefficient from the audio since the
/// previous frame, as in [`follow_level`]. The `first` frame since a reset
/// takes the band as it is: there is nothing before it to average with.
///
/// A band that is not finite (a NaN sample let through: the clamp at the
/// end of the chain keeps a NaN) reads 0 and leaves the average at 0, and
/// an average that is not finite is replaced rather than averaged with:
/// a NaN in it would otherwise stay there for good, through every seek.
fn smooth_bands(power: &mut [f32], bands: &mut [f32], elapsed: Duration, first: bool) {
    let alpha = 1.0 - (-elapsed.as_secs_f32() / BAND_SMOOTHING.as_secs_f32()).exp();
    for (p, band) in power.iter_mut().zip(bands.iter_mut()) {
        let next = *band * *band;
        if !next.is_finite() {
            *p = 0.0;
            *band = 0.0;
            continue;
        }
        if first || !p.is_finite() {
            *p = next;
        } else {
            *p += (next - *p) * alpha;
        }
        *band = p.sqrt();
    }
}

/// Magnitude of each log-spaced band: the peak bin inside it, or, for a
/// band narrower than a bin, the spectrum read at the band's centre
/// frequency by linear interpolation between the two nearest bins.
///
/// The peak rather than the mean: averaging across 20+ bins crushes the
/// very transients that make a visualizer feel alive. The interpolation
/// is what keeps two adjacent narrow bands from reporting the same bin —
/// they read the slope between bins at two different points instead.
fn band_magnitudes(spectrum: &[Complex<f32>], sample_rate: f32, bands: &mut [f32]) {
    let bin_count = spectrum.len();
    if bin_count == 0 {
        bands.fill(0.0);
        return;
    }
    let bin_hz = sample_rate / (FFT_SIZE as f32);
    let log_min = MIN_HZ.ln();
    let log_max = MAX_HZ.ln();
    let band_count = bands.len();

    for (b, band) in bands.iter_mut().enumerate() {
        let lo_hz = (log_min + (log_max - log_min) * b as f32 / band_count as f32).exp();
        let hi_hz = (log_min + (log_max - log_min) * (b + 1) as f32 / band_count as f32).exp();
        let lo = lo_hz / bin_hz;
        let hi = hi_hz / bin_hz;

        if hi - lo < 1.0 {
            // Narrower than a bin: read the spectrum at the geometric
            // centre of the band.
            let centre = (lo * hi).sqrt();
            let i = (centre.floor() as usize).min(bin_count - 1);
            let j = (i + 1).min(bin_count - 1);
            let t = centre - i as f32;
            *band = spectrum[i].norm() * (1.0 - t) + spectrum[j].norm() * t;
            continue;
        }

        // Every bin whose centre falls inside the band. At least one
        // does, since the band is a bin wide or more.
        let lo_bin = lo.ceil() as usize;
        let hi_bin = (hi.floor() as usize + 1).max(lo_bin + 1).min(bin_count);
        let mut peak_sq = 0.0f32;
        for bin_val in spectrum.iter().take(hi_bin).skip(lo_bin) {
            peak_sq = peak_sq.max(bin_val.norm_sqr());
        }
        *band = peak_sq.sqrt();
    }
}

/// Squash raw band magnitudes into 0..1 against the level reference.
///
/// The reference used to be a fixed `250.0`, "a loud bin on typical
/// music", so a quietly mastered track — or one that spreads its energy
/// rather than concentrating it — never came near the top. Scaling
/// against the track's own recent level (with [`HEADROOM`] above it)
/// makes the peaks of the music reach the top whatever the master.
///
/// Above [`KNEE`] the scale bends instead of stopping: a transient
/// louder than the reference — the reference takes a fraction of a
/// second to catch up with it — used to be clipped to 1, so every band
/// of the hit landed on the same flat plateau at the top of the display.
/// Compressed, they approach the top without reaching it, and the loudest
/// of them still stands above its neighbours.
///
/// A small floor then treats the bottom as silence, so quantisation and
/// decoder rounding show as zero rather than a constant haze, and a
/// `sqrt` curve expands the low end, where the ear is most sensitive to
/// loudness changes.
fn scale_bands(raw: &[f32], level: f32, bands: &mut [f32]) {
    const FLOOR: f32 = 0.02;
    let reference = level.max(MIN_LEVEL) * HEADROOM;
    for (band, &mag) in bands.iter_mut().zip(raw) {
        let normalised = soft_limit((mag / reference).max(0.0));
        let cut = (normalised - FLOOR).max(0.0) / (1.0 - FLOOR);
        *band = cut.sqrt();
    }
}

/// Where the scale starts to bend. Below it a band is linear in its
/// magnitude, as before.
const KNEE: f32 = 0.8;

/// Identity up to [`KNEE`], then a hyperbolic approach to 1: continuous
/// and with the same slope at the knee, so nothing jumps where the
/// compression begins, and never reaching 1 however loud the band is.
///
/// Hyperbolic rather than exponential: an exponential is within `f32`
/// rounding of 1 by a few times the reference, which is exactly the
/// transient this is for, and two bands would land on the same value
/// again.
fn soft_limit(x: f32) -> f32 {
    if x <= KNEE {
        return x;
    }
    let room = 1.0 - KNEE;
    let over = (x - KNEE) / room;
    KNEE + room * over / (1.0 + over)
}

#[cfg(test)]
mod tests;
