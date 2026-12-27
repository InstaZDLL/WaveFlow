//! The filter of a resampler whose ratio moves: a windowed sinc tabulated at
//! [`PHASES`] fractions of a sample and interpolated between them, so the
//! output can be taken at any point of the input.

/// Zero crossings of the filter on each side, at a ratio of one.
const HALF_WIDTH: usize = 40;

/// Tabulated positions between two input samples. Interpolating linearly
/// between them leaves an error around −95 dB.
const PHASES: usize = 256;

/// Kaiser window shape: 80 dB of stopband.
const BETA: f64 = 7.857;

/// Middle of the transition, as a share of the lower of the two rates. The
/// band stays flat to 0.437 of that rate (19.3 kHz at 44.1 kHz) and is gone
/// at half of it.
const CUTOFF: f64 = 0.46875;

/// The widest filter: a source this many times the output's rate gets no
/// wider one. 768 kHz down to the 16 kHz of a hands-free headset is 48.
/// Past it the cutoff still follows the rates; only the slope is gentler.
const MAX_NARROWING: f64 = 48.0;

pub struct SincTable {
    half: usize,
    taps: usize,
    /// `PHASES + 1` rows of `taps`.
    rows: Box<[f32]>,
}

impl SincTable {
    /// The filter from `source_rate` to `output_rate`. Allocates, and
    /// computes a few thousand Bessel functions.
    pub fn new(source_rate: u32, output_rate: u32) -> Self {
        let narrowing = (f64::from(source_rate) / f64::from(output_rate.max(1))).max(1.0);
        let half = (HALF_WIDTH as f64 * narrowing.min(MAX_NARROWING)).ceil() as usize;
        let taps = 2 * half;
        let cutoff = CUTOFF / narrowing;
        let mut rows = Vec::with_capacity((PHASES + 1) * taps);
        for phase in 0..=PHASES {
            let frac = phase as f64 / PHASES as f64;
            let row = rows.len();
            for tap in 0..taps {
                // Tap `half - 1` is the input sample at or before the point.
                let x = tap as f64 - (half as f64 - 1.0) - frac;
                let angle = 2.0 * std::f64::consts::PI * cutoff * x;
                let sinc = if x.abs() < 1e-9 {
                    2.0 * cutoff
                } else {
                    angle.sin() / (std::f64::consts::PI * x)
                };
                let edge = (x / half as f64).clamp(-1.0, 1.0);
                let window = bessel_i0(BETA * (1.0 - edge * edge).sqrt()) / bessel_i0(BETA);
                rows.push((sinc * window) as f32);
            }
            // Unity gain at DC at every phase, or a held level would ripple.
            let sum: f32 = rows[row..].iter().sum();
            rows[row..].iter_mut().for_each(|c| *c /= sum);
        }
        Self {
            half,
            taps,
            rows: rows.into_boxed_slice(),
        }
    }

    /// Input samples on each side of the point.
    pub fn half(&self) -> usize {
        self.half
    }

    pub fn taps(&self) -> usize {
        self.taps
    }

    /// The coefficients for a point `frac` of the way from tap `half - 1` to
    /// the next, into `out`.
    pub fn at(&self, frac: f64, out: &mut [f32]) {
        let place = frac.clamp(0.0, 1.0) * PHASES as f64;
        let phase = (place as usize).min(PHASES - 1);
        let blend = (place - phase as f64) as f32;
        let below = &self.rows[phase * self.taps..(phase + 1) * self.taps];
        let above = &self.rows[(phase + 1) * self.taps..(phase + 2) * self.taps];
        for ((c, lo), hi) in out.iter_mut().zip(below).zip(above) {
            *c = lo + (hi - lo) * blend;
        }
    }
}

/// Sum of products, in lanes the compiler can vectorise.
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    const LANES: usize = 8;
    let mut lanes = [0.0_f32; LANES];
    let (a_chunks, b_chunks) = (a.chunks_exact(LANES), b.chunks_exact(LANES));
    let tail: f32 = a_chunks
        .remainder()
        .iter()
        .zip(b_chunks.remainder())
        .map(|(x, y)| x * y)
        .sum();
    for (x, y) in a_chunks.zip(b_chunks) {
        for ((lane, x), y) in lanes.iter_mut().zip(x).zip(y) {
            *lane += x * y;
        }
    }
    lanes.iter().sum::<f32>() + tail
}

fn bessel_i0(x: f64) -> f64 {
    let quarter = x * x / 4.0;
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..64 {
        term *= quarter / f64::from(k * k);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}
