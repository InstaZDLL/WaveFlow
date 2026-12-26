use waveflow_core::parametric_eq::{EqFilter, FilterKind, Preamp};

use super::*;

const RATE: f32 = 44_100.0;

fn chain(gains: [f32; BAND_COUNT]) -> [[f32; 5]; BAND_COUNT] {
    let mut coeffs = [[1.0, 0.0, 0.0, 0.0, 0.0]; BAND_COUNT];
    for (i, &freq) in BAND_FREQS.iter().enumerate() {
        coeffs[i] = peaking_biquad(freq, RATE, gains[i], BAND_Q);
    }
    coeffs
}

fn db(linear: f32) -> f32 {
    20.0 * linear.log10()
}

/// A new preamp is reached over the buffer, not between two samples.
#[test]
fn the_preamp_ramps_across_a_buffer() {
    let mut buf = vec![1.0_f32; 8]; // 4 stereo frames
    apply_preamp(&mut buf, 2, 1.0, 0.5);
    assert_eq!(buf, vec![0.875, 0.875, 0.75, 0.75, 0.625, 0.625, 0.5, 0.5]);

    let mut steady = vec![0.3_f32, -0.7, 0.1, 0.9];
    apply_preamp(&mut steady, 2, 1.0, 1.0);
    assert_eq!(steady, vec![0.3, -0.7, 0.1, 0.9]);
}

/// More attenuation is applied at once, less is given back over the
/// next buffer.
#[test]
fn the_preamp_drops_at_once_and_recovers_over_a_buffer() {
    let shared = EqShared::new();
    shared.set_enabled(true);
    shared.set_band_db(3, 6.0);
    let mut eq = EqProcessor::new();
    let mut silence = vec![0.0_f32; 64];
    eq.process(&mut silence, 1, RATE, &shared);
    let boosted = eq.bands.preamp;
    assert!(boosted < 0.5, "{boosted}");

    shared.set_band_db(3, 0.0);
    let mut buf = vec![1.0_f32; 4];
    eq.process(&mut buf, 1, RATE, &shared);
    // Flat again: the gain climbs back to 1.0 over the buffer, from
    // where it was, rather than jumping.
    assert!(buf[0] < 0.9 && buf[0] > boosted, "{buf:?}");
    assert!((buf[3] - 1.0).abs() < 1e-6, "{buf:?}");
    assert_eq!(eq.bands.preamp, 1.0);
}

#[test]
fn a_flat_or_cutting_setting_leaves_the_level_alone() {
    assert_eq!(headroom_preamp(&chain([0.0; BAND_COUNT]), RATE), 1.0);
    let cuts = preset_gains("bass_reducer").unwrap();
    assert_eq!(headroom_preamp(&chain(cuts), RATE), 1.0);
}

#[test]
fn a_lone_boost_is_matched_by_the_preamp() {
    let mut gains = [0.0; BAND_COUNT];
    gains[3] = 6.0;
    // The boost, plus the 1 dB transient margin.
    let preamp = db(headroom_preamp(&chain(gains), RATE));
    assert!((preamp + 7.0).abs() < 0.1, "{preamp} dB");
}

#[test]
fn overlapping_boosts_take_more_than_the_largest_slider() {
    // Bass booster: +6 / +5 / +3 dB on the three lowest bands, which
    // overlap; their sum peaks past the +6 dB slider.
    let gains = preset_gains("bass_booster").unwrap();
    let preamp = db(headroom_preamp(&chain(gains), RATE));
    assert!(preamp < -7.5, "{preamp} dB");
}

/// The worst transient measured: a sharp full-scale pattern through
/// +12 dB at 15 kHz overshoots the response peak by 0.9 dB, which the
/// margin absorbs.
#[test]
fn a_sharp_full_scale_pattern_under_a_treble_boost_stays_under_unity() {
    let shared = EqShared::new();
    shared.set_enabled(true);
    shared.set_band_db(BAND_COUNT - 1, MAX_GAIN_DB);
    let mut eq = EqProcessor::new();
    let mut buf: Vec<f32> = [1.0, -1.0, -1.0, 1.0, -1.0, -1.0, 1.0].repeat(3);
    eq.process(&mut buf, 1, RATE, &shared);
    let peak = buf.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
    assert!(peak <= 1.0, "peak {peak}");
}

#[test]
fn a_full_scale_tone_under_full_boost_stays_under_unity() {
    let shared = EqShared::new();
    shared.set_enabled(true);
    shared.set_band_db(0, MAX_GAIN_DB);
    let mut eq = EqProcessor::new();
    // One second of a full-scale 60 Hz sine, mono.
    let mut buf: Vec<f32> = (0..RATE as usize)
        .map(|n| (2.0 * PI * 60.0 * n as f32 / RATE).sin())
        .collect();
    eq.process(&mut buf, 1, RATE, &shared);
    // Past the filter's settling time, the output peaks just under
    // full scale (the 1 dB margin) instead of +12 dB over it.
    let settled = &buf[buf.len() / 2..];
    let peak = settled.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
    assert!(peak <= 0.9 && peak > 0.85, "peak {peak}");
}

fn parametric(freq_hz: f64, gain_db: f64, q: f64) -> ParametricEq {
    ParametricEq {
        preamp: Preamp::default(),
        filters: vec![EqFilter {
            enabled: true,
            kind: FilterKind::Peaking,
            freq_hz,
            gain_db,
            q,
        }],
    }
}

/// `frames` stereo frames of a tone, a different level on each side.
fn tone(freq: f32, from: usize, frames: usize) -> Vec<f32> {
    (from..from + frames)
        .flat_map(|n| {
            // In `f64`: the rounding of a phase seconds long is a noise of
            // its own.
            let phase = f64::from(freq) * n as f64 / f64::from(RATE);
            let x = (std::f64::consts::TAU * phase).sin() as f32;
            [0.5 * x, 0.25 * x]
        })
        .collect()
}

/// Play a 200 Hz tone packet by packet, `change` being called before the
/// packet of each step. Packets of a prime length, so that a crossfade
/// never ends with one.
fn play_through(shared: &EqShared, steps: &[&dyn Fn(&EqShared)]) -> Vec<f32> {
    const PACKET: usize = 1151;
    const PACKETS_PER_STEP: usize = 20;
    let mut eq = EqProcessor::new();
    let mut out = Vec::new();
    let mut frame = 0;
    for step in steps {
        step(shared);
        for _ in 0..PACKETS_PER_STEP {
            let mut buf = tone(200.0, frame, PACKET);
            eq.process(&mut buf, 2, RATE, shared);
            out.extend_from_slice(&buf);
            frame += PACKET;
        }
    }
    // The measures taken on it pass over what is not a number.
    assert!(out.iter().all(|x| x.is_finite()));
    out
}

/// The largest second difference of the left channel: small for a tone,
/// whatever its level, large where the signal steps.
fn sharpest_corner(out: &[f32]) -> f32 {
    let left: Vec<f32> = out.iter().step_by(2).copied().collect();
    left.windows(3)
        .map(|w| (w[0] - 2.0 * w[1] + w[2]).abs())
        .fold(0.0, f32::max)
}

/// With the advanced switch off, the parametric setting is nowhere in the
/// signal: the output is that of the six bands alone, bit for bit.
#[test]
fn the_six_bands_play_alone_while_the_advanced_switch_is_off() {
    let shared = EqShared::new();
    shared.set_enabled(true);
    shared.set_parametric(parametric(200.0, 12.0, 1.0));
    let mut eq = EqProcessor::new();
    let mut bands = SixBands::new();
    for (packet, preset) in ["rock", "flat", "bass_reducer", "dance"].iter().enumerate() {
        shared.set_all_bands_db(&preset_gains(preset).unwrap());
        let mut through = tone(200.0, packet * 4096, 4096);
        let mut alone = through.clone();
        eq.process(&mut through, 2, RATE, &shared);
        // The one before took the notice of the change.
        shared.dirty.store(true, Ordering::Release);
        bands.process(&mut alone, 2, RATE, &shared);
        assert_eq!(through, alone, "{preset}");
    }
    assert!(eq.scratch.is_empty());
}

#[test]
fn the_advanced_switch_replaces_the_six_bands() {
    let shared = EqShared::new();
    shared.set_enabled(true);
    shared.set_all_bands_db(&[12.0; BAND_COUNT]);
    shared.set_parametric(ParametricEq::default());
    shared.set_advanced(true);
    // No filter on that side: the signal is as it came.
    let mut eq = EqProcessor::new();
    let mut buf = tone(200.0, 0, 4096);
    eq.process(&mut buf, 2, RATE, &shared);
    assert_eq!(buf, tone(200.0, 0, 4096));
    // And the bands are where they were left.
    assert_eq!(shared.read_bands_db(), [12.0; BAND_COUNT]);
}

#[test]
fn the_main_switch_cuts_the_advanced_equalizer_too() {
    let shared = EqShared::new();
    shared.set_parametric(parametric(200.0, -12.0, 1.0));
    shared.set_advanced(true);
    let out = play_through(
        &shared,
        &[&|_| (), &|s| s.set_enabled(true), &|s| s.set_enabled(false)],
    );
    let step = out.len() / 3;
    assert_eq!(out[..step], tone(200.0, 0, step / 2)[..]);
    let loudest = |part: &[f32]| part.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
    assert!(loudest(&out[step + step / 2..2 * step]) < 0.15);
    // The second half of the last step is long past the crossfade.
    let last = 2 * step + step / 2;
    assert_eq!(out[last..], tone(200.0, last / 2, step / 4)[..]);
}

/// No change made while a tone plays is heard as a click: hardly a corner
/// sharper than those of the loudest tone it goes through (1.1 times),
/// where the same changes made between two samples leave one 300 times
/// sharper.
#[test]
fn a_change_during_playback_does_not_click() {
    let shared = EqShared::new();
    shared.set_enabled(true);
    shared.set_advanced(true);
    shared.set_parametric(parametric(200.0, -12.0, 2.0));
    let out = play_through(
        &shared,
        &[
            &|_| (),
            // Another gain, another frequency, another type, none.
            &|s| s.set_parametric(parametric(200.0, 0.0, 2.0)),
            &|s| s.set_parametric(parametric(5000.0, -12.0, 30.0)),
            &|s| {
                let mut setting = parametric(300.0, -12.0, 0.7);
                setting.filters[0].kind = FilterKind::LowShelf;
                s.set_parametric(setting);
            },
            &|s| s.set_parametric(ParametricEq::default()),
            &|s| s.set_enabled(false),
            &|s| s.set_enabled(true),
            // To the six bands and back.
            &|s| s.set_all_bands_db(&preset_gains("bass_reducer").unwrap()),
            &|s| s.set_advanced(false),
            &|s| s.set_advanced(true),
        ],
    );
    let tone = sharpest_corner(&tone(200.0, 0, 44_100));
    let heard = sharpest_corner(&out);
    assert!(heard < tone * 1.25, "{heard} against {tone}");
}

/// A setting published at every packet, as a drag does, faster than the
/// crossfades: the last one is what plays in the end.
#[test]
fn the_last_of_a_burst_of_settings_is_the_one_in_force() {
    let shared = EqShared::new();
    shared.set_enabled(true);
    shared.set_advanced(true);
    let mut eq = EqProcessor::new();
    for i in 0..50 {
        shared.set_parametric(parametric(200.0, -f64::from(i) / 4.0, 1.0));
        eq.process(&mut tone(200.0, 0, 100), 2, RATE, &shared);
    }
    for _ in 0..40 {
        eq.process(&mut tone(200.0, 0, 100), 2, RATE, &shared);
    }
    assert!(eq.leaving.is_none());
    assert_eq!(eq.setting.1.filters[0].gain_db, -12.25);
    assert_eq!(
        eq.setting.0,
        shared.parametric_version.load(Ordering::Acquire)
    );
}

/// The rate and the channels are the output's, and can change between two
/// tracks: the chain is designed again.
#[test]
fn another_rate_or_channel_count_designs_the_filters_again() {
    let shared = EqShared::new();
    shared.set_enabled(true);
    shared.set_advanced(true);
    shared.set_parametric(parametric(200.0, -12.0, 1.0));
    let mut eq = EqProcessor::new();
    for (channels, rate) in [(2, 44_100.0), (2, 192_000.0), (6, 48_000.0), (1, 8_000.0)] {
        eq.process(&mut vec![0.1; channels * 64], channels, rate, &shared);
        assert!(eq.leaving.is_none());
        let Voice::Parametric(chain) = &eq.voice else {
            panic!("the parametric chain plays");
        };
        assert!(chain.fits(f64::from(rate), channels));
    }
}
