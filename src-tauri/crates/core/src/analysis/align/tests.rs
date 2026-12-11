use super::*;

const RATE: f64 = 11_025.0;

/// A small deterministic generator (xorshift), so the songs are the same
/// at every run.
struct Rng(u64);

impl Rng {
    fn unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }

    fn noise(&mut self) -> f32 {
        self.unit() * 2.0 - 1.0
    }
}

/// A made-up song of `secs` seconds: decaying notes of random pitch every
/// 80 to 350 ms, half of them over a short burst of noise (a hi-hat).
fn song(seed: u64, secs: f64) -> Vec<f32> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let len = (secs * RATE) as usize;
    let mut out = vec![0.0f32; len];
    let mut t = 0.0f64;
    while t < secs {
        let start = (t * RATE) as usize;
        let freq = 110.0 * 2f32.powf(rng.unit() * 4.5);
        let dur = (0.15 + 0.45 * rng.unit()) as f64;
        let amp = 0.1 + 0.3 * rng.unit();
        let n = (dur * RATE) as usize;
        for i in 0..n.min(len.saturating_sub(start)) {
            let x = i as f32 / RATE as f32;
            out[start + i] +=
                amp * (std::f32::consts::TAU * freq * x).sin() * (-x * 6.0 / dur as f32).exp();
        }
        if rng.unit() < 0.5 {
            let n = (0.03 * RATE) as usize;
            for i in 0..n.min(len.saturating_sub(start)) {
                out[start + i] += 0.15 * rng.noise() * (1.0 - i as f32 / n as f32);
            }
        }
        t += 0.08 + 0.27 * f64::from(rng.unit());
    }
    out
}

/// Steady noise, as a scene's sound under no music.
fn noise(seed: u64, secs: f64, amp: f32) -> Vec<f32> {
    let mut rng = Rng(seed | 1);
    (0..(secs * RATE) as usize)
        .map(|_| amp * rng.noise())
        .collect()
}

fn features(signal: &[f32]) -> Features {
    let mut extractor = FeatureExtractor::new(RATE);
    // In pieces, as a decoder hands them over.
    for chunk in signal.chunks(4096) {
        extractor.push(chunk);
    }
    extractor.finish()
}

/// `signal` played `speed` times as fast (the pitch moving with it, as a
/// film shown at 25 frames instead of 24).
fn faster(signal: &[f32], speed: f64) -> Vec<f32> {
    let len = ((signal.len() - 1) as f64 / speed) as usize;
    (0..len)
        .map(|i| {
            let x = i as f64 * speed;
            let j = x as usize;
            let t = (x - j as f64) as f32;
            let a = signal[j];
            let b = signal[(j + 1).min(signal.len() - 1)];
            a + (b - a) * t
        })
        .collect()
}

/// The song under a quieter level and a little noise of its own, as a
/// clip's mix of the same recording.
fn remixed(signal: &[f32], seed: u64) -> Vec<f32> {
    let mut rng = Rng(seed | 1);
    signal
        .iter()
        .map(|s| 0.7 * s + 0.01 * rng.noise())
        .collect()
}

fn concat(parts: &[&[f32]]) -> Vec<f32> {
    parts.iter().flat_map(|p| p.iter().copied()).collect()
}

#[test]
fn an_intro_and_an_outro_are_found() {
    let track = song(1, 90.0);
    let clip = concat(&[
        &noise(7, 12.3, 0.05),
        &remixed(&track, 3),
        &noise(8, 8.0, 0.05),
    ]);
    let found = align(&features(&track), &features(&clip)).expect("matched");
    assert!(
        (found.offset_secs - 12.3).abs() <= 0.05,
        "offset {}",
        found.offset_secs
    );
    assert!((found.speed - 1.0).abs() < 1e-3, "speed {}", found.speed);
    assert!(found.confident, "{found:?}");
}

#[test]
fn an_intro_of_music_of_its_own_is_found() {
    // The clip opens on another piece (a scene with its own score).
    let track = song(2, 80.0);
    let clip = concat(&[&song(99, 25.0), &remixed(&track, 4)]);
    let found = align(&features(&track), &features(&clip)).expect("matched");
    assert!(
        (found.offset_secs - 25.0).abs() <= 0.05,
        "offset {}",
        found.offset_secs
    );
    assert!(found.confident, "{found:?}");
}

#[test]
fn a_clip_cut_from_inside_the_song_is_found() {
    // The clip starts 30 s into the song and stops a minute later.
    let track = song(3, 120.0);
    let cut = &track[(30.0 * RATE) as usize..(90.0 * RATE) as usize];
    let found = align(&features(&track), &features(&remixed(cut, 5))).expect("matched");
    assert!(
        (found.offset_secs + 30.0).abs() <= 0.05,
        "offset {}",
        found.offset_secs
    );
    assert!(found.confident, "{found:?}");
}

#[test]
fn a_film_speed_up_is_measured() {
    // A 24-frame film shown at 25: the clip plays 25/24 as fast.
    let track = song(4, 100.0);
    let clip = concat(&[
        &noise(9, 5.0, 0.05),
        &faster(&remixed(&track, 6), 25.0 / 24.0),
    ]);
    let found = align(&features(&track), &features(&clip)).expect("matched");
    assert!(
        (found.speed - 25.0 / 24.0).abs() < 5e-4,
        "speed {}",
        found.speed
    );
    assert!(
        (found.offset_secs - 5.0).abs() <= 0.05,
        "offset {}",
        found.offset_secs
    );
    // The last line of the song lands where it plays in the clip.
    let song_at = 95.0;
    let clip_at = song_at / found.speed + found.offset_secs;
    let truth = 5.0 + song_at * 24.0 / 25.0;
    assert!((clip_at - truth).abs() <= 0.05, "{clip_at} vs {truth}");
    assert!(found.confident, "{found:?}");
}

#[test]
fn a_slight_drift_is_measured() {
    // A speed no standard gives, found by the finer search.
    let track = song(5, 150.0);
    let clip = concat(&[&noise(10, 3.0, 0.05), &faster(&remixed(&track, 7), 1.0015)]);
    let found = align(&features(&track), &features(&clip)).expect("matched");
    assert!((found.speed - 1.0015).abs() < 2e-4, "speed {}", found.speed);
    let clip_at = 140.0 / found.speed + found.offset_secs;
    let truth = 3.0 + 140.0 / 1.0015;
    assert!((clip_at - truth).abs() <= 0.05, "{clip_at} vs {truth}");
    assert!(found.confident, "{found:?}");
}

#[test]
fn an_unrelated_clip_is_not_trusted() {
    let track = song(6, 90.0);
    let clip = concat(&[&noise(11, 10.0, 0.05), &song(77, 100.0)]);
    let found = align(&features(&track), &features(&clip)).expect("compared");
    assert!(!found.confident, "{found:?}");
    assert!(found.score < MIN_SCORE, "score {}", found.score);
}

#[test]
fn a_scene_in_the_middle_of_the_song_is_not_trusted() {
    // The song stops halfway for 20 s of dialogue, then picks up: one
    // offset holds for one half only.
    let track = song(7, 120.0);
    let half = (60.0 * RATE) as usize;
    let clip = concat(&[
        &noise(12, 8.0, 0.05),
        &remixed(&track[..half], 8),
        &noise(13, 20.0, 0.08),
        &remixed(&track[half..], 9),
    ]);
    let found = align(&features(&track), &features(&clip)).expect("compared");
    assert!(!found.confident, "{found:?}");
}

#[test]
fn a_song_that_only_repeats_itself_is_not_trusted() {
    // The same two-second bar over and over: every bar is as good a
    // match as the next.
    let bar = song(8, 2.0);
    let track: Vec<f32> = bar.iter().copied().cycle().take(bar.len() * 40).collect();
    let clip = concat(&[&noise(14, 6.0, 0.05), &remixed(&track, 10)]);
    let found = align(&features(&track), &features(&clip)).expect("compared");
    assert!(!found.confident, "{found:?}");
}

#[test]
fn too_short_a_file_is_not_matched() {
    let track = song(9, 5.0);
    let clip = song(9, 60.0);
    assert!(align(&features(&track), &features(&clip)).is_none());
}

#[test]
fn the_grid_is_the_same_at_any_rate() {
    // Ten seconds read at 11 025 Hz and at 12 000 Hz give the same number
    // of frames: the grid is in time, not in samples.
    let at = |rate: f64| {
        let mut extractor = FeatureExtractor::new(rate);
        extractor.push(&vec![0.1f32; (10.0 * rate) as usize]);
        extractor.finish().len()
    };
    assert_eq!(at(11_025.0), at(12_000.0));
}
