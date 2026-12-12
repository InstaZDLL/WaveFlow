//! Bridges the shared FFT analyzer to the Tauri player event.

use std::sync::atomic::Ordering;

use tauri::{AppHandle, Emitter};
use waveflow_core::playback::spectrum::SpectrumAnalyzer as Analyzer;

use super::state::SharedPlayback;

pub struct SpectrumAnalyzer(Analyzer);

impl SpectrumAnalyzer {
    pub fn new() -> Self {
        Self(Analyzer::new())
    }

    pub fn discard_pending(&mut self) {
        self.0.discard_pending();
    }

    pub fn reset(&mut self) {
        self.0.reset();
    }

    pub fn feed(
        &mut self,
        samples: &[f32],
        channels: usize,
        sample_rate: f32,
        queued_samples: u64,
        shared: &SharedPlayback,
        app: &AppHandle,
    ) {
        if !shared.visualizer_enabled.load(Ordering::Relaxed) {
            self.0.reset();
            return;
        }
        self.0
            .feed(samples, channels, sample_rate, |bands, midpoint| {
                let _ = app.emit(
                    "player:spectrum",
                    SpectrumPayload {
                        bands: bands.to_vec(),
                        delay_ms: delay_ms(queued_samples, midpoint, channels, sample_rate)
                            .saturating_add(shared.output_latency_ms()),
                    },
                );
            });
    }
}

#[derive(Clone, serde::Serialize)]
struct SpectrumPayload {
    bands: Vec<f32>,
    /// How long until the middle of this frame's window is heard.
    delay_ms: u32,
}

/// Time until the window midpoint reaches the device, before output latency.
fn delay_ms(queued_samples: u64, midpoint: i64, channels: usize, sample_rate: f32) -> u32 {
    let frames = (queued_samples / channels as u64).saturating_add_signed(midpoint);
    (frames as f64 * 1000.0 / f64::from(sample_rate.max(1.0))).round() as u32
}

#[cfg(test)]
mod tests;
