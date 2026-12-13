use super::*;

mod dsd_surround;
mod dsd_tail;

fn stereo() -> ChannelLayout {
    ChannelLayout::from_count(2)
}

/// One second of 44.1 kHz 16-bit stereo PCM, as a WAV file.
fn write_wav(path: &Path) {
    let (rate, frames, channels) = (44_100_u32, 44_100_u32, 2_u16);
    let data_len = frames * u32::from(channels) * 2;
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * u32::from(channels) * 2).to_le_bytes());
    bytes.extend((channels * 2).to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    for i in 0..frames {
        let sample = ((i % 100) as i16 - 50) * 300;
        bytes.extend(sample.to_le_bytes());
        bytes.extend(sample.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}

/// Played to the end at another rate, a track comes out at its full
/// length: what the resampler held at the end is not lost.
#[test]
fn a_track_resampled_to_its_end_keeps_its_length() {
    use rubato::Resampler as _;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    let mut stream = ActiveStream::open(
        &path,
        0,
        0,
        String::new(),
        None,
        TrackGain::default(),
        64,
        false,
    )
    .unwrap();
    assert_eq!(stream.container_duration_ms, Some(1_000));
    assert_eq!(stream.codec.as_deref(), Some("PCM"));

    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    while !stream
        .decode_next(&mut out, &mut scratch, 48_000, &stereo())
        .unwrap()
    {}
    // Asked again at the end, it adds nothing more.
    let at_end = out.len();
    assert!(stream
        .decode_next(&mut out, &mut scratch, 48_000, &stereo())
        .unwrap());
    assert_eq!(out.len(), at_end);

    let delay = match &stream.resampler {
        Resampler::Fft { inner, .. } => inner.output_delay(),
        Resampler::Passthrough => panic!("44.1 kHz to 48 kHz resamples"),
    };
    assert_eq!(out.len() / 2, delay + 48_000);
}

/// The tally counts every frame decoded and the bytes they came from,
/// and a seek adds to it rather than starting it again.
#[test]
fn the_packet_tally_counts_what_was_decoded_and_survives_a_seek() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    let mut stream = ActiveStream::open(
        &path,
        0,
        0,
        String::new(),
        None,
        TrackGain::default(),
        64,
        false,
    )
    .unwrap();
    assert_eq!(stream.packets_read, PacketTally::default());

    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    while !stream
        .decode_next(&mut out, &mut scratch, 44_100, &stereo())
        .unwrap()
    {}
    // One second of 16-bit stereo: 44 100 frames from 176 400 bytes.
    let whole = PacketTally {
        bytes: 176_400,
        frames: 44_100,
    };
    assert_eq!(stream.packets_read, whole);

    stream.seek_ms(0);
    assert_eq!(stream.packets_read, whole);
    assert!(!stream
        .decode_next(&mut out, &mut scratch, 44_100, &stereo())
        .unwrap());
    assert!(stream.packets_read.frames > whole.frames);
    assert!(stream.packets_read.bytes > whole.bytes);
}

/// Read ahead in the background, a track decodes to exactly what the
/// file gives read directly.
#[test]
fn a_track_read_ahead_decodes_like_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    let decode_all = |mut stream: ActiveStream| {
        let (mut out, mut scratch) = (Vec::new(), Vec::new());
        while !stream
            .decode_next(&mut out, &mut scratch, 44_100, &stereo())
            .unwrap()
        {}
        out
    };
    let direct = decode_all(
        ActiveStream::open(
            &path,
            0,
            0,
            String::new(),
            None,
            TrackGain::default(),
            256,
            false,
        )
        .unwrap(),
    );
    let len = std::fs::metadata(&path).unwrap().len();
    let source = ReadAhead::spawn(File::open(&path).unwrap(), None, len).unwrap();
    let read_ahead = decode_all(
        ActiveStream::open_from_source(
            Box::new(source),
            Some("wav"),
            0,
            0,
            String::new(),
            None,
            TrackGain::default(),
        )
        .unwrap(),
    );
    assert_eq!(read_ahead.len(), 44_100 * 2);
    assert_eq!(read_ahead, direct);
}

/// The engine's own path through a file cut short: the stream says it is done
/// at the last whole frame, and a seek past it brings the end at once.
#[test]
fn a_stream_cut_short_ends_at_what_the_file_holds() {
    use ape_decoder::format::parse;

    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lossless/seek_frames_c1000.ape");
    let bytes = std::fs::read(&source).expect("read");
    let info = parse(&mut std::io::Cursor::new(bytes.clone())).expect("parse");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cut.ape");
    std::fs::write(&path, &bytes[..info.seek_byte(2) as usize + 100]).expect("write");

    let open = || {
        ActiveStream::open(
            &path,
            1,
            3_628,
            "local".to_string(),
            None,
            TrackGain::default(),
            256,
            false,
        )
        .expect("open")
    };

    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    let mut stream = open();
    while !stream
        .decode_next(&mut out, &mut scratch, 44_100, &stereo())
        .expect("decode")
    {}
    assert_eq!(out.len() / 2, 2 * 73_728, "two whole frames, nothing after");

    let mut stream = open();
    out.clear();
    assert!(!stream
        .decode_next(&mut out, &mut scratch, 44_100, &stereo())
        .expect("decode"));
    stream.seek_ms(3_500);
    stream.reset_decoder();
    out.clear();
    let mut steps = 0;
    while !stream
        .decode_next(&mut out, &mut scratch, 44_100, &stereo())
        .expect("decode")
    {
        steps += 1;
        assert!(steps < 3, "the end comes at once");
    }
}

/// Skipped packets are bounded by time as well as by count: a slow codec's
/// failures would otherwise keep the player's commands waiting for a minute.
#[test]
fn a_run_of_bad_packets_gives_way_to_the_commands() {
    use std::time::{Duration, Instant};

    let just_now = Instant::now();
    assert!(!should_give_way(1, just_now));
    assert!(should_give_way(MAX_SKIPPED_PACKETS, just_now));
    let a_while_ago = just_now - Duration::from_secs(1);
    assert!(should_give_way(1, a_while_ago));
}

#[test]
fn network_path_heuristic() {
    // Windows UNC + Linux gvfs mounts are network.
    assert!(path_str_is_network(r"\\nas\music\track.flac"));
    assert!(path_str_is_network(
        "/run/user/1000/gvfs/smb-share:server=nas,share=music/track.flac"
    ));
    // Extended-UNC is still network.
    assert!(path_str_is_network(r"\\?\UNC\nas\music\track.flac"));
    // Plain local paths are not.
    assert!(!path_str_is_network("/home/user/Music/track.flac"));
    assert!(!path_str_is_network(r"C:\Users\me\Music\track.flac"));
    // \\?\ and \\.\ namespace prefixes are local, not network.
    assert!(!path_str_is_network(r"\\?\C:\Users\me\Music\track.flac"));
    assert!(!path_str_is_network(r"\\.\C:\Users\me\Music\track.flac"));
    // The UNC exception is \\?\ only — \\.\UNC\ stays local (device).
    assert!(!path_str_is_network(r"\\.\UNC\nas\music\track.flac"));
}

mod extent_tests {
    use super::super::{frames_to_ticks, StreamExtent};

    #[test]
    fn frames_convert_to_the_track_time_base() {
        // FLAC: the time base is the sample rate's reciprocal.
        assert_eq!(frames_to_ticks(4_608, 44_100, 1, 44_100), Some(4_608));
        // A millisecond time base at 48 kHz: 4 608 frames are 96 ms.
        assert_eq!(frames_to_ticks(4_608, 48_000, 1, 1_000), Some(96));
        assert_eq!(frames_to_ticks(4_608, 0, 1, 1_000), None);
    }

    #[test]
    fn a_millisecond_time_base_measures_in_milliseconds() {
        // 2 s declared as 2 000 ms ticks, a lost 96 ms packet.
        let mut extent = StreamExtent::new(0, Some(2_000), Some(96));
        extent.read(1_808, 96);
        assert!(extent.ends_within_last_packet());
        extent.read(1_000, 96);
        assert!(!extent.ends_within_last_packet());
    }

    #[test]
    fn the_seed_gives_way_to_the_first_real_packet() {
        // A 16 384-frame fallback, then 4 608-frame packets: the window is
        // one real packet, not the fallback.
        let mut extent = StreamExtent::new(0, Some(88_200), Some(16_384));
        extent.read(0, 4_608);
        extent.read(70_000, 4_608);
        assert!(!extent.ends_within_last_packet());
        extent.read(82_944, 4_608);
        assert!(extent.ends_within_last_packet());
    }

    #[test]
    fn stray_bytes_after_the_last_frame_end_the_track() {
        // The report's file: 88 200 frames declared, 4 608-frame packets,
        // the last one lost to the trailing bytes.
        let mut extent = StreamExtent::new(0, Some(88_200), Some(4_608));
        extent.read(82_944, 4_608);
        assert!(extent.ends_within_last_packet());
    }

    #[test]
    fn a_file_cut_short_is_still_an_error() {
        let mut extent = StreamExtent::new(0, Some(88_200), Some(4_608));
        extent.read(40_000, 4_608);
        assert!(!extent.ends_within_last_packet());
        // Nothing declared, nothing to measure against.
        let mut unknown = StreamExtent::new(0, None, Some(4_608));
        unknown.read(83_000, 4_608);
        assert!(!unknown.ends_within_last_packet());
    }

    #[test]
    fn decoding_well_past_the_declared_end_is_not_its_end() {
        // Declares 88 200 frames, holds more, and is cut at 200 000.
        let mut extent = StreamExtent::new(0, Some(88_200), Some(4_608));
        extent.read(195_392, 4_608);
        assert!(!extent.ends_within_last_packet());
        // Just past it, within a packet, still is.
        extent.read(86_000, 4_608);
        assert!(extent.ends_within_last_packet());
    }

    #[test]
    fn a_seek_into_the_tail_counts_from_where_it_landed() {
        // No packet read yet: the declared maximum is the measure.
        let mut extent = StreamExtent::new(0, Some(88_200), Some(4_608));
        extent.seeked(86_000);
        assert!(extent.ends_within_last_packet());
        // And with no measure at all, the error stands.
        let mut blind = StreamExtent::new(0, Some(88_200), None);
        blind.seeked(86_000);
        assert!(!blind.ends_within_last_packet());
    }
}

/// A WAV file of one second, a distinct DC level per channel, `mask` naming
/// them in `WAVEFORMATEXTENSIBLE`.
fn write_surround_wav(path: &Path, mask: u32, levels: &[i16]) {
    let channels = levels.len() as u16;
    let (rate, frames) = (48_000_u32, 4_800_u32);
    let data_len = frames * u32::from(channels) * 2;
    let mut fmt = Vec::new();
    fmt.extend(0xFFFE_u16.to_le_bytes());
    fmt.extend(channels.to_le_bytes());
    fmt.extend(rate.to_le_bytes());
    fmt.extend((rate * u32::from(channels) * 2).to_le_bytes());
    fmt.extend((channels * 2).to_le_bytes());
    fmt.extend(16_u16.to_le_bytes());
    fmt.extend(22_u16.to_le_bytes());
    fmt.extend(16_u16.to_le_bytes());
    fmt.extend(mask.to_le_bytes());
    // KSDATAFORMAT_SUBTYPE_PCM
    fmt.extend([
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B,
        0x71,
    ]);
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((4 + 8 + fmt.len() as u32 + 8 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend((fmt.len() as u32).to_le_bytes());
    bytes.extend(&fmt);
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    for _ in 0..frames {
        for level in levels {
            bytes.extend(level.to_le_bytes());
        }
    }
    std::fs::write(path, bytes).unwrap();
}

/// The level of each output channel in the middle of a file decoded to
/// `dst`, as a fraction of the 1000-step unit the levels are written in.
fn decoded_levels(path: &Path, dst: &ChannelLayout) -> Vec<f32> {
    let mut stream = ActiveStream::open(
        path,
        0,
        0,
        String::new(),
        None,
        TrackGain::default(),
        64,
        false,
    )
    .unwrap();
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    while !stream
        .decode_next(&mut out, &mut scratch, 48_000, dst)
        .unwrap()
    {}
    let channels = dst.channels();
    let middle = out.len() / channels / 2 * channels;
    out[middle..middle + channels]
        .iter()
        .map(|s| (s * 32_768.0 / 1_000.0 * 100.0).round() / 100.0)
        .collect()
}

/// The WAVE mask decides, not the count: a 5.1 written with side channels
/// lands on the side speakers of a 7.1 output, one with back channels on the
/// back ones.
#[test]
fn a_file_names_its_own_surrounds() {
    let dir = tempfile::tempdir().unwrap();
    let levels = [1_000, 2_000, 3_000, 4_000, 5_000, 6_000];
    let wide = ChannelLayout::from_count(8);

    let side = dir.path().join("side.wav");
    write_surround_wav(&side, 0x60F, &levels);
    assert_eq!(
        decoded_levels(&side, &wide),
        [1.0, 2.0, 3.0, 4.0, 0.0, 0.0, 5.0, 6.0]
    );

    let back = dir.path().join("back.wav");
    write_surround_wav(&back, 0x3F, &levels);
    assert_eq!(
        decoded_levels(&back, &wide),
        [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 0.0, 0.0]
    );

    // On a 5.1 output they are the same speakers.
    let five_one = ChannelLayout::from_count(6);
    assert_eq!(
        decoded_levels(&side, &five_one),
        [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
    );
    assert_eq!(
        decoded_levels(&back, &five_one),
        [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
    );
}

/// An output that wants its channels in another order gets each one on its
/// own speaker, from the decoder on.
#[test]
fn an_output_in_alsa_order_receives_the_channels_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("five-one.wav");
    write_surround_wav(&path, 0x3F, &[1_000, 2_000, 3_000, 4_000, 5_000, 6_000]);
    assert_eq!(
        decoded_levels(&path, &ChannelLayout::alsa_default(6)),
        [1.0, 2.0, 5.0, 6.0, 3.0, 4.0]
    );
}

/// The 7.1 on 5.1 of the card, through a real stream.
#[test]
fn seven_one_on_five_one_folds_the_sides_in() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seven-one.wav");
    write_surround_wav(
        &path,
        0x63F,
        &[1_000, 2_000, 3_000, 4_000, 5_000, 6_000, 7_000, 8_000],
    );
    let out = decoded_levels(&path, &ChannelLayout::from_count(6));
    // The heaviest channel sums to 1.414, which scales the whole mix by
    // 0.707, leaving each surround at 0.5 + 0.5 of its two sources.
    assert_eq!(out[..4], [0.71, 1.41, 2.12, 2.83]);
    assert!((out[4] - (5.0 + 7.0) * 0.5).abs() < 0.02, "{out:?}");
    assert!((out[5] - (6.0 + 8.0) * 0.5).abs() < 0.02, "{out:?}");
}

#[test]
fn a_dsf_three_one_is_not_read_as_a_quad() {
    use crate::audio_format::dsd::parser::{DsdChannels, DsdContainer, DsdLayout, DsdSpeakers};
    use crate::playback::channels::Speaker::*;
    let base = |speakers, channels| DsdLayout {
        container: DsdContainer::Dsf,
        channels,
        speakers,
        sample_rate_hz: 2_822_400,
        samples_per_channel: 0,
        data_offset: 0,
        data_len_bytes: 0,
        block_interleave: Some(4096),
        lsb_first: true,
    };
    assert_eq!(
        dsd::dsd_channel_layout(&base(DsdSpeakers::DsfType(5), DsdChannels::Multi(4))).speakers(),
        [FrontLeft, FrontRight, FrontCenter, Lfe]
    );
    assert_eq!(
        dsd::dsd_channel_layout(&base(DsdSpeakers::DsfType(4), DsdChannels::Multi(4))),
        ChannelLayout::from_count(4)
    );
    assert_eq!(
        dsd::dsd_channel_layout(&base(DsdSpeakers::DsfType(7), DsdChannels::Multi(6))),
        ChannelLayout::from_count(6)
    );
}

/// Sony's channel types other than the 3.1 of type 5: each names the speakers
/// its count stands for.
#[test]
fn a_dsf_channel_type_names_its_speakers() {
    use crate::audio_format::dsd::parser::{DsdChannels, DsdContainer, DsdLayout, DsdSpeakers};
    use crate::playback::channels::Speaker::*;
    let speakers = |channel_type, channels| {
        dsd::dsd_channel_layout(&DsdLayout {
            container: DsdContainer::Dsf,
            channels,
            speakers: DsdSpeakers::DsfType(channel_type),
            sample_rate_hz: 2_822_400,
            samples_per_channel: 0,
            data_offset: 0,
            data_len_bytes: 0,
            block_interleave: Some(4096),
            lsb_first: true,
        })
    };
    assert_eq!(speakers(1, DsdChannels::Mono).speakers(), [FrontCenter]);
    assert_eq!(
        speakers(2, DsdChannels::Stereo).speakers(),
        [FrontLeft, FrontRight]
    );
    assert_eq!(
        speakers(3, DsdChannels::Multi(3)).speakers(),
        [FrontLeft, FrontRight, FrontCenter]
    );
    assert_eq!(
        speakers(6, DsdChannels::Multi(5)).speakers(),
        [FrontLeft, FrontRight, FrontCenter, BackLeft, BackRight]
    );
}

/// A DFF lists its channels: the order is the file's, whatever it is.
#[test]
fn a_dff_is_read_in_the_order_it_names() {
    use crate::audio_format::dsd::parser::{DsdChannels, DsdContainer, DsdLayout, DsdSpeakers};
    use crate::playback::channels::Speaker::*;
    let base = |speakers, channels| DsdLayout {
        container: DsdContainer::Dff,
        channels,
        speakers,
        sample_rate_hz: 2_822_400,
        samples_per_channel: 0,
        data_offset: 0,
        data_len_bytes: 0,
        block_interleave: None,
        lsb_first: false,
    };
    let odd = DsdSpeakers::DffIds(vec![
        *b"C   ", *b"LFE ", *b"MLFT", *b"MRGT", *b"LS  ", *b"RS  ",
    ]);
    assert_eq!(
        dsd::dsd_channel_layout(&base(odd, DsdChannels::Multi(6))).speakers(),
        [FrontCenter, Lfe, FrontLeft, FrontRight, BackLeft, BackRight]
    );
    // An identifier we do not know, or none at all: the count.
    let unknown = DsdSpeakers::DffIds(vec![*b"XXXX", *b"YYYY"]);
    assert_eq!(
        dsd::dsd_channel_layout(&base(unknown, DsdChannels::Stereo)),
        ChannelLayout::from_count(2)
    );
    let unnamed = DsdSpeakers::DffIds(Vec::new());
    assert_eq!(
        dsd::dsd_channel_layout(&base(unnamed, DsdChannels::Multi(6))),
        ChannelLayout::from_count(6)
    );
}

fn open_tone(path: &Path) -> ActiveStream {
    ActiveStream::open(
        path,
        0,
        0,
        String::new(),
        None,
        TrackGain::default(),
        64,
        false,
    )
    .unwrap()
}

fn decode_to_end(stream: &mut ActiveStream, rate: u32) -> Vec<f32> {
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    while !stream
        .decode_next(&mut out, &mut scratch, rate, &stereo())
        .unwrap()
    {}
    out
}

fn shift(speed: f32, keep_pitch: bool, semitones: f32) -> TimeShift {
    TimeShift {
        speed,
        keep_pitch,
        semitones,
    }
}

/// At 1× with no transposition the audio is what it always was, to the bit,
/// and no stretcher exists: exclusive output and DoP stay bit-perfect.
#[test]
fn at_one_times_nothing_is_built_and_nothing_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    for rate in [44_100, 48_000] {
        let reference = decode_to_end(&mut open_tone(&path), rate);
        let mut stream = open_tone(&path);
        stream.set_time_shift(shift(1.0, true, 0.0));
        stream.set_output_gain(0.5);
        assert_eq!(decode_to_end(&mut stream, rate), reference);
        assert!(stream.stretcher.is_none());
        assert_eq!(
            stream.output_delay_frames(),
            stream.resampler.output_delay_frames()
        );
    }
}

/// With the pitch kept the resampler keeps the true rate, and the length is the
/// source's at the speed: to the frame with no resampling.
#[test]
fn keeping_the_pitch_gives_the_length_of_the_speed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    for speed in [0.75_f32, 1.25, 2.0] {
        let mut stream = open_tone(&path);
        stream.set_time_shift(shift(speed, true, 0.0));
        let out = decode_to_end(&mut stream, 44_100);
        assert!(matches!(stream.resampler, Resampler::Passthrough));
        assert!(stream.stretcher.is_some());
        let expected = (44_100.0 / f64::from(speed)).round() as usize;
        assert_eq!(out.len() / 2, expected, "speed {speed}");
        assert_eq!(stream.output_delay_frames(), 0);
    }
}

/// Through the resampler too, whose delay is dropped on the way in: a stretched
/// stream starts on its first frame, for the gapless hand-off and for AutoMix.
#[test]
fn keeping_the_pitch_at_another_rate_adds_no_delay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    let mut stream = open_tone(&path);
    stream.set_time_shift(shift(1.25, true, 0.0));
    let out = decode_to_end(&mut stream, 48_000);
    assert!(stream.resampler.output_delay_frames() > 0);
    assert_eq!(stream.output_delay_frames(), 0);
    assert_eq!(out.len() / 2, 38_400);
}

/// The other mode is the fake source rate it always was, with no stretcher.
#[test]
fn a_speed_that_moves_the_pitch_goes_through_the_resampler() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    let mut stream = open_tone(&path);
    stream.set_time_shift(shift(1.25, false, 0.0));
    let out = decode_to_end(&mut stream, 44_100);
    assert!(stream.stretcher.is_none());
    assert!(matches!(stream.resampler, Resampler::Fft { .. }));
    let delay = stream.resampler.output_delay_frames() as usize;
    let expected = delay + (44_100.0_f64 / 1.25).round() as usize;
    assert!(out.len() / 2 >= expected - 2 && out.len() / 2 <= expected + 2);
}

/// `seconds` of a sine as a 44.1 kHz 16-bit stereo WAV.
fn write_sine_wav(path: &Path, freq: f64, seconds: f64) {
    let rate = 44_100_u32;
    let frames = (seconds * f64::from(rate)) as u32;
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
    for i in 0..frames {
        let phase = 2.0 * std::f64::consts::PI * freq * f64::from(i) / f64::from(rate);
        let sample = (phase.sin() * 9_000.0) as i16;
        bytes.extend(sample.to_le_bytes());
        bytes.extend(sample.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}

/// Frequency of a pure tone in interleaved stereo, from its rising zero
/// crossings over the steady middle.
fn tone_frequency(out: &[f32], rate: u32) -> f64 {
    let left: Vec<f32> = out.iter().step_by(2).copied().collect();
    let part = &left[left.len() / 4..left.len() * 3 / 4];
    let rising: Vec<f64> = part
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0)
        .map(|(i, w)| i as f64 + f64::from(-w[0] / (w[1] - w[0])))
        .collect();
    (rising.len() - 1) as f64 * f64::from(rate) / (rising[rising.len() - 1] - rising[0])
}

/// The note lands in tune, the bass as well as the rest, whatever the speed, and
/// the length is what the speed says. The stretcher's own transposition is out
/// by up to 12 cents at 110 Hz, which is why it does not do this.
#[test]
fn a_transposition_is_in_tune_and_keeps_the_length_of_the_speed() {
    let dir = tempfile::tempdir().unwrap();
    for freq in [110.0_f64, 440.0, 2_000.0] {
        let path = dir.path().join(format!("{freq}.wav"));
        write_sine_wav(&path, freq, 3.0);
        for (speed, keep_pitch, semitones) in [
            (1.0_f32, true, 3.0_f32),
            (1.0, true, -5.0),
            (1.0, true, 7.0),
            (1.25, true, 2.0),
            (1.25, false, 2.0),
        ] {
            let mut stream = open_tone(&path);
            stream.set_time_shift(shift(speed, keep_pitch, semitones));
            let out = decode_to_end(&mut stream, 44_100);
            assert!(stream.stretcher.is_some());
            assert_eq!(stream.output_delay_frames(), 0);
            let expected = (3.0 * 44_100.0 / f64::from(speed)).round() as usize;
            // Two stages that each round to the frame.
            assert!(
                (out.len() / 2).abs_diff(expected) <= 1,
                "{speed}× {semitones} st: {} for {expected}",
                out.len() / 2
            );
            let want = freq
                * 2f64.powf(f64::from(semitones) / 12.0)
                * if keep_pitch { 1.0 } else { f64::from(speed) };
            let cents = 1200.0 * (tone_frequency(&out, 44_100) / want).log2();
            assert!(
                cents.abs() < 1.0,
                "{freq} Hz {speed}× {semitones} st: {cents} cents"
            );
        }
    }
}

/// A seek drops what the stretcher held and starts over with no delay: the rest
/// of the track comes out at its length, once.
#[test]
fn a_seek_starts_the_stretcher_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    let mut stream = open_tone(&path);
    stream.set_time_shift(shift(1.25, true, 0.0));
    let out = decode_to_end(&mut stream, 44_100);
    assert_eq!(out.len() / 2, 35_280);

    stream.seek_ms(0);
    stream.rebuild_resampler(1.25, 44_100, 2).unwrap();
    stream.reset_decoder();
    assert!(stream.stretcher.is_none());
    assert_eq!(decode_to_end(&mut stream, 44_100).len() / 2, 35_280);

    let landed = stream.seek_ms(500);
    stream.reset_decoder();
    assert!(stream.stretcher.is_some());
    let left = decode_to_end(&mut stream, 44_100).len() / 2;
    let expected = (1_000 - landed) as f64 * 44.1 / 1.25;
    assert!(
        (left as f64 - expected).abs() < 40.0,
        "{left} for {expected}"
    );
}

/// Back at 1× mid-track, the stretcher is gone and the rest is the source's.
#[test]
fn leaving_the_shift_mid_track_drops_the_stretcher() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    let mut stream = open_tone(&path);
    stream.set_time_shift(shift(1.5, true, 0.0));
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    for _ in 0..4 {
        stream
            .decode_next(&mut out, &mut scratch, 44_100, &stereo())
            .unwrap();
    }
    assert!(stream.stretcher.is_some());
    stream.set_time_shift(shift(1.0, true, 0.0));
    stream.rebuild_resampler(1.0, 44_100, 2).unwrap();
    stream.seek_ms(0);
    stream.reset_decoder();
    assert!(stream.stretcher.is_none());
    assert_eq!(
        decode_to_end(&mut stream, 44_100),
        decode_to_end(&mut open_tone(&path), 44_100)
    );
}

/// Chained Ogg Opus, built by hand so what each stream names is visible next
/// to the assertions. Each stream is a real Opus stream of 20 ms CELT frames,
/// its pages checksummed since the reader verifies them.
#[cfg(feature = "opus")]
mod chained {
    use super::*;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    fn crc(data: &[u8]) -> u32 {
        let mut crc = 0u32;
        for byte in data {
            crc ^= u32::from(*byte) << 24;
            for _ in 0..8 {
                crc = if crc & 0x8000_0000 != 0 {
                    (crc << 1) ^ 0x04C1_1DB7
                } else {
                    crc << 1
                };
            }
        }
        crc
    }

    /// One page holding one packet of under 64 KiB, in whole segments.
    fn page(flags: u8, granule: u64, serial: u32, sequence: u32, packet: &[u8]) -> Vec<u8> {
        let mut lacing = vec![255u8; packet.len() / 255];
        lacing.push((packet.len() % 255) as u8);
        let mut page = b"OggS\0".to_vec();
        page.push(flags);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&serial.to_le_bytes());
        page.extend_from_slice(&sequence.to_le_bytes());
        page.extend_from_slice(&0u32.to_le_bytes());
        page.push(lacing.len() as u8);
        page.extend_from_slice(&lacing);
        page.extend_from_slice(packet);
        let checksum = crc(&page);
        page[22..26].copy_from_slice(&checksum.to_le_bytes());
        page
    }

    fn opus_stream(serial: u32, comments: &[&str]) -> Vec<u8> {
        let mut head = b"OpusHead".to_vec();
        head.push(1); // version
        head.push(2); // channels
        head.extend_from_slice(&0u16.to_le_bytes()); // pre-skip
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        head.push(0); // channel mapping family

        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&4u32.to_le_bytes());
        tags.extend_from_slice(b"test");
        tags.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for comment in comments {
            tags.extend_from_slice(&(comment.len() as u32).to_le_bytes());
            tags.extend_from_slice(comment.as_bytes());
        }

        let mut out = page(0x02, 0, serial, 0, &head);
        out.extend_from_slice(&page(0, 0, serial, 1, &tags));
        // TOC 0xFC: CELT fullband, 20 ms, stereo, one frame.
        let frame = [0xFC, 0xFF, 0xFE];
        for n in 0..FRAMES_PER_STREAM {
            let flags = if n + 1 == FRAMES_PER_STREAM { 0x04 } else { 0 };
            let granule = u64::from(n + 1) * 960;
            out.extend_from_slice(&page(flags, granule, serial, n + 2, &frame));
        }
        out
    }

    const FRAMES_PER_STREAM: u32 = 50;

    /// Forward-only, as a live station is to the reader.
    struct Live(Cursor<Vec<u8>>);

    impl Read for Live {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl Seek for Live {
        fn seek(&mut self, _pos: SeekFrom) -> std::io::Result<u64> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    impl MediaSource for Live {
        fn is_seekable(&self) -> bool {
            false
        }

        fn byte_len(&self) -> Option<u64> {
            None
        }
    }

    /// Decode all of `bytes`. Returns what the sink heard, with how many
    /// frames had come out each time, and the frames in all.
    fn heard(bytes: Vec<u8>, watch: bool) -> (Vec<(usize, StreamTags)>, usize) {
        let mut stream = ActiveStream::open_from_source(
            Box::new(Live(Cursor::new(bytes))),
            Some("ogg"),
            -1,
            0,
            "radio".to_string(),
            None,
            TrackGain::default(),
        )
        .expect("opens");
        let frames = Arc::new(Mutex::new(0usize));
        let log = Arc::new(Mutex::new(Vec::new()));
        if watch {
            let (frames, log) = (Arc::clone(&frames), Arc::clone(&log));
            stream.watch_tags(Box::new(move |tags| {
                log.lock().unwrap().push((*frames.lock().unwrap(), tags));
            }));
        }
        let dst = stereo();
        let (mut out, mut scratch) = (Vec::new(), Vec::new());
        loop {
            out.clear();
            let ended = stream
                .decode_next(&mut out, &mut scratch, 48_000, &dst)
                .expect("decodes");
            *frames.lock().unwrap() += out.len() / 2;
            if ended {
                break;
            }
        }
        let total = *frames.lock().unwrap();
        let log = log.lock().unwrap().clone();
        (log, total)
    }

    fn named(title: &str, artist: Option<&str>) -> StreamTags {
        StreamTags {
            title: Some(title.to_string()),
            artist: artist.map(str::to_string),
        }
    }

    #[test]
    fn each_stream_names_its_song_when_the_audio_reaches_it() {
        let mut bytes = opus_stream(1, &["TITLE=First", "ARTIST=One", "ENCODER=x"]);
        bytes.extend(opus_stream(2, &["TITLE=Second", "ARTIST=Two"]));
        bytes.extend(opus_stream(3, &["TITLE=Third"]));
        let (log, total) = heard(bytes, true);

        let per_stream = FRAMES_PER_STREAM as usize * 960;
        assert_eq!(total, 3 * per_stream);
        let songs: Vec<_> = log.iter().map(|(_, tags)| tags.clone()).collect();
        assert_eq!(
            songs,
            vec![
                named("First", Some("One")),
                named("Second", Some("Two")),
                named("Third", None),
            ]
        );
        // The first before any audio, the others at the join.
        let at: Vec<_> = log.iter().map(|(frames, _)| *frames).collect();
        assert_eq!(at, vec![0, per_stream, 2 * per_stream]);
    }

    #[test]
    fn a_stream_that_names_nothing_clears_the_song_before_it() {
        let mut bytes = opus_stream(1, &["TITLE=First"]);
        bytes.extend(opus_stream(2, &[]));
        bytes.extend(opus_stream(3, &["ARTIST=Only a station"]));
        bytes.extend(opus_stream(4, &["TITLE=Fourth"]));
        let (log, _) = heard(bytes, true);
        let titles: Vec<_> = log.iter().map(|(_, tags)| tags.title.as_deref()).collect();
        assert_eq!(titles, vec![Some("First"), None, None, Some("Fourth")]);
    }

    #[test]
    fn a_first_stream_with_no_tags_does_not_hide_the_next_one() {
        let mut bytes = opus_stream(1, &[]);
        bytes.extend(opus_stream(2, &["TITLE=Second"]));
        let (log, _) = heard(bytes, true);
        assert_eq!(log[0].1, StreamTags::default());
        assert_eq!(log[1].1, named("Second", None));
    }

    #[test]
    fn values_are_bounded_on_one_line_and_noise_is_dropped() {
        let long = format!("TITLE={}", "é".repeat(5_000));
        let many: Vec<String> = (0..200).map(|n| format!("ARTIST=Artist {n}")).collect();
        let mut comments = vec![long.as_str()];
        comments.extend(many.iter().map(String::as_str));
        let mut bytes = opus_stream(1, &comments);
        bytes.extend(opus_stream(2, &["TITLE= -", "ARTIST="]));
        bytes.extend(opus_stream(
            3,
            &["TITLE=Two\nlines\u{7}", "ARTIST=A", "ARTIST=B"],
        ));
        let (log, _) = heard(bytes, true);

        let first = &log[0].1;
        let title = first.title.as_deref().unwrap();
        assert!(title.len() <= 512 && title.chars().all(|c| c == 'é'));
        let artist = first.artist.as_deref().unwrap();
        assert!(artist.len() <= 512 && artist.starts_with("Artist 0; Artist 1; "));

        assert_eq!(log[1].1, StreamTags::default());
        // Separated as every multi-artist value in the app is.
        assert_eq!(log[2].1, named("Two lines", Some("A; B")));
    }

    #[test]
    fn the_audio_is_the_same_whether_the_tags_are_watched_or_not() {
        let mut bytes = opus_stream(1, &["TITLE=First"]);
        bytes.extend(opus_stream(2, &["TITLE=Second"]));
        let (log, watched) = heard(bytes.clone(), true);
        let (none, plain) = heard(bytes, false);
        assert_eq!(log.len(), 2);
        assert!(none.is_empty());
        assert_eq!(watched, plain);
    }

    #[test]
    fn a_container_other_than_ogg_is_not_watched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.wav");
        write_wav(&path);
        let mut stream = ActiveStream::open(
            &path,
            -1,
            0,
            "radio".to_string(),
            None,
            TrackGain::default(),
            0,
            false,
        )
        .unwrap();
        stream.watch_tags(Box::new(|_| panic!("a WAV has no chained streams")));
        let (mut out, mut scratch) = (Vec::new(), Vec::new());
        stream
            .decode_next(&mut out, &mut scratch, 48_000, &stereo())
            .unwrap();
    }
}

/// A `MediaSource` over bytes in memory that counts what is read from it.
struct CountingSource {
    bytes: std::io::Cursor<Vec<u8>>,
    read: std::sync::Arc<std::sync::atomic::AtomicU64>,
    seeks: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl std::io::Read for CountingSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = std::io::Read::read(&mut self.bytes, buf)?;
        self.read
            .fetch_add(n as u64, std::sync::atomic::Ordering::SeqCst);
        Ok(n)
    }
}

impl std::io::Seek for CountingSource {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.seeks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::io::Seek::seek(&mut self.bytes, to)
    }
}

impl MediaSource for CountingSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.bytes.get_ref().len() as u64)
    }
}

/// `minutes` of constant-bitrate MP3 with no audio in it: MPEG-1 Layer III at
/// 128 kbit/s and 44.1 kHz, a frame every 26.12 ms, and no index, which is what
/// makes an accurate seek read its way there.
fn silent_mp3(minutes: u64) -> Vec<u8> {
    const FRAME: usize = 417;
    let frames = (minutes * 60 * 44_100 / 1152) as usize;
    let mut bytes = Vec::with_capacity(frames * FRAME);
    for _ in 0..frames {
        bytes.extend([0xFF, 0xFB, 0x90, 0x00]);
        bytes.resize(bytes.len() + FRAME - 4, 0);
    }
    bytes
}

/// Over a network what a seek reads is what it costs. Resuming twenty minutes into
/// an episode must not fetch twenty minutes of it, and the estimate has to land
/// close enough to resume from.
#[test]
fn a_coarse_seek_reads_a_few_blocks_where_an_accurate_one_reads_the_file() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    let bytes = silent_mp3(60);
    let total = bytes.len() as u64;
    let target_ms = 20 * 60 * 1000;
    let read_by = |coarse: bool| {
        let (read, seeks) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let source = CountingSource {
            bytes: std::io::Cursor::new(bytes.clone()),
            read: Arc::clone(&read),
            seeks: Arc::clone(&seeks),
        };
        let mut stream = ActiveStream::open_from_source(
            Box::new(source),
            Some("mp3"),
            0,
            0,
            String::new(),
            None,
            TrackGain::default(),
        )
        .unwrap();
        stream.coarse_seek = coarse;
        let (read_at_open, seeks_at_open) =
            (read.load(Ordering::SeqCst), seeks.load(Ordering::SeqCst));
        let landed = stream.seek_ms(target_ms);
        (
            landed,
            read.load(Ordering::SeqCst) - read_at_open,
            seeks.load(Ordering::SeqCst) - seeks_at_open,
            read_at_open,
        )
    };

    let (accurate_landed, accurate_read, _, _) = read_by(false);
    let (coarse_landed, coarse_read, coarse_seeks, read_at_open) = read_by(true);
    eprintln!(
        "file {total} B, open {read_at_open} B; accurate read {accurate_read} B, \
         coarse read {coarse_read} B in {coarse_seeks} seeks; landed {coarse_landed} ms"
    );
    assert!(
        accurate_read > total / 4,
        "accurate read {accurate_read} of {total}"
    );
    assert!(
        coarse_read < 512 * 1024,
        "coarse read {coarse_read} of {total}"
    );
    assert!(accurate_landed.abs_diff(target_ms) < 1000);
    assert!(
        coarse_landed.abs_diff(target_ms) < 5000,
        "landed at {coarse_landed}"
    );
}

/// A stream that cannot estimate, with no length to go by, still seeks: the way it
/// always has.
#[test]
fn a_coarse_seek_with_nothing_to_estimate_from_falls_back() {
    struct NoLength(std::io::Cursor<Vec<u8>>);
    impl std::io::Read for NoLength {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            std::io::Read::read(&mut self.0, buf)
        }
    }
    impl std::io::Seek for NoLength {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            std::io::Seek::seek(&mut self.0, to)
        }
    }
    impl MediaSource for NoLength {
        fn is_seekable(&self) -> bool {
            true
        }
        fn byte_len(&self) -> Option<u64> {
            None
        }
    }
    let mut stream = ActiveStream::open_from_source(
        Box::new(NoLength(std::io::Cursor::new(silent_mp3(2)))),
        Some("mp3"),
        0,
        0,
        String::new(),
        None,
        TrackGain::default(),
    )
    .unwrap();
    stream.coarse_seek = true;
    assert!(stream.seek_ms(60_000).abs_diff(60_000) < 1000);
}

/// A stream opened from a path keeps it, so the decoder can describe a
/// stream it switched to on its own as a load again (#1103); a stream
/// handed over as bytes has none to keep.
#[test]
fn a_stream_keeps_the_path_it_was_opened_from() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    assert_eq!(
        open_tone(&path).source_path.as_deref(),
        Some(path.as_path())
    );

    let from_bytes = ActiveStream::open_from_source(
        Box::new(File::open(&path).unwrap()),
        Some("wav"),
        0,
        0,
        String::new(),
        None,
        TrackGain::default(),
    )
    .unwrap();
    assert_eq!(from_bytes.source_path, None);
}

/// A file that stops answering for a moment once reading has passed
/// `fail_at`: each read past it fails while `failures` is above zero, which
/// the test sets once the stream is open (the probe reads the head and the
/// tail of the file).
struct Flaky {
    file: File,
    fail_at: u64,
    failures: std::sync::Arc<std::sync::atomic::AtomicU32>,
    kind: std::io::ErrorKind,
    pos: u64,
}

impl std::io::Read for Flaky {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::sync::atomic::Ordering;
        if self.pos >= self.fail_at && self.failures.load(Ordering::SeqCst) > 0 {
            self.failures.fetch_sub(1, Ordering::SeqCst);
            return Err(std::io::Error::new(self.kind, "the disk went away"));
        }
        let n = self.file.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl std::io::Seek for Flaky {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.pos = self.file.seek(to)?;
        Ok(self.pos)
    }
}

impl MediaSource for Flaky {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        self.file.metadata().ok().map(|m| m.len())
    }
}

/// `path` opened through a [`Flaky`] reader that fails `failures` times once
/// past `fail_at`, as a library track of `duration_ms`.
fn open_flaky(
    path: &Path,
    fail_at: u64,
    failures: u32,
    kind: std::io::ErrorKind,
    duration_ms: u64,
) -> ActiveStream {
    use std::sync::atomic::{AtomicU32, Ordering};
    let armed = std::sync::Arc::new(AtomicU32::new(0));
    let ext = path.extension().and_then(|e| e.to_str());
    let mut stream = ActiveStream::open_from_source(
        Box::new(Flaky {
            file: File::open(path).unwrap(),
            fail_at,
            failures: std::sync::Arc::clone(&armed),
            kind,
            pos: 0,
        }),
        ext,
        1,
        duration_ms,
        "local".to_string(),
        None,
        TrackGain::default(),
    )
    .unwrap();
    // What `ActiveStream::open` records: the file to open again.
    stream.source_path = Some(path.to_path_buf());
    armed.store(failures, Ordering::SeqCst);
    stream
}

/// How a [`decode_resuming`] went: how often the file was opened again, and
/// whether a reopened reader landed ahead of the frame decoding had reached.
#[derive(Debug, Default, PartialEq, Eq)]
struct Resumed {
    reopened: u32,
    landed_ahead: bool,
}

/// Decode to the end the way the player does: a read that failed and can
/// be resumed opens the file again, at most three times in a row.
fn decode_resuming(
    stream: &mut ActiveStream,
    rate: u32,
) -> Result<(Vec<f32>, Resumed), DecodeError> {
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    let mut resumed = Resumed::default();
    loop {
        match stream.decode_next(&mut out, &mut scratch, rate, &stereo()) {
            Ok(true) => return Ok((out, resumed)),
            Ok(false) => {}
            Err(err) if stream.can_resume_after(&err) && resumed.reopened < 3 => {
                stream.reopen().map_err(DecodeError::from)?;
                resumed.reopened += 1;
                resumed.landed_ahead |= matches!(
                    stream.backend,
                    StreamBackend::Symphonia {
                        resume_at: Some(_),
                        ..
                    }
                );
            }
            Err(err) => return Err(err),
        }
    }
}

fn decode_plain(path: &Path, rate: u32) -> Vec<f32> {
    let mut stream = ActiveStream::open(
        path,
        1,
        1_000,
        "local".to_string(),
        None,
        TrackGain::default(),
        64,
        false,
    )
    .unwrap();
    let (out, resumed) = decode_resuming(&mut stream, rate).unwrap();
    assert_eq!(resumed, Resumed::default());
    out
}

/// A disk that stops answering mid-track: the file is opened again and the
/// track carries on from the frame it had reached, sample for sample what
/// it would have been. Before, the track failed there ("cannot play this
/// track") with a second and a half of it left.
#[test]
fn a_read_that_fails_mid_track_carries_on_from_the_same_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_sine_wav(&path, 440.0, 3.0);
    let whole = decode_plain(&path, 48_000);

    for kind in [
        std::io::ErrorKind::NotConnected,
        std::io::ErrorKind::TimedOut,
        std::io::ErrorKind::Other,
    ] {
        let mut stream = open_flaky(&path, 300_000, 1, kind, 3_000);
        let (out, resumed) = decode_resuming(&mut stream, 48_000).unwrap();
        assert_eq!(resumed.reopened, 1, "{kind:?}");
        assert_eq!(out.len(), whole.len(), "{kind:?}");
        assert!(out == whole, "{kind:?}: the audio differs after the reopen");
    }
}

/// The same through the other readers a library holds: each lands on the
/// frame when the file is opened again, so the decoder keeps what it holds.
#[test]
fn every_reader_carries_on_from_the_same_frame() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let dir = tempfile::tempdir().unwrap();
    let mp3 = dir.path().join("silence.mp3");
    std::fs::write(&mp3, silent_mp3(1)).unwrap();
    // The tone's last read fails with all its packets decoded: the end of
    // its last one, in its padding, is past where the reopened reader can
    // land, so it lands a few packets back and decodes up to there again.
    for (path, landed_ahead) in [
        (fixtures.join("lossless/seek_blocks.wv"), false),
        (fixtures.join("lossless/seek_frames_c1000.ape"), false),
        (fixtures.join("formats/tone.mp3"), true),
        (mp3, false),
    ] {
        let whole = decode_plain(&path, 44_100);
        let len = std::fs::metadata(&path).unwrap().len();
        let mut stream = open_flaky(&path, len * 2 / 3, 1, std::io::ErrorKind::Other, 1_000);
        let (out, resumed) = decode_resuming(&mut stream, 44_100)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let expected = Resumed {
            reopened: 1,
            landed_ahead,
        };
        assert_eq!(resumed, expected, "{}", path.display());
        assert_eq!(out.len(), whole.len(), "{}", path.display());
        assert!(out == whole, "{}: the audio differs", path.display());
    }
}

/// A file that is not there when it is opened again fails the reopen, and
/// the next try finds it back.
#[test]
fn a_file_back_after_a_failed_reopen_carries_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    let away = dir.path().join("elsewhere.wav");
    write_sine_wav(&path, 440.0, 3.0);
    let whole = decode_plain(&path, 44_100);

    let mut stream = open_flaky(&path, 300_000, 1, std::io::ErrorKind::Other, 3_000);
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    let err = loop {
        match stream.decode_next(&mut out, &mut scratch, 44_100, &stereo()) {
            Ok(done) => assert!(!done, "the read fails before the end"),
            Err(err) => break err,
        }
    };
    assert!(stream.can_resume_after(&err));
    std::fs::rename(&path, &away).unwrap();
    assert!(stream.reopen().is_err(), "nothing to open");
    std::fs::rename(&away, &path).unwrap();
    stream.reopen().unwrap();
    while !stream
        .decode_next(&mut out, &mut scratch, 44_100, &stereo())
        .unwrap()
    {}
    assert!(out == whole);
}

/// A file opened again on another thread while the stream moved (a seek
/// asked for meanwhile) is not put in place: it was placed where the stream
/// no longer is. A job made from where it now stands is.
#[test]
fn a_file_opened_again_before_a_seek_is_not_used_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_sine_wav(&path, 440.0, 3.0);

    let mut stream = open_flaky(&path, 300_000, 1, std::io::ErrorKind::Other, 3_000);
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    let err = loop {
        match stream.decode_next(&mut out, &mut scratch, 44_100, &stereo()) {
            Ok(done) => assert!(!done, "the read fails before the end"),
            Err(err) => break err,
        }
    };
    assert!(stream.can_resume_after(&err));
    let stale = stream.reopen_job().unwrap();
    stream.seek_ms(2_000);
    let stale = std::thread::spawn(move || stale.run(None))
        .join()
        .unwrap()
        .unwrap();
    assert!(!stream.apply_reopened(stale), "the stream moved since");

    let fresh = stream.reopen_job().unwrap().run(None).unwrap();
    assert!(stream.apply_reopened(fresh));
    out.clear();
    while !stream
        .decode_next(&mut out, &mut scratch, 44_100, &stereo())
        .unwrap()
    {}
    // About the last second, from the place the seek asked for.
    let frames = out.len() / 2;
    assert!((40_000..=48_000).contains(&frames), "{frames} frames");
}

/// A file opened again for one stream is never put in another, even one
/// standing at the same place: two tracks that failed at the same frame
/// would otherwise swap files, the second decoding the first's under its
/// own id.
#[test]
fn a_file_opened_again_for_another_stream_is_not_used() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.wav"), dir.path().join("b.wav"));
    write_sine_wav(&a, 440.0, 3.0);
    write_sine_wav(&b, 440.0, 3.0);

    let fail = |path: &std::path::Path| {
        let mut stream = open_flaky(path, 300_000, 1, std::io::ErrorKind::Other, 3_000);
        let (mut out, mut scratch) = (Vec::new(), Vec::new());
        let err = loop {
            match stream.decode_next(&mut out, &mut scratch, 44_100, &stereo()) {
                Ok(done) => assert!(!done, "the read fails before the end"),
                Err(err) => break err,
            }
        };
        assert!(stream.can_resume_after(&err));
        stream
    };
    let mut first = fail(&a);
    let second = fail(&b);
    assert_eq!(first.read_mark(), second.read_mark(), "the same place");

    let for_second = second.reopen_job().unwrap().run(None).unwrap();
    assert!(!first.apply_reopened(for_second), "another stream's file");
    let for_first = first.reopen_job().unwrap().run(None).unwrap();
    assert!(first.apply_reopened(for_first));
}

/// A seek past the end asked for while the file is away lands on the end,
/// not past it: a reopen there still opens, and the track ends.
#[test]
fn a_seek_past_the_end_while_the_file_is_away_lands_on_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_sine_wav(&path, 440.0, 3.0);

    let mut stream = open_flaky(&path, 300_000, 1, std::io::ErrorKind::Other, 3_000);
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    let err = loop {
        match stream.decode_next(&mut out, &mut scratch, 44_100, &stereo()) {
            Ok(done) => assert!(!done, "the read fails before the end"),
            Err(err) => break err,
        }
    };
    assert!(stream.can_resume_after(&err));
    let landed = stream.seek_when_reopened_ms(60_000);
    assert!((2_900..=3_000).contains(&landed), "landed at {landed} ms");
    stream.reopen().unwrap();
    out.clear();
    while !stream
        .decode_next(&mut out, &mut scratch, 44_100, &stereo())
        .unwrap()
    {}
    assert!(
        out.len() / 2 < 4_410,
        "{} frames past the end",
        out.len() / 2
    );
}

/// A seek asked for while the file is away reads nothing: the place is
/// where the reopened file carries on from, to the frame.
#[test]
fn a_seek_while_the_file_is_away_lands_once_it_is_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_sine_wav(&path, 440.0, 3.0);
    let whole = decode_plain(&path, 44_100);

    let mut stream = open_flaky(&path, 300_000, 1, std::io::ErrorKind::Other, 3_000);
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    let err = loop {
        match stream.decode_next(&mut out, &mut scratch, 44_100, &stereo()) {
            Ok(done) => assert!(!done, "the read fails before the end"),
            Err(err) => break err,
        }
    };
    assert!(stream.can_resume_after(&err));
    assert_eq!(stream.seek_when_reopened_ms(2_000), 2_000);
    stream.reset_decoder();
    stream.reopen().unwrap();
    out.clear();
    while !stream
        .decode_next(&mut out, &mut scratch, 44_100, &stereo())
        .unwrap()
    {}
    let from = 2 * 44_100 * 2;
    assert_eq!(out.len(), whole.len() - from);
    assert!(out == whole[from..], "the audio differs");
}

/// A seek asked while the disk was away goes where it was asked once the
/// file is back, not back to where the stream stood. An MP3 has no index, so
/// its accurate seek reads its way there, and that read is what fails. The
/// reopened reader cannot land on the place asked for: it lands a few packets
/// before, the decoder starts over there and what comes before the place is
/// decoded and dropped, so the audio from the place on is the audio a clean
/// read gives there, sample for sample, on a tone rather than silence.
#[test]
fn a_seek_that_failed_with_the_read_lands_once_the_file_is_back() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/formats/tone.mp3");
    let whole = decode_plain(&path, 44_100);

    // The first read after the open fails, the seek's, and the next one too.
    let mut stream = open_flaky(&path, 0, 2, std::io::ErrorKind::Other, 3_000);
    stream.seek_ms(1_500);
    stream.reset_decoder();
    let (out, resumed) = decode_resuming(&mut stream, 44_100).unwrap();
    let expected = Resumed {
        reopened: 1,
        landed_ahead: true,
    };
    assert_eq!(resumed, expected);
    // From 1.500 s on, to the frame, and the same audio as a clean read
    // there: the decoder started over a few packets before and dropped
    // what it decoded up to the place.
    let from = 1_500 * 44_100 / 1_000 * 2;
    assert_eq!(out.len(), whole.len() - from);
    let worst = out
        .iter()
        .zip(&whole[from..])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(out == whole[from..], "the audio differs, by up to {worst}");
}

/// What is not worth a reopen: data that is wrong rather than late, a read
/// let go for a command, a station, bytes with no file behind them, a share
/// whose reader retries on its own.
#[test]
fn what_a_reopen_cannot_mend_is_not_retried() {
    use std::io::{Error, ErrorKind};
    for kind in [
        ErrorKind::InvalidData,
        ErrorKind::InvalidInput,
        ErrorKind::UnexpectedEof,
        ErrorKind::Unsupported,
        ErrorKind::OutOfMemory,
    ] {
        let err = DecodeError::read("next_packet", &Error::new(kind, "no"));
        assert!(!err.is_transient(), "{kind:?}");
    }
    let released = DecodeError::read(
        "next_packet",
        &Error::new(
            ErrorKind::ConnectionAborted,
            super::super::read_ahead::READ_RELEASED,
        ),
    );
    assert!(!released.is_transient());
    assert!(!DecodeError::from("decode fatal: bad".to_string()).is_transient());
    let late = DecodeError::read("next_packet", &Error::other("the disk went away"));
    assert!(late.is_transient());
    assert_eq!(late.message(), "next_packet: the disk went away");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    write_wav(&path);
    let track = open_flaky(&path, 0, 0, ErrorKind::Other, 1_000);
    assert!(track.can_resume_after(&late));
    // A station: nowhere to go back to.
    let station = open_flaky(&path, 0, 0, ErrorKind::Other, 0);
    assert!(!station.can_resume_after(&late));
    // Bytes handed over: no file to open again.
    let mut bytes = open_flaky(&path, 0, 0, ErrorKind::Other, 1_000);
    bytes.source_path = None;
    assert!(!bytes.can_resume_after(&late));
    assert!(bytes.reopen().is_err());
    // A share read directly: its reader waits and retries on its own.
    let mut share = open_flaky(&path, 0, 0, ErrorKind::Other, 1_000);
    share.source_path = Some(std::path::PathBuf::from("wfnet://nas/Music/a.wav"));
    assert!(!share.can_resume_after(&late));
    assert!(share.reopen().is_err());
}

#[test]
fn ticks_and_frames_convert_both_ways() {
    // FLAC and WAV: one tick per frame.
    assert_eq!(
        resume::ticks_to_frames(1_152, 44_100, 1, 44_100),
        Some(1_152)
    );
    // A millisecond time base (Matroska) at 48 kHz.
    assert_eq!(resume::ticks_to_frames(20, 48_000, 1, 1_000), Some(960));
    assert_eq!(frames_to_ticks(960, 48_000, 1, 1_000), Some(20));
    assert_eq!(resume::ticks_to_frames(1, 48_000, 1, 0), None);
}

/// A DSD stream opened again carries on from the byte it had reached.
#[test]
fn a_dsd_stream_opened_again_carries_on_from_the_same_byte() {
    // Half a second of stereo DSD64, a DSF with a payload that is not
    // constant, so a byte read twice or skipped shows.
    let samples_per_channel: u64 = 2_822_400 / 2;
    let payload = (samples_per_channel / 8) * 2;
    let mut bytes = Vec::new();
    bytes.extend(b"DSD ");
    bytes.extend(28_u64.to_le_bytes());
    bytes.extend(0_u64.to_le_bytes());
    bytes.extend(0_u64.to_le_bytes());
    bytes.extend(b"fmt ");
    bytes.extend(52_u64.to_le_bytes());
    bytes.extend(1_u32.to_le_bytes());
    bytes.extend(0_u32.to_le_bytes());
    bytes.extend(2_u32.to_le_bytes());
    bytes.extend(2_u32.to_le_bytes());
    bytes.extend(2_822_400_u32.to_le_bytes());
    bytes.extend(1_u32.to_le_bytes());
    bytes.extend(samples_per_channel.to_le_bytes());
    bytes.extend(4096_u32.to_le_bytes());
    bytes.extend(0_u32.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend((payload + 12).to_le_bytes());
    bytes.extend((0..payload).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("noise.dsf");
    std::fs::write(&path, bytes).unwrap();

    let open = || {
        ActiveStream::open(
            &path,
            1,
            500,
            "local".to_string(),
            None,
            TrackGain::default(),
            64,
            false,
        )
        .unwrap()
    };
    let decode_rest = |stream: &mut ActiveStream, out: &mut Vec<f32>| {
        let mut scratch = Vec::new();
        while !stream
            .decode_next(out, &mut scratch, 44_100, &stereo())
            .unwrap()
        {}
    };
    let mut whole = Vec::new();
    decode_rest(&mut open(), &mut whole);

    let mut stream = open();
    let (mut out, mut scratch) = (Vec::new(), Vec::new());
    for _ in 0..4 {
        assert!(!stream
            .decode_next(&mut out, &mut scratch, 44_100, &stereo())
            .unwrap());
    }
    stream.reopen().unwrap();
    decode_rest(&mut stream, &mut out);
    assert_eq!(out.len(), whole.len());
    assert!(out == whole);
}

/// Waking a file reads its head, at most [`WAKE_BYTES`], and keeps nothing.
#[test]
fn waking_a_file_reads_its_head() {
    let dir = tempfile::tempdir().unwrap();
    let small = dir.path().join("small.wav");
    write_wav(&small);
    assert_eq!(
        wake(&small).unwrap(),
        std::fs::metadata(&small).unwrap().len()
    );
    let large = dir.path().join("large.bin");
    std::fs::write(&large, vec![0_u8; (WAKE_BYTES + 1000) as usize]).unwrap();
    assert_eq!(wake(&large).unwrap(), WAKE_BYTES);
    assert!(wake(&dir.path().join("gone.flac")).is_err());
}
