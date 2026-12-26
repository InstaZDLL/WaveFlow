use super::super::Preamp;
use super::*;

const RATES: [f64; 3] = [44_100.0, 96_000.0, 192_000.0];
const KINDS: [FilterKind; 3] = [
    FilterKind::Peaking,
    FilterKind::LowShelf,
    FilterKind::HighShelf,
];

/// The loudest sample, all of them being numbers: `f32::max` passes over one
/// that is not.
fn loudest(buf: &[f32]) -> f32 {
    assert!(buf.iter().all(|x| x.is_finite()));
    buf.iter().fold(0.0, |m, x| m.max(x.abs()))
}

fn filter(kind: FilterKind, freq_hz: f64, gain_db: f64, q: f64) -> EqFilter {
    EqFilter {
        enabled: true,
        kind,
        freq_hz,
        gain_db,
        q,
    }
}

/// A setting with no preamp, so that only the filters are measured.
fn bare(filters: Vec<EqFilter>) -> ParametricEq {
    ParametricEq {
        preamp: Preamp {
            auto: false,
            db: 0.0,
        },
        filters,
    }
}

/// The gain in dB a cookbook filter has at `freq`, from its analogue
/// prototype under the bilinear transform: nothing of the coefficients the
/// chain uses.
fn theory_db(f: &EqFilter, rate: f64, freq: f64) -> f64 {
    let warp = |hz: f64| (PI * hz / rate).tan();
    prototype_db(f, warp(freq) / warp(f.freq_hz))
}

/// The gain in dB of the analogue prototype of `f` at `s` times its own
/// frequency. The Q is the digital one, which the cookbook applies as it is.
fn prototype_db(f: &EqFilter, s: f64) -> f64 {
    let a = 10f64.powf(f.gain_db / 40.0);
    let modulus = |re: f64, im: f64| re * re + im * im;
    let (num, den) = match f.kind {
        FilterKind::Peaking => (
            modulus(1.0 - s * s, s * a / f.q),
            modulus(1.0 - s * s, s / (a * f.q)),
        ),
        FilterKind::LowShelf => (
            a * a * modulus(a - s * s, a.sqrt() / f.q * s),
            modulus(1.0 - a * s * s, a.sqrt() / f.q * s),
        ),
        FilterKind::HighShelf => (
            a * a * modulus(1.0 - a * s * s, a.sqrt() / f.q * s),
            modulus(a - s * s, a.sqrt() / f.q * s),
        ),
    };
    10.0 * (num / den).log10()
}

/// The gain the chain really applies to a tone, in dB: a sine through it,
/// its level read once it has settled, by correlation with the tone.
fn measured_db(setting: &ParametricEq, rate: f64, freq: f64) -> f64 {
    let mut chain = Chain::new(setting, rate, 1);
    let settle = (rate * 0.25) as usize;
    // A whole number of periods, so the correlation has no leakage.
    let periods = (freq * 0.1).ceil().max(4.0);
    let window = (periods * rate / freq).round();
    let freq = periods * rate / window;
    let mut buf: Vec<f32> = (0..settle + window as usize)
        .map(|n| (0.02 * (2.0 * PI * freq * n as f64 / rate).sin()) as f32)
        .collect();
    chain.process(&mut buf);
    let (mut re, mut im) = (0.0, 0.0);
    for (n, sample) in buf.iter().enumerate().skip(settle) {
        let w = 2.0 * PI * freq * n as f64 / rate;
        re += f64::from(*sample) * w.cos();
        im += f64::from(*sample) * w.sin();
    }
    20.0 * ((re * re + im * im).sqrt() * 2.0 / window / 0.02).log10()
}

/// Every type at every rate, measured on a signal, against the theory.
#[test]
fn each_type_does_to_a_tone_what_its_prototype_says() {
    let mut worst = 0.0_f64;
    for rate in RATES {
        for kind in KINDS {
            for (freq, gain, q) in [(40.0, 9.0, 0.7), (1000.0, -12.0, 2.0), (12_000.0, 6.0, 1.0)] {
                let f = filter(kind, freq, gain, q);
                for tone in [25.0, 40.0, 200.0, 1000.0, 1500.0, 12_000.0, 18_000.0] {
                    let theory = theory_db(&f, rate, tone);
                    let measured = measured_db(&bare(vec![f]), rate, tone);
                    worst = worst.max((theory - measured).abs());
                    assert!(
                        (theory - measured).abs() < 0.02,
                        "{kind:?} {freq} Hz at {rate}: {measured} dB for {theory} at {tone} Hz"
                    );
                }
            }
        }
    }
    println!("worst distance from the theory: {worst:.5} dB");
}

/// The curve on screen is the one that is heard, down to the filters `f32`
/// coefficients cannot hold.
#[test]
fn the_response_drawn_is_the_theory() {
    for rate in RATES {
        for kind in KINDS {
            for q in [0.1, 0.7, 30.0] {
                let f = filter(kind, 20.0, 12.0, q);
                for (freq, gain) in response(&bare(vec![f]), rate).points {
                    let theory = theory_db(&f, rate, freq);
                    assert!(
                        (gain - theory).abs() < 1e-3,
                        "{kind:?} Q {q} at {rate}, {freq} Hz: {gain} for {theory}"
                    );
                }
            }
        }
    }
}

/// The corners of the bounds, at rates low enough for the frequency to be
/// over Nyquist, on a full-scale signal: bounded, and stable. The narrowest
/// shelves ring far over their gain, which the preamp has to cover.
#[test]
fn no_setting_in_bounds_runs_away() {
    for rate in [8_000.0, 22_050.0, 44_100.0, 48_000.0, 768_000.0] {
        for kind in KINDS {
            for freq in [10.0, 4_000.0, 20_000.0, 22_049.0, 22_050.0, 24_000.0] {
                for gain in [-30.0, 30.0] {
                    for q in [0.1, 30.0] {
                        let mut chain =
                            Chain::new(&bare(vec![filter(kind, freq, gain, q)]), rate, 1);
                        let mut seed = 1_u32;
                        let mut noise: Vec<f32> = (0..4096)
                            .map(|_| {
                                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                                if seed >> 31 == 0 {
                                    1.0
                                } else {
                                    -1.0
                                }
                            })
                            .collect();
                        chain.process(&mut noise);
                        let loudest = loudest(&noise);
                        let case = format!("{kind:?} {freq} Hz {gain} dB Q {q} at {rate}");
                        assert!(loudest < 1_000.0, "{case}: {loudest}");
                        // Both poles inside the unit circle: whatever it
                        // rings with dies away.
                        for c in &chain.stages {
                            assert!(c.a2.abs() < 1.0 && c.a1.abs() < 1.0 + c.a2, "{case}: {c:?}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_shelf_over_the_band_is_its_limit() {
    let at = |kind| response(&bare(vec![filter(kind, 24_000.0, 6.0, 0.7)]), 44_100.0);
    for (freq, gain) in at(FilterKind::LowShelf).points {
        assert!((gain - 6.0).abs() < 1e-9, "{gain} at {freq}");
    }
    for kind in [FilterKind::HighShelf, FilterKind::Peaking] {
        assert!(at(kind).points.iter().all(|&(_, gain)| gain == 0.0));
    }
}

#[test]
fn an_empty_setting_leaves_every_bit_alone() {
    let buf: Vec<f32> = (0..999).map(|n| (n as f32 * 0.37).sin()).collect();
    let mut flat = filter(FilterKind::LowShelf, 100.0, 0.0, 0.7);
    let mut off = filter(FilterKind::Peaking, 100.0, 9.0, 1.0);
    off.enabled = false;
    for setting in [
        ParametricEq::default(),
        ParametricEq {
            filters: vec![off],
            ..Default::default()
        },
        // A filter at 0 dB is there without doing anything.
        ParametricEq {
            filters: vec![flat, {
                flat.kind = FilterKind::Peaking;
                flat
            }],
            ..Default::default()
        },
    ] {
        let mut out = buf.clone();
        Chain::new(&setting, 44_100.0, 3).process(&mut out);
        assert_eq!(out, buf);
    }
}

#[test]
fn each_channel_has_its_own_memory() {
    let setting = bare(vec![filter(FilterKind::Peaking, 500.0, 12.0, 4.0)]);
    let tone: Vec<f32> = (0..2000).map(|n| (n as f32 * 0.07).sin() * 0.2).collect();
    let mut alone = tone.clone();
    Chain::new(&setting, 48_000.0, 1).process(&mut alone);
    // The tone on the fourth of six channels, silence on the others.
    let mut six = vec![0.0_f32; tone.len() * 6];
    for (frame, x) in six.chunks_exact_mut(6).zip(&tone) {
        frame[3] = *x;
    }
    Chain::new(&setting, 48_000.0, 6).process(&mut six);
    for (frame, x) in six.chunks_exact(6).zip(&alone) {
        assert_eq!(frame, [0.0, 0.0, 0.0, *x, 0.0, 0.0]);
    }
}

#[test]
fn the_automatic_preamp_covers_the_peak_and_its_margin() {
    let mut setting = bare(vec![
        filter(FilterKind::Peaking, 1000.0, 6.0, 1.0),
        filter(FilterKind::Peaking, 1000.0, 3.0, 1.0),
    ]);
    setting.preamp.auto = true;
    let read = response(&setting, 44_100.0);
    assert!((read.preamp_db + 10.0).abs() < 1e-6, "{}", read.preamp_db);
    assert_eq!(read.over_db, 0.0);
    // The narrowest bell there is, between two points of the sweep.
    setting.filters = vec![filter(FilterKind::Peaking, 1234.5, 20.0, 30.0)];
    let read = response(&setting, 44_100.0);
    assert!((read.preamp_db + 21.0).abs() < 1e-6, "{}", read.preamp_db);
    // Cuts ask for nothing.
    setting.filters = vec![filter(FilterKind::LowShelf, 100.0, -9.0, 0.7)];
    assert_eq!(response(&setting, 44_100.0).preamp_db, 0.0);
}

/// Next to the Nyquist frequency as next to zero, where the terms of a
/// response cancel.
#[test]
fn a_filter_at_the_end_of_the_band_is_read_as_it_is() {
    for rate in [44_100.0, 48_000.0] {
        for under in [2.5, 5.0, 50.0, 500.0] {
            let at = rate * 0.5 - under;
            for kind in KINDS {
                for (gain, q) in [(-12.0, 30.0), (12.0, 30.0), (-30.0, 0.1), (30.0, 0.7)] {
                    let f = filter(kind, at, gain, q);
                    if at >= rate * 0.4999 || at > super::super::FREQ_HZ.1 {
                        continue;
                    }
                    let filters: Vec<Biquad> =
                        stages(&bare(vec![f]), rate).map(|(_, b)| b).collect();
                    for off in [-20.0, -1.0, 0.0, 1.0] {
                        let freq = at + off;
                        let read = gains_db(&filters, rate, std::iter::once(freq))[0];
                        let theory = theory_db(&f, rate, freq);
                        assert!(
                            (read - theory).abs() < 1e-2,
                            "{kind:?} {at} Hz {gain} dB Q {q} at {rate}: {read} for {theory} at {freq}"
                        );
                    }
                }
            }
        }
    }
    // Both read as a boost of over 2,900 dB, which muted everything.
    for (freq, gain, rate, preamp) in [
        (23_995.0, -12.0, 48_000.0, 0.0),
        (22_040.0, 12.0, 44_100.0, -13.0),
    ] {
        let mut setting = bare(vec![filter(FilterKind::Peaking, freq, gain, 30.0)]);
        setting.preamp.auto = true;
        let read = response(&setting, rate).preamp_db;
        assert!((read - preamp).abs() < 1e-3, "{freq} Hz: {read}");
    }
}

/// A shelf of high Q rings beside its own frequency, not at it.
#[test]
fn the_ring_of_a_narrow_shelf_is_found_and_drawn() {
    use FilterKind::{HighShelf, LowShelf};
    for (kind, freq, ring, height) in [
        (LowShelf, 22_000.0, 21_979.34, 39.04),
        (LowShelf, 1_000.0, 708.2, 39.04),
        (HighShelf, 19_000.0, 19_875.0, 39.04),
    ] {
        let mut setting = bare(vec![filter(kind, freq, 12.0, 30.0)]);
        setting.preamp.auto = true;
        let read = response(&setting, 44_100.0);
        assert!(
            (read.preamp_db + height + TRANSIENT_MARGIN_DB).abs() < 0.01,
            "{freq} Hz: {}",
            read.preamp_db
        );
        if ring < 20_000.0 {
            let (at, top) = read
                .points
                .into_iter()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap();
            assert!((at - ring).abs() < 0.5, "drawn at {at} Hz");
            assert!((top - height).abs() < 0.01, "drawn at {top} dB");
        }
    }
}

/// Any setting in bounds, its highest gain against a very fine sweep of the
/// analogue prototypes.
#[test]
fn the_highest_gain_is_the_one_a_dense_sweep_finds() {
    const CASES: usize = 80;
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let (mut under, mut over) = (0.0_f64, 0.0_f64);
    for case in 0..CASES {
        let rate = [32_000.0, 44_100.0, 48_000.0, 192_000.0][case % 4];
        let count = 1 + (random() * 6.0) as usize;
        let near = 10f64.powf(1.0 + 3.38 * random());
        let filters: Vec<EqFilter> = (0..count)
            .map(|_| {
                // Every other setting has its filters on top of one another,
                // where a crest is the work of several.
                let freq = if case % 2 == 0 {
                    near * (0.97 + 0.06 * random())
                } else {
                    10f64.powf(1.0 + 3.38 * random())
                };
                filter(
                    KINDS[(random() * 3.0) as usize],
                    freq.clamp(10.0, 24_000.0_f64.min(rate * 0.4998)),
                    60.0 * random() - 30.0,
                    10f64.powf(-1.0 + 2.477 * random()),
                )
            })
            .collect();
        // On the logarithm of the warped frequency, where every filter is
        // as wide wherever it is, and far enough to stand for both ends.
        let warped: Vec<f64> = filters
            .iter()
            .map(|f| (PI * f.freq_hz / rate).tan())
            .collect();
        let (low, high) = (1e-7_f64.ln(), 1e7_f64.ln());
        let points = 80_000;
        let swept = (0..=points)
            .map(|i| (low + (high - low) * f64::from(i) / f64::from(points)).exp())
            .map(|t| {
                filters
                    .iter()
                    .zip(&warped)
                    .map(|(f, own)| prototype_db(f, t / own))
                    .sum::<f64>()
            })
            .fold(f64::NEG_INFINITY, f64::max);
        let read = peak_db(&bare(filters.clone()), rate);
        under = under.max(swept - read);
        over = over.max(read - swept);
        assert!(
            swept - read < 0.01 && read - swept < 0.1,
            "{read} for {swept} at {rate}: {filters:?}"
        );
    }
    println!("under the sweep by {under:.5} dB at most, over it by {over:.5}");
}

#[test]
fn a_preamp_set_by_hand_counts_what_the_filters_cut() {
    // A low shelf over everything the rate carries: 12 dB down everywhere.
    let mut setting = bare(vec![filter(FilterKind::LowShelf, 24_000.0, -12.0, 0.7)]);
    setting.preamp.db = 6.0;
    assert_eq!(response(&setting, 44_100.0).over_db, 0.0);
    setting.preamp.db = 12.0;
    setting.filters[0].gain_db = -9.0;
    let over = response(&setting, 44_100.0).over_db;
    assert!((over - 3.0).abs() < 1e-6, "{over}");
}

#[test]
fn a_preamp_set_by_hand_says_when_it_is_not_enough() {
    let mut setting = bare(vec![filter(FilterKind::Peaking, 1000.0, 6.0, 1.0)]);
    let over = |s: &ParametricEq| response(s, 44_100.0).over_db;
    assert!((over(&setting) - 6.0).abs() < 1e-6);
    setting.preamp.db = -6.0;
    assert_eq!(over(&setting), 0.0);
    setting.filters.clear();
    setting.preamp.db = 3.0;
    assert_eq!(over(&setting), 3.0);
}

/// A tone through a chain replaced by another: how far the filter that was
/// kept strays from what it played.
#[test]
fn a_filter_that_stays_goes_on_where_it_was() {
    let kept = filter(FilterKind::Peaking, 30.0, 12.0, 8.0);
    let other = filter(FilterKind::Peaking, 5000.0, 0.0, 1.0);
    let tone: Vec<f32> = (0..88_200)
        .map(|n| (0.05 * (2.0 * PI * 30.0 * n as f64 / 44_100.0).sin()) as f32)
        .collect();
    let mut steady = tone.clone();
    Chain::new(&bare(vec![kept]), 44_100.0, 1).process(&mut steady);

    // A filter added before it, after it, on both sides.
    for filters in [
        vec![other, kept],
        vec![kept, other],
        vec![other, kept, other],
    ] {
        let mut buf = tone.clone();
        let (before, after) = buf.split_at_mut(44_100);
        let mut playing = Chain::new(&bare(vec![kept]), 44_100.0, 1);
        playing.process(before);
        let mut next = Chain::new(&bare(filters), 44_100.0, 1);
        next.take_over(&playing);
        next.process(after);
        for (n, (a, b)) in buf.iter().zip(&steady).enumerate() {
            assert!((a - b).abs() < 1e-6, "sample {n}: {a} for {b}");
        }
    }
}

/// A second filter takes the automatic preamp 12 dB down, and gives them
/// back when it goes: what the first one remembers is at the level of
/// before. Left there, a tone at 0.9 came out at 1.24.
#[test]
fn a_new_preamp_does_not_leave_the_old_level_in_a_filter() {
    let bell = filter(FilterKind::Peaking, 30.0, 12.0, 8.0);
    let automatic = |count| {
        let mut setting = bare(vec![bell; count]);
        setting.preamp.auto = true;
        setting
    };
    for (from, to) in [(1, 2), (2, 1), (1, 4), (4, 1)] {
        // The change falls anywhere in the wave.
        for cut in (88_200..88_200 + 1_470).step_by(70) {
            let mut buf: Vec<f32> = (0..cut + 44_100)
                .map(|n| (0.9 * (2.0 * PI * 30.0 * n as f64 / 44_100.0).sin()) as f32)
                .collect();
            let (before, after) = buf.split_at_mut(cut);
            let mut playing = Chain::new(&automatic(from), 44_100.0, 1);
            playing.process(before);
            let mut next = Chain::new(&automatic(to), 44_100.0, 1);
            next.take_over(&playing);
            next.process(after);
            let peak = loudest(after);
            assert!(peak < 0.85, "{from} to {to} filters, cut at {cut}: {peak}");
        }
    }
}

/// A narrow cut taken out from before a bell of the same frequency: beside
/// it the cut did nothing, and what the bell remembers from there is not
/// 30 dB too quiet. Given them back, a tone at 0.3 came out at 1.5.
#[test]
fn a_narrow_cut_taken_out_does_not_make_the_next_filter_ring() {
    let cut = filter(FilterKind::Peaking, 30.0, -30.0, 30.0);
    let bell = filter(FilterKind::Peaking, 30.0, 12.0, 8.0);
    for tone in [20.0, 40.0, 50.0, 90.0] {
        // The change falls anywhere in the wave.
        for at in (88_200..88_200 + 2_205).step_by(105) {
            let mut buf: Vec<f32> = (0..at + 44_100)
                .map(|n| (0.3 * (2.0 * PI * tone * n as f64 / 44_100.0).cos()) as f32)
                .collect();
            let mut steady = buf.clone();
            Chain::new(&bare(vec![bell]), 44_100.0, 1).process(&mut steady);
            let steady = loudest(&steady[at..]);
            let (before, after) = buf.split_at_mut(at);
            let mut playing = Chain::new(&bare(vec![cut, bell]), 44_100.0, 1);
            playing.process(before);
            let mut next = Chain::new(&bare(vec![bell]), 44_100.0, 1);
            next.take_over(&playing);
            next.process(after);
            let peak = loudest(after);
            assert!(
                peak < 1.25 * steady,
                "{tone} Hz, cut at {at}: {peak} for {steady}"
            );
        }
    }
}

/// Dragging a filter makes a new chain every 20 ms, less than what follows
/// it takes to settle: those must not start again each time.
#[test]
fn a_filter_dragged_does_not_empty_the_next_ones() {
    let setting = |freq| {
        let mut setting = bare(vec![
            filter(FilterKind::Peaking, freq, -6.0, 1.0),
            filter(FilterKind::Peaking, 30.0, 12.0, 8.0),
        ]);
        setting.preamp.auto = true;
        setting
    };
    let tone: Vec<f32> = (0..88_200)
        .map(|n| (0.9 * (2.0 * PI * 30.0 * n as f64 / 44_100.0).sin()) as f32)
        .collect();
    let mut chain = Chain::new(&setting(400.0), 44_100.0, 1);
    chain.process(&mut tone.clone());
    let mut dragged = tone.clone();
    for (step, packet) in dragged.chunks_mut(882).enumerate() {
        let mut next = Chain::new(&setting(400.0 - 3.0 * step as f64), 44_100.0, 1);
        next.take_over(&chain);
        next.process(packet);
        chain = next;
    }
    let mut steady = tone;
    Chain::new(&setting(400.0 - 3.0 * 99.0), 44_100.0, 1).process(&mut steady);
    let (last, steady) = (loudest(&dragged[79_380..]), loudest(&steady[79_380..]));
    assert!((last / steady - 1.0).abs() < 0.1, "{last} for {steady}");
}

/// A filter sent from the treble to the bass in one step does not turn what
/// it remembered up there into a bang.
#[test]
fn a_filter_moved_far_does_not_ring() {
    for (from, to, gain, q) in [
        (10_000.0, 30.0, 6.0, 0.7),
        (8_000.0, 50.0, 6.0, 1.0),
        (10_000.0, 40.0, -4.0, 1.4),
    ] {
        for tone in [200.0, 1_000.0, 5_000.0] {
            // The change falls anywhere in the wave.
            for cut in (4_000..4_050).step_by(3) {
                let setting = |freq| {
                    let mut setting = bare(vec![filter(FilterKind::Peaking, freq, gain, q)]);
                    setting.preamp.auto = true;
                    setting
                };
                let mut buf: Vec<f32> = (0..12_000)
                    .map(|n| (0.5 * (2.0 * PI * tone * n as f64 / 44_100.0).sin()) as f32)
                    .collect();
                let (before, after) = buf.split_at_mut(cut);
                let mut playing = Chain::new(&setting(from), 44_100.0, 1);
                playing.process(before);
                let mut next = Chain::new(&setting(to), 44_100.0, 1);
                next.take_over(&playing);
                next.process(after);
                let peak = loudest(after);
                assert!(peak < 0.7, "{from} to {to} Hz, {tone} Hz tone: {peak}");
            }
        }
    }
}

/// However the stream is cut into packets, the sound is the same. The
/// automatic preamp of this one takes the first filters down to 1e-48,
/// which the last ones bring back.
#[test]
fn a_very_low_state_is_not_taken_for_silence() {
    let mut setting = bare(vec![
        filter(FilterKind::Peaking, 1000.0, 30.0, 1.0);
        super::super::MAX_FILTERS
    ]);
    setting.preamp.auto = true;
    let mut whole: Vec<f32> = (0..8_192).map(|n| (n as f32 * 0.142).sin()).collect();
    let mut cut = whole.clone();
    Chain::new(&setting, 44_100.0, 1).process(&mut whole);
    let mut chain = Chain::new(&setting, 44_100.0, 1);
    for packet in cut.chunks_mut(256) {
        chain.process(packet);
    }
    assert!(loudest(&whole) > 0.01);
    assert_eq!(whole, cut);
}

/// Every filter there can be at the highest gain there is, on one
/// frequency: past what an `f32` holds, and still a number.
#[test]
fn the_most_a_setting_can_boost_stays_a_number() {
    let setting = bare(vec![
        filter(FilterKind::Peaking, 1000.0, 30.0, 1.0);
        super::super::MAX_FILTERS
    ]);
    let mut buf: Vec<f32> = (0..8_192).map(|n| (n as f32 * 0.142).sin()).collect();
    Chain::new(&setting, 44_100.0, 1).process(&mut buf);
    assert!(buf.iter().all(|x| x.is_finite()));
    assert!(buf.iter().any(|x| x.abs() == LOUDEST as f32));
}

/// `f32` full of a value that is not a number, then music: the chain
/// recovers with the next buffer.
#[test]
fn a_broken_sample_does_not_silence_the_chain_for_good() {
    let mut chain = Chain::new(
        &bare(vec![filter(FilterKind::Peaking, 500.0, 6.0, 1.0)]),
        44_100.0,
        1,
    );
    chain.process(&mut [0.1, f32::NAN, 0.1]);
    let mut buf = [0.1_f32; 64];
    chain.process(&mut buf);
    assert!(buf.iter().all(|x| x.is_finite()));
}
