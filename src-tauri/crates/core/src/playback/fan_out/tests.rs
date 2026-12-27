use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use super::config::{plan, Blocked, Change, Choices, Refused, Wanted, MAX_OUTPUTS};
use super::follower::{FollowCue, Follower, FollowerSource, Heard};
use super::handoff::Handoff;
use super::tap::{Miss, Tap, TapWriter, MAX_DELAY_MS};
use crate::playback::channels::{ChannelLayout, ChannelMixer};

/// One simulated output: a nominal rate, a clock that is off by some parts
/// per million, a period, and callbacks that come up to `jitter_ns` late.
#[derive(Clone, Copy)]
struct Device {
    rate: u32,
    ppm: f64,
    period: usize,
    jitter_ns: u64,
    /// Frames its very first callback asks for, when that is not a period:
    /// a shared-mode stream starts by filling its whole buffer.
    first_fill: Option<usize>,
    /// Asks, each time it is called, for what its clock has played since
    /// the last time, as a shared-mode stream does: a late callback is a
    /// long one, and two in a row make a short one.
    by_the_clock: bool,
    /// The most such a callback asks for: its device buffer. What its clock
    /// played beyond that while it was not called is lost.
    buffer: usize,
}

impl Device {
    /// With a period of 10 ms.
    fn at(rate: u32, ppm: f64) -> Self {
        Self {
            rate,
            ppm,
            period: rate as usize / 100,
            jitter_ns: 0,
            first_fill: None,
            by_the_clock: false,
            buffer: rate as usize,
        }
    }

    /// A shared-mode stream on a driver that wakes when it can: callbacks up
    /// to `late_ms` late, each asking for what was played meanwhile.
    fn irregular(self, late_ms: u64) -> Self {
        Self {
            jitter_ns: late_ms * 1_000_000,
            by_the_clock: true,
            ..self
        }
    }

    /// The frames its clock has played by `at_ns`.
    fn played(&self, at_ns: u64) -> u64 {
        ((at_ns - START_NS) as f64 * 1e-9 * f64::from(self.rate) * (1.0 + self.ppm * 1e-6)) as u64
    }

    fn jittery(self, jitter_ms: u64) -> Self {
        Self {
            jitter_ns: jitter_ms * 1_000_000,
            ..self
        }
    }

    /// When its `n`-th period is due, on the true clock.
    fn due(&self, n: u64) -> f64 {
        (n * self.period as u64) as f64 * 1e9 / (f64::from(self.rate) * (1.0 + self.ppm * 1e-6))
    }
}

/// A xorshift, so a run is the same every time.
struct Noise(u64);

impl Noise {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        if bound == 0 {
            0
        } else {
            self.0 % bound
        }
    }
}

const START_NS: u64 = 1_000_000_000;
/// The follower's callbacks fall between the main output's.
const OFFSET_NS: u64 = 3_333_333;

/// The two callbacks of a main output and one follower, in the order the true
/// clock calls them.
struct Pair {
    main: Device,
    other: Device,
    channels: usize,
    tap: Arc<Tap>,
    writer: TapWriter,
    source: Option<FollowerSource>,
    follower: Follower,
    noise: Noise,
    main_n: u64,
    other_n: u64,
    main_at: u64,
    other_at: u64,
    /// The main output is not called before this.
    main_held_until: u64,
    /// Nor the follower before this.
    other_held_until: u64,
    /// Where each side's clock stood when it was last called, in frames.
    main_frames: u64,
    other_frames: u64,
    source_frame: u64,
    cue: FollowCue,
}

impl Pair {
    fn new(main: Device, other: Device, layout: ChannelLayout, output: ChannelLayout) -> Self {
        let tap = Tap::new(main.rate, layout.clone());
        Self {
            main,
            other,
            channels: layout.channels(),
            source: Some(FollowerSource::new(tap.clone(), other.rate, &output)),
            tap: tap.clone(),
            writer: TapWriter::new(tap),
            follower: Follower::new(other.rate, output.channels()),
            noise: Noise(0x9E37_79B9_7F4A_7C15),
            main_n: 0,
            other_n: 0,
            main_at: START_NS,
            other_at: START_NS + OFFSET_NS,
            main_held_until: 0,
            other_held_until: 0,
            main_frames: 0,
            other_frames: 0,
            source_frame: 0,
            cue: FollowCue {
                gain: 1.0,
                delay_ms: 0,
            },
        }
    }

    fn mono(main: Device, other: Device) -> Self {
        let mono = ChannelLayout::from_count(1);
        Self::new(main, other, mono.clone(), mono)
    }

    /// Run until the true clock reads `until_s`. `play` gives the main
    /// output's sample for a frame and a channel; `heard` gets each period of
    /// the follower with its time.
    fn run(
        &mut self,
        until_s: f64,
        mut play: impl FnMut(u64, usize) -> f32,
        mut heard: impl FnMut(u64, &[f32], Heard),
    ) {
        let until = START_NS + (until_s * 1e9) as u64;
        let channels = self.follower.channels();
        let mut out = vec![0.0_f32; self.other.rate as usize * channels];
        while self.main_at.min(self.other_at) < until {
            if self.main_at <= self.other_at {
                let frames = if let Some(fill) = self.main.first_fill.take() {
                    fill
                } else if self.main.by_the_clock && self.main_at >= self.main_held_until {
                    let played = self.main.played(self.main_at);
                    // A callback can be timed before the last one, which came
                    // late: it asks for nothing, and takes nothing back.
                    let due = played.saturating_sub(self.main_frames) as usize;
                    self.main_frames = self.main_frames.max(played);
                    due.min(self.main.buffer)
                } else {
                    self.main.period
                };
                if self.main_at >= self.main_held_until && frames > 0 {
                    let mut period = self.writer.period(frames, self.main_at);
                    for _ in 0..frames {
                        for channel in 0..self.channels {
                            period.push(play(self.source_frame, channel));
                        }
                        self.source_frame += 1;
                    }
                }
                self.main_n += 1;
                self.main_at = START_NS
                    + self.main.due(self.main_n) as u64
                    + self.noise.below(self.main.jitter_ns);
            } else {
                let frames = if let Some(fill) = self.other.first_fill.take() {
                    fill
                } else if self.other.by_the_clock && self.other_at >= self.other_held_until {
                    let played = self.other.played(self.other_at);
                    let due = played.saturating_sub(self.other_frames) as usize;
                    self.other_frames = self.other_frames.max(played);
                    due.min(self.other.buffer)
                } else {
                    self.other.period
                };
                if self.other_at >= self.other_held_until && frames > 0 {
                    let out = &mut out[..frames * channels];
                    let did = self.follower.render(
                        self.source.as_mut(),
                        out,
                        self.other_at,
                        self.cue,
                        |slot, v| *slot = v,
                    );
                    heard(self.other_at, out, did);
                }
                self.other_n += 1;
                self.other_at = START_NS
                    + OFFSET_NS
                    + self.other.due(self.other_n) as u64
                    + self.noise.below(self.other.jitter_ns);
            }
        }
    }

    /// The true clock, in seconds since the start.
    fn now_s(&self) -> f64 {
        (self.main_at.min(self.other_at) - START_NS) as f64 * 1e-9
    }
}

const AMPLITUDE: f32 = 0.5;

fn sine(freq: f64, rate: u32) -> impl FnMut(u64, usize) -> f32 {
    move |frame, _| {
        ((frame as f64 * freq / f64::from(rate)).fract() * std::f64::consts::TAU).sin() as f32
            * AMPLITUDE
    }
}

/// The largest step a sine of `freq` makes from one sample to the next at
/// `rate`, a fade of the follower's on top.
fn own_step(freq: f64, rate: u32) -> f32 {
    let fade_frames = (rate * 5 / 1000) as f32;
    AMPLITUDE * (std::f64::consts::TAU * freq / f64::from(rate)) as f32 * 1.02
        + AMPLITUDE / fade_frames
}

/// Tracks the largest step between two samples of the first channel.
#[derive(Default)]
struct Steps {
    previous: f32,
    largest: f32,
}

impl Steps {
    fn take(&mut self, out: &[f32], channels: usize) {
        for sample in out.iter().step_by(channels) {
            self.largest = self.largest.max((sample - self.previous).abs());
            self.previous = *sample;
        }
    }
}

/// What is left of `signal` once the sine at `cycles` per sample is taken
/// out, against that sine, in dB.
fn residual_db(signal: &[f64], cycles: f64) -> f64 {
    let (mut ss, mut cc, mut sc, mut xs, mut xc) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let wave = |i: usize| (i as f64 * cycles * std::f64::consts::TAU).sin_cos();
    for (i, x) in signal.iter().enumerate() {
        let (s, c) = wave(i);
        ss += s * s;
        cc += c * c;
        sc += s * c;
        xs += x * s;
        xc += x * c;
    }
    let det = ss * cc - sc * sc;
    let (a, b) = ((xs * cc - xc * sc) / det, (xc * ss - xs * sc) / det);
    let (mut noise, mut tone) = (0.0, 0.0);
    for (i, x) in signal.iter().enumerate() {
        let (s, c) = wave(i);
        let fit = a * s + b * c;
        noise += (x - fit) * (x - fit);
        tone += fit * fit;
    }
    10.0 * (noise / tone).log10()
}

#[test]
fn a_follower_plays_the_same_sound_at_another_rate() {
    for (main_rate, other_rate) in [
        (44_100, 48_000),
        (48_000, 44_100),
        (48_000, 48_000),
        (192_000, 44_100),
        (44_100, 192_000),
    ] {
        for freq in [997.0, 10_007.0] {
            let mut pair = Pair::mono(Device::at(main_rate, 0.0), Device::at(other_rate, 0.0));
            // Past the first place, which waits for both streams to settle.
            let from = START_NS + 900_000_000;
            let mut kept = Vec::new();
            pair.run(1.2, sine(freq, main_rate), |at, out, _| {
                if at >= from {
                    kept.extend(out.iter().map(|v| f64::from(*v)));
                }
            });
            let noise = residual_db(&kept, freq / f64::from(other_rate));
            assert!(
                noise < -90.0,
                "{main_rate} -> {other_rate}, {freq} Hz: {noise} dB"
            );
        }
    }
}

#[test]
fn channels_are_fitted_to_the_followers_layout() {
    // Stereo on a 7.1 device is the case where six channels are fed nothing
    // and are not worked out: they must still be silence.
    for (from, to) in [(6, 2), (2, 8), (1, 2), (8, 6)] {
        let (layout, output) = (
            ChannelLayout::from_count(from),
            ChannelLayout::from_count(to),
        );
        // A level per channel, and what the mixer makes of one such frame.
        let level = |channel: usize| 0.1 + 0.05 * channel as f32;
        let frame: Vec<f32> = (0..from).map(level).collect();
        let mut expected = Vec::new();
        ChannelMixer::new(&layout, &output).convert(&frame, &mut expected);

        let device = Device::at(8_000, 0.0);
        let mut pair = Pair::new(device, device, layout, output);
        let mut last = vec![0.0; to];
        pair.run(
            1.2,
            |_, channel| level(channel),
            |_, out, _| {
                last.copy_from_slice(&out[out.len() - to..]);
            },
        );
        for (channel, (got, want)) in last.iter().zip(&expected).enumerate() {
            assert!(
                (got - want).abs() < 1e-4,
                "{from} -> {to}, channel {channel}: {got} for {want}"
            );
        }
    }
}

#[test]
fn drifting_clocks_are_followed_without_a_seam() {
    for ppm in [-200.0, 200.0, 500.0] {
        let main = Device::at(8_000, 0.0).jittery(2);
        let other = Device::at(8_000, ppm).jittery(2);
        let mut pair = Pair::mono(main, other);
        let (mut steps, mut last) = (Steps::default(), Heard::default());
        let mut worst_error = 0.0_f64;
        pair.run(90.0, sine(97.0, 8_000), |at, out, heard| {
            steps.take(out, 1);
            if at > START_NS + 60_000_000_000 {
                worst_error = worst_error.max(heard.error_s.abs());
            }
            last = heard;
        });
        assert_eq!(last.placements, 1, "{ppm} ppm: it lost its place");
        assert!(
            steps.largest < own_step(97.0, 8_000),
            "{ppm} ppm: a step of {}",
            steps.largest
        );
        // A follower whose clock runs fast is asked for more frames a second
        // than the main output plays: each of them moves less far.
        assert!(
            (last.correction_ppm + ppm).abs() < 60.0,
            "{ppm} ppm: {last:?}"
        );
        assert!(worst_error < 0.001, "{ppm} ppm: {worst_error} s off");
    }
}

/// How much of a tone at `cycles` per source sample the filter lets through,
/// for a point half way between two samples.
fn passed(table: &super::sinc::SincTable, cycles: f64) -> f64 {
    let mut coefficients = vec![0.0_f32; table.taps()];
    table.at(0.5, &mut coefficients);
    let (mut re, mut im) = (0.0, 0.0);
    for (tap, c) in coefficients.iter().enumerate() {
        let (s, k) = (tap as f64 * cycles * std::f64::consts::TAU).sin_cos();
        re += f64::from(*c) * k;
        im += f64::from(*c) * s;
    }
    re.hypot(im)
}

#[test]
fn the_filter_cuts_at_the_lower_rate_however_far_apart_the_two_are() {
    for (source, output) in [
        (48_000, 48_000),
        (192_000, 44_100),
        (768_000, 16_000),
        (768_000, 8_000),
    ] {
        let table = super::sinc::SincTable::new(source, output);
        let of_output = |share: f64| share * f64::from(output) / f64::from(source);
        // Kept well under half the output's rate.
        let kept = passed(&table, of_output(0.2));
        assert!(kept > 0.99, "{source} -> {output}: {kept} kept");
        // Gone above it, where the source has anything there: what is left
        // would fold back into what is heard.
        if source >= 2 * output {
            let cut = passed(&table, of_output(0.75));
            assert!(cut < 0.01, "{source} -> {output}: {cut} left");
        }
    }
    // A follower faster than the main output keeps the whole band.
    let table = super::sinc::SincTable::new(44_100, 192_000);
    assert!(passed(&table, 0.4) > 0.99);
}

/// A level that only rises tells where the follower is to a fraction of a
/// frame: what it plays is the number of the frame it is on.
fn place(frame: u64) -> f32 {
    frame as f32 / (1u32 << 23) as f32
}

/// The follower's distance behind the main output, in milliseconds, at the
/// end of each of its periods, with the time in seconds.
fn distances(pair: &mut Pair, until_s: f64) -> Vec<(f64, f64)> {
    let (rate, main, period) = (f64::from(pair.main.rate), pair.main, pair.other.period);
    let other_rate = f64::from(pair.other.rate);
    let mut seen = Vec::new();
    pair.run(
        until_s,
        |frame, _| place(frame),
        |at, out, heard| {
            // The last frame of the period against the frame the main output
            // hands over when it is played, by the true clock.
            let played_s = (at - START_NS) as f64 * 1e-9 + (period - 1) as f64 / other_rate;
            let handed_over = played_s * rate * (1.0 + main.ppm * 1e-6);
            let here = f64::from(out[out.len() - 1]) * f64::from(1u32 << 23);
            if heard.following && here > 0.0 {
                seen.push((played_s, (handed_over - here) / rate * 1e3));
            }
        },
    );
    seen
}

#[test]
fn a_delay_is_the_delay_asked_for() {
    let device = Device::at(8_000, 0.0);
    let settled = |delay_ms: u32| {
        let mut pair = Pair::mono(device, device);
        pair.cue.delay_ms = delay_ms;
        let seen = distances(&mut pair, 3.0);
        seen[seen.len() - 1].1
    };
    let closest = settled(0);
    // The main output's period of 10 ms, the fade and the slack of 5 ms
    // each, and the filter's 5 ms at this rate; the follower's own period is
    // behind its last frame, which is the one measured.
    assert!((20.0..30.0).contains(&closest), "{closest} ms");
    for delay_ms in [1, 20, 250, MAX_DELAY_MS] {
        let added = settled(delay_ms) - closest;
        assert!(
            (added - f64::from(delay_ms)).abs() < 0.2,
            "{delay_ms} ms gave {added}"
        );
    }
    // Past the longest one, the longest one.
    let added = settled(MAX_DELAY_MS * 3) - closest;
    assert!((added - f64::from(MAX_DELAY_MS)).abs() < 0.2, "{added}");
}

#[test]
fn a_changed_delay_is_faded_to() {
    let device = Device::at(8_000, 0.0);
    let mut pair = Pair::mono(device, device);
    let (mut steps, mut last) = (Steps::default(), Heard::default());
    let mut note = |_: u64, out: &[f32], heard: Heard| {
        steps.take(out, 1);
        last = heard;
    };
    pair.run(1.0, sine(97.0, 8_000), &mut note);
    pair.cue.delay_ms = 120;
    pair.run(2.0, sine(97.0, 8_000), &mut note);
    assert_eq!(last.placements, 2);
    assert!(last.following);
    assert!(steps.largest < own_step(97.0, 8_000), "{}", steps.largest);
}

#[test]
fn a_volume_change_is_a_slope() {
    let device = Device::at(8_000, 0.0);
    let mut pair = Pair::mono(device, device);
    let mut steps = Steps::default();
    let mut level = 0.0;
    pair.run(1.0, |_, _| 0.5, |_, out, _| steps.take(out, 1));
    // The fade in of a level of 0.5 over 40 frames.
    assert!(steps.largest < 0.5 / 39.0, "{}", steps.largest);
    steps.largest = 0.0;
    pair.cue.gain = 0.2;
    pair.run(
        2.0,
        |_, _| 0.5,
        |_, out, _| {
            steps.take(out, 1);
            level = out[out.len() - 1];
        },
    );
    assert!((level - 0.1).abs() < 1e-4, "{level}");
    // 0.4 less over a period of 80 frames.
    assert!(steps.largest < 0.4 / 79.0, "{}", steps.largest);
}

#[test]
fn a_main_output_that_stops_leaves_silence_and_comes_back_faded() {
    let device = Device::at(8_000, 0.0);
    let mut pair = Pair::mono(device, device);
    let (mut steps, mut silent, mut last) = (Steps::default(), 0, Heard::default());
    for round in 1..=3 {
        pair.run(
            f64::from(round) * 3.0,
            sine(97.0, 8_000),
            |_, out, heard| {
                steps.take(out, 1);
                if out.iter().all(|sample| *sample == 0.0) {
                    silent += 1;
                }
                last = heard;
            },
        );
        // Not called for a second: a device that hangs, a machine that sleeps.
        pair.main_held_until = pair.main_at + 1_000_000_000;
    }
    assert!(steps.largest < own_step(97.0, 8_000), "{}", steps.largest);
    // The 65 periods before its first place, then two holes of a second,
    // in periods of 10 ms, and nothing played twice to fill them.
    assert!((260..=280).contains(&silent), "{silent} silent periods");
    assert_eq!(last.placements, 3);
    assert!(last.following);
}

#[test]
fn a_follower_left_behind_takes_its_place_again() {
    let device = Device::at(8_000, 0.0);
    let mut pair = Pair::mono(device, device);
    let before = distances(&mut pair, 2.0);
    let nominal = before[before.len() - 1].1;
    // Its callback does not come for 300 ms.
    pair.other_held_until = pair.other_at + 300_000_000;
    let after = distances(&mut pair, 4.0);
    let (back_at, back) = after[after.len() - 1];
    assert!((back - nominal).abs() < 0.5, "{back} ms for {nominal}");
    // Back within a quarter of a second of its return, not after half a
    // minute of bent pitch.
    let returned = after
        .iter()
        .find(|(at, distance)| *at > 2.3 && (distance - nominal).abs() < 0.5)
        .map(|(at, _)| *at);
    assert!(
        returned.is_some_and(|at| at < 2.6),
        "{returned:?} of {back_at}"
    );
}

#[test]
fn late_callbacks_cost_a_wider_margin_once_and_no_pitch() {
    // Both callbacks up to 15 ms late, on periods of 10 ms.
    let main = Device::at(8_000, 0.0).jittery(15);
    let other = Device::at(8_000, 100.0).jittery(15);
    let mut pair = Pair::mono(main, other);
    let (mut steps, mut settled, mut last) = (Steps::default(), 0, Heard::default());
    pair.run(120.0, sine(97.0, 8_000), |at, out, heard| {
        steps.take(out, 1);
        if at < START_NS + 30_000_000_000 {
            settled = heard.placements;
        }
        last = heard;
    });
    assert!(steps.largest < own_step(97.0, 8_000), "{}", steps.largest);
    assert!(settled <= 5, "{settled} placements to settle");
    assert_eq!(last.placements, settled, "it went on losing its place");
    // A third of a cent at the worst, from callbacks 15 ms late.
    assert!((last.correction_ppm + 100.0).abs() < 400.0, "{last:?}");
}

#[test]
fn another_main_output_is_faded_into() {
    let main = Device::at(8_000, 0.0);
    let other = Device::at(8_000, 0.0);
    let mut pair = Pair::mono(main, other);
    let mut steps = Steps::default();
    pair.run(1.0, sine(97.0, 8_000), |_, out, _| steps.take(out, 1));

    // A new main output opens at another rate: its own tap, offered while
    // the first still plays.
    let mono = ChannelLayout::from_count(1);
    let next_main = Device::at(11_025, 0.0);
    let tap = Tap::new(next_main.rate, mono.clone());
    let mut next = Some(FollowerSource::new(tap.clone(), other.rate, &mono));
    let mut swapped_at = None;
    let mut out = vec![0.0_f32; other.period];
    while pair.now_s() < 1.5 {
        let until = pair.now_s() + 0.005;
        pair.run(until, sine(97.0, 8_000), |_, out, _| steps.take(out, 1));
        if next.is_some() && pair.follower.leave() {
            pair.source = next.take();
            pair.follower.source_changed();
            swapped_at = Some(pair.now_s());
        }
    }
    assert!(swapped_at.is_some_and(|at| at < 1.05), "{swapped_at:?}");
    // The first output is gone, the new one plays.
    pair.main = next_main;
    pair.writer = TapWriter::new(tap);
    pair.main_n = 0;
    let restart = pair.main_at;
    let mut following = false;
    for n in 0..100u64 {
        let at = restart + n * 10_000_000;
        let mut period = pair.writer.period(next_main.period, at);
        for _ in 0..next_main.period {
            period.push(sine(97.0, 11_025)(pair.source_frame, 0));
            pair.source_frame += 1;
        }
        drop(period);
        let heard = pair.follower.render(
            pair.source.as_mut(),
            &mut out,
            at + OFFSET_NS,
            pair.cue,
            |slot, v| *slot = v,
        );
        steps.take(&out, 1);
        following = heard.following;
    }
    assert!(following);
    assert!(steps.largest < own_step(97.0, 8_000), "{}", steps.largest);
}

#[test]
fn a_follower_that_does_not_read_costs_the_writer_nothing() {
    let device = Device::at(8_000, 0.0);
    let mut pair = Pair::mono(device, device);
    // The follower's callback never comes, for longer than the history is.
    pair.other_held_until = u64::MAX;
    pair.run(30.0, |frame, _| place(frame), |_, _, _| {});
    assert_eq!(pair.source_frame, 30 * 8_000);
    // And when it does, it starts from what is there now.
    pair.other_held_until = 0;
    let seen = distances(&mut pair, 31.0);
    assert!(seen[seen.len() - 1].1 < 45.0, "{:?}", seen.last());
}

#[test]
fn without_a_source_a_follower_is_silent() {
    let mut follower = Follower::new(48_000, 2);
    let mut out = [1.0_f32; 960];
    let cue = FollowCue {
        gain: 1.0,
        delay_ms: 0,
    };
    let heard = follower.render(None, &mut out, 0, cue, |slot, v| *slot = v);
    assert!(!heard.following);
    assert!(out.iter().all(|sample| *sample == 0.0));
    assert!(follower.leave());
    // A buffer that is not whole frames is silence to its last sample.
    let mut odd = [1.0_f32; 7];
    follower.render(None, &mut odd, 0, cue, |slot, v| *slot = v);
    assert_eq!(odd, [0.0; 7]);
}

fn stereo_tap() -> (Arc<Tap>, TapWriter) {
    let tap = Tap::new(8_000, ChannelLayout::from_count(2));
    (tap.clone(), TapWriter::new(tap))
}

/// Write `frames` frames whose two samples are the frame's number and its
/// negative.
fn write_numbered(writer: &mut TapWriter, first: u64, frames: usize, now_ns: u64) {
    let mut period = writer.period(frames, now_ns);
    for frame in first..first + frames as u64 {
        period.push(frame as f32);
        period.push(-(frame as f32));
    }
}

#[test]
fn a_tap_gives_back_what_was_written_until_it_is_overwritten() {
    let (tap, mut writer) = stereo_tap();
    assert_eq!(tap.stamp(), None);
    write_numbered(&mut writer, 0, 80, 7);
    assert_eq!(tap.written(), 80);
    let stamp = tap.stamp().expect("a period was written");
    assert_eq!((stamp.frames, stamp.at_ns), (80, 7));

    let mut out = [0.0_f32; 8];
    tap.read(76, &mut out).expect("the last four frames");
    assert_eq!(out, [76.0, -76.0, 77.0, -77.0, 78.0, -78.0, 79.0, -79.0]);
    assert_eq!(tap.read(77, &mut out), Err(Miss::NotYet));

    // Two seconds and more of history, then the oldest frames go.
    let mut next = 80;
    while next < 40_000 {
        write_numbered(&mut writer, next, 80, next);
        next += 80;
    }
    tap.read(next - 16_000, &mut out).expect("two seconds back");
    assert_eq!(out[0], (next - 16_000) as f32);
    assert_eq!(tap.read(0, &mut out), Err(Miss::Gone));
    assert_eq!(tap.write_size(), 80);
    assert_eq!(tap.periods(), 500);
    // A read across the place where the history wraps, in whole frames: the
    // second channel stays the second.
    tap.read(16_384 * 2 - 2, &mut out).expect("still held");
    let wrap = (16_384 * 2 - 2) as f32;
    assert_eq!(
        out,
        [
            wrap,
            -wrap,
            wrap + 1.0,
            -wrap - 1.0,
            wrap + 2.0,
            -wrap - 2.0,
            wrap + 3.0,
            -wrap - 3.0
        ]
    );

    // A period that stood out is forgotten once it is 64 periods old.
    write_numbered(&mut writer, next, 4_000, 0);
    assert_eq!(tap.write_size(), 4_000);
    for _ in 0..63 {
        write_numbered(&mut writer, 0, 80, 0);
    }
    assert_eq!(tap.write_size(), 4_000);
    write_numbered(&mut writer, 0, 80, 0);
    assert_eq!(tap.write_size(), 80);
}

#[test]
fn a_period_cut_short_is_padded_with_silence() {
    let (tap, mut writer) = stereo_tap();
    let mut period = writer.period(4, 0);
    period.push(1.0);
    period.push(2.0);
    period.push(3.0);
    drop(period);
    let mut out = [9.0_f32; 8];
    tap.read(0, &mut out).unwrap();
    assert_eq!(out, [1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    // And one that is handed too much keeps to its frames.
    let mut period = writer.period(1, 0);
    (0..6).for_each(|n| period.push(n as f32));
    drop(period);
    assert_eq!(tap.written(), 5);
}

#[test]
fn a_reader_racing_the_writer_never_takes_a_torn_frame_for_a_whole_one() {
    let (tap, mut writer) = stereo_tap();
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let (tap, stop) = (tap.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut out = [0.0_f32; 64];
            let (mut read, mut refused) = (0u64, 0u64);
            while !stop.load(Ordering::Relaxed) {
                // As far back as the history goes, where the writer is about
                // to pass.
                let Some(start) = tap.written().checked_sub(16_384) else {
                    continue;
                };
                match tap.read(start, &mut out) {
                    Ok(()) => {
                        for (i, frame) in out.chunks_exact(2).enumerate() {
                            let number = ((start + i as u64) % (1 << 20)) as f32;
                            assert_eq!(frame, [number, -number]);
                        }
                        read += 1;
                    }
                    Err(_) => refused += 1,
                }
            }
            (read, refused)
        })
    };
    let started = std::time::Instant::now();
    let mut next = 0u64;
    while started.elapsed() < std::time::Duration::from_millis(300) {
        let mut period = writer.period(64, next);
        for frame in next..next + 64 {
            let number = (frame % (1 << 20)) as f32;
            period.push(number);
            period.push(-number);
        }
        drop(period);
        next += 64;
    }
    stop.store(true, Ordering::Relaxed);
    let (read, refused) = reader.join().expect("no torn frame was accepted");
    assert!(read + refused > 0);
}

/// Counts its drops.
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn a_handoff_frees_nothing_on_the_receiving_side() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let counted = || Some(Counted(dropped.clone()));
    let (handoff, mut receiver) = Handoff::new();
    assert!(!receiver.pending());
    assert!(!receiver.adopt());
    assert!(receiver.get().is_none());

    handoff.offer(counted());
    assert!(receiver.pending());
    assert!(receiver.adopt());
    assert!(receiver.get().is_some());
    assert!(!receiver.adopt());

    // Replaced: the first one waits on the list, alive, until the control
    // side comes by.
    handoff.offer(counted());
    assert!(receiver.adopt());
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    handoff.collect();
    assert_eq!(dropped.load(Ordering::Relaxed), 1);

    // Never picked up: freed by the offer that replaces it.
    handoff.offer(counted());
    handoff.offer(None);
    assert_eq!(dropped.load(Ordering::Relaxed), 2);
    assert!(receiver.adopt());
    assert!(receiver.get().is_none());
    assert_eq!(dropped.load(Ordering::Relaxed), 2);
    handoff.collect();
    assert_eq!(dropped.load(Ordering::Relaxed), 3);

    // A receiver that goes gives back what it held; the last side to go
    // frees it.
    handoff.offer(counted());
    assert!(receiver.adopt());
    handoff.offer(counted());
    drop(receiver);
    assert_eq!(dropped.load(Ordering::Relaxed), 3);
    drop(handoff);
    assert_eq!(dropped.load(Ordering::Relaxed), 5);
}

#[test]
fn a_handoff_survives_both_sides_at_once() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let (handoff, mut receiver) = Handoff::new();
    let stop = Arc::new(AtomicBool::new(false));
    let taker = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut adopted = 0u32;
            while !stop.load(Ordering::Relaxed) {
                if receiver.adopt() {
                    adopted += 1;
                }
            }
            adopted
        })
    };
    const OFFERS: usize = 20_000;
    for _ in 0..OFFERS {
        handoff.offer(Some(Counted(dropped.clone())));
    }
    stop.store(true, Ordering::Relaxed);
    taker.join().unwrap();
    drop(handoff);
    assert_eq!(dropped.load(Ordering::Relaxed), OFFERS);
}

#[test]
fn stored_choices_are_read_as_hostile() {
    for junk in [
        "",
        "null",
        "{}",
        "[1, 2]",
        "[{\"name\": \"no id\"}]",
        "{\"id\":",
    ] {
        assert_eq!(Choices::parse(junk), Choices::default(), "{junk}");
    }
    let stored = r#"[
        {"id": "a", "name": "A", "selected": true, "volume": 250, "delay_ms": 99999},
        {"id": "a", "name": "again", "selected": false},
        {"id": "", "selected": true},
        {"id": "b", "selected": true},
        {"id": "c", "selected": true},
        {"id": "d", "selected": true, "volume": 40},
        {"id": "e"}
    ]"#;
    let choices = Choices::parse(stored);
    let ids: Vec<&str> = choices.all().iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "d", "e"]);
    let a = choices.get("a").unwrap();
    assert_eq!(
        (a.name.as_str(), a.volume, a.delay_ms),
        ("A", 100, MAX_DELAY_MS)
    );
    // No more than three play, and the fourth keeps its volume.
    assert_eq!(choices.selected().count(), MAX_OUTPUTS);
    let d = choices.get("d").unwrap();
    assert_eq!((d.selected, d.volume), (false, 40));
    assert_eq!(choices.get("e").unwrap().volume, 100);
    assert_eq!(Choices::parse(&choices.to_json()), choices);
}

#[test]
fn a_stored_value_out_of_range_or_a_damaged_entry_loses_no_other_device() {
    // Numbers no `u8` or `u32` holds, a volume that is not a number, an
    // entry that is not a device: each is brought back in or left out, and
    // the devices around it keep their volume and delay.
    let stored = r#"[
        {"id": "a", "selected": true, "volume": 35, "delay_ms": 120},
        {"id": "b", "volume": 256, "delay_ms": -40},
        {"id": "c", "volume": -3, "delay_ms": 4294967296},
        {"id": "d", "volume": "loud"},
        "not a device",
        {"id": "e", "volume": 99.6, "delay_ms": 250.4},
        {"id": "f", "volume": 1e30, "delay_ms": 1e30}
    ]"#;
    let choices = Choices::parse(stored);
    let read: Vec<(&str, u8, u32)> = choices
        .all()
        .iter()
        .map(|c| (c.id.as_str(), c.volume, c.delay_ms))
        .collect();
    assert_eq!(
        read,
        [
            ("a", 35, 120),
            ("b", 100, 0),
            ("c", 0, MAX_DELAY_MS),
            ("e", 100, 250),
            ("f", 100, MAX_DELAY_MS),
        ]
    );
    assert!(choices.get("a").unwrap().selected);
}

#[test]
fn a_device_keeps_its_volume_and_delay_while_deselected() {
    let mut choices = Choices::default();
    let select = Change {
        selected: Some(true),
        ..Change::default()
    };
    choices.change("cable", "Cable", select).unwrap();
    let tuned = Change {
        volume: Some(35),
        delay_ms: Some(120),
        ..Change::default()
    };
    choices.change("cable", "", tuned).unwrap();
    let off = Change {
        selected: Some(false),
        ..Change::default()
    };
    choices.change("cable", "Cable (renamed)", off).unwrap();
    let cable = choices.get("cable").unwrap();
    assert_eq!(
        (
            cable.name.as_str(),
            cable.selected,
            cable.volume,
            cable.delay_ms
        ),
        ("Cable (renamed)", false, 35, 120)
    );
    assert!((cable.gain() - 0.35).abs() < 1e-6);
    // A device adjusted before it was ever selected is remembered too.
    choices.change("tv", "TV", tuned).unwrap();
    assert!(!choices.get("tv").unwrap().selected);

    assert_eq!(choices.change("", "x", select), Err(Refused::BadDevice));
    for id in ["one", "two", "three"] {
        choices.change(id, id, select).unwrap();
    }
    assert_eq!(choices.change("cable", "", select), Err(Refused::TooMany));
    // One already selected can still be adjusted, or selected again.
    choices.change("one", "", select).unwrap();
    choices.change("one", "", tuned).unwrap();
    assert_eq!(choices.selected().count(), MAX_OUTPUTS);
}

#[test]
fn only_selected_devices_play_and_never_the_main_one_twice() {
    let choices = Choices::parse(
        r#"[{"id": "cable", "selected": true}, {"id": "speakers", "selected": true},
            {"id": "tv", "selected": false}]"#,
    );
    let wanted = |enabled, blocked, main| -> Vec<(String, Wanted)> {
        plan(enabled, blocked, main, &choices)
            .into_iter()
            .map(|(choice, wanted)| (choice.id.clone(), wanted))
            .collect()
    };
    assert!(wanted(false, None, None).is_empty());
    assert!(wanted(true, Some(Blocked::Exclusive), None).is_empty());
    assert!(wanted(true, Some(Blocked::Dop), Some("cable")).is_empty());
    assert_eq!(
        wanted(true, None, Some("headphones")),
        [
            ("cable".to_string(), Wanted::Open),
            ("speakers".to_string(), Wanted::Open)
        ]
    );
    assert_eq!(
        wanted(true, None, Some("speakers")),
        [
            ("cable".to_string(), Wanted::Open),
            ("speakers".to_string(), Wanted::SameAsMain)
        ]
    );
}

/// Four hours of two clocks 200 ppm apart, with callbacks up to 2 ms late.
/// Long: `cargo test --release -p waveflow-core fan_out -- --ignored`.
#[test]
#[ignore = "long"]
fn hours_of_drift_are_followed_from_one_place() {
    for ppm in [200.0, -200.0] {
        let main = Device::at(8_000, 0.0).jittery(2);
        let other = Device::at(8_000, ppm).jittery(2);
        let mut pair = Pair::mono(main, other);
        let (mut steps, mut last) = (Steps::default(), Heard::default());
        let (mut worst, mut low, mut high) = (0.0_f64, f64::MAX, f64::MIN);
        pair.run(4.0 * 3600.0, sine(97.0, 8_000), |at, out, heard| {
            steps.take(out, 1);
            if at > START_NS + 60_000_000_000 {
                worst = worst.max(heard.error_s.abs());
                low = low.min(heard.correction_ppm);
                high = high.max(heard.correction_ppm);
            }
            last = heard;
        });
        println!(
            "{ppm} ppm, 4 h: off by {:.3} ms at worst, correction {low:.0} to {high:.0} ppm",
            worst * 1e3
        );
        assert_eq!(last.placements, 1);
        assert!(steps.largest < own_step(97.0, 8_000));
        assert!(worst < 0.001);
        assert!(low > -ppm - 150.0 && high < -ppm + 150.0);
    }
}

/// What a follower and the copy cost, as a share of one core. A measure, not
/// a check: `cargo test --release -p waveflow-core fan_out -- --ignored --nocapture`.
#[test]
#[ignore = "measure"]
fn the_cost_of_a_follower() {
    for (main_rate, other_rate, channels) in [
        (48_000, 48_000, 2),
        (44_100, 48_000, 2),
        (192_000, 48_000, 2),
        (48_000, 192_000, 2),
        (48_000, 48_000, 8),
        (96_000, 96_000, 8),
    ] {
        let layout = ChannelLayout::from_count(channels);
        let (main, other) = (Device::at(main_rate, 0.0), Device::at(other_rate, 50.0));
        let mut pair = Pair::new(main, other, layout.clone(), layout);
        pair.run(2.0, |_, _| 0.1, |_, _, _| {});
        let (mut follow, mut copy, mut worst) = (0.0_f64, 0.0_f64, 0.0_f64);
        let mut out = vec![0.0_f32; other.period * channels];
        const PERIODS: u32 = 1_000;
        for _ in 0..PERIODS {
            let started = std::time::Instant::now();
            let mut period = pair.writer.period(main.period, pair.main_at);
            (0..main.period * channels).for_each(|_| period.push(0.1));
            drop(period);
            copy += started.elapsed().as_secs_f64();
            pair.main_at += 10_000_000;
            let started = std::time::Instant::now();
            pair.follower.render(
                pair.source.as_mut(),
                &mut out,
                pair.main_at - 5_000_000,
                pair.cue,
                |slot, v| *slot = v,
            );
            let took = started.elapsed().as_secs_f64();
            worst = worst.max(took);
            follow += took;
        }
        let share = |spent: f64| spent / (f64::from(PERIODS) * 0.01) * 100.0;
        println!(
            "{main_rate} -> {other_rate}, {channels} ch: follower {:.3} % (worst period {:.0} us), copy {:.4} %",
            share(follow),
            worst * 1e6,
            share(copy)
        );
    }
}

#[test]
fn irregular_callbacks_are_followed_from_one_place() {
    // What two shared-mode streams on virtual drivers were measured to do:
    // callbacks up to 20 ms apart, sometimes two at once, each asking for
    // what its clock played meanwhile.
    for (ppm, late_ms) in [(0.0, 10), (80.0, 25), (-150.0, 25)] {
        let main = Device::at(8_000, 0.0).irregular(late_ms);
        let other = Device::at(8_000, ppm).irregular(late_ms);
        let mut pair = Pair::mono(main, other);
        let (mut steps, mut last, mut settled) = (Steps::default(), Heard::default(), 0);
        let (mut silent, mut worst) = (0u32, 0.0_f64);
        pair.run(180.0, sine(97.0, 8_000), |at, out, heard| {
            steps.take(out, 1);
            if at < START_NS + 20_000_000_000 {
                settled = heard.placements;
            } else {
                silent += u32::from(out.contains(&0.0));
                worst = worst.max(heard.correction_ppm.abs());
            }
            last = heard;
        });
        println!(
            "{ppm} ppm, up to {late_ms} ms late: {} placements ({settled} in 20 s), {silent} periods with a hole after that, correction {:.0} ppm (worst {worst:.0})",
            last.placements, last.correction_ppm
        );
        assert!(settled <= 6, "{ppm} ppm: {settled} placements to settle");
        assert_eq!(
            last.placements, settled,
            "{ppm} ppm: it went on losing its place"
        );
        assert_eq!(silent, 0, "{ppm} ppm: holes once settled");
        assert!(steps.largest < own_step(97.0, 8_000), "{}", steps.largest);
        assert!(
            (last.correction_ppm + ppm).abs() < 300.0,
            "{ppm} ppm: {last:?}"
        );
    }
}

#[test]
fn a_stream_that_starts_by_filling_its_buffer_is_not_followed_from_that_far() {
    // A shared-mode stream's first callback asks for its whole buffer, 150 ms
    // of it on a virtual cable, and never again for more than a period.
    let quick = Device::at(8_000, 0.0);
    let filled = Device {
        first_fill: Some(1_200),
        ..quick
    };
    for (main, other, what) in [
        (quick, filled, "the follower's"),
        (filled, quick, "the main output's"),
    ] {
        let mut pair = Pair::mono(main, other);
        let mut last = Heard::default();
        pair.run(3.0, |_, _| 0.1, |_, _, heard| last = heard);
        assert!(
            (0.02..0.045).contains(&last.distance_s),
            "{what} first fill: a distance of {} s",
            last.distance_s
        );
        // And from its first place: without the wait it would start that far
        // behind and skip closer a second and a half later.
        assert_eq!(last.placements, 1, "{what} first fill");
    }
}

/// The distance a follower holds and the places it has taken by the time
/// the clock reads `until_s`.
fn watch(pair: &mut Pair, until_s: f64) -> (f64, u32) {
    let mut last = Heard::default();
    pair.run(until_s, |_, _| 0.1, |_, _, heard| last = heard);
    (last.distance_s, last.placements)
}

/// Two shared-mode streams with a device buffer of 150 ms: after a while
/// without a callback, the next one asks for what the clock played, up to
/// the whole buffer, and the rest is lost.
fn buffered() -> Device {
    Device {
        buffer: 1_200,
        ..Device::at(8_000, 0.0).irregular(10)
    }
}

#[test]
fn a_stop_of_either_side_costs_no_distance_once_it_is_over() {
    // Under the distance held, between it and what counts as stopped, past
    // that, past the device buffer, and past the whole history.
    for stop_ms in [50, 120, 180, 300, 2_900] {
        for stopped in ["the follower", "the main output"] {
            let mut pair = Pair::mono(buffered(), buffered());
            let (before, _) = watch(&mut pair, 3.0);
            let stop = stop_ms * 1_000_000;
            if stopped == "the follower" {
                pair.other_held_until = pair.other_at + stop;
            } else {
                pair.main_held_until = pair.main_at + stop;
            }
            // Back at what it needs within a few seconds, and there to stay.
            let (held, places) = watch(&mut pair, 11.0);
            let (later, places_later) = watch(&mut pair, 20.0);
            assert!(
                (held - before).abs() < 0.012,
                "{stopped} stopped {stop_ms} ms: {before} s before, {held} s after"
            );
            assert_eq!(
                (later, places_later),
                (held, places),
                "{stopped} stopped {stop_ms} ms: it went on moving"
            );
            assert!(
                places <= 3,
                "{stopped} stopped {stop_ms} ms: {places} places"
            );
        }
    }
}

#[test]
fn a_side_that_keeps_stopping_does_not_make_it_swing() {
    // Every 5 s, twelve times over: this output not called for 300 ms, the
    // main output stopped for 300 ms, and the main output 60 ms late, which
    // is lateness and not a stop.
    for (stopped, stop_ms) in [
        ("the follower", 300),
        ("the main output", 300),
        ("the main output", 60),
    ] {
        let mut pair = Pair::mono(buffered(), buffered());
        let (before, _) = watch(&mut pair, 3.0);
        let (mut places, mut held) = (Vec::new(), 0.0);
        for round in 0..12 {
            let stop = stop_ms * 1_000_000;
            if stopped == "the follower" {
                pair.other_held_until = pair.other_at + stop;
            } else {
                pair.main_held_until = pair.main_at + stop;
            }
            let (distance, taken) = watch(&mut pair, 8.0 + 5.0 * f64::from(round));
            places.push(taken);
            held = distance;
        }
        let last_six = places[11] - places[5];
        println!("{stopped}, {stop_ms} ms every 5 s: places {places:?}, {before} s then {held} s");
        if stop_ms == 60 {
            // The slack is widened until it covers them, and from there
            // they cost nothing: no place, and the margin they call for.
            assert_eq!(last_six, 0, "{stopped}, {stop_ms} ms: {places:?}");
            assert!(held > before + 0.03 && held < before + 0.09, "{held}");
        } else {
            // A stop is answered once and given back once, and leaves
            // nothing behind: neither a third place nor a wider margin.
            assert!(last_six <= 12, "{stopped}, {stop_ms} ms: {places:?}");
            assert!(
                (held - before).abs() < 0.012,
                "{stopped}, {stop_ms} ms: {before} s before, {held} s after twelve"
            );
        }
    }
}

#[test]
fn ordinary_playback_never_takes_a_closer_place() {
    // Irregular drivers, drifting clocks, a delay: the sizes move what is
    // needed by a period or two, never by enough to come closer.
    for (ppm, late_ms, delay_ms) in [(0.0, 10, 0), (120.0, 25, 0), (-80.0, 25, 300)] {
        let main = Device::at(8_000, 0.0).irregular(late_ms);
        let other = Device::at(8_000, ppm).irregular(late_ms);
        let mut pair = Pair::mono(main, other);
        pair.cue.delay_ms = delay_ms;
        let (first, places) = watch(&mut pair, 20.0);
        let (held, places_later) = watch(&mut pair, 300.0);
        assert_eq!(
            (held, places_later),
            (first, places),
            "{ppm} ppm, {late_ms} ms late, a delay of {delay_ms} ms"
        );
    }
}

#[test]
fn a_delay_that_changes_moves_it_once() {
    let mut pair = Pair::mono(buffered(), buffered());
    let (before, places) = watch(&mut pair, 5.0);
    for (delay_ms, until_s) in [(400, 12.0), (20, 19.0), (0, 26.0)] {
        pair.cue.delay_ms = delay_ms;
        let (held, _) = watch(&mut pair, until_s);
        let asked = f64::from(delay_ms) * 1e-3;
        assert!(
            (held - before - asked).abs() < 0.012,
            "a delay of {delay_ms} ms: {held} s held, {before} s without"
        );
    }
    let (_, places_after) = watch(&mut pair, 40.0);
    assert_eq!(places_after, places + 3);
}

#[test]
fn a_main_output_that_ended_is_left_for_the_next_one() {
    // The main output plays, then is never called again: the stream was
    // replaced. Whatever the two rates and the follower's period, it must
    // end up holding no place in that history, or the next one is never
    // taken and the added output stays silent.
    let mut stuck = Vec::new();
    for (main_rate, rate, period, ppm) in [
        (48_000, 48_000, 480, 0.0),
        (48_000, 44_100, 441, 0.0),
        (44_100, 48_000, 480, 120.0),
        (48_000, 48_000, 64, 0.0),
        (48_000, 48_000, 128, -150.0),
        (44_100, 48_000, 128, 80.0),
        (48_000, 96_000, 256, 0.0),
        (48_000, 44_100, 100, 150.0),
        (96_000, 48_000, 96, 0.0),
        (48_000, 8_000, 80, 0.0),
    ] {
        for stop_ms in [2_000u64, 2_003, 2_007, 2_011] {
            let other = Device {
                period,
                ..Device::at(rate, ppm)
            };
            let mut pair = Pair::mono(Device::at(main_rate, 0.0), other);
            pair.run(stop_ms as f64 * 1e-3, sine(97.0, main_rate), |_, _, _| {});
            pair.main_held_until = u64::MAX;
            let mut left = false;
            while pair.now_s() < 4.0 && !left {
                let until = pair.now_s() + 0.005;
                pair.run(until, sine(97.0, main_rate), |_, _, _| {});
                left = pair.follower.leave();
            }
            if !left {
                stuck.push((main_rate, rate, period, ppm, stop_ms));
            }
        }
    }
    assert!(stuck.is_empty(), "never left: {stuck:?}");
}

#[test]
fn a_history_that_ran_out_unannounced_is_left_for_the_next_one() {
    // The main output stops halfway through publishing a stamp, and never
    // writes again: the follower is not told where the main output is, so
    // it does not see the end of the history coming and has no time to fade
    // out of it. Silent all the same, it must hold no place there, or the
    // next main output's history is never taken.
    let mut pair = Pair::mono(Device::at(48_000, 0.0), Device::at(44_100, 0.0));
    let mut following = false;
    pair.run(2.0, sine(97.0, 48_000), |_, _, heard| {
        following = heard.following
    });
    assert!(following);
    pair.tap.tear_stamp();
    pair.main_held_until = u64::MAX;
    let mut last = Vec::new();
    pair.run(2.5, sine(97.0, 48_000), |_, out, heard| {
        following = heard.following;
        last = out.to_vec();
    });
    assert!(!following && last.iter().all(|v| *v == 0.0));
    // The next main output is there: asked to leave, it has left.
    pair.follower.leave();
    pair.run(2.6, sine(97.0, 48_000), |_, _, _| {});
    assert!(
        pair.follower.leave(),
        "still holds a place in a history that ended"
    );
}
