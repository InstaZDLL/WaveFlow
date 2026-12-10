use std::io::{Error, ErrorKind};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use waveflow_core::playback::replay_gain::TrackGain;
use waveflow_core::playback::stream::{ActiveStream, DecodeError};

use super::read_retry::{Declick, ReadRetry, REOPEN_DELAYS};
use crate::audio::state::SharedPlayback;

/// A tenth of a second of 44.1 kHz stereo silence, as a library track.
fn track(dir: &std::path::Path) -> ActiveStream {
    let path = dir.join("a.wav");
    let frames = 4_410_u32;
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((36 + frames * 4).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(44_100_u32.to_le_bytes());
    bytes.extend((44_100_u32 * 4).to_le_bytes());
    bytes.extend(4_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend((frames * 4).to_le_bytes());
    bytes.resize(bytes.len() + (frames * 4) as usize, 0);
    std::fs::write(&path, bytes).unwrap();
    ActiveStream::open(
        &path,
        7,
        100,
        "local".to_string(),
        None,
        TrackGain::default(),
        64,
        false,
    )
    .unwrap()
}

fn gone() -> DecodeError {
    DecodeError::read("next_packet", &Error::new(ErrorKind::NotConnected, "gone"))
}

/// Three tries, half a second, one and two seconds apart; then the track
/// fails with the read's own error, the way it did before any try.
#[test]
fn the_file_is_tried_three_times_then_the_track_fails_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let stream = track(dir.path());
    let t0 = Instant::now();
    let mut retry = ReadRetry::start(&stream, gone(), false, &mut None, t0).unwrap();
    assert!(!retry.is_due(t0 + REOPEN_DELAYS[0] - Duration::from_millis(1)));
    assert!(retry.is_due(t0 + REOPEN_DELAYS[0]));

    let mut now = t0 + REOPEN_DELAYS[0];
    for wait in &REOPEN_DELAYS[1..] {
        assert!(retry.failed(&stream, "open: not found", now));
        assert!(!retry.is_due(now + *wait - Duration::from_millis(1)));
        assert!(retry.is_due(now + *wait));
        now += *wait;
    }
    assert!(
        !retry.failed(&stream, "open: not found", now),
        "three tries"
    );
    assert_eq!(retry.error, "next_packet: gone");
    assert_eq!(
        REOPEN_DELAYS.iter().sum::<Duration>(),
        Duration::from_millis(3_500)
    );
}

/// A read that fails again at the same place, after the file opened again,
/// goes on with the tries already made: a spot that never reads ends the
/// track after three in all, instead of three more each time. One anywhere
/// else, or a failure on the other track of a fade, starts afresh.
#[test]
fn a_read_that_fails_again_at_the_same_place_does_not_start_over() {
    let dir = tempfile::tempdir().unwrap();
    let mut stream = track(dir.path());
    let now = Instant::now();
    let mut spent = None;
    for wait in REOPEN_DELAYS {
        let retry = ReadRetry::start(&stream, gone(), false, &mut spent, now).unwrap();
        assert!(!retry.is_due(now + wait - Duration::from_millis(1)));
        assert!(retry.is_due(now + wait));
        spent = Some(retry.succeeded(&stream));
    }
    let mut kept = spent.clone();
    assert_eq!(
        ReadRetry::start(&stream, gone(), false, &mut spent, now),
        Err("next_packet: gone".to_string()),
        "the fourth failure at the same place ends the track"
    );

    // The track fading in has its own count.
    let incoming = ReadRetry::start(&stream, gone(), true, &mut kept, now).unwrap();
    assert!(incoming.is_due(now + REOPEN_DELAYS[0]));
    assert!(kept.is_some(), "the other side's series is left alone");

    // Past where it failed, a new failure is a new one.
    stream.seek_ms(50);
    let further = ReadRetry::start(&stream, gone(), false, &mut kept, now).unwrap();
    assert!(further.is_due(now + REOPEN_DELAYS[0]));
    assert!(kept.is_none());

    // And so is one before it, after a seek back.
    let mut spent = Some(further.succeeded(&stream));
    stream.seek_ms(20);
    let before = ReadRetry::start(&stream, gone(), false, &mut spent, now).unwrap();
    assert!(before.is_due(now + REOPEN_DELAYS[0]));
}

/// What a reopen cannot mend fails the track at once, with its message.
#[test]
fn a_failure_that_is_not_a_late_read_fails_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let stream = track(dir.path());
    let bad = DecodeError::read("next_packet", &Error::new(ErrorKind::InvalidData, "bad"));
    assert_eq!(
        ReadRetry::start(&stream, bad, false, &mut None, Instant::now()),
        Err("next_packet: bad".to_string())
    );
    let decode = DecodeError::from("decode fatal: nope".to_string());
    assert!(ReadRetry::start(&stream, decode, false, &mut None, Instant::now()).is_err());
}

/// The ring ends on a ramp from the last frame pushed down to zero, written
/// once, when the ring is nearly dry; the file back, the audio comes in on a
/// ramp up from zero.
#[test]
fn the_silence_starts_and_ends_on_a_ramp() {
    let rate = 48_000;
    let mut declick = Declick::new(2);
    declick.pushed(&[0.1, 0.2, 0.8, -0.6]);
    // A second queued: not yet.
    assert!(!declick.wants_fade_out(96_000, rate));
    assert!(declick.wants_fade_out(4_800, rate));

    let ramp = declick.fade_out(rate, 12_345);
    // 5 ms at 48 kHz, stereo.
    assert_eq!(ramp.len(), 240 * 2);
    // Starts next to the last frame, ends at zero, never steps.
    assert!((ramp[0] - 0.8).abs() < 0.01 && (ramp[1] + 0.6).abs() < 0.01);
    assert_eq!(&ramp[ramp.len() - 2..], &[0.0, 0.0]);
    let mut previous = (0.8_f32, -0.6_f32);
    for frame in ramp.chunks(2) {
        assert!((previous.0 - frame[0]).abs() <= 0.8 / 240.0 + 1e-6);
        assert!((previous.1 - frame[1]).abs() <= 0.6 / 240.0 + 1e-6);
        previous = (frame[0], frame[1]);
    }
    // Once is enough, however long the wait.
    assert!(!declick.wants_fade_out(0, rate));

    assert_eq!(declick.resume(rate), Some(12_345));
    let mut back = vec![1.0_f32; 300 * 2];
    declick.fade_in(&mut back);
    assert_eq!(&back[..2], &[0.0, 0.0]);
    assert!(back[2] > 0.0 && back[2] < 0.01);
    assert!(back.chunks(2).take(240).all(|f| f[0] < 1.0));
    assert!(back[240 * 2..].iter().all(|&s| s == 1.0));
    // Nothing more to put back, nothing more to raise.
    assert_eq!(declick.resume(rate), None);
    let mut later = vec![1.0_f32; 4];
    declick.fade_in(&mut later);
    assert_eq!(later, vec![1.0; 4]);
}

/// A source back before the ring ran dry: no ramp was written, and the audio
/// carries on untouched.
#[test]
fn a_source_back_in_time_is_not_heard() {
    let mut declick = Declick::new(2);
    declick.pushed(&[0.5, 0.5]);
    assert_eq!(declick.resume(48_000), None);
    let mut back = vec![0.5_f32; 8];
    declick.fade_in(&mut back);
    assert_eq!(back, vec![0.5; 8]);
}

/// A seek during the wait: its clock stands, nothing is put back.
#[test]
fn a_seek_during_the_wait_keeps_its_own_clock() {
    let mut declick = Declick::new(2);
    declick.pushed(&[0.5, 0.5]);
    let _ = declick.fade_out(48_000, 1_000);
    declick.forget();
    assert_eq!(declick.resume(48_000), None);
    assert!(declick.wants_fade_out(0, 48_000));
}

/// The clock put back after the ramp: where the audio stopped once what is
/// left of the ramp has played, and the ramp is not heard as listening.
#[test]
fn the_ramp_does_not_move_the_clock() {
    let shared = SharedPlayback::new();
    shared.sample_rate.store(48_000, Ordering::Relaxed);
    shared.channels.store(2, Ordering::Relaxed);
    shared.restart_clock(10_000, 0, false);
    // Two seconds heard, then the 5 ms ramp: 240 frames, 480 samples.
    shared.samples_played.store(2 * 96_000, Ordering::Relaxed);
    let at = shared.decoded_position_ms(0);
    assert_eq!(at, 12_000);
    shared.samples_played.fetch_add(480, Ordering::Relaxed);

    // The file is back with 100 samples of the ramp still queued.
    let heard = shared.session_listened_ms();
    shared.restart_clock(at, 100, true);
    shared.listened_carry_ms.store(heard, Ordering::Relaxed);
    shared.samples_played.fetch_add(100, Ordering::Relaxed);
    assert_eq!(shared.current_position_ms(), 12_000);
    assert_eq!(shared.session_listened_ms(), heard);
}
