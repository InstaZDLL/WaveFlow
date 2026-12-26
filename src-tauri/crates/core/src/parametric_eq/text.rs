//! Reading and writing a [`ParametricEq`] in the text format of Equalizer
//! APO, which AutoEQ and most headphone databases publish theirs in:
//!
//! ```text
//! Preamp: -6.1 dB
//! Filter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70
//! Filter 2: ON PK Fc 8800 Hz Gain 5.1 dB Q 1.42
//! ```
//!
//! The file is whatever the user picked, so nothing in it is trusted: the
//! caller bounds what is read by [`MAX_BYTES`], a number that is not one,
//! or that is out of [bounds](super), refuses its line, and the filters
//! stop at [`MAX_FILTERS`]. And nothing is dropped in silence: every line
//! that says something this equalizer does not do is in
//! [`EqFile::skipped`], with the reason.

use serde::Serialize;

use super::{
    within, EqFilter, FilterKind, ParametricEq, Preamp, FREQ_HZ, GAIN_DB, MAX_FILTERS, PREAMP_DB, Q,
};

/// The most of a file that is read. A preset is under a kilobyte, a whole
/// Equalizer APO configuration a few dozen.
pub const MAX_BYTES: usize = 256 * 1024;

/// How many of the skipped lines are quoted; all of them are counted.
const MAX_QUOTED: usize = 20;

/// How much of a skipped line is quoted, in characters.
const MAX_QUOTE_CHARS: usize = 80;

/// The comment [`write`] ends a file on whose preamp was the automatic one,
/// before the value it had. The format has no way to say it, and the value
/// can be under any this equalizer takes by hand.
const AUTOMATIC: &str = "# WaveFlow: automatic preamp";

/// Why a line of the file was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// A command or a type of filter this equalizer does not have.
    Unsupported,
    /// A filter for some of the channels or devices only, or under a
    /// condition: applied everywhere it would be another setting.
    Scoped,
    /// A value outside of what this equalizer takes.
    OutOfRange,
    /// A filter over the most one setting holds.
    TooMany,
    /// Not a line of this format, or one with a value missing.
    Unreadable,
    /// A value in a unit this format does not give it in: read without it,
    /// it would be another value.
    UnknownUnit,
    /// A usable part of a preamp whose other part is not: alone it would be
    /// another preamp.
    PartialPreamp,
}

/// A line left out, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedLine {
    /// From 1.
    pub number: usize,
    pub text: String,
    pub reason: SkipReason,
}

/// What a file held.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct EqFile {
    pub setting: ParametricEq,
    /// Every line left out.
    pub skipped_count: usize,
    /// The first of them.
    pub skipped: Vec<SkippedLine>,
}

/// Read the text of a file.
///
/// A file with a `Preamp` gets a preamp set by hand to its value (the sum,
/// when there are several, as Equalizer APO has it). Without a usable one
/// the preamp is automatic: the format's own answer, none at all, would
/// let the filters clip. It is automatic too for a file [written](write)
/// here from an automatic one, as long as the value is still the one
/// written.
pub fn parse(text: &str) -> EqFile {
    let mut file = EqFile::default();
    let mut preamp: Option<f64> = None;
    let mut preamp_refused = false;
    // The lines the preamp was read from: all of them counted, the first
    // ones quoted.
    let mut preamp_count = 0;
    let mut preamp_lines = Vec::new();
    let automatic = text.lines().find_map(read_automatic);
    let mut scope = Scope::default();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let outcome = match line.split_once(':') {
            None => Err(SkipReason::Unreadable),
            Some((command, value)) => {
                let command = command.trim().to_ascii_lowercase();
                let value = value.trim();
                if scope.enters(&command, value) {
                    // A line that selects everything restricts nothing, and
                    // the end of a condition is nothing to report.
                    if scope.everywhere() {
                        Ok(())
                    } else {
                        Err(SkipReason::Scoped)
                    }
                } else if command == "preamp" {
                    scope
                        .check()
                        .and_then(|()| read_preamp(value, preamp.unwrap_or(0.0), automatic))
                        .map(|db| {
                            preamp = Some(db);
                            preamp_count += 1;
                            if preamp_lines.len() < MAX_QUOTED {
                                preamp_lines.push(SkippedLine {
                                    number: index + 1,
                                    text: quote(line),
                                    reason: SkipReason::PartialPreamp,
                                });
                            }
                        })
                        .inspect_err(|_| preamp_refused = true)
                } else if is_filter(&command) {
                    match scope.check().and_then(|()| read_filter(value)) {
                        // An empty slot, which exporters write out.
                        Ok(None) => Ok(()),
                        Ok(Some(_)) if file.setting.filters.len() == MAX_FILTERS => {
                            Err(SkipReason::TooMany)
                        }
                        Ok(Some(filter)) => {
                            file.setting.filters.push(filter);
                            Ok(())
                        }
                        Err(reason) => Err(reason),
                    }
                } else if KNOWN_COMMANDS.contains(&command.as_str()) {
                    Err(SkipReason::Unsupported)
                } else {
                    Err(SkipReason::Unreadable)
                }
            }
        };
        if let Err(reason) = outcome {
            file.skipped_count += 1;
            if file.skipped.len() < MAX_QUOTED {
                file.skipped.push(SkippedLine {
                    number: index + 1,
                    text: quote(line),
                    reason,
                });
            }
        }
    }
    if preamp_refused {
        // Part of a preamp would be another preamp: what could be read of
        // it is left out with the rest, and said to be.
        file.skipped_count += preamp_count;
        file.skipped.append(&mut preamp_lines);
        file.skipped.sort_by_key(|line| line.number);
        file.skipped.truncate(MAX_QUOTED);
    } else if let Some(db) = preamp.filter(|_| preamp != automatic) {
        file.setting.preamp = Preamp { auto: false, db };
    }
    file
}

/// The value of the automatic preamp a file was written with.
fn read_automatic(line: &str) -> Option<f64> {
    let value = line.trim().strip_prefix(AUTOMATIC)?;
    next_value(&mut value.split_whitespace().peekable(), &["db"]).ok()
}

/// `setting` as a file of this format, for a preamp of `preamp_db`: the one
/// in force, since the format has no automatic one. That it was automatic
/// is a comment, which only [`parse`] reads.
pub fn write(setting: &ParametricEq, preamp_db: f64) -> String {
    let mut out = format!("Preamp: {} dB\n", written_db(preamp_db));
    for (index, filter) in setting.filters.iter().enumerate() {
        let state = if filter.enabled { "ON" } else { "OFF" };
        let kind = match filter.kind {
            FilterKind::Peaking => "PK",
            FilterKind::LowShelf => "LSC",
            FilterKind::HighShelf => "HSC",
        };
        out.push_str(&format!(
            "Filter {}: {state} {kind} Fc {} Hz Gain {} dB Q {}\n",
            index + 1,
            written_freq(filter.freq_hz),
            written_db(filter.gain_db),
            written_q(filter.q),
        ));
    }
    if setting.preamp.auto {
        out.push_str(&format!("{AUTOMATIC} {} dB\n", written_db(preamp_db)));
    }
    out
}

/// A gain to a hundredth of a dB, with one decimal when that says it all.
fn written_db(db: f64) -> String {
    let written = format!("{db:.2}");
    written
        .strip_suffix('0')
        .map_or(written.clone(), str::to_string)
}

/// A Q to a thousandth, with two decimals when they say it all.
fn written_q(q: f64) -> String {
    let written = format!("{q:.3}");
    written
        .strip_suffix('0')
        .map_or(written.clone(), str::to_string)
}

/// A frequency to a tenth of a hertz. Never three decimals, which the
/// format reads as thousands.
fn written_freq(hz: f64) -> String {
    if (hz - hz.round()).abs() < 0.05 {
        format!("{hz:.0}")
    } else {
        format!("{hz:.1}")
    }
}

/// The commands of the format this equalizer has no counterpart for. Told
/// apart from a line that is no command only for the reason given.
const KNOWN_COMMANDS: &[&str] = &[
    "graphiceq",
    "convolution",
    "copy",
    "delay",
    "include",
    "eval",
    "loudnesscorrection",
    "vstplugin",
];

/// Where the lines that follow apply, as the selecting commands leave it.
#[derive(Debug, Default)]
struct Scope {
    channel: bool,
    device: bool,
    stage: bool,
    /// How many conditions are open.
    conditions: usize,
}

impl Scope {
    /// Take in a line that moves the scope; false for any other.
    ///
    /// A choice made under a condition outlives it, and nothing here says
    /// whether it was made: it counts as a part until the next one made
    /// outside of any.
    fn enters(&mut self, command: &str, value: &str) -> bool {
        let unsure = self.conditions > 0;
        let part = unsure || !value.eq_ignore_ascii_case("all");
        match command {
            "channel" => self.channel = part,
            "device" => self.device = part,
            // Filters of either output stage are applied to everything
            // played, and those of both twice, which one filter here
            // cannot say. What is recorded is somewhere else.
            "stage" => {
                let outputs = value
                    .split_ascii_whitespace()
                    .filter(|s| !s.eq_ignore_ascii_case("capture"))
                    .count();
                self.stage = unsure || outputs != 1;
            }
            "if" => self.conditions += 1,
            "elseif" | "else" => {}
            "endif" => self.conditions = self.conditions.saturating_sub(1),
            _ => return false,
        }
        true
    }

    fn everywhere(&self) -> bool {
        !self.channel && !self.device && !self.stage && self.conditions == 0
    }

    fn check(&self) -> Result<(), SkipReason> {
        if self.everywhere() {
            Ok(())
        } else {
            Err(SkipReason::Scoped)
        }
    }
}

/// `filter`, `filter 1`, `filter  12`: the number is only for the reader.
fn is_filter(command: &str) -> bool {
    command
        .strip_prefix("filter")
        .is_some_and(|rest| rest.trim().chars().all(|c| c.is_ascii_digit()))
}

/// The preamp once this line's is added to the one `so_far`. In the bounds
/// of one set by hand, unless it is the `automatic` one.
fn read_preamp(value: &str, so_far: f64, automatic: Option<f64>) -> Result<f64, SkipReason> {
    let db = so_far + next_value(&mut value.split_whitespace().peekable(), &["db"])?;
    if within(db, PREAMP_DB) || automatic == Some(db) {
        Ok(db)
    } else {
        Err(SkipReason::OutOfRange)
    }
}

/// How a filter's width is given.
enum Width {
    Q(f64),
    /// The bandwidth, in octaves.
    Octaves(f64),
    /// The slope of a shelf, in dB per octave.
    Slope(f64),
}

/// What follows `Filter:`. `None` for a slot with no filter in it.
fn read_filter(value: &str) -> Result<Option<EqFilter>, SkipReason> {
    let value = join_grouped_digits(value);
    let mut words = value.split_whitespace().peekable();
    let enabled = match words.next().map(str::to_ascii_lowercase).as_deref() {
        Some("on") => true,
        Some("off") => false,
        _ => return Err(SkipReason::Unreadable),
    };
    let Some(kind) = words.next().map(str::to_ascii_lowercase) else {
        return if enabled {
            Err(SkipReason::Unreadable)
        } else {
            Ok(None)
        };
    };
    // `LS` and `HS` give the corner of the shelf, where its slope starts,
    // `LSC` and `HSC` its middle.
    let (kind, corner) = match kind.as_str() {
        "none" => return Ok(None),
        "pk" | "peq" | "modal" => (FilterKind::Peaking, false),
        "ls" => (FilterKind::LowShelf, true),
        "lsc" => (FilterKind::LowShelf, false),
        "hs" => (FilterKind::HighShelf, true),
        "hsc" => (FilterKind::HighShelf, false),
        _ => return Err(SkipReason::Unsupported),
    };
    let mut freq = None;
    let mut gain = None;
    let mut width = None;
    // The slope is the one value with no name: it comes right after the
    // type.
    if words
        .peek()
        .is_some_and(|word| !split_number(word).0.is_empty())
    {
        width = Some(Width::Slope(next_value(&mut words, &["db"])?));
    }
    while let Some(word) = words.next() {
        match word.to_ascii_lowercase().as_str() {
            "fc" => freq = Some(next_frequency(&mut words)?),
            "gain" => gain = Some(next_value(&mut words, &["db"])?),
            // A slope wins over a Q, as in Equalizer APO.
            "q" => {
                let q = next_value(&mut words, &[])?;
                if !matches!(width, Some(Width::Slope(_))) {
                    width = Some(Width::Q(q));
                }
            }
            "bw" => {
                words.next_if(|word| word.eq_ignore_ascii_case("oct"));
                width = Some(Width::Octaves(next_value(&mut words, &["oct"])?));
            }
            _ => {}
        }
    }
    let (Some(mut freq_hz), Some(gain_db)) = (freq, gain) else {
        return Err(SkipReason::Unreadable);
    };
    if !within(gain_db, GAIN_DB) {
        return Err(SkipReason::OutOfRange);
    }
    let q = match (kind, &width) {
        (FilterKind::Peaking, Some(Width::Q(q))) => *q,
        (FilterKind::Peaking, Some(Width::Octaves(octaves))) => octaves_to_q(*octaves),
        // A bell has no default width, and no slope.
        (FilterKind::Peaking, _) => return Err(SkipReason::Unreadable),
        (_, Some(Width::Q(q))) => *q,
        (_, Some(Width::Slope(db_per_octave))) => slope_to_q(db_per_octave / 12.0, gain_db),
        (_, _) => slope_to_q(DEFAULT_SHELF_SLOPE, gain_db),
    };
    if !within(q, Q) {
        return Err(SkipReason::OutOfRange);
    }
    // The default slope is given for the middle, whatever the type.
    if corner && matches!(width, Some(Width::Q(_) | Width::Slope(_))) {
        freq_hz = corner_to_middle(kind, freq_hz, gain_db, q);
    }
    if !within(freq_hz, FREQ_HZ) {
        return Err(SkipReason::OutOfRange);
    }
    Ok(Some(EqFilter {
        enabled,
        kind,
        freq_hz,
        gain_db,
        q,
    }))
}

/// The slope of a shelf that gives none: 0.9 of the steepest one that does
/// not overshoot.
const DEFAULT_SHELF_SLOPE: f64 = 0.9;

fn octaves_to_q(octaves: f64) -> f64 {
    1.0 / (2.0 * (std::f64::consts::LN_2 / 2.0 * octaves).sinh())
}

/// The Q of a shelf of `slope` (1 is the steepest with no overshoot) at
/// `gain_db`. Not a number for a slope no shelf has.
fn slope_to_q(slope: f64, gain_db: f64) -> f64 {
    let a = 10f64.powf(gain_db / 40.0);
    1.0 / ((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0).sqrt()
}

/// From the frequency a shelf's slope starts at to the middle of it.
fn corner_to_middle(kind: FilterKind, freq_hz: f64, gain_db: f64, q: f64) -> f64 {
    let a = 10f64.powf(gain_db / 40.0);
    let slope = 1.0 / ((1.0 / (q * q) - 2.0) / (a + 1.0 / a) + 1.0);
    let factor = 10f64.powf(gain_db.abs() / 80.0 / slope);
    if kind == FilterKind::LowShelf {
        freq_hz * factor
    } else {
        freq_hz / factor
    }
}

/// Whether `c` is one of the spaces that group thousands without ending
/// the number.
fn groups_digits(c: char) -> bool {
    matches!(c, '\u{a0}' | '\u{202f}')
}

/// `1 000 Hz`, written with a space that does not break, made one word.
fn join_grouped_digits(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let digit = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(char::is_ascii_digit)
    };
    chars
        .iter()
        .enumerate()
        .filter(|&(i, &c)| !(groups_digits(c) && digit(i.checked_sub(1)) && digit(Some(i + 1))))
        .map(|(_, &c)| c)
        .collect()
}

/// The words of a line, one ahead.
type Words<'a> = std::iter::Peekable<std::str::SplitWhitespace<'a>>;

/// What names a value in the line of a filter: after a number, the next
/// value and not a unit.
const NAMES: &[&str] = &["fc", "gain", "q", "bw"];

/// The number `word` starts with, and what is stuck to it.
fn split_number(word: &str) -> (&str, &str) {
    let end = word
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | ',')))
        .unwrap_or(word.len());
    word.split_at(end)
}

/// The next number as it is written, and its unit in lower case: stuck to
/// it, or the word after it. Empty for a number with none.
///
/// A unit has no digit in it: what is stuck to a number and has one, like
/// the `e3` of `1e3`, makes it no number.
fn next_with_unit<'a>(words: &mut Words<'a>) -> Result<(&'a str, String), SkipReason> {
    let has_digit = |word: &str| word.contains(|c: char| c.is_ascii_digit());
    let (digits, stuck) = split_number(words.next().ok_or(SkipReason::Unreadable)?);
    if plain_number(digits).is_none() || has_digit(stuck) {
        return Err(SkipReason::Unreadable);
    }
    if !stuck.is_empty() {
        return Ok((digits, stuck.to_lowercase()));
    }
    let after = words.next_if(|word| {
        !has_digit(word) && !NAMES.iter().any(|name| word.eq_ignore_ascii_case(name))
    });
    Ok((digits, after.unwrap_or_default().to_lowercase()))
}

/// The next number, which can do without a unit but not have one that is
/// not in `units`.
fn next_value(words: &mut Words, units: &[&str]) -> Result<f64, SkipReason> {
    let (digits, unit) = next_with_unit(words)?;
    if !unit.is_empty() && !units.contains(&unit.as_str()) {
        return Err(SkipReason::UnknownUnit);
    }
    plain_number(digits).ok_or(SkipReason::Unreadable)
}

/// A number, with a point or a comma before its decimals. No exponent, no
/// `inf`, no `nan`.
fn plain_number(digits: &str) -> Option<f64> {
    let value: f64 = digits.replace(',', ".").parse().ok()?;
    value.is_finite().then_some(value)
}

/// The next number as a frequency, in Hz.
///
/// Three digits after the only separator are thousands, whichever it is:
/// exporters write `1.000 Hz` or `1,000 Hz` for 1 kHz, and Equalizer APO
/// reads them so. In kHz they are decimals: thousands of them would be past
/// anything heard.
fn next_frequency(words: &mut Words) -> Result<f64, SkipReason> {
    let (digits, unit) = next_with_unit(words)?;
    let value = plain_number(digits).ok_or(SkipReason::Unreadable)?;
    let grouped = digits.len() >= 5
        && digits
            .rfind(['.', ','])
            .is_some_and(|at| at == digits.len() - 4);
    match unit.as_str() {
        "khz" => Ok(value * 1000.0),
        "" | "hz" if grouped => Ok(value * 1000.0),
        "" | "hz" => Ok(value),
        _ => Err(SkipReason::UnknownUnit),
    }
}

/// `line` as it can be shown: no control character, and not too long.
fn quote(line: &str) -> String {
    let mut chars = line.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut quoted: String = chars.by_ref().take(MAX_QUOTE_CHARS).collect();
    if chars.next().is_some() {
        quoted.push('…');
    }
    quoted
}

#[cfg(test)]
mod tests;
