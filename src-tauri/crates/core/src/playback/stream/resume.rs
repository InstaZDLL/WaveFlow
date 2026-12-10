//! Carrying on after a read that failed for a moment.
//!
//! A library on a mounted share or a USB disk can stop answering for a
//! second: the link drops, the disk is reset. The read fails, and the track
//! used to fail with it. [`ActiveStream::reopen`] opens the file again and
//! carries on from the frame decoding had reached; the decoder decides when
//! to call it and how often ([`DecodeError::is_transient`],
//! [`ActiveStream::can_resume_after`]).
//!
//! A share read directly rather than mounted (a locator) is not reopened
//! here: its reader already waits for the share and retries on its own
//! (`netlib`), and a second round on top would only double the wait.

use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Seek, SeekFrom};

use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Timestamp;

use super::{open_file_source, ActiveStream, StreamBackend};

/// Why [`ActiveStream::decode_next`] stopped short of the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    message: String,
    /// What the read failed with, when reading the source is what failed
    /// rather than decoding what was read.
    read: Option<ErrorKind>,
}

impl DecodeError {
    /// Reading the source failed: `context` is the step, as the message
    /// has always named it (`next_packet`, `dsd read`).
    pub fn read(context: &str, err: &std::io::Error) -> Self {
        Self {
            message: format!("{context}: {err}"),
            read: Some(err.kind()),
        }
    }

    /// The message, as the error used to be given.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// A read that failed in a way the same read may not fail again: a link
    /// that dropped, a disk that went away for a moment.
    ///
    /// Not a file that holds bad data, or less than it says
    /// (`InvalidData`, `UnexpectedEof`), not a request the source cannot
    /// serve (`InvalidInput`, `Unsupported`), not memory (`OutOfMemory`):
    /// reading those again gives the same answer. Nor a read let go because
    /// a command replaces what plays ([`super::super::read_ahead::READ_RELEASED`]):
    /// that command is already waiting.
    pub fn is_transient(&self) -> bool {
        match self.read {
            Some(
                ErrorKind::InvalidData
                | ErrorKind::InvalidInput
                | ErrorKind::UnexpectedEof
                | ErrorKind::Unsupported
                | ErrorKind::OutOfMemory,
            )
            | None => false,
            Some(_) => !self
                .message
                .contains(super::super::read_ahead::READ_RELEASED),
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DecodeError {}

impl From<String> for DecodeError {
    fn from(message: String) -> Self {
        Self {
            message,
            read: None,
        }
    }
}

impl From<DecodeError> for String {
    fn from(err: DecodeError) -> Self {
        err.message
    }
}

impl ActiveStream {
    /// Whether `err` is worth [`Self::reopen`]: a transient read, on a track
    /// opened from a file of known length.
    ///
    /// Not a live station (`duration_ms == 0`), which has no place to go back
    /// to, nor a stream handed over as bytes, which has no file to open
    /// again, nor a share read directly, whose reader retries on its own. A
    /// track read ahead from a network path gets here when its transfer
    /// fails, and is read ahead again.
    pub fn can_resume_after(&self, err: &DecodeError) -> bool {
        err.is_transient()
            && self.duration_ms > 0
            && self
                .source_path
                .as_deref()
                .is_some_and(|path| !crate::network_locator::is_locator_path(path))
    }

    /// How far the track has been read: the end of the last packet decoded,
    /// in the track's time base, or the bytes of a DSD stream read so far.
    /// The two never meet: it is only compared with itself, on one stream,
    /// to tell whether a read that fails again failed further on.
    pub fn read_mark(&self) -> i64 {
        match &self.backend {
            StreamBackend::Symphonia { extent, .. } => extent.decoded_to,
            StreamBackend::Dsd { bytes_read, .. } | StreamBackend::Dop { bytes_read, .. } => {
                i64::try_from(*bytes_read).unwrap_or(i64::MAX)
            }
        }
    }

    /// Open the file again and carry on from the frame decoding had
    /// reached, after a read failed ([`Self::can_resume_after`]).
    ///
    /// Only the reader is replaced. The decoder, the resampler and the mixer
    /// keep what they hold, so the audio carries on without a seam, unless
    /// the reopened reader can only land ahead of that frame: the decoder is
    /// then started over from there and what it decodes up to the frame is
    /// dropped ([`StreamBackend::Symphonia`]'s `resume_at`). A seek that
    /// failed with the read has already moved that frame to where it was
    /// asked to go.
    ///
    /// The file goes through the same opening as the first time: read ahead
    /// into RAM when it lives on a network share, the same probe.
    pub fn reopen(&mut self) -> Result<(), String> {
        let path = self
            .source_path
            .clone()
            .ok_or_else(|| "no file to open again".to_string())?;
        if crate::network_locator::is_locator_path(&path) {
            return Err("a share's reader retries on its own".to_string());
        }
        match &mut self.backend {
            StreamBackend::Symphonia {
                format,
                decoder,
                symphonia_track_id,
                extent,
                resume_at,
                ..
            } => {
                let mut hint = Hint::new();
                if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
                    hint.with_extension(&ext.to_ascii_lowercase());
                }
                let mss = MediaSourceStream::new(open_file_source(&path)?, Default::default());
                let mut reopened = crate::audio_format::probe()
                    .probe(
                        &hint,
                        mss,
                        FormatOptions::default(),
                        MetadataOptions::default(),
                    )
                    .map_err(|e| format!("probe: {e}"))?;
                let track = reopened
                    .default_track(TrackType::Audio)
                    .ok_or_else(|| "no decodable track".to_string())?;
                let (track_id, start_ts) = (track.id, track.start_ts.get());
                let at = extent.decoded_to;
                let mut discard_until = None;
                if at > start_ts {
                    let seeked = reopened
                        .seek(
                            SeekMode::Accurate,
                            SeekTo::Timestamp {
                                ts: Timestamp::new(at),
                                track_id,
                            },
                        )
                        .map_err(|e| format!("seek: {e}"))?;
                    if seeked.actual_ts.get() != at {
                        decoder.reset();
                        discard_until = Some(at);
                    }
                }
                *format = reopened;
                *symphonia_track_id = track_id;
                *resume_at = discard_until;
                Ok(())
            }
            StreamBackend::Dsd {
                file,
                layout,
                bytes_read,
                ..
            }
            | StreamBackend::Dop {
                file,
                layout,
                bytes_read,
                ..
            } => {
                let mut reopened = File::open(&path).map_err(|e| format!("open: {e}"))?;
                reopened
                    .seek(SeekFrom::Start(layout.data_offset + *bytes_read))
                    .map_err(|e| format!("dsd seek: {e}"))?;
                *file = reopened;
                Ok(())
            }
        }
    }
}

/// `ticks` of a `numer / denom` second time base, in frames at `rate` Hz:
/// the reverse of [`super::frames_to_ticks`].
pub(super) fn ticks_to_frames(ticks: u64, rate: u32, numer: u32, denom: u32) -> Option<u64> {
    if denom == 0 {
        return None;
    }
    let frames = u128::from(ticks) * u128::from(numer) * u128::from(rate) / u128::from(denom);
    u64::try_from(frames).ok()
}
