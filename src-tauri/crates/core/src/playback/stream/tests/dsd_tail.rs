//! The end of a DSD stream. A DSF fills the last block of each channel out
//! with zeros, and a zero byte of DSD is eight samples at −1, not silence:
//! played to the end of the payload, it is up to a block (11.6 ms at DSD64)
//! of full-scale negative DC on every channel. The stream stops at the
//! samples the header counts, on the PCM path and on the DoP one; a DFF,
//! which has no such padding, plays every byte it holds.

use super::dsd_surround::{dff, dsf, pack, tones, BLOCK, DSD64, PCM_RATE, TAPS};
use super::*;

/// What the converter divides the DSD rate by.
const DECIMATION: usize = 64;
/// The PCM frames the converter drops while its filter fills.
const PRIMING: usize = TAPS / DECIMATION;
/// The DSD64 samples per channel of the test streams: three short of a whole
/// byte, and nowhere near a whole block.
const SAMPLES: usize = 846_717;

/// Two tones of [`SAMPLES`] samples each.
fn short_tones() -> Vec<Vec<bool>> {
    tones(2)
        .into_iter()
        .map(|mut bits| {
            bits.truncate(SAMPLES);
            bits
        })
        .collect()
}

fn write(file: &[u8], ext: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("tail.{ext}"));
    std::fs::write(&path, file).unwrap();
    (dir, path)
}

fn open(path: &Path, dop: bool) -> ActiveStream {
    ActiveStream::open(
        path,
        0,
        0,
        String::new(),
        None,
        TrackGain::default(),
        TAPS,
        dop,
    )
    .unwrap()
}

/// What is left of `stream`, decoded to stereo PCM.
fn decode_rest(stream: &mut ActiveStream) -> Vec<f32> {
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    while !stream
        .decode_next(&mut out, &mut scratch, PCM_RATE, &stereo())
        .unwrap()
    {}
    out
}

/// No stretch of the decode sits at the −1 a zero byte decodes to: the
/// tones are written at half scale.
fn assert_no_negative_rail(out: &[f32]) {
    let railed = out.iter().filter(|s| **s <= -0.9).count();
    assert_eq!(railed, 0, "{railed} samples at the negative rail");
}

#[test]
fn a_dsf_ends_on_its_last_sample_not_on_the_block_padding() {
    let (_dir, path) = write(&dsf(2, &short_tones()), "dsf");
    let out = decode_rest(&mut open(&path, false));
    assert_no_negative_rail(&out);
    // One frame per 64 samples the header counts, less the filter's start.
    assert_eq!(out.len() / 2, SAMPLES / DECIMATION - PRIMING);
}

/// A seek into the last block decodes what is left of the samples, and no
/// more of the block.
#[test]
fn a_dsf_sought_into_its_last_block_still_ends_on_its_last_sample() {
    let (_dir, path) = write(&dsf(2, &short_tones()), "dsf");
    let mut stream = open(&path, false);
    let duration_ms = (SAMPLES as u64) * 1000 / u64::from(DSD64);
    stream.seek_ms(duration_ms - 5);
    stream.reset_decoder();
    let out = decode_rest(&mut stream);
    assert_no_negative_rail(&out);
    // The seek lands on the start of a whole stride: a block per channel.
    let stride = (BLOCK * 2) as u64;
    let target = (duration_ms - 5) * u64::from(DSD64) * 2 / 8 / 1000;
    let start = (target / stride * stride / 2 * 8) as usize;
    assert!(start > 0);
    assert_eq!(out.len() / 2, (SAMPLES - start) / DECIMATION - PRIMING);
}

/// Every DoP word of `path`, then each channel's DSD bytes back out of them
/// in the container's bit order, checking the marker cadence on the way.
fn dop_payload(path: &Path, lsb_first: bool) -> [Vec<u8>; 2] {
    let mut stream = open(path, true);
    let mut words = Vec::new();
    while !stream.decode_dop_block(&mut words).unwrap() {}
    assert_eq!(words.len() % 2, 0, "a torn frame");
    let mut channels = [Vec::new(), Vec::new()];
    for (frame, pair) in words.chunks(2).enumerate() {
        let marker = if frame % 2 == 0 { 0x05 } else { 0xFA };
        for (channel, word) in channels.iter_mut().zip(pair) {
            assert_eq!(word >> 16, marker, "frame {frame}");
            for byte in [(word >> 8) as u8, *word as u8] {
                channel.push(if lsb_first { byte.reverse_bits() } else { byte });
            }
        }
    }
    channels
}

/// No byte of the padding reaches the DAC: what DoP carries is the file's
/// own bytes, up to the last whole pair the samples fill. The byte the last
/// samples share with the padding is not sent, nor is a byte left without
/// its pair.
#[test]
fn a_dsf_sends_no_padding_over_dop() {
    let bits = short_tones();
    let (_dir, path) = write(&dsf(2, &bits), "dsf");
    let sent = dop_payload(&path, true);
    let whole_pairs = SAMPLES / 16 * 2;
    for (channel, bits) in sent.iter().zip(&bits) {
        assert_eq!(channel.len(), whole_pairs);
        assert!(*channel == pack(bits, true)[..whole_pairs]);
    }
}

/// A DFF's payload is all samples: it decodes to its last byte and is sent
/// whole over DoP.
#[test]
fn a_dff_still_plays_every_byte_it_holds() {
    let bits = tones(2);
    let samples = bits[0].len();
    assert_eq!(samples % 16, 0);
    let (_dir, path) = write(&dff(&[*b"SLFT", *b"SRGT"], &bits), "dff");

    let out = decode_rest(&mut open(&path, false));
    assert_no_negative_rail(&out);
    assert_eq!(out.len() / 2, samples / DECIMATION - PRIMING);

    let sent = dop_payload(&path, false);
    for (channel, bits) in sent.iter().zip(&bits) {
        assert!(*channel == pack(bits, false));
    }
}
