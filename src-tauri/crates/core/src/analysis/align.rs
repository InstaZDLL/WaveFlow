//! Where a music video plays the song: the offset, and the speed, that
//! put a track's audio on its clip's.
//!
//! A clip is rarely the album version. It opens on a scene, stops for one,
//! runs an outro; an old transfer can even play a few percent fast (a film
//! at 24 frames shown at 25). The lyrics of the track are stamped on the
//! track's own time, so to follow them on the clip the two timelines have
//! to be put on one another:
//!
//! ```text
//! song_time = (clip_time − offset) × speed
//! ```
//!
//! **What is compared.** Each file is decoded through the app's own
//! registry ([`open_audio`](super::open_audio) for the track, the clip's
//! container reader for the clip), summed to mono, averaged down to about
//! 11 kHz and read as a **band-wise onset strength**: 100 times a second,
//! how much each of eight bands between 60 Hz and 5 kHz rose, in dB, with
//! its slow trend removed. Rises in dB make the comparison blind to the two
//! files' levels and to a different mastering; eight bands rather than one
//! sum keep a bar of a chorus from looking like the bar beside it, which a
//! single envelope of a steady beat cannot tell apart.
//!
//! **How they are matched.** The track's features are stretched by a
//! candidate speed and cross-correlated with the clip's over every lag, by
//! FFT, each lag normalized by the energy of the two stretches that
//! overlap there, so the score reads like a correlation coefficient
//! (about 0 for unrelated audio, near 1 for the same recording). The speeds
//! tried are 1, the two NTSC ratios (1000/1001) and the two PAL ones
//! (25/24), then a finer search around the best: a mismatch of 0.1 %
//! drifts by a quarter of a second over four minutes, more than a lyric
//! line can bear.
//!
//! **How far to trust it** ([`Alignment::confident`]): the best score has
//! to be high enough, stand clear of the best one elsewhere (a song that
//! repeats itself offers near-copies of its peak a bar or a chorus away),
//! and hold across the song — the windows of it that carry sound have to
//! agree with the mapping. A clip that cuts the song in two for a scene
//! agrees on one side only, and gets no mapping rather than a wrong half.
//!
//! Blocking and CPU-bound, like the rest of the analysis: a full decode of
//! both files, then a few hundred FFTs.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::units::TimeBase;

/// Feature frames per second, the same grid for both files whatever their
/// rates: a frame starts every 10 ms from the first sample.
pub const FRAMES_PER_SEC: f64 = 100.0;
/// Rate the features are taken at, as in the onset detector of the tempo
/// analysis: everything up to ~5 kHz kept, a quarter of the work.
const TARGET_RATE_HZ: u32 = 11_025;
/// Samples per analysis frame at the decimated rate (~46 ms at 11 kHz).
const FFT_LEN: usize = 512;
const BANDS: usize = 8;
const MIN_HZ: f64 = 60.0;
const MAX_HZ: f64 = 5_000.0;
/// Floor for the band energies, so a silent band does not swing by tens of
/// dB on rounding noise.
const ENERGY_FLOOR: f32 = 1e-9;
/// Half-width of the moving average taken off the onset strength, in
/// frames: what is left is the attacks, centred on zero.
const TREND_HALF_FRAMES: usize = 50;
/// Audio read from either file at most. A longer clip — a concert film —
/// is matched on its first twenty minutes.
pub const MAX_SECS: f64 = 1200.0;
/// Shortest file worth matching.
const MIN_SECS: f64 = 10.0;
/// The longest a clip's sound is taken to start after its picture. Beyond,
/// the tracks' timestamps are taken not to share an origin.
const MAX_LEAD_SECS: f64 = 60.0;

/// The speeds tried first: as recorded, NTSC's 1000/1001 either way, and
/// a 24-frame film shown at 25 (or the reverse).
const SPEED_CANDIDATES: [f64; 5] = [
    1.0,
    1000.0 / 1001.0,
    1001.0 / 1000.0,
    24.0 / 25.0,
    25.0 / 24.0,
];
/// The finer search around the best candidate: steps, and how many on
/// each side.
const SPEED_REFINE: [(f64, i32); 2] = [(0.0004, 5), (0.0001, 3)];
/// What a speed of the finer search has to gain over the best so far to
/// replace it. At the right speed its neighbours score a hair lower or
/// higher on noise alone, and a 1.0001 taken for 1 drifts by a few tens of
/// milliseconds over a song; a real drift gains far more than this.
const SPEED_REFINE_GAIN: f32 = 0.005;

/// A score below this is no match.
pub const MIN_SCORE: f64 = 0.2;
/// How far the best score has to stand above the best one more than
/// [`MARGIN_EXCLUDE_SECS`] away from it: at least this, and at least
/// [`MIN_RELATIVE_MARGIN`] of the score. A clip that plays the song in two
/// pieces offers two peaks of comparable height, one per piece.
pub const MIN_MARGIN: f64 = 0.06;
pub const MIN_RELATIVE_MARGIN: f64 = 0.3;
const MARGIN_EXCLUDE_SECS: f64 = 1.5;
/// The windows the agreement across the song is judged over, and the
/// share of those carrying sound that have to agree.
const COVERAGE_WINDOW_SECS: f64 = 10.0;
pub const MIN_COVERAGE: f64 = 0.8;
/// A window agrees when its own score reaches this share of the overall
/// one (and at least [`MIN_SCORE`]).
const COVERAGE_RELATIVE: f64 = 0.4;

/// One file read as band-wise onset strength, [`FRAMES_PER_SEC`] frames a
/// second.
#[derive(Debug, Clone)]
pub struct Features {
    /// `BANDS` rows of one value per frame, each scaled to unit power.
    bands: Vec<Vec<f32>>,
    /// Where frame 0 falls in the file's own timeline, in seconds: a clip
    /// whose sound starts after its picture, or an excerpt.
    lead_secs: f64,
    /// `false` when the sound's start could not be placed on the file's
    /// timeline (a lead past [`MAX_LEAD_SECS`], or not a number): a match
    /// is then not trusted, since its offset could be off by that much.
    origin_known: bool,
}

impl Features {
    /// Frames held.
    pub fn len(&self) -> usize {
        self.bands.first().map_or(0, Vec::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Length in seconds.
    pub fn secs(&self) -> f64 {
        self.len() as f64 / FRAMES_PER_SEC
    }

    /// The stretch from `start_secs`, `secs` long (shorter at the end), to
    /// match a part on its own. It keeps its place in the file: an
    /// alignment of the part is still in the file's time.
    pub fn excerpt(&self, start_secs: f64, secs: f64) -> Features {
        let start = ((start_secs * FRAMES_PER_SEC) as usize).min(self.len());
        let end = (((start_secs + secs) * FRAMES_PER_SEC) as usize).clamp(start, self.len());
        Features {
            bands: self
                .bands
                .iter()
                .map(|row| row[start..end].to_vec())
                .collect(),
            lead_secs: self.lead_secs + start as f64 / FRAMES_PER_SEC,
            origin_known: self.origin_known,
        }
    }
}

/// Builds [`Features`] from a mono signal fed in pieces.
pub struct FeatureExtractor {
    rate: f64,
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    frame_in: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    band_bins: Vec<(usize, usize)>,
    /// Samples not yet consumed; `origin` is the index of the first one
    /// in the whole signal.
    buffer: Vec<f32>,
    origin: usize,
    next_frame: usize,
    max_frames: usize,
    previous_db: Option<[f32; BANDS]>,
    flux: Vec<Vec<f32>>,
}

impl FeatureExtractor {
    /// For a signal at `rate` samples a second (already mono).
    pub fn new(rate: f64) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_LEN);
        let spectrum = fft.make_output_vec();
        let scratch = fft.make_scratch_vec();
        let window = (0..FFT_LEN)
            .map(|i| {
                let x = std::f32::consts::PI * 2.0 * i as f32 / FFT_LEN as f32;
                0.5 - 0.5 * x.cos()
            })
            .collect();
        let bin_hz = rate / FFT_LEN as f64;
        let nyquist_bin = FFT_LEN / 2;
        let band_bins = (0..BANDS)
            .map(|b| {
                let edge = |i: usize| MIN_HZ * (MAX_HZ / MIN_HZ).powf(i as f64 / BANDS as f64);
                let lo = ((edge(b) / bin_hz).ceil() as usize).clamp(1, nyquist_bin);
                let hi = ((edge(b + 1) / bin_hz).ceil() as usize).clamp(lo + 1, nyquist_bin + 1);
                (lo, hi)
            })
            .collect();
        Self {
            rate,
            fft,
            window,
            frame_in: vec![0.0; FFT_LEN],
            spectrum,
            scratch,
            band_bins,
            buffer: Vec::new(),
            origin: 0,
            next_frame: 0,
            max_frames: (MAX_SECS * FRAMES_PER_SEC) as usize,
            previous_db: None,
            flux: vec![Vec::new(); BANDS],
        }
    }

    /// Whether [`MAX_SECS`] have been read: what follows is not looked at.
    pub fn is_full(&self) -> bool {
        self.next_frame >= self.max_frames
    }

    fn frame_start(&self, frame: usize) -> usize {
        (frame as f64 * self.rate / FRAMES_PER_SEC).round() as usize
    }

    /// Feed the next samples.
    pub fn push(&mut self, samples: &[f32]) {
        if self.is_full() {
            return;
        }
        self.buffer.extend_from_slice(samples);
        loop {
            if self.is_full() {
                self.buffer.clear();
                return;
            }
            let start = self.frame_start(self.next_frame);
            if start + FFT_LEN > self.origin + self.buffer.len() {
                break;
            }
            let at = start - self.origin;
            self.process(at);
            self.next_frame += 1;
        }
        // Keep only what the next frame still needs. At a rate above
        // `FFT_LEN` × `FRAMES_PER_SEC` the next frame can start past what
        // has arrived: drop what is held, and no more.
        let keep_from = self
            .frame_start(self.next_frame)
            .saturating_sub(self.origin)
            .min(self.buffer.len());
        if keep_from >= 8 * FFT_LEN {
            self.buffer.drain(..keep_from);
            self.origin += keep_from;
        }
    }

    fn process(&mut self, at: usize) {
        for (i, slot) in self.frame_in.iter_mut().enumerate() {
            *slot = self.buffer[at + i] * self.window[i];
        }
        if self
            .fft
            .process_with_scratch(&mut self.frame_in, &mut self.spectrum, &mut self.scratch)
            .is_err()
        {
            return;
        }
        let mut db = [0.0f32; BANDS];
        for (b, &(lo, hi)) in self.band_bins.iter().enumerate() {
            let energy: f32 = self.spectrum[lo..hi].iter().map(|c| c.norm_sqr()).sum();
            db[b] = 10.0 * (energy + ENERGY_FLOOR).log10();
        }
        for (b, row) in self.flux.iter_mut().enumerate() {
            let rise = self
                .previous_db
                .map_or(0.0, |previous| (db[b] - previous[b]).max(0.0));
            row.push(rise);
        }
        self.previous_db = Some(db);
    }

    /// The features: each band's onset strength with its slow trend taken
    /// off, scaled to unit power (a band that never moves stays zero).
    pub fn finish(self) -> Features {
        let bands = self
            .flux
            .into_iter()
            .map(|row| {
                let mut row = detrend(&row, TREND_HALF_FRAMES);
                let power = row
                    .iter()
                    .map(|v| f64::from(*v) * f64::from(*v))
                    .sum::<f64>()
                    / row.len().max(1) as f64;
                if power > 1e-12 {
                    let scale = (1.0 / power.sqrt()) as f32;
                    row.iter_mut().for_each(|v| *v *= scale);
                } else {
                    row.iter_mut().for_each(|v| *v = 0.0);
                }
                row
            })
            .collect();
        Features {
            bands,
            lead_secs: 0.0,
            origin_known: true,
        }
    }
}

/// `row` minus its moving average over `half` frames on each side.
fn detrend(row: &[f32], half: usize) -> Vec<f32> {
    let mut prefix = Vec::with_capacity(row.len() + 1);
    prefix.push(0.0f64);
    for &v in row {
        prefix.push(prefix.last().copied().unwrap_or(0.0) + f64::from(v));
    }
    (0..row.len())
        .map(|i| {
            let lo = i.saturating_sub(half);
            let hi = (i + half + 1).min(row.len());
            let mean = (prefix[hi] - prefix[lo]) / (hi - lo) as f64;
            (f64::from(row[i]) - mean) as f32
        })
        .collect()
}

/// Why [`features_file`] or [`align_until`] produced nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlignError {
    /// `keep_going` said stop.
    Cancelled,
    Failed(String),
}

/// Which registry reads the file: a track's, or a clip's (which adds the
/// video containers, see [`crate::audio_format::clip_probe`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Track,
    Clip,
}

/// Decode `path`'s audio and read its [`Features`], up to [`MAX_SECS`].
/// `keep_going` is asked before the file is opened and after every packet;
/// `false` stops with [`AlignError::Cancelled`]. A packet the decoder
/// refuses is read as silence for its duration, so what follows keeps its
/// place in time; one whose duration cannot be read, or reads as zero,
/// fails the file.
pub fn features_file(
    path: &Path,
    source: Source,
    mut keep_going: impl FnMut() -> bool,
) -> Result<Features, AlignError> {
    // Stopped while waiting for a thread: the file is not even opened.
    if !keep_going() {
        return Err(AlignError::Cancelled);
    }
    let probe = match source {
        Source::Track => crate::audio_format::probe(),
        Source::Clip => crate::audio_format::clip_probe(),
    };
    let super::OpenedAudio {
        mut format,
        track_id,
        mut decoder,
        ..
    } = super::open_audio_with(path, probe).map_err(AlignError::Failed)?;

    // Each track's time base, to read where its first packet sits: a clip's
    // sound can start after its picture, and the webview plays it there.
    let time_bases: HashMap<u32, TimeBase> = format
        .tracks()
        .iter()
        .filter_map(|t| Some((t.id, t.time_base?)))
        .collect();
    let mut first_secs: HashMap<u32, f64> = HashMap::new();

    let mut interleaved: Vec<f32> = Vec::new();
    let mut mono: Vec<f32> = Vec::new();
    let mut extractor: Option<FeatureExtractor> = None;
    let mut channels = 1usize;
    let mut stride = 1usize;
    let mut group_sum = 0.0f32;
    let mut group_len = 0usize;
    // Seconds of the sound refused by the decoder and not yet in the
    // extractor (which a refusal before the first decoded packet precedes).
    let mut skipped_secs = 0.0f64;

    loop {
        if !keep_going() {
            return Err(AlignError::Cancelled);
        }
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymphoniaError::ResetRequired) => break,
            Err(e) => return Err(AlignError::Failed(format!("next_packet: {e}"))),
        };
        if source == Source::Clip && !first_secs.contains_key(&packet.track_id) {
            if let Some(base) = time_bases.get(&packet.track_id) {
                let at = base.calc_time_saturating(packet.pts).as_secs_f64();
                first_secs.insert(packet.track_id, at);
            }
        }
        if packet.track_id != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(e)) => {
                tracing::warn!(error = %e, "clip alignment: decode error, packet read as silence");
                let lost = time_bases
                    .get(&track_id)
                    .and_then(|base| base.calc_duration(packet.dur))
                    .map(|time| time.as_secs_f64())
                    // A zero length is what a demuxer gives a block it was
                    // told no duration for: as unknown as none at all.
                    .filter(|secs| secs.is_finite() && *secs > 0.0);
                let Some(lost) = lost else {
                    return Err(AlignError::Failed(
                        "a refused packet of unknown length".into(),
                    ));
                };
                // Past the read's end anyway: no more than that is kept.
                skipped_secs = (skipped_secs + lost).min(MAX_SECS);
                continue;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(e) => return Err(AlignError::Failed(format!("decode: {e}"))),
        };
        if extractor.is_none() {
            let spec = decoded.spec();
            channels = spec.channels().count().max(1);
            let rate = spec.rate().max(1);
            stride = (rate / TARGET_RATE_HZ).max(1) as usize;
            extractor = Some(FeatureExtractor::new(f64::from(rate) / stride as f64));
        }
        decoded.copy_to_vec_interleaved(&mut interleaved);
        mono.clear();
        for frame in interleaved.chunks_exact(channels) {
            group_sum += frame.iter().sum::<f32>() / channels as f32;
            group_len += 1;
            if group_len >= stride {
                mono.push(group_sum / group_len as f32);
                group_sum = 0.0;
                group_len = 0;
            }
        }
        if let Some(extractor) = extractor.as_mut() {
            if skipped_secs > 0.0 {
                extractor.push(&vec![0.0; silence_len(skipped_secs, extractor.rate)]);
                skipped_secs = 0.0;
            }
            extractor.push(&mono);
            if extractor.is_full() {
                break;
            }
        }
    }
    let mut features = extractor
        .map(FeatureExtractor::finish)
        .filter(|f| !f.is_empty())
        .ok_or_else(|| AlignError::Failed("no samples decoded".into()))?;
    match sound_lead(&first_secs, track_id) {
        Some(lead) => features.lead_secs = lead,
        None => features.origin_known = false,
    }
    Ok(features)
}

/// Samples of silence standing for `secs` of sound at `rate`.
fn silence_len(secs: f64, rate: f64) -> usize {
    (secs * rate).round().max(0.0) as usize
}

/// How long after the earliest track of the file its sound starts, from
/// each track's first packet. Zero when the sound starts first (a codec's
/// priming), or when no packet carried a time. `None` when the answer is
/// too large to be a lead-in rather than timestamps that do not share an
/// origin, or is not a number: the sound's place in the file is unknown.
fn sound_lead(first_secs: &HashMap<u32, f64>, sound: u32) -> Option<f64> {
    let Some(&start) = first_secs.get(&sound) else {
        return Some(0.0);
    };
    let origin = first_secs.values().copied().fold(start, f64::min);
    let lead = start - origin;
    (lead.is_finite() && lead <= MAX_LEAD_SECS).then_some(lead)
}

/// The mapping found by [`align`]:
/// `song_time = (clip_time − offset_secs) × speed`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Alignment {
    /// Where the song's start falls in the clip, in seconds (negative when
    /// the clip starts inside the song).
    pub offset_secs: f64,
    /// Song seconds per clip second.
    pub speed: f64,
    /// The correlation at the mapping, about 0 for unrelated audio.
    pub score: f64,
    /// How far `score` stands above the best score elsewhere.
    pub margin: f64,
    /// The share of the song's windows carrying sound that agree.
    pub coverage: f64,
    /// Whether to follow it. See the module documentation.
    pub confident: bool,
}

/// One speed's correlation curve: `values[k]` is the score at the lag
/// `first_lag + k` (in frames: the clip frame the song's first frame
/// falls on).
struct Curve {
    speed: f64,
    first_lag: i64,
    values: Vec<f32>,
}

impl Curve {
    fn best(&self) -> Option<(usize, f32)> {
        self.values
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, v)| v.is_finite())
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }
}

/// The song's features read on the clip's time grid at `speed`: frame `i`
/// is the song at `i × speed` frames, interpolated.
fn stretch(song: &Features, speed: f64) -> Vec<Vec<f32>> {
    let len = song.len();
    if len == 0 {
        return vec![Vec::new(); BANDS];
    }
    let out_len = ((len - 1) as f64 / speed).floor() as usize + 1;
    song.bands
        .iter()
        .map(|row| {
            (0..out_len)
                .map(|i| {
                    let x = i as f64 * speed;
                    let j = x.floor() as usize;
                    let t = (x - j as f64) as f32;
                    let a = row[j.min(len - 1)];
                    let b = row[(j + 1).min(len - 1)];
                    a + (b - a) * t
                })
                .collect()
        })
        .collect()
}

/// Running sums of each frame's energy over all bands.
fn energy_prefix(bands: &[Vec<f32>]) -> Vec<f64> {
    let len = bands.first().map_or(0, Vec::len);
    let mut prefix = Vec::with_capacity(len + 1);
    prefix.push(0.0f64);
    for i in 0..len {
        let e: f64 = bands
            .iter()
            .map(|row| f64::from(row[i]) * f64::from(row[i]))
            .sum();
        prefix.push(prefix[i] + e);
    }
    prefix
}

/// The clip's side of the correlation, computed once for every speed.
struct ClipSide {
    n: usize,
    spectra: Vec<Vec<Complex<f32>>>,
    prefix: Vec<f64>,
    len: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn realfft::ComplexToReal<f32>>,
}

impl ClipSide {
    fn new(clip: &Features, n: usize) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(n);
        let inverse = planner.plan_fft_inverse(n);
        let spectra = clip
            .bands
            .iter()
            .map(|row| spectrum_of(&forward, row, n))
            .collect();
        Self {
            n,
            spectra,
            prefix: energy_prefix(&clip.bands),
            len: clip.len(),
            forward,
            inverse,
        }
    }

    /// The normalized correlation of the song stretched to `speed` with
    /// the clip, at every lag where the two overlap by `min_overlap`
    /// frames or more.
    fn correlate(&self, song: &Features, speed: f64, min_overlap: usize) -> Option<Curve> {
        let t = stretch(song, speed);
        let t_len = t.first().map_or(0, Vec::len);
        if t_len == 0 || t_len + self.len > self.n {
            return None;
        }
        // A song sped up below the overlap asked for, or a clip shorter
        // than it, has no lag where the two overlap that much.
        if t_len < min_overlap || self.len < min_overlap {
            return None;
        }
        let mut sum = vec![Complex::new(0.0f32, 0.0); self.n / 2 + 1];
        for (row, clip_spectrum) in t.iter().zip(&self.spectra) {
            let s = spectrum_of(&self.forward, row, self.n);
            for ((acc, c), y) in sum.iter_mut().zip(clip_spectrum).zip(&s) {
                *acc += c * y.conj();
            }
        }
        // The inverse of a real signal's spectrum: imaginary parts of the
        // two ends must be zero.
        sum[0].im = 0.0;
        if let Some(last) = sum.last_mut() {
            last.im = 0.0;
        }
        let mut raw = self.inverse.make_output_vec();
        let mut scratch = self.inverse.make_scratch_vec();
        self.inverse
            .process_with_scratch(&mut sum, &mut raw, &mut scratch)
            .ok()?;
        let t_prefix = energy_prefix(&t);
        let scale = 1.0 / self.n as f64;
        let min_overlap = min_overlap.max(1) as i64;
        let first_lag = -(t_len as i64) + min_overlap;
        let last_lag = self.len as i64 - min_overlap;
        if last_lag < first_lag {
            return None;
        }
        let values = (first_lag..=last_lag)
            .map(|lag| {
                // Song frames [lo, hi) overlap clip frames [lo + lag, hi + lag).
                let lo = (-lag).max(0) as usize;
                let hi = (self.len as i64 - lag).min(t_len as i64) as usize;
                if hi <= lo {
                    return f32::NAN;
                }
                let e_t = t_prefix[hi] - t_prefix[lo];
                let c_lo = (lo as i64 + lag) as usize;
                let c_hi = (hi as i64 + lag) as usize;
                let e_c = self.prefix[c_hi] - self.prefix[c_lo];
                let denom = (e_t * e_c).sqrt();
                if denom <= 1e-9 {
                    return f32::NAN;
                }
                let index = lag.rem_euclid(self.n as i64) as usize;
                (f64::from(raw[index]) * scale / denom) as f32
            })
            .collect();
        Some(Curve {
            speed,
            first_lag,
            values,
        })
    }
}

fn spectrum_of(fft: &Arc<dyn RealToComplex<f32>>, row: &[f32], n: usize) -> Vec<Complex<f32>> {
    let mut input = vec![0.0f32; n];
    input[..row.len()].copy_from_slice(row);
    let mut output = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    // The lengths are the plan's own: this cannot fail.
    let _ = fft.process_with_scratch(&mut input, &mut output, &mut scratch);
    output
}

/// Find where `song` plays in `clip`, and how far to trust it. `None` when
/// either is too short to match (under ten seconds).
pub fn align(song: &Features, clip: &Features) -> Option<Alignment> {
    align_until(song, clip, || true).unwrap_or(None)
}

/// [`align`], asking `keep_going` before the clip's spectra are prepared,
/// before each speed is tried and before the coverage is measured; `false`
/// stops with [`AlignError::Cancelled`], so a search cut short never
/// answers.
pub fn align_until(
    song: &Features,
    clip: &Features,
    keep_going: impl Fn() -> bool,
) -> Result<Option<Alignment>, AlignError> {
    let min_frames = (MIN_SECS * FRAMES_PER_SEC) as usize;
    if song.len() < min_frames || clip.len() < min_frames {
        return Ok(None);
    }
    let stopped = || -> Result<(), AlignError> {
        if keep_going() {
            Ok(())
        } else {
            Err(AlignError::Cancelled)
        }
    };
    stopped()?;
    // Overlap asked of a lag: half of the shorter of the two, so a clip
    // that is a cut of the song is still matched, never a sliver of it.
    let slowest = SPEED_CANDIDATES
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min)
        - SPEED_REFINE
            .iter()
            .map(|(s, k)| s * f64::from(*k))
            .sum::<f64>();
    let longest_t = ((song.len() as f64) / slowest).ceil() as usize + 2;
    let n = (longest_t + clip.len()).next_power_of_two();
    let clip_side = ClipSide::new(clip, n);
    stopped()?;
    let min_overlap = |speed: f64| {
        let t_len = (song.len() as f64 / speed) as usize;
        (t_len.min(clip.len()) / 2).max(min_frames)
    };
    let score_of = |curve: &Curve| curve.best().map_or(f32::NEG_INFINITY, |(_, v)| v);

    // The best of `speeds`, by the peak of its curve; a stop asked for
    // between two speeds ends the search.
    let best_of = |speeds: &mut dyn Iterator<Item = f64>| -> Result<Option<Curve>, AlignError> {
        let mut best: Option<Curve> = None;
        for speed in speeds {
            stopped()?;
            if let Some(found) = clip_side.correlate(song, speed, min_overlap(speed)) {
                if best
                    .as_ref()
                    .map_or(true, |b| score_of(&found) >= score_of(b))
                {
                    best = Some(found);
                }
            }
        }
        Ok(best)
    };
    let Some(mut curve) = best_of(&mut SPEED_CANDIDATES.into_iter())? else {
        return Ok(None);
    };
    for (step, count) in SPEED_REFINE {
        let centre = curve.speed;
        let mut around = (-count..=count)
            .filter(|k| *k != 0)
            .map(|k| centre + step * f64::from(k));
        if let Some(finer) = best_of(&mut around)? {
            if score_of(&finer) > score_of(&curve) + SPEED_REFINE_GAIN {
                curve = finer;
            }
        }
    }
    let Some((index, score)) = curve.best() else {
        return Ok(None);
    };

    // Between two frames, from the neighbours.
    let at = |i: usize| curve.values.get(i).copied().filter(|v| v.is_finite());
    let fraction = match (index.checked_sub(1).and_then(at), at(index + 1)) {
        (Some(l), Some(r)) => {
            let denom = f64::from(l) - 2.0 * f64::from(score) + f64::from(r);
            if denom.abs() > 1e-12 {
                (0.5 * (f64::from(l) - f64::from(r)) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        }
        _ => 0.0,
    };
    let lag = curve.first_lag + index as i64;
    let exclude = (MARGIN_EXCLUDE_SECS * FRAMES_PER_SEC) as usize;
    let second = curve
        .values
        .iter()
        .enumerate()
        .filter(|(i, v)| i.abs_diff(index) > exclude && v.is_finite())
        .map(|(_, v)| *v)
        .fold(f32::NEG_INFINITY, f32::max);
    let margin = if second.is_finite() {
        f64::from(score - second)
    } else {
        f64::from(score)
    };
    let score = f64::from(score);
    stopped()?;
    let coverage = coverage(song, clip, curve.speed, lag, score);
    Ok(Some(Alignment {
        // The lag is between the first frames read; each file's lead puts
        // it back on the file's own time.
        offset_secs: (lag as f64 + fraction) / FRAMES_PER_SEC + clip.lead_secs
            - song.lead_secs / curve.speed,
        speed: curve.speed,
        score,
        margin,
        coverage,
        confident: song.origin_known
            && clip.origin_known
            && score >= MIN_SCORE
            && margin >= MIN_MARGIN.max(MIN_RELATIVE_MARGIN * score)
            && coverage >= MIN_COVERAGE,
    }))
}

/// The share of the song's windows that carry sound (in the overlap with
/// the clip) whose own score at the mapping reaches a share of `score`.
fn coverage(song: &Features, clip: &Features, speed: f64, lag: i64, score: f64) -> f64 {
    let t = stretch(song, speed);
    let t_len = t.first().map_or(0, Vec::len);
    let lo = (-lag).max(0) as usize;
    let hi = (clip.len() as i64 - lag).min(t_len as i64).max(0) as usize;
    if hi <= lo {
        return 0.0;
    }
    let window = (COVERAGE_WINDOW_SECS * FRAMES_PER_SEC) as usize;
    // (dot product, energy of the song's side, of the clip's, frames).
    let windows: Vec<(f64, f64, f64, usize)> = (lo..hi)
        .step_by(window)
        .map(|start| {
            let end = (start + window).min(hi);
            let (mut dot, mut e_t, mut e_c) = (0.0f64, 0.0f64, 0.0f64);
            for b in 0..BANDS {
                for i in start..end {
                    let x = f64::from(t[b][i]);
                    let y = f64::from(clip.bands[b][(i as i64 + lag) as usize]);
                    dot += x * y;
                    e_t += x * x;
                    e_c += y * y;
                }
            }
            (dot, e_t, e_c, end - start)
        })
        .collect();
    let per_frame = |e: f64, len: usize| e / len.max(1) as f64;
    let mean_energy =
        windows.iter().map(|w| per_frame(w.1, w.3)).sum::<f64>() / windows.len() as f64;
    let threshold = (COVERAGE_RELATIVE * score).max(MIN_SCORE);
    let mut active = 0usize;
    let mut agreeing = 0usize;
    for &(dot, e_t, e_c, len) in &windows {
        // A quiet stretch of the song (a break, the fade-out) says nothing.
        if per_frame(e_t, len) < 0.2 * mean_energy {
            continue;
        }
        active += 1;
        let denom = (e_t * e_c).sqrt();
        if denom > 1e-9 && dot / denom >= threshold {
            agreeing += 1;
        }
    }
    if active == 0 {
        0.0
    } else {
        agreeing as f64 / active as f64
    }
}

#[cfg(test)]
mod tests;
