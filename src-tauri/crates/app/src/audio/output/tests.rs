use std::sync::atomic::Ordering;
use std::time::Duration;

use super::fill_pcm_period;
use super::period::PeriodRenderer;
use crate::audio::state::SharedPlayback;
use rtrb::{Consumer, RingBuffer};

/// A stereo renderer at 48 kHz whose opening fade-in has played, on a
/// ring of 1.0 deep enough for every test here.
fn opened(shared: &SharedPlayback) -> (PeriodRenderer, rtrb::Producer<f32>, Consumer<f32>) {
    let (mut producer, mut consumer) = RingBuffer::<f32>::new(48_000);
    for _ in 0..40_000 {
        producer.push(1.0).expect("ring has room");
    }
    let mut renderer = PeriodRenderer::new(48_000, 2);
    let mut warm = [0.0_f32; 480];
    fill_pcm_period(shared, &mut renderer, &mut consumer, &mut warm, None);
    shared.samples_played.store(0, Ordering::Relaxed);
    (renderer, producer, consumer)
}

#[test]
fn a_dry_ring_yields_silence_that_is_not_credited() {
    // The counter drives the progress bar and play crediting: an
    // underrun must leave the track where it was, not advance it.
    let shared = SharedPlayback::new();
    let (_producer, mut consumer) = RingBuffer::<f32>::new(8);
    let mut renderer = PeriodRenderer::new(48_000, 2);
    let mut samples = [1.0_f32; 4];
    let written = fill_pcm_period(&shared, &mut renderer, &mut consumer, &mut samples, None);
    assert_eq!(written, 0);
    assert_eq!(samples, [0.0; 4]);
    assert_eq!(shared.samples_played.load(Ordering::Relaxed), 0);
}

#[test]
fn volume_is_applied_here_because_a_raw_device_has_no_mixer() {
    let shared = SharedPlayback::new();
    shared.set_volume(0.5);
    let (mut renderer, _producer, mut consumer) = opened(&shared);
    let mut samples = [0.0_f32; 4];
    let written = fill_pcm_period(&shared, &mut renderer, &mut consumer, &mut samples, None);
    assert_eq!(written, 4);
    assert_eq!(samples, [0.5; 4]);
    assert_eq!(shared.samples_played.load(Ordering::Relaxed), 4);
}

#[test]
fn the_mono_switch_is_not_the_output_s_job() {
    // Folded on the decoder thread, before the balance; folding again
    // here would average a balanced frame back over both speakers.
    let shared = SharedPlayback::new();
    shared.mono_enabled.store(true, Ordering::Relaxed);
    let (mut renderer, _producer, _consumer) = opened(&shared);
    let (mut producer, mut consumer) = RingBuffer::<f32>::new(8);
    producer.push(0.0).expect("ring has room");
    producer.push(1.0).expect("ring has room");
    let mut samples = [0.5_f32; 2];
    let written = fill_pcm_period(&shared, &mut renderer, &mut consumer, &mut samples, None);
    assert_eq!(written, 2);
    assert_eq!(samples, [0.0, 1.0]);
}

#[test]
fn a_pause_counts_its_fade_and_a_drain_does_not() {
    // A pause's fade is heard and the resume carries on after it; a
    // drain's belongs to the position the clock has already left.
    let shared = SharedPlayback::new();
    let (mut renderer, _producer, mut consumer) = opened(&shared);
    let mut samples = [0.0_f32; 960];

    shared.paused_output.store(true, Ordering::Release);
    fill_pcm_period(&shared, &mut renderer, &mut consumer, &mut samples, None);
    assert_eq!(shared.samples_played.load(Ordering::Relaxed), 480);
    let held = consumer.slots();
    fill_pcm_period(&shared, &mut renderer, &mut consumer, &mut samples, None);
    assert_eq!(
        consumer.slots(),
        held,
        "paused: the ring is kept for the resume"
    );

    shared.paused_output.store(false, Ordering::Release);
    fill_pcm_period(&shared, &mut renderer, &mut consumer, &mut samples, None);
    shared.samples_played.store(0, Ordering::Relaxed);
    shared.drain_silent.store(true, Ordering::Release);
    fill_pcm_period(&shared, &mut renderer, &mut consumer, &mut samples, None);
    assert_eq!(shared.samples_played.load(Ordering::Relaxed), 0);
    assert_eq!(consumer.slots(), 0, "drained once the fade has played");
}

#[test]
fn the_pause_wins_over_a_drain() {
    // As before the fades: a drain raised under a pause does not pop the
    // ring, and the decoder clears the pause first when it means to drain.
    let shared = SharedPlayback::new();
    let (mut renderer, _producer, mut consumer) = opened(&shared);
    let mut samples = [0.0_f32; 960];
    shared.paused_output.store(true, Ordering::Release);
    fill_pcm_period(&shared, &mut renderer, &mut consumer, &mut samples, None);
    shared.drain_silent.store(true, Ordering::Release);
    let held = consumer.slots();
    fill_pcm_period(&shared, &mut renderer, &mut consumer, &mut samples, None);
    assert_eq!(consumer.slots(), held);
}

#[test]
fn the_latency_and_what_the_device_holds_are_published() {
    let shared = SharedPlayback::new();
    shared.sample_rate.store(48_000, Ordering::Relaxed);
    shared.channels.store(2, Ordering::Relaxed);
    let (mut renderer, _producer, mut consumer) = opened(&shared);
    let mut samples = [0.0_f32; 960];
    // Five periods of 480 frames, 10 ms each, with 20 ms of latency.
    for _ in 0..5 {
        fill_pcm_period(
            &shared,
            &mut renderer,
            &mut consumer,
            &mut samples,
            Some(Duration::from_millis(20)),
        );
    }
    assert_eq!(shared.output_latency_ms(), 20);
    // The latency runs to the first frame of the last period, which is
    // all still to be heard behind it.
    assert_eq!(shared.output_in_flight.load(Ordering::Relaxed), 1_920 + 960);
    assert_eq!(shared.written_position_ms(), 50);
    assert_eq!(
        shared.current_position_ms(),
        20,
        "what is heard trails by the latency and the period"
    );

    shared.forget_output_latency();
    assert_eq!(shared.output_latency_ms(), 0);
    assert_eq!(shared.current_position_ms(), 50);
}

#[test]
fn a_full_scale_sample_stays_in_range_as_i24() {
    use cpal::Sample;
    // Unbounded, +1.0 lands one past the largest 24-bit value.
    assert_eq!(cpal::I24::from_sample(1.0_f32).inner(), 8_388_608);
    let peak = cpal::I24::from_sample(1.0_f32.min(super::I24_CEILING));
    assert_eq!(peak.inner(), 8_388_607);
    assert_eq!(cpal::I24::from_sample(-1.0_f32).inner(), -8_388_608);
}

/// A shared state whose simultaneous outputs are on: nothing is copied
/// while they are off.
fn shared_with_outputs_on() -> SharedPlayback {
    use waveflow_core::playback::fan_out::Choices;

    let shared = SharedPlayback::new();
    let devices = Choices::parse(r#"[{"id": "cable", "selected": true}]"#);
    let asked_at = shared.extra_outputs.offs();
    shared
        .extra_outputs
        .apply_for(1, devices, Some(true), asked_at);
    shared
}

/// One period of a stereo output on a ring of 1.0, copied: what the device
/// and the history were handed.
fn copied_period(
    shared: &SharedPlayback,
    renderer: &mut PeriodRenderer,
    consumer: &mut Consumer<f32>,
) -> ([f32; 2], [f32; 2]) {
    use waveflow_core::playback::channels::ChannelLayout;
    use waveflow_core::playback::fan_out::{Tap, TapWriter};

    let tap = Tap::new(48_000, ChannelLayout::from_count(2));
    let mut writer = TapWriter::new(tap.clone());
    let mut samples = [0.0_f32; 960];
    super::render_period(
        shared,
        renderer,
        consumer,
        &mut samples,
        None,
        Some(&mut writer),
        |slot, v| *slot = v,
    );
    let mut copied = [0.0_f32; 960];
    tap.read(0, &mut copied).expect("the period was copied");
    ([samples[958], samples[959]], [copied[958], copied[959]])
}

#[test]
fn the_copy_has_the_normalization_and_not_the_volume() {
    let shared = shared_with_outputs_on();
    shared.set_volume(0.5);
    shared.normalize_enabled.store(true, Ordering::Relaxed);
    let (mut renderer, _producer, mut consumer) = opened(&shared);
    let (device, copied) = copied_period(&shared, &mut renderer, &mut consumer);
    let normalized = crate::audio::state::NORMALIZE_GAIN;
    assert_eq!(device, [0.5 * normalized; 2]);
    assert_eq!(copied, [normalized; 2]);
    // The play clock is the device's, whether it is copied or not.
    assert_eq!(shared.samples_played.load(Ordering::Relaxed), 960);
}

#[test]
fn a_muted_player_and_the_sleep_fade_reach_the_copy() {
    let shared = shared_with_outputs_on();
    let (mut renderer, _producer, mut consumer) = opened(&shared);
    // The sleep timer's fade, half way down.
    shared.extra_outputs.set_fade(0.5);
    let (_, copied) = copied_period(&shared, &mut renderer, &mut consumer);
    assert_eq!(copied, [0.5; 2]);
    shared.extra_outputs.set_fade(1.0);
    // A volume of zero is how the player is muted: every output is.
    shared.set_volume(0.0);
    let (device, copied) = copied_period(&shared, &mut renderer, &mut consumer);
    assert_eq!((device, copied), ([0.0; 2], [0.0; 2]));
    // Any other volume is the main output's alone.
    shared.set_volume(0.01);
    let (_, copied) = copied_period(&shared, &mut renderer, &mut consumer);
    assert_eq!(copied, [1.0; 2]);
}
