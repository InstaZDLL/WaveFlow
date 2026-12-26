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
/// takes the first filters down to 1e-95.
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

/// Somewhere in the band: the squared sine and cosine of half its angle.
///
/// The angle itself loses what is next to it at both ends of the band: near
/// zero its cosine is 1 to the last digit, near the Nyquist frequency -1.
/// Each of these is small at one end, and exact there.
#[derive(Debug, Clone, Copy)]
struct Place {
    sin2: f64,
    cos2: f64,
}

impl Place {
    const ZERO: Self = Self {
        sin2: 0.0,
        cos2: 1.0,
    };
    const NYQUIST: Self = Self {
        sin2: 1.0,
        cos2: 0.0,
    };

    fn at(freq: f64, rate: f64) -> Self {
        let (sin, cos) = (PI * freq / rate).sin_cos();
        Self {
            sin2: sin * sin,
            cos2: cos * cos,
        }
    }

    /// The one whose frequency on the analogue axis, `tan(w/2)`, has `log`
    /// for a logarithm.
    fn warped(log: f64) -> Self {
        let squared = (2.0 * log).exp();
        let cos2 = 1.0 / (1.0 + squared);
        Self {
            sin2: squared * cos2,
            cos2,
        }
    }
}

impl Biquad {
    /// The gain at `place`, squared.
    ///
    /// Two squares added, with nothing for them to cancel; the first is of
    /// a difference, taken from the end of the band that is nearer, where
    /// both of its terms are small.
    fn power(&self, place: Place) -> f64 {
        let Place { sin2, cos2 } = place;
        let part = |c0: f64, c1: f64, c2: f64| {
            let real = if sin2 <= cos2 {
                (c0 + c1 + c2) - 2.0 * (c0 + c2) * sin2
            } else {
                2.0 * (c0 + c2) * cos2 - (c0 - c1 + c2)
            };
            real * real + 4.0 * sin2 * cos2 * (c0 - c2) * (c0 - c2)
        };
        part(self.b0, self.b1, self.b2) / part(1.0, self.a1, self.a2).max(f64::MIN_POSITIVE)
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

/// The gain in dB of `filters` together at `place`.
///
/// Multiplied before the one logarithm, which an `f64` has room for: the
/// most a setting can boost, 32 narrow shelves at +30 dB, is 1e190.
fn gain_db(filters: &[Biquad], place: Place) -> f64 {
    10.0 * filters
        .iter()
        .map(|f| f.power(place))
        .product::<f64>()
        .log10()
}

/// The gain in dB of `filters` together at each of `freqs`. Zero over the
/// Nyquist frequency, where there is no signal.
fn gains_db(filters: &[Biquad], rate: f64, freqs: impl Iterator<Item = f64>) -> Vec<f64> {
    freqs
        .map(|freq| {
            if freq > rate * 0.5 {
                0.0
            } else {
                gain_db(filters, Place::at(freq, rate))
            }
        })
        .collect()
}

/// Where the response of `filter` turns at `rate`, as logarithms of
/// `tan(w/2)`: at its poles, where it is at its highest or on its way
/// there, and at its zeros. Around each, close enough to follow the turn of
/// a narrow filter.
///
/// A bell has both at its frequency. A shelf has them on either side of it,
/// and rings there when its Q is high.
fn turns(filter: &EqFilter, rate: f64) -> Vec<f64> {
    /// Over this Q, a turn is narrower than the sweeps are fine.
    const NARROW: f64 = 5.0;
    if filter.freq_hz >= rate * 0.4999 {
        return Vec::new();
    }
    let a = 10f64.powf(filter.gain_db / 40.0);
    let own = (PI * filter.freq_hz / rate).tan().ln();
    let apart = 0.5 * a.ln();
    let both = match filter.kind {
        FilterKind::Peaking => [(own, filter.q * a), (own, filter.q / a)],
        FilterKind::LowShelf | FilterKind::HighShelf => {
            [(own - apart, filter.q), (own + apart, filter.q)]
        }
    };
    both.into_iter()
        .flat_map(|(at, q)| {
            let around: &[f64] = if q > NARROW {
                &[-4.0, -2.0, -1.0, -0.5, -0.25, 0.0, 0.25, 0.5, 1.0, 2.0, 4.0]
            } else {
                &[0.0]
            };
            around.iter().map(move |by| at + by / (2.0 * q))
        })
        .collect()
}

/// The highest points of the response of `stages` between its two ends, as
/// logarithms of `tan(w/2)`, each with its gain in dB.
///
/// On that axis a filter is as wide wherever it is, while in Hz one next to
/// the Nyquist frequency is squeezed against it. The sweep goes over the
/// band, and over every place a filter [turns](turns); then each crest is
/// followed up to its top.
fn crests(stages: &[(EqFilter, Biquad)], rate: f64) -> Vec<(f64, f64)> {
    const SWEEP: usize = 512;
    /// Each leaves 62 % of the space the top is in.
    const STEPS: usize = 16;
    /// A rise smaller than this is rounding, or as good as at its top.
    const FLAT_DB: f64 = 1e-6;
    let filters: Vec<Biquad> = stages.iter().map(|(_, b)| *b).collect();
    let gain = |log: f64| gain_db(&filters, Place::warped(log));
    // From 1 Hz to so close to the Nyquist frequency that nothing turns any
    // more.
    let (low, high) = ((PI / rate).tan().ln(), 1e5_f64.ln());
    let mut logs: Vec<f64> = (0..SWEEP)
        .map(|i| low + (high - low) * i as f64 / (SWEEP - 1) as f64)
        .chain(stages.iter().flat_map(|(f, _)| turns(f, rate)))
        .collect();
    logs.sort_by(f64::total_cmp);
    logs.dedup();
    let gains: Vec<f64> = logs.iter().map(|&log| gain(log)).collect();
    (1..logs.len() - 1)
        .filter(|&i| gains[i] >= gains[i - 1] && gains[i] >= gains[i + 1])
        .filter(|&i| gains[i] - gains[i - 1].min(gains[i + 1]) > FLAT_DB)
        .map(|i| {
            // A golden-section search, one new point a step.
            let golden = (5f64.sqrt() - 1.0) / 2.0;
            let (mut from, mut to) = (logs[i - 1], logs[i + 1]);
            let mut top = (logs[i], gains[i]);
            let mut left = to - golden * (to - from);
            let mut right = from + golden * (to - from);
            let (mut at_left, mut at_right) = (gain(left), gain(right));
            for _ in 0..STEPS {
                for found in [(left, at_left), (right, at_right)] {
                    if found.1 > top.1 {
                        top = found;
                    }
                }
                if at_left > at_right {
                    to = right;
                    (right, at_right) = (left, at_left);
                    left = to - golden * (to - from);
                    at_left = gain(left);
                } else {
                    from = left;
                    (left, at_left) = (right, at_right);
                    right = from + golden * (to - from);
                    at_right = gain(right);
                }
            }
            top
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
fn peak_db(setting: &ParametricEq, rate: f64) -> f64 {
    let stages: Vec<_> = stages(setting, rate).collect();
    highest_db(&stages, &crests(&stages, rate))
}

/// The highest gain of `stages`: at one of their `crests`, or at an end of
/// the band.
fn highest_db(stages: &[(EqFilter, Biquad)], crests: &[(f64, f64)]) -> f64 {
    let filters: Vec<Biquad> = stages.iter().map(|(_, b)| *b).collect();
    [Place::ZERO, Place::NYQUIST]
        .into_iter()
        .map(|end| gain_db(&filters, end))
        .chain(crests.iter().map(|&(_, gain)| gain))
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

/// The response of `setting` at `rate`, from 20 Hz to 20 kHz: at points
/// evenly spread by ear, and at the turns and the crests between them.
pub fn response(setting: &ParametricEq, rate: f64) -> Response {
    let stages: Vec<_> = stages(setting, rate).collect();
    let crests = crests(&stages, rate);
    let filters: Vec<Biquad> = stages.iter().map(|(_, b)| *b).collect();
    let mut freqs: Vec<f64> = spread(20.0, 20_000.0, 256).collect();
    freqs.extend(
        stages
            .iter()
            .flat_map(|(f, _)| turns(f, rate))
            .chain(crests.iter().map(|&(log, _)| log))
            .map(|log| log.exp().atan() * rate / PI)
            .chain(setting.filters.iter().map(|f| f.freq_hz))
            .filter(|f| (20.0..=20_000.0).contains(f)),
    );
    freqs.sort_by(f64::total_cmp);
    let gains = gains_db(&filters, rate, freqs.iter().copied());
    let peak = highest_db(&stages, &crests);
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
    ///
    /// What a filter remembers is as loud as what it was given, and the
    /// preamp or a filter before it can have changed that, so its memory is
    /// brought to the new level at its own frequency. What it remembers may
    /// come from beside that frequency, though, where a narrow cut taken out
    /// before it changed nothing: 30 dB given back to it there rang at five
    /// times the signal, and for longer than the crossfade. So a memory is
    /// made louder by no more than the preamp was, and the filters before it
    /// only ever make up for a preamp turned down.
    ///
    /// Clearing the memory instead, behind every filter that changed, was
    /// measured on random pairs and is worse than leaving it as it was:
    /// dragging one filter would empty all the next.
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
            let place = Place::at(filter.freq_hz, self.rate);
            let preamp = self.preamp / playing.preamp;
            let level = (self.level_before(stage, place) / playing.level_before(from, place))
                .min(preamp.max(1.0));
            for channel in 0..self.channels {
                let Memory { z1, z2 } = playing.memory[channel * old + from];
                self.memory[channel * new + stage] = Memory {
                    z1: z1 * level,
                    z2: z2 * level,
                };
            }
        }
    }

    /// How much louder what is at `place` is when it reaches `stage` than
    /// when it came in.
    fn level_before(&self, stage: usize, place: Place) -> f64 {
        let power: f64 = self.stages[..stage]
            .iter()
            .map(|s| s.power(place))
            .product();
        self.preamp * power.sqrt()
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
