//! Local and radio output for the experiment. Core decodes/resamples outside the
//! device callback. The callback only touches atomics and the SPSC buffer.

mod spectrum;

use crate::online::radio::{self, Station};
use anyhow::{anyhow, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    FromSample, SampleFormat, SizedSample,
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
        mpsc, Arc, OnceLock,
    },
    thread,
    time::Duration,
};
use waveflow_core::playback::{
    channels::ChannelLayout,
    equalizer::{EqProcessor, EqShared},
    stream::ActiveStream,
    stretch::TimeShift,
};

pub struct Options {
    pub device_id: Option<String>,
    pub shift: TimeShift,
    pub eq: Arc<EqShared>,
    pub spectrum: bool,
}

#[derive(Clone)]
pub struct DeviceInfo {
    pub id: cpal::DeviceId,
    pub name: String,
    pub format: Option<String>,
    pub system_default: bool,
}

pub fn output_devices() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default_id = host
        .default_output_device()
        .and_then(|device| device.id().ok());
    let mut seen = std::collections::HashSet::new();
    let mut list: Vec<_> = host
        .output_devices()?
        .take(96)
        .filter_map(|device| {
            let id = device.id().ok()?;
            if !seen.insert(id.clone()) {
                return None;
            }
            let name = device
                .description()
                .ok()
                .map(|d| d.name().to_owned())
                .unwrap_or_else(|| id.id().to_owned());
            let format = device.default_output_config().ok().map(|config| {
                format!(
                    "{} ch · {} kHz · {}",
                    config.channels(),
                    f64::from(config.sample_rate()) / 1000.,
                    config.sample_format()
                )
            });
            Some(DeviceInfo {
                system_default: default_id.as_ref() == Some(&id),
                id,
                name,
                format,
            })
        })
        .collect();
    list.sort_by(|a, b| {
        b.system_default
            .cmp(&a.system_default)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(list)
}

pub struct OutputInfo {
    pub name: String,
    pub rate: u32,
    pub channels: u16,
}

#[derive(Default)]
struct Signal {
    cancelled: Arc<AtomicBool>,
    paused: AtomicBool,
    ended: AtomicBool,
    failed: AtomicBool,
    samples: AtomicU64,
    rate: AtomicU32,
    output_info: OnceLock<OutputInfo>,
    volume: AtomicU32,
    spectrum: spectrum::Tap,
}

enum Source {
    Local(PathBuf),
    Live(Station),
    Seekable(crate::online::podcasts::StreamRequest),
}

pub struct Output {
    signal: Arc<Signal>,
    offset: u64,
    speed: f32,
    errors: mpsc::Receiver<String>,
}

impl Output {
    pub fn start(
        path: PathBuf,
        duration: u64,
        offset: u64,
        volume: u8,
        paused: bool,
        options: Options,
    ) -> Result<Self> {
        Self::start_source(
            Source::Local(path),
            duration,
            offset,
            volume,
            paused,
            options,
        )
    }

    pub fn start_radio(station: Station, volume: u8, options: Options) -> Result<Self> {
        Self::start_source(Source::Live(station), 0, 0, volume, false, options)
    }

    pub fn start_seekable_stream(
        stream: crate::online::podcasts::StreamRequest,
        duration: u64,
        offset: u64,
        volume: u8,
        paused: bool,
        options: Options,
    ) -> Result<Self> {
        Self::start_source(
            Source::Seekable(stream),
            duration,
            offset,
            volume,
            paused,
            options,
        )
    }

    fn start_source(
        source: Source,
        duration: u64,
        offset: u64,
        volume: u8,
        paused: bool,
        options: Options,
    ) -> Result<Self> {
        let signal = Arc::new(Signal::default());
        signal.volume.store(volume.into(), Relaxed);
        signal.spectrum.set_enabled(options.spectrum);
        signal.paused.store(paused, Relaxed);
        let (sender, errors) = mpsc::channel();
        let worker = signal.clone();
        let speed = options.shift.speed;
        thread::Builder::new()
            .name("studio-audio".into())
            .spawn(move || {
                if let Err(error) = run(source, duration, offset, &worker, options) {
                    if !worker.cancelled.load(Relaxed) {
                        let _ = sender.send(error.to_string());
                    }
                }
                worker.ended.store(true, Relaxed);
            })?;
        Ok(Self {
            signal,
            offset,
            speed,
            errors,
        })
    }

    pub fn pause(&self, paused: bool) {
        self.signal.paused.store(paused, Relaxed);
    }

    pub fn volume(&self, volume: u8) {
        self.signal.volume.store(volume.into(), Relaxed);
    }

    pub fn set_spectrum(&self, enabled: bool) {
        self.signal.spectrum.set_enabled(enabled);
    }

    pub fn spectrum(&self) -> [f32; waveflow_core::playback::spectrum::BAND_COUNT] {
        self.signal.spectrum.read(self.signal.samples.load(Relaxed))
    }

    pub fn position(&self) -> u64 {
        self.offset
            + elapsed_media_ms(
                self.signal.samples.load(Relaxed),
                self.signal.rate.load(Relaxed),
                self.speed,
            )
    }

    pub fn sample_rate(&self) -> Option<u32> {
        self.info().map(|output| output.rate)
    }

    pub fn info(&self) -> Option<&OutputInfo> {
        self.signal.output_info.get()
    }

    pub fn ended(&self) -> bool {
        self.signal.ended.load(Relaxed)
    }

    pub fn error(&self) -> Option<String> {
        self.errors.try_recv().ok()
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.signal.cancelled.store(true, Relaxed);
    }
}

fn elapsed_media_ms(samples: u64, samples_per_second: u32, speed: f32) -> u64 {
    (1000. * samples as f64 * f64::from(speed) / f64::from(samples_per_second.max(1))) as u64
}

fn run(
    source: Source,
    duration: u64,
    offset: u64,
    signal: &Arc<Signal>,
    options: Options,
) -> Result<()> {
    let mut decoder = match source {
        Source::Local(path) => ActiveStream::open(
            &path,
            0,
            duration,
            "local".into(),
            None,
            Default::default(),
            128,
            false,
        ),
        Source::Live(station) => {
            let (source, hint) = radio::open(&station, signal.cancelled.clone())?;
            ActiveStream::open_from_source(
                source,
                hint.as_deref(),
                0,
                0,
                "radio".into(),
                None,
                Default::default(),
            )
        }
        Source::Seekable(request) => {
            let (source, hint) = request.open(signal.cancelled.clone())?;
            ActiveStream::open_from_source(
                source,
                (!hint.is_empty()).then_some(hint),
                0,
                duration,
                "stream".into(),
                None,
                Default::default(),
            )
        }
    }
    .map_err(|e| anyhow!(e))?;
    if signal.cancelled.load(Relaxed) {
        return Ok(());
    }
    decoder.set_time_shift(options.shift);
    if offset != 0 {
        decoder.seek_ms(offset);
    }

    let host = cpal::default_host();
    let device = options
        .device_id
        .as_deref()
        .and_then(|id| id.parse::<cpal::DeviceId>().ok())
        .and_then(|id| host.device_by_id(&id))
        .or_else(|| host.default_output_device())
        .ok_or_else(|| anyhow!("No audio output device"))?;
    let supported = device.default_output_config()?;
    let config = supported.config();
    let channels = config.channels;
    let rate = config.sample_rate;
    let layout = ChannelLayout::from_count(channels as usize);
    let sample_rate = rate * u32::from(channels);
    signal.rate.store(sample_rate, Relaxed);
    let (mut producer, consumer) = rtrb::RingBuffer::new(sample_rate as usize / 4);
    let capacity = producer.slots();

    let stream = match supported.sample_format() {
        SampleFormat::F32 => open_device::<f32>(&device, config, signal.clone(), consumer),
        SampleFormat::F64 => open_device::<f64>(&device, config, signal.clone(), consumer),
        SampleFormat::I16 => open_device::<i16>(&device, config, signal.clone(), consumer),
        SampleFormat::I24 => open_device::<cpal::I24>(&device, config, signal.clone(), consumer),
        SampleFormat::I32 => open_device::<i32>(&device, config, signal.clone(), consumer),
        SampleFormat::U16 => open_device::<u16>(&device, config, signal.clone(), consumer),
        other => return Err(anyhow!("Unsupported device sample format: {other}")),
    }?;

    let _ = signal.output_info.set(OutputInfo {
        name: device
            .description()
            .map(|description| description.name().to_owned())
            .unwrap_or_else(|_| "System output".into()),
        rate,
        channels,
    });

    let mut written = 0;
    let mut visualizer = spectrum::DecoderSpectrum::default();
    let mut pcm = Vec::new();
    let mut scratch = Vec::new();
    let mut equalizer = EqProcessor::new();
    let wait = Duration::from_millis(4);
    let mut started = false;
    let interrupted = || signal.cancelled.load(Relaxed) || signal.failed.load(Relaxed);
    loop {
        if interrupted() {
            break;
        }
        pcm.clear();
        let eof = decoder
            .decode_next(&mut pcm, &mut scratch, rate, &layout)
            .map_err(|e| anyhow!(e))?;
        equalizer.process(&mut pcm, channels as usize, rate as f32, &options.eq);
        visualizer.feed(&signal.spectrum, &pcm, channels as usize, rate, written);
        let mut queued = 0;
        while queued < pcm.len() && !interrupted() {
            let count = producer.slots().min(pcm.len() - queued);
            for &sample in &pcm[queued..queued + count] {
                let _ = producer.push(sample);
            }
            queued += count;
            if !started && producer.slots() <= capacity / 2 {
                stream.play()?;
                started = true;
            }
            if count == 0 {
                thread::sleep(wait);
            }
        }
        written += queued as u64;
        if eof {
            if !started && !interrupted() {
                stream.play()?;
            }
            while producer.slots() != capacity && !interrupted() {
                thread::sleep(wait);
            }
            break;
        }
    }
    if signal.failed.load(Relaxed) {
        return Err(anyhow!("Audio output was interrupted"));
    }
    Ok(())
}

fn open_device<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    signal: Arc<Signal>,
    mut consumer: rtrb::Consumer<f32>,
) -> std::result::Result<cpal::Stream, cpal::Error> {
    let errors = signal.clone();
    device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            if signal.cancelled.load(Relaxed) || signal.paused.load(Relaxed) {
                data.fill(T::from_sample(0.0));
                return;
            }
            let volume = signal.volume.load(Relaxed) as f32 / 100.0;
            let mut consumed = 0;
            for slot in data {
                let sample = consumer.pop().ok();
                consumed += u64::from(sample.is_some());
                *slot = T::from_sample(sample.unwrap_or(0.0) * volume);
            }
            signal.samples.fetch_add(consumed, Relaxed);
        },
        move |error| {
            if !matches!(
                error.kind(),
                cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied
            ) {
                errors.failed.store(true, Relaxed);
            }
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn playback_clock_reports_source_time_at_different_speeds() {
        assert_eq!(super::elapsed_media_ms(96_000, 96_000, 1.25), 1250);
        assert_eq!(super::elapsed_media_ms(48_000, 96_000, 0.75), 375);
    }
}
