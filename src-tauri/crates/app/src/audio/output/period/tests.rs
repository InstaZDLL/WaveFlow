use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rtrb::{Consumer, Producer, RingBuffer};

use std::sync::Arc;

use waveflow_core::playback::channels::ChannelLayout;
use waveflow_core::playback::fan_out::{Tap, TapWriter};

use super::{Copy, Cue, Mode, PeriodRenderer, Rendered, MAX_OUTPUT_LATENCY};

const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
/// [`super::FADE`] at [`RATE`], in frames.
const FADE_FRAMES: usize = 240;
/// A 1 kHz-ish tone, off any round number so no period lands on a zero.
const FREQ: f32 = 997.0;

fn play(gain: f32) -> Cue {
    Cue {
        mode: Mode::Play,
        gain,
    }
}

fn cue(mode: Mode) -> Cue {
    Cue { mode, gain: 1.0 }
}

/// A ring holding `frames` frames of a full-scale stereo sine.
fn sine(frames: usize) -> (Producer<f32>, Consumer<f32>) {
    let (mut producer, consumer) = RingBuffer::<f32>::new(frames * CHANNELS + 64);
    for n in 0..frames {
        let s = (2.0 * std::f32::consts::PI * FREQ * n as f32 / RATE as f32).sin();
        for _ in 0..CHANNELS {
            producer.push(s).expect("ring has room");
        }
    }
    (producer, consumer)
}

/// A ring holding `samples` samples of 1.0.
fn ones(samples: usize) -> (Producer<f32>, Consumer<f32>) {
    let (mut producer, consumer) = RingBuffer::<f32>::new(samples + 64);
    for _ in 0..samples {
        producer.push(1.0).expect("ring has room");
    }
    (producer, consumer)
}

fn render(
    renderer: &mut PeriodRenderer,
    consumer: &mut Consumer<f32>,
    frames: usize,
    cue: Cue,
) -> (Vec<f32>, Rendered) {
    render_moved(renderer, consumer, frames, cue, &AtomicU32::new(0))
}

/// [`render`] with the decoder's fade restart count at `restart`.
fn render_moved(
    renderer: &mut PeriodRenderer,
    consumer: &mut Consumer<f32>,
    frames: usize,
    cue: Cue,
    restart: &AtomicU32,
) -> (Vec<f32>, Rendered) {
    let mut out = vec![f32::NAN; frames * CHANNELS];
    let rendered = renderer.render(consumer, &mut out, cue, restart, |slot, v| *slot = v);
    (out, rendered)
}

/// A renderer whose fade-in has already played.
fn open_renderer(consumer: &mut Consumer<f32>) -> PeriodRenderer {
    let mut renderer = PeriodRenderer::new(RATE, CHANNELS);
    render(&mut renderer, consumer, FADE_FRAMES, play(1.0));
    renderer
}

/// The largest jump between two frames of the left channel.
fn largest_step(heard: &[f32]) -> f32 {
    let left: Vec<f32> = heard.iter().step_by(CHANNELS).copied().collect();
    left.windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f32::max)
}

/// The sine's own largest step from one frame to the next.
fn natural_step() -> f32 {
    2.0 * std::f32::consts::PI * FREQ / RATE as f32
}

#[test]
fn a_pause_on_a_full_scale_sine_is_a_slope_not_a_step() {
    // The cut used to go from the sine's value straight to zero: 0.84 on
    // this tone, 16 dB above anything the sine itself does. Faded, the
    // largest step stays the sine's own.
    let (_producer, mut consumer) = sine(RATE as usize);
    let mut renderer = PeriodRenderer::new(RATE, CHANNELS);
    let mut heard = Vec::new();
    // 10 ms periods; the first is 12 frames longer, which puts the pause
    // on a crest of the tone.
    let periods = [
        (492, Mode::Play),
        (480, Mode::Play),
        (480, Mode::Play),
        (480, Mode::Pause),
        (480, Mode::Pause),
        (480, Mode::Play),
        (480, Mode::Play),
    ];
    for (frames, mode) in periods {
        let (out, _) = render(&mut renderer, &mut consumer, frames, cue(mode));
        heard.extend(out);
    }
    // Skip the opening fade-in, which starts from silence.
    let step = largest_step(&heard[FADE_FRAMES * CHANNELS..]);
    assert!(
        step <= natural_step() * 1.05,
        "largest step {step}, the sine's own {}",
        natural_step()
    );
}

#[test]
fn a_pause_plays_its_fade_and_counts_it_then_stops_taking_from_the_ring() {
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);
    let before = consumer.slots();

    let (out, rendered) = render(&mut renderer, &mut consumer, 480, cue(Mode::Pause));
    // The fade is heard, so it is played and credited: the resume picks
    // up right after it, and the clock has to be there too.
    assert_eq!(rendered.credited, (FADE_FRAMES * CHANNELS) as u64);
    assert_eq!(before - consumer.slots(), FADE_FRAMES * CHANNELS);
    assert!(
        out[0] > 0.99 && out[0] < 1.0,
        "first frame barely down: {}",
        out[0]
    );
    let last_faded = out[(FADE_FRAMES - 1) * CHANNELS];
    assert!(
        last_faded.abs() < 1e-6,
        "the fade ends at silence: {last_faded}"
    );
    assert!(out[FADE_FRAMES * CHANNELS..].iter().all(|s| *s == 0.0));

    // Paused on: silence, and the ring is left alone for the resume.
    let held = consumer.slots();
    let (out, rendered) = render(&mut renderer, &mut consumer, 480, cue(Mode::Pause));
    assert_eq!(rendered.credited, 0);
    assert_eq!(consumer.slots(), held);
    assert!(out.iter().all(|s| *s == 0.0));
}

#[test]
fn the_resume_fades_in() {
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);
    render(&mut renderer, &mut consumer, 480, cue(Mode::Pause));

    let (out, rendered) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert_eq!(rendered.credited, 480 * CHANNELS as u64);
    assert!(
        out[0] > 0.0 && out[0] < 0.01,
        "first frame barely up: {}",
        out[0]
    );
    let rising = out[..FADE_FRAMES * CHANNELS]
        .chunks(CHANNELS)
        .map(|frame| frame[0])
        .collect::<Vec<_>>();
    assert!(rising.windows(2).all(|w| w[1] > w[0]));
    assert!(out[FADE_FRAMES * CHANNELS..].iter().all(|s| *s == 1.0));
}

#[test]
fn a_drain_fades_out_then_empties_the_ring_and_credits_nothing() {
    // A drain follows a clock restart (a seek, a load) or ends the track:
    // its fade belongs to a position the clock has already left.
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);

    let (out, rendered) = render(&mut renderer, &mut consumer, 480, cue(Mode::Drain));
    assert_eq!(rendered.credited, 0);
    assert_eq!(
        consumer.slots(),
        0,
        "the ring is emptied once the fade has played"
    );
    assert!(out[0] > 0.99);
    assert!(out[FADE_FRAMES * CHANNELS..].iter().all(|s| *s == 0.0));
}

#[test]
fn a_fade_longer_than_the_period_carries_on_into_the_next() {
    // A 64-frame period is shorter than the 240-frame fade: the drain
    // must not empty the ring until the fade has finished.
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);

    let (first, _) = render(&mut renderer, &mut consumer, 64, cue(Mode::Drain));
    assert!(
        consumer.slots() > 0,
        "still fading: the ring is not dropped yet"
    );
    let (second, _) = render(&mut renderer, &mut consumer, 64, cue(Mode::Drain));
    assert!(
        second[0] < first[first.len() - 1],
        "the second period continues the slope"
    );
    for _ in 0..3 {
        render(&mut renderer, &mut consumer, 64, cue(Mode::Drain));
    }
    assert_eq!(consumer.slots(), 0);
}

#[test]
fn a_drain_whose_ring_runs_dry_mid_fade_ends_it() {
    // 128 frames left for a 240-frame fade over 64-frame periods: the
    // ring is empty after two periods, with no failed pop to say so.
    let (mut producer, mut consumer) = ones((FADE_FRAMES + 128) * CHANNELS);
    let mut renderer = open_renderer(&mut consumer);
    render(&mut renderer, &mut consumer, 64, cue(Mode::Drain));
    render(&mut renderer, &mut consumer, 64, cue(Mode::Drain));
    assert_eq!(consumer.slots(), 0);
    // Ended by the drain itself, not left for the next Play to end.
    assert_eq!(renderer.fade, 0);

    // What the decoder brings next fades in from silence.
    for _ in 0..CHANNELS {
        producer.push(1.0).expect("ring has room");
    }
    let (out, _) = render(&mut renderer, &mut consumer, 1, play(1.0));
    assert!(out[0] < 0.01, "first frame back: {}", out[0]);
}

#[test]
fn a_drain_from_silence_drops_the_ring_at_once() {
    // A drain after a pause: the pause has already faded out, there is
    // nothing to play before throwing the ring away.
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);
    render(&mut renderer, &mut consumer, 480, cue(Mode::Pause));

    let (out, _) = render(&mut renderer, &mut consumer, 480, cue(Mode::Drain));
    assert_eq!(consumer.slots(), 0);
    assert!(out.iter().all(|s| *s == 0.0));
}

#[test]
fn the_volume_ramps_across_the_period_instead_of_stepping() {
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);

    let (out, _) = render(&mut renderer, &mut consumer, 100, play(0.5));
    let left: Vec<f32> = out.iter().step_by(CHANNELS).copied().collect();
    assert!((left[0] - 0.995).abs() < 1e-4, "first frame: {}", left[0]);
    assert!((left[99] - 0.5).abs() < 1e-6, "last frame: {}", left[99]);
    assert!(left.windows(2).all(|w| w[1] < w[0]));

    // Reached: the next period stays there.
    let (out, _) = render(&mut renderer, &mut consumer, 100, play(0.5));
    assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6));
}

#[test]
fn a_volume_move_with_a_pause_ramps_under_the_fade() {
    // Gain 1.0 → 0.5 in the period that pauses: the first frame starts
    // from the old gain, under a fade just begun, not from the new one.
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);
    let pause = Cue {
        mode: Mode::Pause,
        gain: 0.5,
    };
    let (out, _) = render(&mut renderer, &mut consumer, 480, pause);
    let left: Vec<f32> = out.iter().step_by(CHANNELS).copied().collect();
    let first = left[0];
    assert!(first > 0.98, "first frame: {first}");
    assert!(largest_step(&out) < 0.01);
    assert!(left[FADE_FRAMES..].iter().all(|s| *s == 0.0));
}

#[test]
fn an_open_output_passes_the_ring_through_untouched() {
    // A crossfade, an AutoMix transition or a gapless hand-off raises no
    // flag: what the decoder mixed reaches the device as it is.
    let (_producer, mut consumer) = sine(4_800);
    let mut renderer = open_renderer(&mut consumer);
    let expected: Vec<f32> = {
        let (_p, mut reference) = sine(4_800);
        for _ in 0..FADE_FRAMES * CHANNELS {
            reference.pop().expect("reference holds the sine");
        }
        (0..480 * CHANNELS)
            .map(|_| reference.pop().expect("reference holds the sine"))
            .collect()
    };
    let (out, _) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert_eq!(out, expected);
}

#[test]
fn an_underrun_is_silence_not_credited_and_what_follows_fades_in() {
    let (mut producer, mut consumer) = RingBuffer::<f32>::new(4_800);
    for _ in 0..FADE_FRAMES * CHANNELS {
        producer.push(1.0).expect("ring has room");
    }
    let mut renderer = open_renderer(&mut consumer);

    let (out, rendered) = render(&mut renderer, &mut consumer, 4, play(1.0));
    assert_eq!(rendered.credited, 0);
    assert!(out.iter().all(|s| *s == 0.0));

    for _ in 0..480 * CHANNELS {
        producer.push(1.0).expect("ring has room");
    }
    let (out, _) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert!(out[0] < 0.01, "back in from silence: {}", out[0]);
}

#[test]
fn a_new_output_fades_in_its_first_audio() {
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = PeriodRenderer::new(RATE, CHANNELS);
    let (out, _) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert!(out[0] < 0.01);
    assert_eq!(out[out.len() - 1], 1.0);
}

#[test]
fn the_latency_is_bounded_and_smoothed() {
    let mut renderer = PeriodRenderer::new(RATE, CHANNELS);
    assert_eq!(renderer.latency(), Duration::ZERO);
    renderer.note_latency(None);
    assert_eq!(
        renderer.latency(),
        Duration::ZERO,
        "nothing reported, nothing assumed"
    );

    renderer.note_latency(Some(Duration::from_millis(200)));
    let first = renderer.latency().as_secs_f32();
    assert!(
        (first - 0.2).abs() < 1e-4,
        "the first reading is taken as is"
    );

    // One wild reading moves the estimate by a tenth of a bounded step.
    renderer.note_latency(Some(Duration::from_secs(5)));
    let after = renderer.latency().as_secs_f32();
    let bounded = MAX_OUTPUT_LATENCY.as_secs_f32();
    assert!(
        (after - (0.2 + (bounded - 0.2) * 0.1)).abs() < 1e-4,
        "{after}"
    );

    // A steady reading wins.
    for _ in 0..200 {
        renderer.note_latency(Some(Duration::from_millis(180)));
    }
    assert!((renderer.latency().as_secs_f32() - 0.18).abs() < 1e-3);
}

#[test]
fn what_the_device_holds_follows_the_audio_through_a_pause() {
    // 10 ms of latency (960 samples) ahead of 10 ms periods (960 more):
    // 1 920 samples in flight while playing.
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = PeriodRenderer::new(RATE, CHANNELS);
    renderer.note_latency(Some(Duration::from_millis(10)));

    let (_, rendered) = render(&mut renderer, &mut consumer, 240, play(1.0));
    assert_eq!(rendered.in_flight, 480, "everything handed over so far");
    let (_, rendered) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert_eq!(rendered.in_flight, 1_440, "everything handed over so far");
    let (_, rendered) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert_eq!(
        rendered.in_flight, 1_920,
        "never more than the latency and the period"
    );

    // Pausing: the fade's 240 frames are the last audio, behind the
    // latency; the rest of the period is silence after them.
    let (_, rendered) = render(&mut renderer, &mut consumer, 480, cue(Mode::Pause));
    assert_eq!(rendered.in_flight, 960 + 480);
    let (_, rendered) = render(&mut renderer, &mut consumer, 480, cue(Mode::Pause));
    assert_eq!(rendered.in_flight, 1_440 - 960);
    let (_, rendered) = render(&mut renderer, &mut consumer, 480, cue(Mode::Pause));
    assert_eq!(rendered.in_flight, 0, "everything played has been heard");

    // Resuming builds it back up from nothing.
    let (_, rendered) = render(&mut renderer, &mut consumer, 120, play(1.0));
    assert_eq!(rendered.in_flight, 240);
}

#[test]
fn a_quick_resume_lets_the_audio_left_before_the_pause_count_as_heard() {
    // 20 ms of latency (1 920 samples) and 10 ms periods (960): a pause of
    // one period leaves audio in the device, the pause's silence behind it.
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = PeriodRenderer::new(RATE, CHANNELS);
    renderer.note_latency(Some(Duration::from_millis(20)));
    for _ in 0..4 {
        render(&mut renderer, &mut consumer, 480, play(1.0));
    }
    let (_, paused) = render(&mut renderer, &mut consumer, 480, cue(Mode::Pause));
    assert_eq!(paused.in_flight, 2_400, "the fade's audio, then silence");

    // Resumed: the old audio plays out first, so while it does each
    // period's audio is heard as it is credited and the held-back amount
    // stays put; once the silence reaches the far end it holds back more.
    let held: Vec<u64> = (0..4)
        .map(|_| {
            render(&mut renderer, &mut consumer, 480, play(1.0))
                .1
                .in_flight
        })
        .collect();
    assert_eq!(held, [2_400, 2_400, 2_880, 2_880]);
}

#[test]
fn audio_handed_over_ahead_of_silence_waits_its_turn() {
    // An underrun after 240 frames of a fresh output: the audio is ahead
    // of the silence in the device and none of it has been heard.
    let (_producer, mut consumer) = ones(240 * CHANNELS);
    let mut renderer = PeriodRenderer::new(RATE, CHANNELS);
    renderer.note_latency(Some(Duration::from_millis(20)));
    let (_, rendered) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert_eq!(rendered.credited, 480);
    assert_eq!(rendered.in_flight, 480);
}

#[test]
fn a_play_after_a_drain_fades_in_from_silence() {
    // The ring refilled under a drain whose fade had not ended: the next
    // position starts from silence, not from where the fade had got to.
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);
    render(&mut renderer, &mut consumer, 64, cue(Mode::Drain));
    assert!(consumer.slots() > 0);
    let (out, _) = render(&mut renderer, &mut consumer, 1, play(1.0));
    assert!(out[0] < 0.01, "first frame: {}", out[0]);
}

/// A renderer, its fade open, that has just taken the last sample of a
/// ring of 1.0 without running dry, and the producer to refill it.
fn emptied_on_the_last_sample() -> (PeriodRenderer, Producer<f32>, Consumer<f32>) {
    let (mut producer, mut consumer) = RingBuffer::<f32>::new(4_096);
    for _ in 0..(FADE_FRAMES + 480) * CHANNELS {
        producer.push(1.0).expect("ring has room");
    }
    let mut renderer = open_renderer(&mut consumer);
    let (out, _) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert!(consumer.is_empty());
    assert_eq!(out[out.len() - 1], 1.0);
    for _ in 0..480 * CHANNELS {
        producer.push(-1.0).expect("ring has room");
    }
    (renderer, producer, consumer)
}

#[test]
fn a_move_on_an_empty_ring_fades_in_from_silence() {
    // The decoder moved with nothing to drain: the last period took the
    // last sample at full gain, and the new position must not follow it
    // at full gain too.
    let (mut renderer, _producer, mut consumer) = emptied_on_the_last_sample();
    let moved = AtomicU32::new(1);
    let (out, _) = render_moved(&mut renderer, &mut consumer, 480, play(1.0), &moved);
    assert!(out[0].abs() < 0.01, "first frame: {}", out[0]);
    assert!(largest_step(&out) < 0.01);
}

#[test]
fn a_move_made_while_a_period_plays_fades_in_from_silence() {
    // The decoder empties-checks, bumps and refills between two frames of
    // the same period: the ring never runs dry, and the count read at the
    // start of the period is already stale when the new position arrives.
    const OLD: usize = 64;
    let (mut producer, mut consumer) = RingBuffer::<f32>::new(4_096);
    for _ in 0..(FADE_FRAMES + OLD) * CHANNELS {
        producer.push(1.0).expect("ring has room");
    }
    let mut renderer = open_renderer(&mut consumer);
    let restart = AtomicU32::new(0);
    let mut written = 0;
    let mut out = vec![f32::NAN; 2 * OLD * CHANNELS];
    renderer.render(&mut consumer, &mut out, play(1.0), &restart, |slot, v| {
        *slot = v;
        written += 1;
        if written == OLD * CHANNELS {
            // The decoder's side, right after the last old sample left.
            restart.fetch_add(1, Ordering::Release);
            for _ in 0..OLD * CHANNELS {
                producer.push(-1.0).expect("ring has room");
            }
        }
    });
    assert_eq!(out[OLD * CHANNELS - 1], 1.0);
    let first_new = out[OLD * CHANNELS];
    assert!(
        first_new.abs() < 0.01,
        "first frame of the move: {first_new}"
    );
}

#[test]
fn a_move_made_after_a_frame_found_the_ring_empty_waits_for_the_next() {
    // The frame finds the ring empty; the decoder bumps and refills before
    // that frame is done. Nothing of the new position may play in it, and
    // the next frame, which reads the count again, fades it in.
    const OLD: usize = 64;
    let (mut producer, mut consumer) = RingBuffer::<f32>::new(4_096);
    for _ in 0..(FADE_FRAMES + OLD) * CHANNELS {
        producer.push(1.0).expect("ring has room");
    }
    let mut renderer = open_renderer(&mut consumer);
    let restart = AtomicU32::new(0);
    let mut written = 0;
    let mut out = vec![f32::NAN; 2 * OLD * CHANNELS];
    renderer.render(&mut consumer, &mut out, play(1.0), &restart, |slot, v| {
        *slot = v;
        written += 1;
        if written == OLD * CHANNELS + 1 {
            // The decoder's side, after the empty frame's first slot.
            restart.fetch_add(1, Ordering::Release);
            for _ in 0..OLD * CHANNELS {
                producer.push(-1.0).expect("ring has room");
            }
        }
    });
    let empty = &out[OLD * CHANNELS..(OLD + 1) * CHANNELS];
    assert!(
        empty.iter().all(|s| *s == 0.0),
        "the empty frame: {empty:?}"
    );
    let next = out[(OLD + 1) * CHANNELS];
    assert!(next.abs() < 0.01, "the frame after: {next}");
}

#[test]
fn audio_that_carries_on_after_an_empty_ring_stays_open() {
    // The same ring refilled in time by the same position: no restart, so
    // nothing dips.
    let (mut renderer, _producer, mut consumer) = emptied_on_the_last_sample();
    let (out, _) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert_eq!(out[0], -1.0);
}

#[test]
fn an_output_that_reports_no_latency_holds_nothing_back() {
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = PeriodRenderer::new(RATE, CHANNELS);
    let (_, rendered) = render(&mut renderer, &mut consumer, 480, play(1.0));
    assert_eq!(rendered.in_flight, 0);
}

/// A xorshift, so the scenario below is the same on every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

/// FNV-1a over everything an output hands on.
struct Digest(u64);

impl Digest {
    fn take(&mut self, word: u64) {
        for byte in word.to_le_bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01B3);
        }
    }
}

/// Two thousand periods in the life of an output: every size of period,
/// plays, pauses and drains of a few periods, the volume moving, the ring
/// fed too little and running dry, the decoder moving on an empty ring, a
/// latency that wanders. Each period is rendered by `period`, and what it
/// wrote and reported goes into the digest returned.
fn long_scenario(
    mut period: impl FnMut(
        &mut PeriodRenderer,
        &mut Consumer<f32>,
        &mut [f32],
        Cue,
        &AtomicU32,
    ) -> Rendered,
) -> u64 {
    let mut dice = Dice(0x2545_F491_4F6C_DD1D);
    let mut digest = Digest(0xCBF2_9CE4_8422_2325);
    let (mut producer, mut consumer) = RingBuffer::<f32>::new(48_000);
    let mut renderer = PeriodRenderer::new(RATE, CHANNELS);
    let restart = AtomicU32::new(0);
    let (mut mode, mut left, mut gain, mut fed) = (Mode::Play, 0u64, 1.0_f32, 0u64);
    for _ in 0..2_000 {
        if left == 0 {
            (mode, left) = match dice.roll(10) {
                0 => (Mode::Pause, 1 + dice.roll(4)),
                1 => (Mode::Drain, 1 + dice.roll(3)),
                _ => (Mode::Play, 1 + dice.roll(12)),
            };
        }
        left -= 1;
        if dice.roll(6) == 0 {
            gain = dice.roll(101) as f32 / 100.0;
        }
        if dice.roll(40) == 0 && consumer.is_empty() {
            restart.fetch_add(1, Ordering::Release);
        }
        if dice.roll(5) != 0 {
            renderer.note_latency(Some(Duration::from_micros(dice.roll(60_000))));
        }
        // Most of the time more than a period, sometimes too little.
        let feed = dice.roll(3_000) as usize;
        for _ in 0..feed.min(producer.slots()) {
            let sample = ((fed % 977) as f32 / 488.5 - 1.0) * 0.9;
            producer.push(sample).expect("room was checked");
            fed += 1;
        }
        let frames = 1 + dice.roll(1_024) as usize;
        let mut out = vec![f32::NAN; frames * CHANNELS];
        let rendered = period(
            &mut renderer,
            &mut consumer,
            &mut out,
            Cue { mode, gain },
            &restart,
        );
        out.iter().for_each(|s| digest.take(u64::from(s.to_bits())));
        digest.take(rendered.credited);
        digest.take(rendered.in_flight);
    }
    digest.0
}

/// What [`long_scenario`] came to on the renderer as it was before an output
/// could be copied to others. An output that is not copied must go on
/// handing the device the same bits.
const LONG_SCENARIO: u64 = 0x309B_8859_CCAF_42DF;

#[test]
fn an_output_that_is_not_copied_plays_the_same_bits_as_before() {
    let digest = long_scenario(|renderer, consumer, out, cue, restart| {
        renderer.render(consumer, out, cue, restart, |slot, v| *slot = v)
    });
    assert_eq!(digest, LONG_SCENARIO, "{digest:#018X}");
}

/// A history for a stereo output at [`RATE`], and its writing side.
fn history() -> (Arc<Tap>, TapWriter) {
    let tap = Tap::new(RATE, ChannelLayout::from_count(CHANNELS));
    (tap.clone(), TapWriter::new(tap))
}

/// [`render`] with the period copied at `copy_gain`: what the device was
/// handed, and what the history took.
fn render_copied(
    renderer: &mut PeriodRenderer,
    consumer: &mut Consumer<f32>,
    frames: usize,
    cue: Cue,
    (tap, writer): &mut (Arc<Tap>, TapWriter),
    copy_gain: f32,
) -> (Vec<f32>, Vec<f32>) {
    let mut out = vec![f32::NAN; frames * CHANNELS];
    let start = tap.written();
    let mut period = writer.period(frames, 0);
    let copy = Copy {
        to: &mut period,
        gain: copy_gain,
    };
    let restart = AtomicU32::new(0);
    renderer.render_copied(consumer, &mut out, cue, &restart, Some(copy), |slot, v| {
        *slot = v
    });
    drop(period);
    let mut copied = vec![f32::NAN; frames * CHANNELS];
    tap.read(start, &mut copied)
        .expect("the period was written");
    (out, copied)
}

#[test]
fn an_output_that_is_copied_plays_the_same_bits_too() {
    let (tap, mut writer) = history();
    let mut frames = 0;
    let digest = long_scenario(|renderer, consumer, out, cue, restart| {
        frames += (out.len() / CHANNELS) as u64;
        let mut period = writer.period(out.len() / CHANNELS, 0);
        let copy = Copy {
            to: &mut period,
            gain: 0.37,
        };
        renderer.render_copied(consumer, out, cue, restart, Some(copy), |slot, v| *slot = v)
    });
    assert_eq!(digest, LONG_SCENARIO, "{digest:#018X}");
    // Every frame handed to the device went into the history, silence
    // included.
    assert_eq!(tap.written(), frames);
}

#[test]
fn the_copy_leaves_the_volume_out() {
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);
    let mut history = history();
    let (out, copied) = render_copied(
        &mut renderer,
        &mut consumer,
        480,
        play(0.25),
        &mut history,
        1.0,
    );
    // The device gets the volume, reached by the end of the period; the
    // history gets the ring as it is.
    assert_eq!(out[out.len() - 1], 0.25);
    assert!(copied.iter().all(|s| *s == 1.0), "{:?}", &copied[..4]);
}

#[test]
fn the_copy_carries_the_fades_and_the_silences() {
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);
    let mut history = history();
    // A pause: the 5 ms fade out, then silence, in the history as on the
    // device.
    let (out, copied) = render_copied(
        &mut renderer,
        &mut consumer,
        480,
        cue(Mode::Pause),
        &mut history,
        1.0,
    );
    assert_eq!(out, copied);
    assert!(copied[0] < 1.0 && copied[0] > 0.9);
    assert!(copied[(FADE_FRAMES - 1) * CHANNELS..]
        .iter()
        .all(|s| *s == 0.0));
    // And the fade back in.
    let (out, copied) = render_copied(
        &mut renderer,
        &mut consumer,
        480,
        play(1.0),
        &mut history,
        1.0,
    );
    assert_eq!(out, copied);
    assert!(copied[0] > 0.0 && copied[0] < 0.01);
    // A ring that runs dry: the frames it could not fill are silence there
    // too.
    let (_producer, mut short) = ones(100 * CHANNELS);
    let (out, copied) = render_copied(&mut renderer, &mut short, 480, play(1.0), &mut history, 1.0);
    assert_eq!(out, copied);
    assert!(copied[100 * CHANNELS..].iter().all(|s| *s == 0.0));
}

#[test]
fn the_copy_s_gain_moves_as_a_slope_of_its_own() {
    let (_producer, mut consumer) = ones(48_000);
    let mut renderer = open_renderer(&mut consumer);
    let mut history = history();
    // A copy that starts takes its gain at once: there is no last period to
    // come from.
    let (_, copied) = render_copied(
        &mut renderer,
        &mut consumer,
        480,
        play(1.0),
        &mut history,
        0.5,
    );
    assert!(copied.iter().all(|s| *s == 0.5));
    // Then to silence over the period, as a mute does, while the device's
    // own gain stays where it is.
    let (out, copied) = render_copied(
        &mut renderer,
        &mut consumer,
        480,
        play(1.0),
        &mut history,
        0.0,
    );
    assert!(out.iter().all(|s| *s == 1.0));
    assert_eq!(copied[copied.len() - 1], 0.0);
    assert!(largest_step(&copied) < 0.5 / 479.0);
    // A gain that comes back during a pause is not heard on the pause's
    // fade: it stays where it was until the ring plays again.
    let (_, copied) = render_copied(
        &mut renderer,
        &mut consumer,
        480,
        cue(Mode::Pause),
        &mut history,
        1.0,
    );
    assert!(copied.iter().all(|s| *s == 0.0), "heard on the fade out");
    let (_, copied) = render_copied(
        &mut renderer,
        &mut consumer,
        480,
        play(1.0),
        &mut history,
        1.0,
    );
    assert_eq!(copied[copied.len() - 1], 1.0);
    // A copy that stopped and starts again starts as a new one.
    render(&mut renderer, &mut consumer, 480, play(1.0));
    let (_, copied) = render_copied(
        &mut renderer,
        &mut consumer,
        480,
        play(1.0),
        &mut history,
        0.8,
    );
    assert!(copied.iter().all(|s| *s == 0.8));
}
