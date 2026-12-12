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
    // The song stops for 20 s of dialogue, then picks up: one offset holds
    // for one part only. The cut is off-centre on purpose: at the middle,
    // the two halves match equally well and the margin alone turns the
    // match down, so the test would pass without the coverage check it is
    // here for. At 85 s of 120, the first part wins by a clear margin and
    // only the coverage (0.75) refuses it.
    let track = song(7, 120.0);
    let half = (85.0 * RATE) as usize;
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

#[test]
fn a_clip_whose_sound_starts_after_its_picture_keeps_that_lead() {
    // The sound starts 4 s into the video: the webview plays the song's
    // start at 4 s + where it lies in the sound.
    let track = song(11, 60.0);
    let clip = concat(&[&noise(12, 6.0, 0.05), &remixed(&track, 13)]);
    let mut clip = features(&clip);
    clip.lead_secs = 4.0;
    let found = align(&features(&track), &clip).expect("matched");
    assert!(
        (found.offset_secs - 10.0).abs() <= 0.05,
        "offset {}",
        found.offset_secs
    );
    assert!(found.confident, "{found:?}");
}

#[test]
fn an_excerpt_is_aligned_in_its_file_s_time() {
    let track = song(14, 90.0);
    let clip = concat(&[&noise(15, 7.5, 0.05), &remixed(&track, 16)]);
    let part = features(&track).excerpt(30.0, 30.0);
    let found = align(&part, &features(&clip)).expect("matched");
    assert!(
        (found.offset_secs - 7.5).abs() <= 0.05,
        "offset {}",
        found.offset_secs
    );
}

#[test]
fn a_lead_is_measured_from_the_earliest_track() {
    let firsts = HashMap::from([(1, 0.0), (2, 3.5)]);
    assert!((sound_lead(&firsts, 2).expect("a lead") - 3.5).abs() < 1e-9);
    // Sound first (an encoder's priming): no lead.
    let firsts = HashMap::from([(1, 0.02), (2, -0.02)]);
    assert_eq!(sound_lead(&firsts, 2), Some(0.0));
    // Up to a minute, still a lead.
    let firsts = HashMap::from([(1, 0.0), (2, 60.0)]);
    assert_eq!(sound_lead(&firsts, 2), Some(60.0));
    // Timestamps that cannot share an origin, or no number: unknown.
    let firsts = HashMap::from([(1, 0.0), (2, 61.0)]);
    assert_eq!(sound_lead(&firsts, 2), None);
    let firsts = HashMap::from([(1, 0.0), (2, f64::INFINITY)]);
    assert_eq!(sound_lead(&firsts, 2), None);
    // Nothing seen of the sound.
    assert_eq!(sound_lead(&HashMap::new(), 2), Some(0.0));
}

#[test]
fn a_refused_packet_keeps_its_time_as_silence() {
    // 1152 frames at 44.1 kHz, read at 44.1 kHz / 4.
    assert_eq!(silence_len(1152.0 / 44_100.0, 44_100.0 / 4.0), 288);
    assert_eq!(silence_len(0.0, 11_025.0), 0);
    // The silence keeps what follows in place: a song with a gap read as
    // silence still sits where the gap-less clip puts it.
    let track = song(21, 60.0);
    let mut gapped = track.clone();
    let gap = (20.0 * RATE) as usize..(20.5 * RATE) as usize;
    gapped[gap].iter_mut().for_each(|v| *v = 0.0);
    let clip = concat(&[&noise(22, 6.0, 0.05), &remixed(&track, 23)]);
    let found = align(&features(&gapped), &features(&clip)).expect("matched");
    assert!(
        (found.offset_secs - 6.0).abs() <= 0.05,
        "offset {}",
        found.offset_secs
    );
}

#[test]
fn a_clip_whose_sound_cannot_be_placed_is_not_trusted() {
    // The same pair as an intro found with confidence, but the clip's
    // sound starts at a time that cannot be a lead-in.
    let track = song(1, 90.0);
    let clip = concat(&[&noise(7, 12.3, 0.05), &remixed(&track, 3)]);
    let mut clip = features(&clip);
    clip.origin_known = false;
    let found = align(&features(&track), &clip).expect("matched");
    assert!(found.score >= MIN_SCORE, "{found:?}");
    assert!(!found.confident, "{found:?}");
    // And an excerpt keeps that.
    assert!(!clip.excerpt(0.0, 30.0).origin_known);
}

#[test]
fn a_stop_ends_the_search_without_an_answer() {
    let track = features(&song(1, 60.0));
    let clip = features(&concat(&[&noise(7, 5.0, 0.05), &song(1, 60.0)]));
    // At once.
    assert_eq!(
        align_until(&track, &clip, || false),
        Err(AlignError::Cancelled)
    );
    // Between two speeds: the third question is the second speed's.
    let asked = std::cell::Cell::new(0u32);
    let stop_at = |n: u32| {
        let asked = &asked;
        move || {
            asked.set(asked.get() + 1);
            asked.get() < n
        }
    };
    assert_eq!(
        align_until(&track, &clip, stop_at(4)),
        Err(AlignError::Cancelled)
    );
    assert_eq!(asked.get(), 4);
    // Never stopped: the same answer as `align`.
    let full = align_until(&track, &clip, || true).expect("not stopped");
    assert_eq!(full, align(&track, &clip));
    assert!(full.is_some_and(|a| a.confident));
}

#[test]
fn a_speed_that_leaves_less_than_the_overlap_asked_for_is_not_scored() {
    let track = features(&song(17, 10.5));
    let clip = features(&song(17, 15.0));
    let min_overlap = track.len() - 10;
    let side = ClipSide::new(&clip, 4096);
    assert!(side.correlate(&track, 1.0, min_overlap).is_some());
    // At 25/24 the song is 4 % shorter than itself: under the overlap.
    assert!(side.correlate(&track, 25.0 / 24.0, min_overlap).is_none());
}

#[test]
fn a_rate_whose_frames_are_further_apart_than_their_length_is_read() {
    // At 96 kHz a frame starts every 960 samples, past the 512 it reads:
    // the next one can start beyond a piece handed over.
    let rate = 96_000.0;
    let secs = 12.0;
    let signal: Vec<f32> = (0..(secs * rate) as usize)
        .map(|i| (i as f32 * 0.01).sin())
        .collect();
    let mut extractor = FeatureExtractor::new(rate);
    for chunk in signal.chunks(8192) {
        extractor.push(chunk);
    }
    let read = extractor.finish();
    let expected = (secs * FRAMES_PER_SEC) as usize;
    assert!(
        read.len().abs_diff(expected) <= 1,
        "{} frames for {expected}",
        read.len()
    );
}
