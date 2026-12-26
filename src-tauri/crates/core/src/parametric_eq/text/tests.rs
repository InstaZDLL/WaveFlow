use super::*;

fn filter(kind: FilterKind, freq_hz: f64, gain_db: f64, q: f64) -> EqFilter {
    EqFilter {
        enabled: true,
        kind,
        freq_hz,
        gain_db,
        q,
    }
}

/// The one filter of a file made of `line`.
fn only(line: &str) -> EqFilter {
    let file = parse(line);
    assert_eq!(file.skipped, vec![], "{line}");
    assert_eq!(file.setting.filters.len(), 1, "{line}");
    file.setting.filters[0]
}

/// Why the one line `line` was left out.
fn refused(line: &str) -> SkipReason {
    let file = parse(line);
    assert_eq!(file.setting.filters, vec![], "{line}");
    assert_eq!(file.skipped_count, 1, "{line}");
    file.skipped[0].reason
}

#[test]
fn a_published_headphone_preset_is_read_whole() {
    let file = parse(
        "Preamp: -6.1 dB\n\
         Filter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70\n\
         Filter 2: ON PK Fc 8800 Hz Gain 5.1 dB Q 1.42\n\
         Filter 3: ON HSC Fc 10000 Hz Gain -2.1 dB Q 0.70\n",
    );
    assert_eq!(file.skipped_count, 0);
    assert_eq!(
        file.setting,
        ParametricEq {
            preamp: Preamp {
                auto: false,
                db: -6.1
            },
            filters: vec![
                filter(FilterKind::LowShelf, 105.0, 6.4, 0.7),
                filter(FilterKind::Peaking, 8800.0, 5.1, 1.42),
                filter(FilterKind::HighShelf, 10_000.0, -2.1, 0.7),
            ],
        }
    );
}

#[test]
fn a_file_with_no_preamp_gets_the_automatic_one() {
    let file = parse("Filter: ON PK Fc 100 Hz Gain 6 dB Q 1");
    assert!(file.setting.preamp.auto);
}

#[test]
fn several_preamps_add_up() {
    let file = parse("Preamp: -6 dB\nPreamp: -1,5 dB");
    assert_eq!(
        file.setting.preamp,
        Preamp {
            auto: false,
            db: -7.5
        }
    );
}

/// Half of the preamp a file asks for could let it clip.
#[test]
fn a_preamp_that_cannot_be_used_whole_leaves_the_automatic_one() {
    for text in [
        "Preamp: -6 dB\nPreamp: lots",
        "Preamp: 90 dB",
        "Preamp: 8 dB\nPreamp: 8 dB",
        "Preamp: -6 dB\nChannel: L\nPreamp: -3 dB",
    ] {
        let file = parse(text);
        assert!(file.setting.preamp.auto, "{text}");
        assert!(file.skipped_count > 0, "{text}");
    }
}

/// The part that could have been used is said to be left out too, in its
/// place among the lines.
#[test]
fn the_rest_of_a_preamp_that_cannot_be_used_is_not_dropped_in_silence() {
    use SkipReason::*;
    let file = parse("Preamp: -6 dB\nPreamp: lots\nCopy: L=R\nPreamp: -1 dB");
    let left: Vec<_> = file.skipped.iter().map(|s| (s.number, s.reason)).collect();
    assert_eq!(
        left,
        [
            (1, PartialPreamp),
            (2, Unreadable),
            (3, Unsupported),
            (4, PartialPreamp)
        ]
    );
    assert_eq!(file.skipped[0].text, "Preamp: -6 dB");
    assert_eq!(file.skipped_count, 4);

    // All of them counted, the first ones quoted.
    let usable = "Preamp: -1 dB\n".repeat(MAX_QUOTED + 5);
    let file = parse(&format!("Copy: L=R\n{usable}Preamp: lots"));
    assert_eq!(file.skipped_count, MAX_QUOTED + 7);
    let quoted: Vec<_> = file.skipped.iter().map(|s| s.number).collect();
    assert_eq!(quoted, (1..=MAX_QUOTED).collect::<Vec<_>>());
}

#[test]
fn numbers_are_read_as_exporters_write_them() {
    let at = |hz: f64| filter(FilterKind::Peaking, hz, -3.5, 0.7);
    for (line, hz) in [
        ("Filter 1: ON PK Fc 63,00 Hz Gain -3,5 dB Q 0,70", 63.0),
        (
            "Filter  1: ON  PK   Fc   63.0 Hz  Gain -3.5 dB  Q 0.70",
            63.0,
        ),
        ("filter:on pk fc 63hz gain -3.5db q .7", 63.0),
        // Thousands, whichever way they are grouped.
        ("Filter 1: ON PK Fc 1,000 Hz Gain -3.5 dB Q 0.70", 1000.0),
        ("Filter 1: ON PK Fc 1.000 Hz Gain -3,5 dB Q 0,70", 1000.0),
        (
            "Filter 1: ON PK Fc 1\u{a0}000 Hz Gain -3.5 dB Q 0.70",
            1000.0,
        ),
        ("Filter 1: ON PK Fc 1 kHz Gain -3.5 dB Q 0.70", 1000.0),
        ("Filter 1: ON PK Fc 1.5kHz Gain -3.5 dB Q 0.70", 1500.0),
    ] {
        assert_eq!(only(line), at(hz), "{line}");
    }
}

#[test]
fn a_filter_switched_off_stays_off_and_an_empty_slot_is_nothing() {
    assert!(!only("Filter 1: OFF PK Fc 100 Hz Gain 3 dB Q 1").enabled);
    for empty in ["Filter 4: OFF None", "Filter 4: ON None", "Filter 4: OFF"] {
        assert_eq!(parse(empty), EqFile::default(), "{empty}");
    }
}

#[test]
fn a_width_in_octaves_becomes_a_q() {
    // One octave is a Q of 1.414.
    let read = only("Filter: ON PK Fc 1000 Hz Gain 3 dB BW Oct 1");
    assert!(
        (read.q - std::f64::consts::SQRT_2).abs() < 1e-3,
        "{}",
        read.q
    );
}

#[test]
fn shelves_are_brought_to_their_middle_and_a_q() {
    // The steepest slope with no overshoot is a Q of 0.707 whatever the gain.
    let read = only("Filter: ON LSC 12 dB Fc 100 Hz Gain 8 dB");
    assert!((read.q - 0.5_f64.sqrt()).abs() < 1e-9);
    assert_eq!(read.freq_hz, 100.0);
    // The same shelf given by its corner: 8 dB at 12 dB per octave has its
    // middle 10^(8/80) higher, and lower for a high shelf.
    let low = only("Filter: ON LS 12dB Fc 100 Hz Gain -8 dB");
    assert!((low.freq_hz - 125.89).abs() < 0.01, "{}", low.freq_hz);
    let high = only("Filter: ON HS 12dB Fc 1000 Hz Gain 8 dB");
    assert!((high.freq_hz - 794.33).abs() < 0.01, "{}", high.freq_hz);
    // Given by its Q, the slope is worked out from it.
    let by_q = only("Filter: ON LS Fc 100 Hz Gain 8 dB Q 0.7071067811865476");
    assert!((by_q.freq_hz - 125.89).abs() < 0.01, "{}", by_q.freq_hz);
    // With neither, the frequency is the middle and the slope the default.
    let bare = only("Filter: ON LS Fc 100 Hz Gain 8 dB");
    assert_eq!(bare.freq_hz, 100.0);
    assert!(bare.q > 0.6 && bare.q < 0.7, "{}", bare.q);
}

#[test]
fn what_is_not_supported_is_said_not_swallowed() {
    use SkipReason::*;
    for (line, reason) in [
        ("Filter: ON LP Fc 100 Hz", Unsupported),
        ("Filter: ON NO Fc 50 Hz Q 30", Unsupported),
        ("GraphicEQ: 20 0; 1000 -3", Unsupported),
        ("Include: other.txt", Unsupported),
        ("Channel: L", Scoped),
        ("Filter: ON PK Fc 100 Hz Q 1", Unreadable),
        ("Filter: ON PK Fc 100 Hz Gain 3 dB", Unreadable),
        ("Filter: ON PK Fc `x` Hz Gain 3 dB Q 1", Unreadable),
        ("Filter: PK Fc 100 Hz Gain 3 dB Q 1", Unreadable),
        ("Filters: ON PK Fc 100 Hz Gain 3 dB Q 1", Unreadable),
        ("not a line of the format", Unreadable),
    ] {
        assert_eq!(refused(line), reason, "{line}");
    }
    assert_eq!(parse("# a comment\n\n   \n").skipped_count, 0);
}

/// Every value a hostile file can put in a number.
#[test]
fn no_value_gets_past_its_bounds() {
    use SkipReason::*;
    for (value, reason) in [
        ("NaN", Unreadable),
        ("inf", Unreadable),
        ("-infinity", Unreadable),
        ("1e999", Unreadable),
        ("1e3", Unreadable),
        ("0x10", Unreadable),
        ("--3", Unreadable),
        ("1.2.3", Unreadable),
        ("", Unreadable),
        ("99999999999999999999", OutOfRange),
        ("-5", OutOfRange),
        ("0", OutOfRange),
    ] {
        for line in [
            format!("Filter: ON PK Fc {value} Hz Gain 3 dB Q 1"),
            format!("Filter: ON PK Fc 100 Hz Gain 3 dB Q {value}"),
        ] {
            assert_eq!(refused(&line), reason, "{line}");
        }
    }
    // Digits without end make an infinite number, not a panic.
    let huge = "9".repeat(5000);
    assert_eq!(
        refused(&format!("Filter: ON PK Fc {huge} Hz Gain 3 dB Q 1")),
        Unreadable
    );
    assert_eq!(
        refused("Filter: ON LSC 0 dB Fc 100 Hz Gain 3 dB"),
        OutOfRange
    );
    assert_eq!(
        refused("Filter: ON PK Fc 100 Hz Gain 31 dB Q 1"),
        OutOfRange
    );
}

/// A filter for one channel, one device or one condition is not a filter
/// for everything.
#[test]
fn a_filter_for_a_part_of_the_sound_is_left_out() {
    let line = "Filter: ON PK Fc 100 Hz Gain 3 dB Q 1";
    for (before, after) in [
        ("Channel: L", "Channel: all"),
        ("Device: Speakers", "Device: all"),
        ("Stage: capture", "Stage: post-mix"),
        ("Stage: pre-mix post-mix", "Stage: pre-mix capture"),
        ("If: sampleRate == 44100", "EndIf:"),
        // What a condition may have chosen still holds after it.
        ("Channel: L\nIf: a\nChannel: all\nEndIf:", "Channel: all"),
        ("If: a\nStage: capture\nEndIf:", "Stage: post-mix"),
    ] {
        let file = parse(&format!("{before}\n{line}\n{after}\n{line}"));
        assert_eq!(file.setting.filters.len(), 1, "{before}");
        // The filter, and each line that chose the part it is for.
        assert_eq!(file.skipped_count, 1 + before.lines().count(), "{before}");
        assert!(file.skipped.iter().all(|s| s.reason == SkipReason::Scoped));
    }
}

#[test]
fn filters_stop_at_the_limit_and_the_rest_is_counted() {
    let text = "Filter: ON PK Fc 100 Hz Gain 3 dB Q 1\n".repeat(MAX_FILTERS + 40);
    let file = parse(&text);
    assert_eq!(file.setting.filters.len(), MAX_FILTERS);
    assert_eq!(file.skipped_count, 40);
    assert_eq!(file.skipped.len(), MAX_QUOTED);
    assert_eq!(file.skipped[0].reason, SkipReason::TooMany);
    assert_eq!(file.skipped[0].number, MAX_FILTERS + 1);
}

/// Whatever is read, the setting is one the chain takes as it is.
#[test]
fn any_bytes_at_all_are_read_without_harm() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let words = [
        "Filter:",
        "Filter 1:",
        "Preamp:",
        "Channel:",
        "ON",
        "OFF",
        "PK",
        "LS",
        "HSC",
        "Fc",
        "Gain",
        "Q",
        "BW",
        "Oct",
        "Hz",
        "kHz",
        "dB",
        "1",
        "-3.5",
        "1,000",
        "\u{a0}",
        "NaN",
        "é",
        "\u{0}",
        "\n",
        "\n",
        "#",
        "12dB",
        "`",
    ];
    for _ in 0..2000 {
        let mut text = String::new();
        for _ in 0..40 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            text.push_str(words[(seed % words.len() as u64) as usize]);
            if seed & 0x100 != 0 {
                text.push(' ');
            }
        }
        let file = parse(&text);
        assert_eq!(file.setting.clone().sanitized(), file.setting, "{text:?}");
    }
}

#[test]
fn a_quoted_line_is_short_and_printable() {
    let file = parse(&format!("\u{1b}[31m{}", "x".repeat(500)));
    let text = &file.skipped[0].text;
    assert_eq!(text.chars().count(), MAX_QUOTE_CHARS + 1);
    assert!(!text.chars().any(char::is_control));
}

#[test]
fn a_written_setting_reads_back_the_same() {
    let setting = ParametricEq {
        preamp: Preamp {
            auto: false,
            db: -6.25,
        },
        filters: vec![
            filter(FilterKind::LowShelf, 105.0, 6.4, 0.7),
            EqFilter {
                enabled: false,
                ..filter(FilterKind::Peaking, 31.5, -3.25, 1.41)
            },
            filter(FilterKind::HighShelf, 12_345.0, -10.0, 0.123),
        ],
    };
    let text = write(&setting, setting.preamp.db);
    assert_eq!(
        text,
        "Preamp: -6.25 dB\n\
         Filter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70\n\
         Filter 2: OFF PK Fc 31.5 Hz Gain -3.25 dB Q 1.41\n\
         Filter 3: ON HSC Fc 12345 Hz Gain -10.0 dB Q 0.123\n"
    );
    let file = parse(&text);
    assert_eq!(file.setting, setting);
    assert_eq!(file.skipped_count, 0);
}

/// Something stuck to a number that is no unit refuses the line: read as
/// one, it would leave a frequency nobody wrote.
#[test]
fn an_exponent_is_not_a_unit() {
    assert_eq!(
        refused("Filter: ON PK Fc 100e1 Hz Gain 3 dB Q 1"),
        SkipReason::Unreadable
    );
    let read = parse("Filter: ON PK Fc 1.250 kHz Gain 3 dB Q 1");
    assert_eq!(read.setting.filters[0].freq_hz, 1250.0);
}

/// `100 MHz` is not 100 Hz, nor `-6 %` a preamp of -6 dB.
#[test]
fn a_value_in_another_unit_is_refused() {
    let filter = |fc: &str, gain: &str, q: &str| format!("Filter: ON PK Fc {fc} Gain {gain} Q {q}");
    for line in [
        filter("100MHz", "3dB", "1"),
        filter("100 MHz", "3 dB", "1"),
        filter("100k", "3 dB", "1"),
        filter("100 rad/s", "3 dB", "1"),
        filter("100 dB", "3 dB", "1"),
        filter("100 Hz", "3 dBFS", "1"),
        filter("100 Hz", "3 %", "1"),
        filter("100 Hz", "3 Hz", "1"),
        filter("100 Hz", "3 dB", "1oct"),
        "Filter: ON PK Fc 100 Hz Gain 3 dB BW 20 Hz".to_string(),
        "Filter: ON LS 12 dB/oct Fc 100 Hz Gain 3 dB".to_string(),
        "Filter: ON LS 12dB/oct Fc 100 Hz Gain 3 dB".to_string(),
        "Preamp: -6 %".to_string(),
        "Preamp: -6Bel".to_string(),
    ] {
        assert_eq!(refused(&line), SkipReason::UnknownUnit, "{line}");
    }
    // No unit at all is the format's own, and what follows a value is not
    // its unit when it names another.
    let bell = self::filter(FilterKind::Peaking, 100.0, 3.0, 1.0);
    for line in [
        filter("100", "3", "1"),
        filter("100HZ", "3DB", "1"),
        filter("0.1 KHz", "3 db", "1 T60 target 300 ms"),
        "Filter: ON PK Q 1 Gain 3 Fc 100".to_string(),
    ] {
        assert_eq!(only(&line), bell, "{line}");
    }
    assert_eq!(parse("Preamp: -6").setting.preamp.db, -6.0);
}

/// The automatic preamp has no bound: two bells at +30 dB ask for 61 dB.
#[test]
fn a_file_written_here_is_read_back_without_a_warning() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let bell = filter(FilterKind::Peaking, 1000.0, 30.0, 1.0);
    let mut settings = vec![
        ParametricEq {
            filters: vec![bell; 2],
            ..Default::default()
        },
        ParametricEq {
            filters: vec![bell; MAX_FILTERS],
            ..Default::default()
        },
    ];
    for _ in 0..300 {
        let mut setting = ParametricEq::default();
        setting.preamp.auto = random() < 0.5;
        setting.preamp.db = PREAMP_DB.0 + (PREAMP_DB.1 - PREAMP_DB.0) * random();
        for _ in 0..1 + (random() * 6.0) as usize {
            let kind = [
                FilterKind::Peaking,
                FilterKind::LowShelf,
                FilterKind::HighShelf,
            ][(random() * 3.0) as usize];
            // Past the bounds as often as not, to be brought to them.
            setting.filters.push(filter(
                kind,
                10f64.powf(0.8 + 3.8 * random()),
                100.0 * random() - 50.0,
                10f64.powf(-1.5 + 3.5 * random()),
            ));
        }
        settings.push(setting.sanitized());
    }
    for setting in settings {
        let preamp_db = super::super::chain::response(&setting, 44_100.0).preamp_db;
        let text = write(&setting, preamp_db);
        let file = parse(&text);
        assert_eq!(file.skipped, vec![], "{text}");
        assert_eq!(file.setting.filters.len(), setting.filters.len(), "{text}");
        assert_eq!(file.setting.preamp.auto, setting.preamp.auto, "{text}");
        if !setting.preamp.auto {
            assert!((file.setting.preamp.db - setting.preamp.db).abs() < 0.006);
        }
    }
}

/// What the file says of its preamp holds for the preamp it was written
/// with, and for no other.
#[test]
fn a_preamp_changed_by_hand_is_no_longer_the_automatic_one() {
    let setting = ParametricEq {
        filters: vec![filter(FilterKind::Peaking, 1000.0, 30.0, 1.0); 2],
        ..Default::default()
    };
    let text = write(&setting, -61.0);
    assert!(text.starts_with("Preamp: -61.0 dB\nFilter 1: "), "{text}");
    let changed = parse(&text.replace("Preamp: -61.0", "Preamp: -20.0"));
    assert_eq!(
        changed.setting.preamp,
        Preamp {
            auto: false,
            db: -20.0
        }
    );
    // Out of bounds, and written by nobody here.
    let foreign = parse(&text.replace("Preamp: -61.0", "Preamp: -62.0"));
    assert_eq!(foreign.skipped[0].reason, SkipReason::OutOfRange);
    let more = parse(&format!("{text}Preamp: -3 dB\n"));
    assert!(more.setting.preamp.auto);
    assert_eq!(more.skipped_count, 2);
}
