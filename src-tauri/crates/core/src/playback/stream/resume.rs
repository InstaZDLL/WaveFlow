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
use std::sync::Arc;

use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, Timestamp};

use super::{open_file_source_holding, ActiveStream, StreamBackend};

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
    /// reached, after a read failed ([`Self::can_resume_after`]), here and
    /// now: [`Self::reopen_job`], run, then [`Self::apply_reopened`]. The
    /// play loop runs the job on a thread of its own instead, since opening
    /// a file on a share that hangs can take as long as the share does.
    pub fn reopen(&mut self) -> Result<(), String> {
        let reopened = self.reopen_job()?.run(None)?;
        if self.apply_reopened(reopened) {
            Ok(())
        } else {
            Err("the stream moved while the file was opened again".to_string())
        }
    }

    /// A seek asked for while the file is away ([`Self::can_resume_after`]):
    /// the place is taken as where the reopened file carries on from, and
    /// nothing is read. The old reader is the one that failed: a seek
    /// through it (an MP3 reading its way to the place, a WavPack locating
    /// its block) could hang on the share as long as the share hangs, and
    /// with it the commands. Returns the position the track will play from.
    ///
    /// A place past the declared end is brought back to it: a reader can
    /// refuse a target past its end (a WavPack past its declared frames),
    /// and a reopen landing there, and a few packets before it, would fail
    /// each try. From the end, the reopened file ends the track as a seek
    /// to its end does.
    pub fn seek_when_reopened_ms(&mut self, ms: u64) -> u64 {
        self.tail_flushed = false;
        match &mut self.backend {
            StreamBackend::Symphonia {
                format,
                symphonia_track_id,
                extent,
                resume_at,
                ..
            } => {
                *resume_at = None;
                let time = Time::try_from_secs_f64(ms as f64 / 1000.0).unwrap_or_default();
                let time_base = format
                    .tracks()
                    .iter()
                    .find(|t| t.id == *symphonia_track_id)
                    .and_then(|t| t.time_base);
                let Some(asked) = time_base.and_then(|tb| tb.calc_timestamp(time)) else {
                    return ms;
                };
                let landed = extent.within_declared(asked.get());
                extent.seeked(landed);
                if landed == asked.get() {
                    return ms;
                }
                time_base
                    .and_then(|tb| tb.calc_time(Timestamp::new(landed)))
                    .map_or(ms, |t| (t.as_micros() / 1000) as u64)
                    .min(ms)
            }
            StreamBackend::Dsd {
                layout, bytes_read, ..
            } => {
                let target = super::dsd_byte_offset_for_ms(layout, ms);
                let stride = super::interleave_stride(layout);
                *bytes_read = super::aligned_byte_offset(target, stride, layout.data_len_bytes);
                super::dsd_ms_for_byte_offset(layout, *bytes_read)
            }
            StreamBackend::Dop {
                layout,
                bytes_read,
                encoder,
                ..
            } => {
                let target = super::dsd_byte_offset_for_ms(layout, ms);
                let stride = super::interleave_stride(layout);
                *bytes_read = super::aligned_byte_offset(target, stride, layout.data_len_bytes);
                encoder.reset();
                super::dsd_ms_for_byte_offset(layout, *bytes_read)
            }
        }
    }

    /// What opening the file again takes: its path, and where to land in
    /// it, read from where decoding stands now. The job holds nothing of
    /// the stream, so it can run on another thread while this one serves
    /// its commands.
    pub fn reopen_job(&self) -> Result<ReopenJob, String> {
        let path = self
            .source_path
            .clone()
            .ok_or_else(|| "no file to open again".to_string())?;
        if crate::network_locator::is_locator_path(&path) {
            return Err("a share's reader retries on its own".to_string());
        }
        let at = match &self.backend {
            StreamBackend::Symphonia { extent, .. } => Landing::Timestamp {
                at: extent.decoded_to,
                preroll: i64::try_from(extent.longest_packet.saturating_mul(PREROLL_PACKETS))
                    .unwrap_or(i64::MAX),
            },
            StreamBackend::Dsd {
                layout, bytes_read, ..
            }
            | StreamBackend::Dop {
                layout, bytes_read, ..
            } => Landing::Byte {
                offset: layout.data_offset + *bytes_read,
                read: *bytes_read,
            },
        };
        Ok(ReopenJob {
            path,
            track_id: self.track_id,
            at,
        })
    }

    /// Put the reader a [`ReopenJob`] opened in place of the old one.
    ///
    /// Only the reader is replaced. The decoder, the resampler and the mixer
    /// keep what they hold, so the audio carries on without a seam, unless
    /// the reopened reader could only land ahead of the frame: the decoder is
    /// then started over from there and what it decodes up to the frame is
    /// dropped ([`StreamBackend::Symphonia`]'s `resume_at`).
    ///
    /// `false`, and nothing changed, when the stream is no longer where the
    /// job was made from (a seek asked for while the file was away): the
    /// reader would land in the wrong place, and the job is to be made
    /// again. `false` too for a job made from another stream, which could
    /// stand at the same place (two tracks failing at their first read).
    pub fn apply_reopened(&mut self, reopened: Reopened) -> bool {
        if reopened.track_id != self.track_id
            || self.source_path.as_deref() != Some(reopened.path.as_path())
        {
            return false;
        }
        match (&mut self.backend, reopened.opened) {
            (
                StreamBackend::Symphonia {
                    format,
                    decoder,
                    symphonia_track_id,
                    extent,
                    resume_at,
                    ..
                },
                Opened::Format {
                    reader,
                    track_id,
                    at,
                    landed_ahead,
                },
            ) => {
                if extent.decoded_to != at {
                    return false;
                }
                if landed_ahead {
                    decoder.reset();
                }
                *format = reader;
                *symphonia_track_id = track_id;
                *resume_at = landed_ahead.then_some(at);
                true
            }
            (
                StreamBackend::Dsd {
                    file, bytes_read, ..
                }
                | StreamBackend::Dop {
                    file, bytes_read, ..
                },
                Opened::File {
                    file: reopened,
                    read,
                },
            ) => {
                if *bytes_read != read {
                    return false;
                }
                *file = reopened;
                true
            }
            _ => false,
        }
    }
}

/// How many of a stream's longest packets a reopened reader lands before
/// the frame it carries on from, when it cannot land on it: enough for any
/// decoder here to be primed (an MP3 frame's main data reaches back up to
/// 511 bytes, a few frames at a low bit rate), little to decode again.
const PREROLL_PACKETS: u64 = 8;

/// Where a reopened file is to be read from.
enum Landing {
    /// The end of the last packet decoded, in the track's time base, and how
    /// far before it to land when the reader cannot land on it.
    Timestamp { at: i64, preroll: i64 },
    /// A DSD stream: the byte to read next, and the stream's count of bytes
    /// read it stands for.
    Byte { offset: u64, read: u64 },
}

/// Opening a track's file again, made by [`ActiveStream::reopen_job`]: the
/// blocking half of a reopen, which owns all it needs and can run on any
/// thread.
pub struct ReopenJob {
    path: std::path::PathBuf,
    /// The stream the job was made from, with `path`: what
    /// [`ActiveStream::apply_reopened`] checks its result against.
    track_id: i64,
    at: Landing,
}

/// A file opened again and placed where decoding stood, for
/// [`ActiveStream::apply_reopened`].
pub struct Reopened {
    path: std::path::PathBuf,
    track_id: i64,
    opened: Opened,
}

enum Opened {
    Format {
        reader: Box<dyn FormatReader>,
        track_id: u32,
        at: i64,
        /// The reader could only land before `at`: the decoder starts over
        /// and drops what it decodes up to it.
        landed_ahead: bool,
    },
    File {
        file: File,
        read: u64,
    },
}

impl ReopenJob {
    /// Open the file, through the same opening as the first time (read
    /// ahead into RAM when it lives on a network share, the same probe),
    /// and seek it to where decoding stood. As slow as the disk or the
    /// share.
    ///
    /// `hold` is kept until the job returns, and past that by the transfer
    /// into RAM of a file on a share, if one starts, until that transfer
    /// ends ([`super::read_ahead::ReadAhead::spawn_holding`]): a caller that
    /// bounds the tries alive counts each down only when nothing of it is
    /// left running.
    pub fn run(self, hold: Option<Arc<dyn Send + Sync>>) -> Result<Reopened, String> {
        let Self {
            path,
            track_id: stream_id,
            at,
        } = self;
        let opened = match at {
            Landing::Timestamp { at, preroll } => {
                let mut hint = Hint::new();
                if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
                    hint.with_extension(&ext.to_ascii_lowercase());
                }
                let mss = MediaSourceStream::new(
                    open_file_source_holding(&path, hold.clone())?,
                    Default::default(),
                );
                let mut reader = crate::audio_format::probe()
                    .probe(
                        &hint,
                        mss,
                        FormatOptions::default(),
                        MetadataOptions::default(),
                    )
                    .map_err(|e| format!("probe: {e}"))?;
                let track = reader
                    .default_track(TrackType::Audio)
                    .ok_or_else(|| "no decodable track".to_string())?;
                let (track_id, start_ts) = (track.id, track.start_ts.get());
                let seek = |reader: &mut Box<dyn FormatReader>, ts: i64| {
                    reader.seek(
                        SeekMode::Accurate,
                        SeekTo::Timestamp {
                            ts: Timestamp::new(ts),
                            track_id,
                        },
                    )
                };
                let mut landed_ahead = false;
                if at > start_ts {
                    let exact =
                        seek(&mut reader, at).is_ok_and(|seeked| seeked.actual_ts.get() == at);
                    if !exact {
                        // Landed before the frame, or refused it (the end
                        // of a stream whose last packet runs into its
                        // padding): land a few packets further back, so the
                        // decoder, started over, has what came before the
                        // frame (an MP3's overlap and bit reservoir) by the
                        // time it gets there.
                        let back = at.saturating_sub(preroll).max(start_ts);
                        seek(&mut reader, back).map_err(|e| format!("seek: {e}"))?;
                        landed_ahead = true;
                    }
                }
                Opened::Format {
                    reader,
                    track_id,
                    at,
                    landed_ahead,
                }
            }
            Landing::Byte { offset, read } => {
                let mut file = File::open(&path).map_err(|e| format!("open: {e}"))?;
                file.seek(SeekFrom::Start(offset))
                    .map_err(|e| format!("dsd seek: {e}"))?;
                Opened::File { file, read }
            }
        };
        drop(hold);
        Ok(Reopened {
            path,
            track_id: stream_id,
            opened,
        })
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
