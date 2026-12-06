//! A tag written into a file the decoder holds open, by each of the three
//! ways this module writes one (#1202). It passed on Linux and on Windows
//! (NTFS), which is why a rating no longer pauses the track; run it again
//! by hand, on Windows above all, before relying on it elsewhere:
//!
//! ```text
//! cargo test --manifest-path src-tauri/Cargo.toml -p waveflow-core --features playback --lib tagio::rating_while_playing -- --ignored --nocapture
//! ```
//!
//! The decoder is the real one, [`ActiveStream::open`], which opens a local
//! file with `std::fs::File::open`: on Windows that handle shares read, write
//! and delete. The question each case answers is whether the write goes
//! through beside that handle, and whether the stream then plays to its end
//! with the samples it would have played untouched:
//!
//! - **in place**, [`with_writable_file`], which is how an ID3v2 tag or a
//!   FLAC comment block that fits its padding is written: the same file
//!   opened for writing, bytes changed ahead of the audio, length unchanged;
//! - **replaced**, [`rewrite_via_temp`], which is how everything else is
//!   written (an ID3v2 tag that outgrows its padding, MP4, Ogg, Opus, WAV,
//!   AIFF, APE, WavPack, a FLAC that outgrows its padding): a copy, changed
//!   and renamed over the original, so the audio moves in the new file;
//! - **a DSF tag**, [`write_dsf_id3v2`] under [`with_writable_file`], which
//!   writes behind the audio and sets the file's length.
//!
//! Ignored because it is a measure of the platform, not of this code: a red
//! result on a new platform or file system is a finding, not a broken
//! build.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::{rewrite_via_temp, with_writable_file, write_dsf_id3v2};
use crate::playback::channels::ChannelLayout;
use crate::playback::replay_gain::TrackGain;
use crate::playback::stream::ActiveStream;

const OUTPUT_RATE: u32 = 48_000;

/// Room ahead of the audio, the way a tag's padding is.
const JUNK_LEN: u32 = 4096;

fn open(path: &Path) -> ActiveStream {
    ActiveStream::open(
        path,
        1,
        0,
        String::new(),
        None,
        TrackGain::default(),
        64,
        false,
    )
    .unwrap_or_else(|err| panic!("{}: open: {err}", path.display()))
}

fn decode(stream: &mut ActiveStream, out: &mut Vec<f32>, until: usize) -> Result<bool, String> {
    let stereo = ChannelLayout::from_count(2);
    let mut scratch = Vec::new();
    while out.len() < until {
        if stream.decode_next(out, &mut scratch, OUTPUT_RATE, &stereo)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A WAV with a `JUNK` chunk ahead of its audio, `seconds` long: several
/// megabytes, far past what the decoder buffers.
fn write_wav(path: &Path, seconds: u32) {
    let rate = 44_100_u32;
    let frames = rate * seconds;
    let data_len = frames * 4;
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((4 + 24 + 8 + JUNK_LEN + 8 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * 4).to_le_bytes());
    bytes.extend(4_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"JUNK");
    bytes.extend(JUNK_LEN.to_le_bytes());
    bytes.extend(vec![0_u8; JUNK_LEN as usize]);
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    for i in 0..frames {
        let s = (((i * 7) % 400) as i16 - 200) * 100;
        bytes.extend(s.to_le_bytes());
        bytes.extend(s.wrapping_neg().to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}

/// A stereo DSD64 file with no tag yet.
fn write_dsf(path: &Path, blocks: u64) {
    let block = 4096_u64;
    let payload = blocks * block * 2;
    let mut out = Vec::new();
    out.extend(b"DSD ");
    out.extend(28_u64.to_le_bytes());
    out.extend((28 + 52 + 12 + payload).to_le_bytes());
    out.extend(0_u64.to_le_bytes());
    out.extend(b"fmt ");
    out.extend(52_u64.to_le_bytes());
    out.extend(1_u32.to_le_bytes());
    out.extend(0_u32.to_le_bytes());
    out.extend(2_u32.to_le_bytes());
    out.extend(2_u32.to_le_bytes());
    out.extend(2_822_400_u32.to_le_bytes());
    out.extend(1_u32.to_le_bytes());
    out.extend((blocks * block * 8).to_le_bytes());
    out.extend((block as u32).to_le_bytes());
    out.extend(0_u32.to_le_bytes());
    out.extend(b"data");
    out.extend((payload + 12).to_le_bytes());
    out.extend((0..payload).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8));
    std::fs::write(path, out).unwrap();
}

/// Overwrite the `JUNK` chunk's body where it lies.
fn overwrite_junk(file: &mut std::fs::File) -> io::Result<()> {
    file.seek(SeekFrom::Start(12 + 24 + 8))?;
    file.write_all(&[0x5A; JUNK_LEN as usize])
}

/// Grow the `JUNK` chunk by a kilobyte, which moves the audio.
fn grow_junk(file: &mut std::fs::File) -> io::Result<()> {
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    file.read_to_end(&mut bytes)?;
    let junk_at = 12 + 24;
    let grown = JUNK_LEN + 1024;
    bytes[junk_at + 4..junk_at + 8].copy_from_slice(&grown.to_le_bytes());
    let body_end = junk_at + 8 + JUNK_LEN as usize;
    bytes.splice(body_end..body_end, [0x5A; 1024]);
    let riff = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&riff.to_le_bytes());
    file.seek(SeekFrom::Start(0))?;
    file.set_len(0)?;
    file.write_all(&bytes)
}

/// Decode `path` a third of the way, `write` it, decode to the end, and
/// compare with a decode of an untouched copy.
fn while_playing(
    case: &str,
    path: &Path,
    write: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), String> {
    let reference_path = path.with_extension(format!(
        "reference.{}",
        path.extension().unwrap().to_string_lossy()
    ));
    std::fs::copy(path, &reference_path).unwrap();
    let mut reference = Vec::new();
    decode(&mut open(&reference_path), &mut reference, usize::MAX)?;

    let mut stream = open(path);
    let mut out = Vec::new();
    if decode(&mut stream, &mut out, reference.len() / 3)? {
        return Err(format!("{case}: the stream ended before the write"));
    }
    write(path).map_err(|err| format!("{case}: the write failed beside the open stream: {err}"))?;
    decode(&mut stream, &mut out, usize::MAX)
        .map_err(|err| format!("{case}: the stream failed after the write: {err}"))?;
    if out.len() != reference.len() {
        return Err(format!(
            "{case}: {} samples instead of {}",
            out.len(),
            reference.len()
        ));
    }
    if let Some(at) = out
        .iter()
        .zip(&reference)
        .position(|(a, b)| a.to_bits() != b.to_bits())
    {
        return Err(format!("{case}: samples differ from sample {at}"));
    }
    // And the next open reads what was written.
    let mut again = Vec::new();
    decode(&mut open(path), &mut again, usize::MAX)
        .map_err(|err| format!("{case}: the written file does not open: {err}"))?;
    if again.len() != reference.len()
        || again
            .iter()
            .zip(&reference)
            .any(|(a, b)| a.to_bits() != b.to_bits())
    {
        return Err(format!("{case}: the written file holds other samples"));
    }
    Ok(())
}

#[test]
#[ignore = "a measure of the platform, run by hand on Windows (#1202)"]
fn a_tag_written_beside_the_open_stream() {
    let dir = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();
    let mut report = |case: &str, result: Result<(), String>| match result {
        Ok(()) => println!("{case}: ok"),
        Err(err) => {
            println!("{err}");
            failures.push(err);
        }
    };

    let in_place = dir.path().join("in_place.wav");
    write_wav(&in_place, 30);
    report(
        "in place",
        while_playing("in place", &in_place, |path| {
            with_writable_file(path, overwrite_junk)
        }),
    );

    let replaced = dir.path().join("replaced.wav");
    write_wav(&replaced, 30);
    report(
        "replaced",
        while_playing("replaced", &replaced, |path| {
            rewrite_via_temp(path, grow_junk)
        }),
    );

    let dsf = dir.path().join("tagged.dsf");
    write_dsf(&dsf, 256);
    let tag = {
        let mut tag = b"ID3\x04\x00\x00\x00\x00\x00\x0a".to_vec();
        tag.extend(b"\x00".repeat(10));
        tag
    };
    report(
        "dsf",
        while_playing("dsf", &dsf, |path| {
            with_writable_file(path, |file| write_dsf_id3v2(file, &tag))?;
            // And again, shorter: the length is cut while the stream reads.
            with_writable_file(path, |file| write_dsf_id3v2(file, &[]))
        }),
    );

    assert!(failures.is_empty(), "{failures:#?}");
}
