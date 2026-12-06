//! A rating written into the file of the track that is playing, while the
//! real decoder reads it (#1202).
//!
//! Each file is decoded twice: once untouched, for reference, and once with
//! two ratings written through [`patch_file`] while the stream is open, a
//! third and two thirds of the way in. The first write meets the file as it
//! came, the second the file the first one left, so a container whose first
//! write outgrows its room and rewrites the file usually takes its second in
//! place. Both decodes must end without an error and give the same samples.
//!
//! What this answers is the platform-independent half: whether the decoder,
//! holding the file open, survives either way of writing it. Whether Windows
//! lets the write happen at all beside that open handle is
//! `waveflow_core::tagio`'s `rating_while_playing` test, run there by hand.

use std::path::{Path, PathBuf};

use waveflow_core::playback::channels::ChannelLayout;
use waveflow_core::playback::replay_gain::TrackGain;
use waveflow_core::playback::stream::ActiveStream;

use super::{patch_file, TagPatch};

/// The rate everything is decoded to, so the two decodes of a file go
/// through the same pipeline whatever the file's own rate.
const OUTPUT_RATE: u32 = 48_000;

/// How a write reached the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WritePath {
    /// The same file, rewritten where it lies.
    InPlace,
    /// A new file renamed over the old one.
    Replaced,
    /// Not told apart off Unix.
    Unknown,
}

/// What one file went through.
#[derive(Debug)]
struct Measure {
    writes: [WritePath; 2],
    lengths: [u64; 3],
    samples: usize,
}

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

/// Decode until `out` holds `until` samples or the stream ends; `true` at
/// the end.
fn decode(stream: &mut ActiveStream, out: &mut Vec<f32>, until: usize, path: &Path) -> bool {
    let stereo = ChannelLayout::from_count(2);
    let mut scratch = Vec::new();
    while out.len() < until {
        match stream.decode_next(out, &mut scratch, OUTPUT_RATE, &stereo) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(err) => panic!("{}: decode: {err}", path.display()),
        }
    }
    false
}

#[cfg(unix)]
fn identity(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(std::fs::metadata(path).unwrap().ino())
}

#[cfg(not(unix))]
fn identity(_path: &Path) -> Option<u64> {
    None
}

fn rate(path: &Path, byte: u8) -> WritePath {
    let before = identity(path);
    patch_file(path, &TagPatch::Rating(Some(byte)))
        .unwrap_or_else(|err| panic!("{}: rating write: {err}", path.display()));
    match (before, identity(path)) {
        (Some(a), Some(b)) if a == b => WritePath::InPlace,
        (Some(_), Some(_)) => WritePath::Replaced,
        _ => WritePath::Unknown,
    }
}

/// Decode `source` untouched, then again with two ratings written into it
/// mid-stream, and compare.
fn measure(source: &Path, dir: &Path) -> Measure {
    let name = source.file_name().unwrap();
    let reference_path = dir.join("reference").join(name);
    let subject_path = dir.join("subject").join(name);
    std::fs::create_dir_all(reference_path.parent().unwrap()).unwrap();
    std::fs::create_dir_all(subject_path.parent().unwrap()).unwrap();
    std::fs::copy(source, &reference_path).unwrap();
    std::fs::copy(source, &subject_path).unwrap();

    let mut reference = Vec::new();
    decode(
        &mut open(&reference_path),
        &mut reference,
        usize::MAX,
        &reference_path,
    );
    assert!(
        !reference.is_empty(),
        "{}: nothing decoded",
        source.display()
    );

    let len = |p: &Path| std::fs::metadata(p).unwrap().len();
    let mut lengths = [len(&subject_path), 0, 0];
    let mut stream = open(&subject_path);
    let mut out = Vec::new();
    let mut writes = [WritePath::Unknown; 2];
    let mut ended = false;
    for (step, byte) in [(0, 204_u8), (1, 51)] {
        // A fixture of a few packets is read whole by its first decode;
        // it still checks the writes, the long files check the rest.
        let until = reference.len() * (step + 1) / 3;
        ended = ended || decode(&mut stream, &mut out, until, &subject_path);
        writes[step] = rate(&subject_path, byte);
        lengths[step + 1] = len(&subject_path);
    }
    if !ended {
        decode(&mut stream, &mut out, usize::MAX, &subject_path);
    }

    assert_eq!(
        out.len(),
        reference.len(),
        "{}: sample count changed by the writes",
        source.display()
    );
    // Bit for bit: both decodes run the same code over what should be the
    // same audio, so a single differing sample is a read that went wrong.
    let first_difference = out
        .iter()
        .zip(&reference)
        .position(|(a, b)| a.to_bits() != b.to_bits());
    assert_eq!(
        first_difference,
        None,
        "{}: samples changed by the writes",
        source.display()
    );
    let found = super::super::scan::read_file_rating(&subject_path).unwrap();
    assert!(
        found.is_some(),
        "{}: the rating is not in the file",
        source.display()
    );
    Measure {
        writes,
        lengths,
        samples: out.len(),
    }
}

/// A tone as 16-bit stereo PCM, `frames` long.
fn tone(frames: u32) -> impl Iterator<Item = i16> {
    (0..frames).flat_map(|i| {
        let s = (((i * 7) % 400) as i16 - 200) * 100;
        [s, s.wrapping_neg()]
    })
}

fn write_wav(path: &Path, frames: u32) {
    let rate = 44_100_u32;
    let data_len = frames * 4;
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * 4).to_le_bytes());
    bytes.extend(4_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    for s in tone(frames) {
        bytes.extend(s.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}

fn write_aiff(path: &Path, frames: u32) {
    let data_len = frames as usize * 4;
    let mut comm = Vec::new();
    comm.extend(2_u16.to_be_bytes());
    comm.extend(frames.to_be_bytes());
    comm.extend(16_u16.to_be_bytes());
    // 44 100 Hz as an 80-bit extended float.
    comm.extend([0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
    let mut body = Vec::new();
    body.extend(b"AIFF");
    body.extend(b"COMM");
    body.extend((comm.len() as u32).to_be_bytes());
    body.extend(&comm);
    body.extend(b"SSND");
    body.extend(((8 + data_len) as u32).to_be_bytes());
    body.extend(0_u32.to_be_bytes());
    body.extend(0_u32.to_be_bytes());
    for s in tone(frames) {
        body.extend(s.to_be_bytes());
    }
    let mut out = Vec::new();
    out.extend(b"FORM");
    out.extend((body.len() as u32).to_be_bytes());
    out.extend(body);
    std::fs::write(path, out).unwrap();
}

/// A stereo DSD64 file with no tag, `blocks` blocks of 4096 bytes per
/// channel long.
fn write_dsf(path: &Path, blocks: u64) {
    let block = 4096_u64;
    let payload = blocks * block * 2;
    let samples_per_channel = blocks * block * 8;
    let total = 28 + 52 + 12 + payload;
    let mut out = Vec::new();
    out.extend(b"DSD ");
    out.extend(28_u64.to_le_bytes());
    out.extend(total.to_le_bytes());
    out.extend(0_u64.to_le_bytes());
    out.extend(b"fmt ");
    out.extend(52_u64.to_le_bytes());
    out.extend(1_u32.to_le_bytes());
    out.extend(0_u32.to_le_bytes());
    out.extend(2_u32.to_le_bytes());
    out.extend(2_u32.to_le_bytes());
    out.extend(2_822_400_u32.to_le_bytes());
    out.extend(1_u32.to_le_bytes());
    out.extend(samples_per_channel.to_le_bytes());
    out.extend((block as u32).to_le_bytes());
    out.extend(0_u32.to_le_bytes());
    out.extend(b"data");
    out.extend((payload + 12).to_le_bytes());
    // Not silence, so a block read from the wrong place shows.
    out.extend((0..payload).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8));
    std::fs::write(path, out).unwrap();
}

/// One line per file, for `--nocapture`.
fn report(source: &Path, measured: &Measure) {
    println!(
        "{}: writes {:?}, lengths {:?}, {} samples, identical",
        source.file_name().unwrap().to_string_lossy(),
        measured.writes,
        measured.lengths,
        measured.samples
    );
}

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// Every container the rating reaches, through the writer the command uses,
/// while the stream of the track is open and half read.
///
/// Not on Windows, where whether a file held open may be renamed over is the
/// question itself, asked by `waveflow_core::tagio`'s `rating_while_playing`.
#[test]
#[cfg_attr(windows, ignore = "Windows is measured by tagio::rating_while_playing")]
fn a_rating_written_while_the_track_plays_leaves_its_stream_whole() {
    let dir = tempfile::tempdir().unwrap();
    let generated = dir.path().join("generated");
    std::fs::create_dir_all(&generated).unwrap();
    // Several hundred kilobytes each, well past what the decoder buffers,
    // so it goes back to the disk after the writes.
    write_wav(&generated.join("tone.wav"), 44_100 * 3);
    write_aiff(&generated.join("tone.aiff"), 44_100 * 3);
    write_dsf(&generated.join("tone.dsf"), 64);

    let mut sources = vec![
        generated.join("tone.wav"),
        generated.join("tone.aiff"),
        generated.join("tone.dsf"),
    ];
    for relative in [
        "tests/fixtures/tags/silence.mp3",
        "tests/fixtures/tags/tone.flac",
        "tests/fixtures/tags/silence.m4a",
        "tests/fixtures/tags/silence.ogg",
        "tests/fixtures/tags/silence.opus",
        "../core/tests/fixtures/formats/aac.m4a",
        "../core/tests/fixtures/formats/vorbis.ogg",
        "../core/tests/fixtures/formats/opus.opus",
        "../core/tests/fixtures/lossless/s16_stereo.wv",
        "../core/tests/fixtures/lossless/s16_stereo_c2000.ape",
    ] {
        sources.push(fixture(relative));
    }
    for source in &sources {
        let measured = measure(source, dir.path());
        report(source, &measured);
        // A DSF's tag is written behind the audio, in the file itself.
        if source.extension().is_some_and(|e| e == "dsf") && cfg!(unix) {
            assert_eq!(measured.writes, [WritePath::InPlace; 2]);
        }
    }
}

/// The same measure over long files of your own, outside the repository:
/// `WAVEFLOW_RATING_MEASURE_DIR=/some/dir cargo test -p waveflow --lib
/// rating_while_playing -- --ignored --nocapture`. Every file in the folder
/// is copied first, never written where it is.
#[test]
#[ignore = "reads a folder named by WAVEFLOW_RATING_MEASURE_DIR"]
fn rating_while_playing_over_a_folder_of_long_files() {
    let Ok(folder) = std::env::var("WAVEFLOW_RATING_MEASURE_DIR") else {
        panic!("set WAVEFLOW_RATING_MEASURE_DIR to a folder of audio files");
    };
    let dir = tempfile::tempdir().unwrap();
    let mut entries: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .collect();
    entries.sort();
    for source in entries {
        report(&source, &measure(&source, dir.path()));
    }
}
