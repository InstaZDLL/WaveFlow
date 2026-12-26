//! Audio playback subsystem.
//!
//! Three-thread architecture:
//! - Tauri command handlers (tokio) send `AudioCmd`s on a crossbeam channel
//! - A dedicated `std::thread` owns the symphonia decoder state
//! - cpal runs a real-time callback that pulls f32 samples from an SPSC ring
//!
//! Shared state lives in `SharedPlayback` — every field is atomic so the
//! audio callback can read/write without locks.
//!
//! This module is built up incrementally across the audio playback
//! checkpoints; `#[allow(dead_code)]` on currently-unwired items keeps
//! cargo quiet until the command layer comes online.

#![allow(dead_code)]

#[cfg(target_os = "linux")]
pub mod alsa_exclusive;
pub mod analytics;
// AutoMix's switch and the hints the analytics task leaves the decoder.
pub mod automix;
// What a device accepts, asked one device at a time and never during
// enumeration (#593).
pub mod capabilities;
#[cfg(target_os = "macos")]
pub mod coreaudio_exclusive;
pub mod crossfade;
pub mod decoder;
// Windows + macOS: subscribes to the system's default-output changes so
// an unpinned stream follows them (#627). On Linux it starts
// `sink_watch` instead: the sound server already moves the stream.
pub mod default_device;
// Linux-only: asks the sound server for the card before we try to open
// it exclusively. See the module doc for why an `EBUSY` is a question
// and not an answer.
#[cfg(target_os = "linux")]
pub mod device_reservation;
pub mod dop_pack;
pub mod engine;
pub mod eq;
pub mod events;
// Simultaneous audio outputs: the main output's audio on other devices too.
pub mod extra_outputs;
pub mod http_source;
pub mod live;
// The next track handed to the decoder, sent again when the queue changes.
pub mod next_track;
pub mod output;
// The integer packing of the exclusive backends (WASAPI, ALSA); tested on
// every system.
#[cfg(any(target_os = "windows", target_os = "linux", test))]
pub mod pcm_scale;
// Decoding, resampling and ReplayGain live in `waveflow_core::playback`;
// `replay_gain` keeps its old path here for the many places that name it.
pub use waveflow_core::playback::replay_gain;
// Linux-only: watches the sink our stream plays through, since a device
// that goes away under PipeWire / PulseAudio moves the stream instead
// of failing it (#1158).
#[cfg(target_os = "linux")]
pub mod sink_watch;
pub mod spectrum;
pub mod state;
pub mod stereo;
pub mod stream_cache;
pub mod test_tone;
#[cfg(target_os = "windows")]
pub mod wasapi_exclusive;

pub use engine::{AudioCmd, AudioEngine, OutputMode};
pub use output::list_output_devices;
pub use state::PlayerState;
