//! What a [`ParametricEq`] does to a signal: its filters designed for a
//! sample rate, their response, and the chain that runs them.
//!
//! The designs are the RBJ Audio EQ Cookbook's, in `f64` from end to end.
//! At 192 kHz a 20 Hz filter has its poles so close to 1 that `f32`
//! coefficients miss its response by up to 12 dB (measured, a bell of Q 30),
//! and here any frequency can meet any rate.

use std::f64::consts::PI;

use super::{EqFilter, FilterKind, ParametricEq};

/// Extra attenuation of the automatic preamp, in dB, for a setting that
/// boosts: the response bounds a steady signal, not a transient. The same
/// margin the six-band equalizer takes. It covers a bell on any pattern; a
/// high shelf set low can still take a full-scale square wave, which music
/// is not, 4.5 dB over full scale (measured), and the clamp at the end of
/// the decoder is there for that.
pub const TRANSIENT_MARGIN_DB: f64 = 1.0;

/// A boost smaller than this is rounding, not a boost.
const NO_BOOST_DB: f64 = 0.01;

/// States below this are silence. Flushed so that a filter ringing out
/// never leaves the processor on denormal numbers, which are slow. Far
/// under what the loudest setting can bring back: its automatic preamp
/// takes the first filters down to 1e-48.
const SILENCE: f64 = 1e-200;

/// What a sample is held to. Far over anything the clamp at the end of the
/// decoder lets out: only there because 32 filters at +30 dB reach past what
/// an `f32` holds, and an infinite sample is not a number one step later.
const LOUDEST: f64 = 1e6;

/// One filter's coefficients, divided by `a0`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

/// The coefficients of `filter` at `rate`, or `None` when it does nothing
/// there.
///
/// A filter at or over the Nyquist frequency has no design. The limit of
/// the one just under it is what it becomes: nothing for a bell and a high
/// shelf, whose whole effect is above the band, and the whole gain for a
/// low shelf, whose band is all there is.
fn design(filter: &EqFilter, rate: f64) -> Option<Biquad> {
    let a = 10f64.powf(filter.gain_db / 40.0);
    if filter.freq_hz >= rate * 0.4999 {
        return (filter.kind == FilterKind::LowShelf).then_some(Biquad {
            b0: a * a,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        });
    }
    let w = 2.0 * PI * filter.freq_hz / rate;
    let (sin, cos) = w.sin_cos();
    let alpha = sin / (2.0 * filter.q);
    let slope = 2.0 * a.sqrt() * alpha;
    let (b0, b1, b2, a0, a1, a2) = match filter.kind {
        FilterKind::Peaking => (
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        ),
        FilterKind::LowShelf => (
            a * ((a + 1.0) - (a - 1.0) * cos + slope),
            2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
            a * ((a + 1.0) - (a - 1.0) * cos - slope),
            (a + 1.0) + (a - 1.0) * cos + slope,
            -2.0 * ((a - 1.0) + (a + 1.0) * cos),
            (a + 1.0) + (a - 1.0) * cos - slope,
        ),
        FilterKind::HighShelf => (
            a * ((a + 1.0) + (a - 1.0) * cos + slope),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
            a * ((a + 1.0) + (a - 1.0) * cos - slope),
            (a + 1.0) - (a - 1.0) * cos + slope,
            2.0 * ((a - 1.0) - (a + 1.0) * cos),
            (a + 1.0) - (a - 1.0) * cos - slope,
        ),
    };
    Some(Biquad {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    })
}

impl Biquad {
    /// The gain at `w` radians per sample, squared.
    ///
    /// Written on `sin²(w/2)` rather than on the cosines: near zero these
    /// are all 1 to the last digit, and the terms they are summed with
    /// cancel.
    fn power(&self, w: f64) -> f64 {
        let phi = (w / 2.0).sin().powi(2);
        let part = |c0: f64, c1: f64, c2: f64| {
            let sum = c0 + c1 + c2;
            sum * sum - 4.0 * (c0 * c1 + 4.0 * c0 * c2 + c1 * c2) * phi + 16.0 * c0 * c2 * phi * phi
        };
        part(self.b0, self.b1, self.b2).max(0.0)
            / part(1.0, self.a1, self.a2).max(f64::MIN_POSITIVE)
    }
}

/// The filters of `setting` that act at `rate`, designed.
fn stages(setting: &ParametricEq, rate: f64) -> impl Iterator<Item = (EqFilter, Biquad)> + '_ {
    setting
        .filters
        .iter()
        .filter(|f| f.enabled)
        .filter_map(move |f| Some((*f, design(f, rate)?)))
}

/// The gain in dB of `filters` together at each of `freqs`. Zero over the
/// Nyquist frequency, where there is no signal.
fn gains_db(filters: &[Biquad], rate: f64, freqs: impl Iterator<Item = f64>) -> Vec<f64> {
    freqs
        .map(|freq| {
            if freq > rate * 0.5 {
                return 0.0;
            }
            let w = 2.0 * PI * freq / rate;
            filters.iter().map(|f| 10.0 * f.power(w).log10()).sum()
        })
        .collect()
}

/// `count` frequencies from `low` to `high`, evenly spread by ear.
fn spread(low: f64, high: f64, count: usize) -> impl Iterator<Item = f64> {
    // The last one can round to just over `high`.
    (0..count).map(move |i| (low * (high / low).powf(i as f64 / (count - 1) as f64)).min(high))
}

/// The highest gain, in dB, of the filters of `setting` together, the
/// preamp left out. Under 0 for a setting that cuts everywhere.
///
/// Read over the whole band the rate carries, both ends included, and at
/// every filter's own frequency, where a narrow bell peaks between two
/// points of the sweep.
fn peak_db(setting: &ParametricEq, rate: f64) -> f64 {
    let filters: Vec<Biquad> = stages(setting, rate).map(|(_, b)| b).collect();
    if filters.is_empty() {
        return 0.0;
    }
    let nyquist = rate * 0.5;
    let own = setting.filters.iter().map(|f| f.freq_hz.min(nyquist));
    let freqs = std::iter::once(0.0)
        .chain(spread(5.0_f64.min(nyquist), nyquist, 1024))
        .chain(own);
    gains_db(&filters, rate, freqs)
        .into_iter()
        .fold(f64::NEG_INFINITY, f64::max)
}

/// The preamp that keeps a chain peaking at `peak_db` under full scale:
/// none for one that boosts nothing.
fn headroom_db(peak_db: f64) -> f64 {
    if peak_db > NO_BOOST_DB {
        -(peak_db + TRANSIENT_MARGIN_DB)
    } else {
        0.0
    }
}

/// What a setting does, for a screen to draw and to warn about.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Response {
    /// Frequency in Hz and gain in dB of the filters together, the preamp
    /// left out, in order of frequency.
    pub points: Vec<(f64, f64)>,
    /// The preamp in force: the automatic one, or the one set by hand.
    pub preamp_db: f64,
    /// How far a full-scale signal can come out over full scale, in dB; 0
    /// when it cannot.
    pub over_db: f64,
}

/// The response of `setting` at `rate`, from 20 Hz to 20 kHz.
pub fn response(setting: &ParametricEq, rate: f64) -> Response {
    let filters: Vec<Biquad> = stages(setting, rate).map(|(_, b)| b).collect();
    let mut freqs: Vec<f64> = spread(20.0, 20_000.0, 256).collect();
    freqs.extend(
        setting
            .filters
            .iter()
            .map(|f| f.freq_hz)
            .filter(|f| (20.0..=20_000.0).contains(f)),
    );
    freqs.sort_by(f64::total_cmp);
    let gains = gains_db(&filters, rate, freqs.iter().copied());
    let peak = peak_db(setting, rate);
    let preamp_db = if setting.preamp.auto {
        headroom_db(peak)
    } else {
        setting.preamp.db
    };
    let over = peak + preamp_db;
    Response {
        points: freqs.into_iter().zip(gains).collect(),
        preamp_db,
        over_db: if over > NO_BOOST_DB { over } else { 0.0 },
    }
}

/// One filter's memory on one channel (direct form II transposed).
#[derive(Debug, Clone, Copy, Default)]
struct Memory {
    z1: f64,
    z2: f64,
}

/// A setting running on a stream: its filters designed for the stream's
/// rate, and what each remembers of each channel.
///
/// Nothing in it changes once it is built but that memory. A new setting is
/// a new chain, which [`takes over`](Self::take_over) from the one playing
/// and is faded in by the caller.
#[derive(Debug, Clone)]
pub struct Chain {
    /// The filter each stage came from, to tell which of them a new
    /// setting kept.
    filters: Vec<EqFilter>,
    stages: Vec<Biquad>,
    /// Channel after channel, one per stage.
    memory: Vec<Memory>,
    preamp: f64,
    channels: usize,
    rate: f64,
}

/// Whether a filter can go on from what another remembers. The memory of one
/// far above is a wild one for a filter in the bass: a bell sent from 10 kHz
/// to 30 Hz rang at over ten times full scale. Up to an octave and twice the
/// Q, it settles no worse than from silence (measured on random pairs).
fn close(a: &EqFilter, b: &EqFilter) -> bool {
    let within_twice = |a: f64, b: f64| (0.5..=2.0).contains(&(a / b));
    a.kind == b.kind && within_twice(a.freq_hz, b.freq_hz) && within_twice(a.q, b.q)
}

impl Chain {
    pub fn new(setting: &ParametricEq, rate: f64, channels: usize) -> Self {
        let (filters, stages): (Vec<_>, Vec<_>) = stages(setting, rate).unzip();
        let preamp_db = if setting.preamp.auto {
            headroom_db(peak_db(setting, rate))
        } else {
            setting.preamp.db
        };
        Self {
            memory: vec![Memory::default(); stages.len() * channels],
            filters,
            stages,
            preamp: 10f64.powf(preamp_db / 20.0),
            channels,
            rate,
        }
    }

    /// Whether this chain is one for such a stream.
    pub fn fits(&self, rate: f64, channels: usize) -> bool {
        self.rate == rate && self.channels == channels
    }

    /// Start from what `playing` remembers of the signal rather than from
    /// silence, so that a filter kept, or moved, does not have to settle
    /// again: a narrow one at 30 Hz takes a tenth of a second to.
    ///
    /// A filter found again further down the chain playing goes on from
    /// there, whatever was added or removed around it. One that is not, when
    /// there are as many as before, was moved: it goes on from the filter at
    /// its place if it is still [`close`] to it. Any other starts from
    /// silence.
    pub fn take_over(&mut self, playing: &Chain) {
        if !playing.fits(self.rate, self.channels) {
            return;
        }
        let (new, old) = (self.stages.len(), playing.stages.len());
        let mut passed = 0;
        for (stage, filter) in self.filters.iter().enumerate() {
            let found = playing.filters[passed..].iter().position(|f| f == filter);
            let from = if let Some(at) = found {
                passed += at + 1;
                passed - 1
            } else if new == old && close(filter, &playing.filters[stage]) {
                stage
            } else {
                continue;
            };
            for channel in 0..self.channels {
                self.memory[channel * new + stage] = playing.memory[channel * old + from];
            }
        }
    }

    /// Run the chain over an interleaved buffer, in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        let count = self.stages.len();
        if count == 0 {
            if self.preamp != 1.0 {
                for sample in buf {
                    *sample = (f64::from(*sample) * self.preamp) as f32;
                }
            }
            return;
        }
        for (channel, memory) in self.memory.chunks_exact_mut(count).enumerate() {
            for sample in buf.iter_mut().skip(channel).step_by(self.channels) {
                let mut x = f64::from(*sample) * self.preamp;
                for (m, c) in memory.iter_mut().zip(&self.stages) {
                    let y = c.b0 * x + m.z1;
                    m.z1 = c.b1 * x - c.a1 * y + m.z2;
                    m.z2 = c.b2 * x - c.a2 * y;
                    x = y;
                }
                *sample = x.clamp(-LOUDEST, LOUDEST) as f32;
            }
            for m in memory {
                for z in [&mut m.z1, &mut m.z2] {
                    // Also what clears a memory that something which is not
                    // a number got into, and would otherwise never leave.
                    if !(SILENCE..f64::INFINITY).contains(&z.abs()) {
                        *z = 0.0;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
