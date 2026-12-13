//! Multichannel DSD, from the container to the output's speakers. A DSF or
//! DFF is written in memory with one tone per channel, opened and decoded the
//! way playback does it ([`ActiveStream::open`], then `decode_next`), and
//! each tone is looked for on the speaker its channel names. No music file
//! is needed: the bitstream comes from a sigma-delta modulator.

use super::*;
use crate::audio_format::dsd::parser::{DsdChannels, DsdContainer, DsdLayout, DsdSpeakers};
use crate::playback::channels::tests::mix;
use crate::playback::channels::Speaker::*;

pub(super) const DSD64: u32 = 2_822_400;
/// What the converter decimates DSD64 to, which is also the rate the output
/// is asked for here, so no resampler runs.
pub(super) const PCM_RATE: u32 = DSD64 / 64;
/// DSF's block per channel.
pub(super) const BLOCK: usize = 4096;
/// The converter's default filter length.
pub(super) const TAPS: usize = 256;
/// One tone per channel, in stream order: 200 Hz apart, each a whole number
/// of cycles in [`WINDOW`].
const TONES: [f64; 6] = [300.0, 500.0, 700.0, 900.0, 1_100.0, 1_300.0];
/// Long enough to leave the filter's start and the zeroed end of the last
/// block well outside [`WINDOW`]; not a whole number of DSF blocks.
const SECONDS: f64 = 0.3;
/// The frames analysed: 100 ms from 100 ms in.
const WINDOW: std::ops::Range<usize> = 4_410..8_820;
/// How far under a channel's own tone every other tone must be.
const ISOLATION_DB: f64 = 30.0;

/// A sine of `freq` at half scale as DSD64 bits, true for +1, from a
/// second-order sigma-delta modulator: two integrators fed back from the
/// 1-bit output, whose noise transfer is (1 - z⁻¹)² and signal transfer
/// unity.
pub(super) fn sigma_delta(freq: f64) -> Vec<bool> {
    let samples = (SECONDS * f64::from(DSD64)) as usize;
    let step = 2.0 * std::f64::consts::PI * freq / f64::from(DSD64);
    let (mut first, mut second, mut out) = (0.0_f64, 0.0_f64, 1.0_f64);
    (0..samples)
        .map(|n| {
            let x = 0.5 * (step * n as f64).sin();
            first += x - out;
            second += first - out;
            out = if second >= 0.0 { 1.0 } else { -1.0 };
            out > 0.0
        })
        .collect()
}

/// One bitstream per channel, each on its tone of [`TONES`].
pub(super) fn tones(channels: usize) -> Vec<Vec<bool>> {
    TONES[..channels].iter().map(|f| sigma_delta(*f)).collect()
}

/// Eight DSD samples to a byte: the earliest in the lowest bit for a DSF,
/// in the highest for a DFF.
pub(super) fn pack(bits: &[bool], lsb_first: bool) -> Vec<u8> {
    bits.chunks(8)
        .map(|chunk| {
            chunk.iter().enumerate().fold(0_u8, |byte, (i, bit)| {
                let shift = if lsb_first { i } else { 7 - i };
                byte | (u8::from(*bit) << shift)
            })
        })
        .collect()
}

/// A DSF as Sony lays it out: the `DSD `, `fmt ` and `data` chunks, then a
/// block of 4096 bytes per channel in turn, the last block of each channel
/// filled out with zeros.
pub(super) fn dsf(channel_type: u32, channels: &[Vec<bool>]) -> Vec<u8> {
    let samples = channels[0].len();
    let blocks = samples.div_ceil(8).div_ceil(BLOCK);
    let packed: Vec<Vec<u8>> = channels
        .iter()
        .map(|bits| {
            let mut bytes = pack(bits, true);
            bytes.resize(blocks * BLOCK, 0);
            bytes
        })
        .collect();
    let mut data: Vec<u8> = Vec::with_capacity(blocks * BLOCK * channels.len());
    for block in 0..blocks {
        for channel in &packed {
            data.extend(&channel[block * BLOCK..(block + 1) * BLOCK]);
        }
    }
    let (dsd_chunk, fmt_chunk, data_header) = (28_u64, 52_u64, 12_u64);
    let mut file = Vec::new();
    file.extend(b"DSD ");
    file.extend(dsd_chunk.to_le_bytes());
    file.extend((dsd_chunk + fmt_chunk + data_header + data.len() as u64).to_le_bytes());
    file.extend(0_u64.to_le_bytes()); // no metadata chunk
    file.extend(b"fmt ");
    file.extend(fmt_chunk.to_le_bytes());
    // Version, format (DSD raw), channel type, channel count, rate, bits.
    for field in [1, 0, channel_type, channels.len() as u32, DSD64, 1] {
        file.extend(field.to_le_bytes());
    }
    file.extend((samples as u64).to_le_bytes());
    file.extend((BLOCK as u32).to_le_bytes());
    file.extend(0_u32.to_le_bytes()); // reserved
    file.extend(b"data");
    file.extend((data_header + data.len() as u64).to_le_bytes());
    file.extend(data);
    file
}

/// A DFF (DSDIFF 1.5): `FVER`, then `PROP` with the rate, the channels `ids`
/// names in stream order and the compression, then the bitstream a byte per
/// channel in turn, most significant bit first.
pub(super) fn dff(ids: &[[u8; 4]], channels: &[Vec<bool>]) -> Vec<u8> {
    let packed: Vec<Vec<u8>> = channels.iter().map(|bits| pack(bits, false)).collect();
    let dsd: Vec<u8> = (0..packed[0].len())
        .flat_map(|i| packed.iter().map(move |channel| channel[i]))
        .collect();
    let chunk = |id: &[u8; 4], payload: &[u8]| {
        let mut bytes = id.to_vec();
        bytes.extend((payload.len() as u64).to_be_bytes());
        bytes.extend(payload);
        // IFF chunks are word-aligned: an odd payload is followed by a pad
        // byte its size does not count.
        if payload.len() % 2 == 1 {
            bytes.push(0);
        }
        bytes
    };
    let mut chnl = (ids.len() as u16).to_be_bytes().to_vec();
    chnl.extend(ids.iter().flatten());
    let mut prop = b"SND ".to_vec();
    prop.extend(chunk(b"FS  ", &DSD64.to_be_bytes()));
    prop.extend(chunk(b"CHNL", &chnl));
    // Uncompressed: the type, then the name as a counted string, 19 bytes
    // and a pad byte.
    prop.extend(chunk(b"CMPR", b"DSD \x0enot compressed"));
    let mut form = b"DSD ".to_vec();
    form.extend(chunk(b"FVER", &0x0105_0000_u32.to_be_bytes()));
    form.extend(chunk(b"PROP", &prop));
    form.extend(chunk(b"DSD ", &dsd));
    chunk(b"FRM8", &form)
}

/// `file` played to an output of `dst`, one vector per output channel.
fn decode(file: &[u8], ext: &str, dst: &ChannelLayout) -> Vec<Vec<f32>> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("surround.{ext}"));
    std::fs::write(&path, file).unwrap();
    let mut stream = ActiveStream::open(
        &path,
        0,
        0,
        String::new(),
        None,
        TrackGain::default(),
        TAPS,
        false,
    )
    .unwrap();
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    while !stream
        .decode_next(&mut out, &mut scratch, PCM_RATE, dst)
        .unwrap()
    {}
    let width = dst.channels();
    assert!(
        out.len() / width > WINDOW.end,
        "{} frames",
        out.len() / width
    );
    (0..width)
        .map(|ch| out.iter().skip(ch).step_by(width).copied().collect())
        .collect()
}

/// The amplitude of `freq` in `samples`: one bin of a Hann-windowed DFT,
/// scaled by the window's coherent gain.
fn amplitude(samples: &[f32], freq: f64) -> f64 {
    let n = samples.len() as f64;
    let (mut re, mut im) = (0.0_f64, 0.0_f64);
    for (i, sample) in samples.iter().enumerate() {
        let t = i as f64;
        let window = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * t / n).cos();
        let phase = 2.0 * std::f64::consts::PI * freq * t / f64::from(PCM_RATE);
        re += f64::from(*sample) * window * phase.cos();
        im -= f64::from(*sample) * window * phase.sin();
    }
    2.0 * re.hypot(im) / (n * 0.5)
}

/// Each output channel carries the tone `expected` gives it, with every other
/// tone at least [`ISOLATION_DB`] under it, or is silent throughout.
fn assert_tones(channels: &[Vec<f32>], expected: &[Option<f64>]) {
    assert_eq!(channels.len(), expected.len());
    for (ch, (samples, want)) in channels.iter().zip(expected).enumerate() {
        let Some(freq) = want else {
            assert!(
                samples.iter().all(|s| *s == 0.0),
                "channel {ch} should be silent"
            );
            continue;
        };
        let window = &samples[WINDOW];
        let own = amplitude(window, *freq);
        // The modulator writes half scale, and the filter passes it at unity.
        assert!((own - 0.5).abs() < 0.05, "channel {ch}: {freq} Hz at {own}");
        for other in TONES.iter().filter(|other| *other != freq) {
            let under = 20.0 * (own / amplitude(window, *other)).log10();
            assert!(
                under >= ISOLATION_DB,
                "channel {ch}: {other} Hz only {under:.1} dB under {freq} Hz"
            );
        }
    }
}

/// What a decode to the file's own speakers carries: channel n on tone n.
fn each_on_its_own(channels: usize) -> Vec<Option<f64>> {
    TONES[..channels].iter().copied().map(Some).collect()
}

fn seven_one() -> ChannelLayout {
    ChannelLayout::from_count(8)
}

/// The DSF type 6 of a multichannel SACD: FL FR C BL BR, no LFE. On a 7.1
/// output the surrounds stay on the back pair, at the level they have on a
/// 5.0 output, and nothing is invented for the LFE or the sides.
#[test]
fn a_dsf_five_zero_keeps_its_surrounds_on_the_back_pair() {
    let file = dsf(6, &tones(5));
    let own = decode(
        &file,
        "dsf",
        &ChannelLayout::new(vec![
            FrontLeft,
            FrontRight,
            FrontCenter,
            BackLeft,
            BackRight,
        ]),
    );
    assert_tones(&own, &each_on_its_own(5));

    let wide = decode(&file, "dsf", &seven_one());
    let [fl, fr, c, bl, br, _] = TONES;
    assert_tones(
        &wide,
        &[
            Some(fl),
            Some(fr),
            Some(c),
            None,
            Some(bl),
            Some(br),
            None,
            None,
        ],
    );
    // Copied, not mixed: every speaker the source has is the same samples.
    for (from, to) in [(0, 0), (1, 1), (2, 2), (3, 4), (4, 5)] {
        assert_eq!(own[from], wide[to], "channel {from} on output {to}");
    }
}

/// Type 7: FL FR C LFE BL BR, the LFE kept and the surrounds on the back pair
/// of a 7.1 output.
#[test]
fn a_dsf_five_one_keeps_its_lfe_and_surrounds() {
    let file = dsf(7, &tones(6));
    let own = decode(&file, "dsf", &ChannelLayout::from_count(6));
    assert_tones(&own, &TONES.map(Some));

    let wide = decode(&file, "dsf", &seven_one());
    let mut expected = TONES.map(Some).to_vec();
    expected.extend([None, None]);
    assert_tones(&wide, &expected);
}

/// Type 4: FL FR BL BR, the rear pair on the back speakers of a 7.1 output,
/// nothing on its centre or LFE.
#[test]
fn a_dsf_quad_lands_on_the_four_corners() {
    let file = dsf(4, &tones(4));
    let own = decode(
        &file,
        "dsf",
        &ChannelLayout::new(vec![FrontLeft, FrontRight, BackLeft, BackRight]),
    );
    assert_tones(&own, &each_on_its_own(4));

    let wide = decode(&file, "dsf", &seven_one());
    let [fl, fr, bl, br, ..] = TONES;
    assert_tones(
        &wide,
        &[
            Some(fl),
            Some(fr),
            None,
            None,
            Some(bl),
            Some(br),
            None,
            None,
        ],
    );
}

/// Type 5 has as many channels as a quad, but they are FL FR C LFE: read as a
/// quad, the third and fourth tones would be taken for the rear pair and
/// folded into the front one, leaving the centre and the LFE silent.
#[test]
fn a_dsf_three_one_lands_on_the_centre_and_lfe() {
    let file = dsf(5, &tones(4));
    let own = decode(
        &file,
        "dsf",
        &ChannelLayout::new(vec![FrontLeft, FrontRight, FrontCenter, Lfe]),
    );
    assert_tones(&own, &each_on_its_own(4));
}

/// A DFF names its channels in its own order, here C first and the front pair
/// with the multichannel identifiers: each tone follows its name, not its
/// place in the stream.
#[test]
fn a_dff_in_its_own_order_lands_by_name() {
    let ids = [*b"C   ", *b"MLFT", *b"MRGT", *b"LS  ", *b"RS  "];
    let file = dff(&ids, &tones(5));
    // FL FR C BL BR.
    let out = decode(&file, "dff", &ChannelLayout::from_count(5));
    let [c, fl, fr, bl, br, _] = TONES;
    assert_tones(&out, &[Some(fl), Some(fr), Some(c), Some(bl), Some(br)]);
}

/// The speakers `dsd_channel_layout` gives a DSF of `channel_type`.
fn dsf_speakers(channel_type: u32, count: u8) -> ChannelLayout {
    dsd::dsd_channel_layout(&DsdLayout {
        container: DsdContainer::Dsf,
        channels: DsdChannels::Multi(count),
        speakers: DsdSpeakers::DsfType(channel_type),
        sample_rate_hz: DSD64,
        samples_per_channel: 0,
        data_offset: 0,
        data_len_bytes: 0,
        block_interleave: Some(BLOCK as u32),
        lsb_first: true,
    })
}

// The mixer on a DSD source's speakers, one level per channel. The PCM side
// of the same outputs is in `playback::channels::tests`: a 5.1 side on 7.1 in
// `five_one_on_seven_one_keeps_each_pair_on_its_own_speakers`, a 7.1 on 7.1
// in `equal_layouts_are_copied_bit_for_bit`.

#[test]
fn a_dsd_five_zero_mix_invents_no_lfe_and_duplicates_nothing() {
    let five_zero = dsf_speakers(6, 5);
    let frame = [0.1, 0.2, 0.3, 0.4, 0.5];
    // FL FR C LFE BL BR
    assert_eq!(
        mix(&five_zero, &ChannelLayout::from_count(6), &frame),
        [0.1, 0.2, 0.3, 0.0, 0.4, 0.5]
    );
    // FL FR C LFE BL BR SL SR
    assert_eq!(
        mix(&five_zero, &seven_one(), &frame),
        [0.1, 0.2, 0.3, 0.0, 0.4, 0.5, 0.0, 0.0]
    );
}

#[test]
fn a_dsd_five_one_mix_on_seven_one_keeps_lfe_and_surrounds() {
    assert_eq!(
        mix(
            &dsf_speakers(7, 6),
            &seven_one(),
            &[0.1, 0.2, 0.3, 0.4, 0.5, 0.6]
        ),
        [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.0, 0.0]
    );
}

#[test]
fn a_dsd_quad_and_three_one_mix_on_seven_one_keep_their_speakers() {
    let frame = [0.1, 0.2, 0.3, 0.4];
    assert_eq!(
        mix(&dsf_speakers(4, 4), &seven_one(), &frame),
        [0.1, 0.2, 0.0, 0.0, 0.3, 0.4, 0.0, 0.0]
    );
    assert_eq!(
        mix(&dsf_speakers(5, 4), &seven_one(), &frame),
        [0.1, 0.2, 0.3, 0.4, 0.0, 0.0, 0.0, 0.0]
    );
}
