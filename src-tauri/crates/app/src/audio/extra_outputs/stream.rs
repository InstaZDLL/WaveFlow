//! One added output: a cpal stream on its own thread, whose callback is a
//! [`Follower`].
//!
//! Much less than the main output's thread, on purpose. It follows no
//! default device, never falls back to another one and rebuilds nothing: a
//! stream that fails says so once and is closed, and the worker tries its
//! device again later.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use crossbeam_channel::{bounded, Receiver, Sender};
use std::time::Duration;
use waveflow_core::playback::channels::ChannelLayout;
use waveflow_core::playback::fan_out::{self, FollowCue, Follower, FollowerSource, Handoff, Heard};

use crate::audio::output::{device_key, silence_alsa_stderr};

/// How long a stream that is being closed is given to fade out: its gain
/// reaches silence over one period, and a period is rarely past 20 ms.
const FADE_OUT: Duration = Duration::from_millis(30);

/// What is set from outside and read by the callback.
pub(super) struct Controls {
    gain_bits: AtomicU32,
    delay_ms: AtomicU32,
    /// The stream reported an error it does not play through.
    failed: AtomicBool,
    /// What its last period did ([`Heard`]), for the worker's log: whether
    /// it follows, its correction in millionths, how far from its place it
    /// is and the distance it holds behind the main output, in
    /// microseconds, and how many times it took its place.
    following: AtomicBool,
    correction_ppm: AtomicI32,
    error_us: AtomicI32,
    distance_us: AtomicU32,
    placements: AtomicU32,
    /// How long a sample handed to this stream takes to be heard, as its
    /// backend last said, in microseconds. With the distance, it is what a
    /// measured gap between two devices is made of.
    latency_us: AtomicU32,
}

impl Controls {
    /// Those of a stream that is being opened: silent until it is given a
    /// volume.
    fn silent(delay_ms: u32) -> Arc<Self> {
        Arc::new(Self {
            gain_bits: AtomicU32::new(0.0_f32.to_bits()),
            delay_ms: AtomicU32::new(delay_ms),
            failed: AtomicBool::new(false),
            following: AtomicBool::new(false),
            correction_ppm: AtomicI32::new(0),
            error_us: AtomicI32::new(0),
            distance_us: AtomicU32::new(0),
            placements: AtomicU32::new(0),
            latency_us: AtomicU32::new(0),
        })
    }

    /// Its volume and delay, heard from the next period.
    pub fn set(&self, gain: f32, delay_ms: u32) {
        self.gain_bits.store(gain.to_bits(), Ordering::Relaxed);
        self.delay_ms.store(delay_ms, Ordering::Relaxed);
    }

    /// Silence from the next period, reached as a slope.
    pub fn silence(&self) {
        self.gain_bits.store(0.0_f32.to_bits(), Ordering::Relaxed);
    }

    /// The gain its callback plays at.
    #[cfg(test)]
    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }

    /// Audio-thread code: plain stores.
    fn note(&self, heard: Heard, latency: Option<Duration>) {
        self.distance_us
            .store((heard.distance_s * 1e6).round() as u32, Ordering::Relaxed);
        if let Some(latency) = latency {
            self.latency_us.store(
                u32::try_from(latency.as_micros()).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
        }
        self.following.store(heard.following, Ordering::Relaxed);
        self.correction_ppm
            .store(heard.correction_ppm.round() as i32, Ordering::Relaxed);
        self.error_us
            .store((heard.error_s * 1e6).round() as i32, Ordering::Relaxed);
        self.placements.store(heard.placements, Ordering::Relaxed);
    }
}

/// An added output that is open.
pub(super) struct ExtraStream {
    pub id: String,
    pub sample_rate: u32,
    pub layout: ChannelLayout,
    /// Where its callback is handed the history to read.
    pub source: Arc<Handoff<FollowerSource>>,
    /// The main output whose history it was last handed.
    pub source_of: Option<u64>,
    controls: Arc<Controls>,
    shutdown: Sender<()>,
    join: JoinHandle<()>,
}

impl ExtraStream {
    /// Open the device `id`, and no other. Blocks until its stream plays or
    /// is refused. It plays silence until it is given a volume.
    pub fn open(id: &str, delay_ms: u32) -> Result<Self, String> {
        // The clock every callback reads is set going here: its first
        // reading takes a lock once, and that must not be a callback's.
        let _ = fan_out::now_ns();
        let (source, receiver) = Handoff::new();
        let controls = Controls::silent(delay_ms);
        let (shutdown, stopped) = bounded::<()>(1);
        let (opened_tx, opened) = bounded(1);
        let parts = (receiver, controls.clone());
        let device = id.to_string();
        let join = std::thread::Builder::new()
            .name("waveflow-extra-output".into())
            .spawn(move || thread_main(&device, parts, &stopped, &opened_tx))
            .map_err(|e| format!("spawn output thread: {e}"))?;
        match opened.recv() {
            Ok(Ok((sample_rate, layout))) => Ok(Self {
                id: id.to_string(),
                sample_rate,
                layout,
                source,
                source_of: None,
                controls,
                shutdown,
                join,
            }),
            Ok(Err(err)) => {
                let _ = join.join();
                Err(err)
            }
            Err(_) => Err("output thread died before its stream opened".into()),
        }
    }

    /// An output with no device behind it, for a test of the worker: a
    /// thread that waits to be stopped, and nothing that plays.
    #[cfg(test)]
    pub fn without_a_device(id: &str, delay_ms: u32) -> Self {
        let (source, _receiver) = Handoff::new();
        let (shutdown, stopped) = bounded::<()>(1);
        Self {
            id: id.to_string(),
            sample_rate: 44_100,
            layout: ChannelLayout::from_count(2),
            source,
            source_of: None,
            controls: Controls::silent(delay_ms),
            shutdown,
            join: std::thread::spawn(move || {
                let _ = stopped.recv();
            }),
        }
    }

    pub fn failed(&self) -> bool {
        self.controls.failed.load(Ordering::Acquire)
    }

    /// Where its volume and delay are set.
    pub fn controls(&self) -> Arc<Controls> {
        self.controls.clone()
    }

    /// How it follows the main output, for the log: two sound cards are
    /// never told apart by ear, and a report of one that drifts needs the
    /// figures.
    pub fn log(&self) {
        tracing::info!(
            device = %self.id,
            following = self.controls.following.load(Ordering::Relaxed),
            correction_ppm = self.controls.correction_ppm.load(Ordering::Relaxed),
            off_by_us = self.controls.error_us.load(Ordering::Relaxed),
            distance_us = self.controls.distance_us.load(Ordering::Relaxed),
            latency_us = self.controls.latency_us.load(Ordering::Relaxed),
            placements = self.controls.placements.load(Ordering::Relaxed),
            "simultaneous outputs: following the main output"
        );
    }

    /// Fade out, drop the stream and wait for its thread. A stream that
    /// failed plays nothing to fade.
    pub fn stop(self) {
        if !self.failed() {
            self.controls.silence();
            std::thread::sleep(FADE_OUT);
        }
        let _ = self.shutdown.send(());
        let _ = self.join.join();
    }
}

/// What a stream's callbacks own.
type Parts = (fan_out::Receiver<FollowerSource>, Arc<Controls>);

/// Thread body: owns the `!Send` stream from its opening to its drop.
fn thread_main(
    id: &str,
    parts: Parts,
    stopped: &Receiver<()>,
    opened: &Sender<Result<(u32, ChannelLayout), String>>,
) {
    let built = silence_alsa_stderr(|| build(id, parts));
    let (stream, sample_rate, layout) = match built {
        Ok(built) => built,
        Err(err) => {
            let _ = opened.send(Err(err));
            return;
        }
    };
    if let Err(err) = stream.play() {
        let _ = opened.send(Err(format!("stream play: {err}")));
        return;
    }
    let _ = opened.send(Ok((sample_rate, layout)));
    let _ = stopped.recv();
    drop(stream);
}

/// Find the device `id` among those connected and open a stream on it at the
/// configuration it runs at.
fn build(id: &str, parts: Parts) -> Result<(Stream, u32, ChannelLayout), String> {
    let host = cpal::default_host();
    let device = host
        .output_devices()
        .map_err(|e| format!("enumerate output devices: {e}"))?
        .find(|device| device_key(device).as_deref() == Some(id))
        .ok_or_else(|| "device not connected".to_string())?;
    let default = device
        .default_output_config()
        .map_err(|e| format!("default output config: {e}"))?;
    let (format, channels, sample_rate) = (
        default.sample_format(),
        default.channels(),
        default.sample_rate(),
    );
    let config: StreamConfig = default.into();
    let stream = match format {
        SampleFormat::F32 => open::<f32>(&device, config, parts),
        SampleFormat::F64 => open::<f64>(&device, config, parts),
        SampleFormat::I32 => open::<i32>(&device, config, parts),
        SampleFormat::I24 => open::<cpal::I24>(&device, config, parts),
        SampleFormat::I16 => open::<i16>(&device, config, parts),
        SampleFormat::U16 => open::<u16>(&device, config, parts),
        other => Err(format!("unsupported sample format: {other:?}")),
    }?;
    // The same reading of a shared stream's channels as the main output's.
    #[cfg(target_os = "linux")]
    let layout = ChannelLayout::alsa_default(usize::from(channels));
    #[cfg(not(target_os = "linux"))]
    let layout = ChannelLayout::from_count(usize::from(channels));
    Ok((stream, sample_rate, layout))
}

/// The largest sample that converts to `I24` without overflow, as on the
/// main output.
const I24_CEILING: f32 = 8_388_607.0 / 8_388_608.0;

fn open<T>(
    device: &cpal::Device,
    config: StreamConfig,
    (mut source, controls): Parts,
) -> Result<Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32> + Send + 'static,
{
    // Built here, outside the callback, which never allocates.
    let mut follower = Follower::new(config.sample_rate, usize::from(config.channels));
    let ceiling = if T::FORMAT == SampleFormat::I24 {
        I24_CEILING
    } else {
        1.0
    };
    let errors = controls.clone();
    // On ALSA and WASAPI this runs on the audio thread: it raises a flag
    // and nothing else, and the worker, which looks every second, closes
    // the stream and logs. An underrun cpal recovered from and a notice that
    // leaves the stream playing are not failures.
    let on_error = move |err: cpal::Error| {
        let plays_on = matches!(
            err.kind(),
            cpal::ErrorKind::Xrun
                | cpal::ErrorKind::DeviceChanged
                | cpal::ErrorKind::RealtimeDenied
        );
        if !plays_on {
            errors.failed.store(true, Ordering::Release);
        }
    };
    device
        .build_output_stream(
            config,
            move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
                // Another main output's history is taken once this one has
                // faded out of the last.
                if source.pending() && follower.leave() {
                    source.adopt();
                    follower.source_changed();
                }
                let cue = FollowCue {
                    gain: f32::from_bits(controls.gain_bits.load(Ordering::Relaxed)),
                    delay_ms: controls.delay_ms.load(Ordering::Relaxed),
                };
                // The resampler can overshoot a full-scale peak by a little,
                // and not every integer conversion saturates.
                let heard =
                    follower.render(source.get(), out, fan_out::now_ns(), cue, |slot, value| {
                        *slot = T::from_sample(value.clamp(-1.0, ceiling));
                    });
                let stamp = info.timestamp();
                controls.note(heard, stamp.playback.checked_duration_since(stamp.callback));
            },
            on_error,
            None,
        )
        .map_err(|e| format!("build_output_stream: {e}"))
}
