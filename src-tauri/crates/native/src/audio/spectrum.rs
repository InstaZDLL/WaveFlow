use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Mutex,
    },
};

use waveflow_core::playback::spectrum::{SpectrumAnalyzer, BAND_COUNT};

type Bands = [f32; BAND_COUNT];

struct Frames {
    epoch: u64,
    pending: VecDeque<(u64, Bands)>,
    current: Bands,
}

impl Default for Frames {
    fn default() -> Self {
        Self {
            epoch: 0,
            pending: VecDeque::with_capacity(64),
            current: [0.; BAND_COUNT],
        }
    }
}

/// Only the decoder and GPUI share this queue. The device callback publishes
/// its existing consumed-sample counter and never touches the visualizer.
#[derive(Default)]
pub(super) struct Tap {
    enabled: AtomicBool,
    frames: Mutex<Frames>,
}

impl Tap {
    pub(super) fn set_enabled(&self, enabled: bool) {
        if self.enabled.load(Relaxed) == enabled {
            return;
        }
        let mut frames = self
            .frames
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.enabled.store(enabled, Relaxed);
        frames.epoch = frames.epoch.wrapping_add(1);
        frames.pending.clear();
        frames.current.fill(0.);
    }

    pub(super) fn read(&self, played: u64) -> Bands {
        let mut frames = self
            .frames
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while frames
            .pending
            .front()
            .is_some_and(|(due, _)| *due <= played)
        {
            if let Some((_, bands)) = frames.pending.pop_front() {
                frames.current = bands;
            }
        }
        frames.current
    }

    fn epoch(&self) -> Option<u64> {
        if !self.enabled.load(Relaxed) {
            return None;
        }
        let frames = self
            .frames
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.enabled.load(Relaxed).then_some(frames.epoch)
    }

    fn publish(&self, epoch: u64, due: u64, bands: Bands) {
        let mut frames = self
            .frames
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if frames.epoch != epoch {
            return;
        }
        // Much larger than the quarter-second playback ring. Bound the
        // queue even if a decoder returns an unusually large PCM packet.
        if frames.pending.len() == 64 {
            frames.pending.pop_front();
        }
        frames.pending.push_back((due, bands));
    }
}

#[derive(Default)]
pub(super) struct DecoderSpectrum {
    analyzer: Option<SpectrumAnalyzer>,
    epoch: Option<u64>,
}

impl DecoderSpectrum {
    pub(super) fn feed(
        &mut self,
        tap: &Tap,
        samples: &[f32],
        channels: usize,
        rate: u32,
        written: u64,
    ) {
        let Some(epoch) = tap.epoch() else { return };
        let analyzer = self.analyzer.get_or_insert_with(SpectrumAnalyzer::new);
        if self.epoch.replace(epoch) != Some(epoch) {
            analyzer.reset();
        }
        analyzer.feed(samples, channels, rate as f32, |bands, midpoint| {
            // Use the absolute stream position. Pausing leaves the sample
            // clock and the pending spectra in place. A seek gets a new tap.
            let due = written.saturating_add_signed(midpoint * channels as i64);
            tap.publish(epoch, due, *bands);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spectrum_waits_for_the_playback_clock_and_discards_old_epochs() {
        let tap = Tap::default();
        tap.set_enabled(true);
        let first = tap.epoch().unwrap();
        tap.publish(first, 2048, [0.25; BAND_COUNT]);
        tap.publish(first, 4096, [0.5; BAND_COUNT]);
        assert_eq!(tap.read(2047), [0.; BAND_COUNT]);
        assert_eq!(tap.read(2048), [0.25; BAND_COUNT]);
        assert_eq!(tap.read(2048), [0.25; BAND_COUNT]);
        assert_eq!(tap.read(4096), [0.5; BAND_COUNT]);
        tap.set_enabled(false);
        tap.set_enabled(true);
        tap.publish(first, 4096, [1.; BAND_COUNT]);
        assert_eq!(tap.read(8192), [0.; BAND_COUNT]);
    }
}
