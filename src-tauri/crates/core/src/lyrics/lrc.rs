//! LRC and Enhanced LRC.
//!
//! `[mm:ss.xx]line` stamps a line; Enhanced LRC adds `<mm:ss.xx>` before
//! each word and one after the last, where the line ends. Two conventions
//! the wild uses are honoured both ways:
//!
//! - a timestamped **empty** line marks where the line before it ends,
//!   which is how plain LRC says "silence from here";
//! - a second line with the **same** timestamp is that line's
//!   translation, the way most LRC sites ship bilingual lyrics.
//!
//! Some sources write the word stamps in the line stamps' brackets,
//! `[00:01.00]la[00:01.50]la[00:02.00]`: past the stamps a line opens with,
//! one in brackets is a word stamp ([`angle_word_stamps`]). A line repeated
//! at several times has them all in front. A singer's marker in a line
//! stamped so is one wherever it is, as right before a word stamp.
//!
//! LRC has no standard for singers or backing vocals. Files converted from
//! a music service's TTML carry them in one convention, which is read:
//!
//! - `v1:`, `v2:`, `v1000:` opening a line's text, after its stamps and
//!   before its first word stamp (`[00:12.34]v2:<00:12.34>la <00:12.80>la`),
//!   is the TTML `ttm:agent` singing it: the line's [`Line::agent`], with
//!   the [`Agent`] declared in order of appearance;
//! - `[bg: … ]` holds the backing vocals sung over a line, word-stamped
//!   like the line (`[bg:<00:13.10>ooh <00:13.90>]`): on a line of its own
//!   without a stamp, after the line it accompanies, or inside the line
//!   itself. Either way it becomes that line's [`Line::background`].
//!
//! Neither is written back on export.

use std::borrow::Cow;

use crate::lyrics::cue::MAX_SPEAKERS;
use crate::lyrics::model::{Agent, AgentKind, Document, Line, Translation, Word};
use crate::lyrics::resolve::{resolve, Units};
use crate::lyrics::time::{format_lrc_time, parse_lrc_time};
use crate::lyrics::ExportError;

/// A line of the file as first read, before the singers are decided on.
enum Raw<'a> {
    /// Stamped at `times`: its text, and the `[bg: … ]` parts taken out of
    /// it.
    Stamped {
        times: Vec<u64>,
        text: Cow<'a, str>,
        background: Vec<&'a str>,
    },
    /// `[bg: … ]` on a line of its own: sung over the line before.
    Background(Vec<&'a str>),
}

/// Read LRC or Enhanced LRC. Lines without a timestamp are ignored, as
/// every player does, but for backing vocals on a line of their own;
/// `[offset:]` is applied to every time and dropped.
pub fn parse(content: &str) -> Document {
    let content = angle_word_stamps(content.trim_start_matches('\u{feff}'));
    let mut doc = Document::default();
    let mut offset: i64 = 0;
    let mut raws: Vec<Raw> = Vec::new();

    for raw in content.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        // `[bg: … ]` among the stamps, or as the whole line.
        let mut lead = Vec::new();
        while let Some(after) = rest.trim_start().strip_prefix('[') {
            let Some((tag, tail)) = after.split_once(']') else {
                break;
            };
            if let Some(t) = parse_lrc_time(tag) {
                times.push(t);
                rest = tail;
                continue;
            }
            if let Some(inner) = tag.strip_prefix(BACKGROUND_TAG) {
                lead.push(inner.trim());
                rest = tail.trim_start();
                continue;
            }
            if times.is_empty() {
                if let Some((key, value)) = tag.split_once(':') {
                    read_tag(&mut doc, &mut offset, key.trim(), value.trim());
                    rest = tail;
                    continue;
                }
            }
            break;
        }
        if times.is_empty() {
            if !lead.is_empty() && rest.trim().is_empty() {
                raws.push(Raw::Background(lead));
            }
            continue;
        }
        let (text, mut background) = take_background(rest);
        background.splice(0..0, lead);
        raws.push(Raw::Stamped {
            times,
            text,
            background,
        });
    }

    let voiced = marks_voices(&raws);
    // (time, sequence) keeps lines with equal times in file order.
    let mut entries: Vec<(u64, usize, Line)> = Vec::new();
    let mut ends: Vec<u64> = Vec::new();
    // The copies of the last line read, by index in `entries`, with the
    // shift from the times its stamps were written for: backing vocals
    // after it join each copy. A translation on its stamps is not that
    // line, as it is folded into the line it translates.
    let mut last: Vec<(usize, u64, u64)> = Vec::new();
    let mut last_times: Vec<u64> = Vec::new();
    let mut last_agent: Option<String> = None;
    // Backing vocals read before any line: they join the first one.
    let mut pending: Vec<Word> = Vec::new();

    for raw in raws {
        let (times, text, background) = match raw {
            Raw::Background(parts) => {
                let words = background_words(&parts);
                attach_background(&mut entries, &last, &mut pending, words);
                continue;
            }
            Raw::Stamped {
                times,
                text,
                background,
            } => (times, text, background),
        };
        let (agent, text) = match voice_marker(&text) {
            Some((id, tail)) if voiced || starts_with_word_stamp(tail) => {
                (agent_id(&mut doc.agents, id), tail)
            }
            _ => (None, text.trim()),
        };
        let mut background = background_words(&background);
        if text.is_empty() {
            if background.is_empty() {
                ends.extend(times);
            } else {
                // Backing vocals stamped with nothing else are sung over
                // the line before: no format writes a line without words.
                attach_background(&mut entries, &last, &mut pending, background);
            }
            continue;
        }
        background.splice(0..0, std::mem::take(&mut pending));
        let parsed = parse_word_stamps(text);
        // Read as the fold below reads a translation: no other singer, no word
        // stamped anywhere but where the line starts.
        let translation = (agent.is_none() || agent == last_agent)
            && times.iter().all(|t| last_times.contains(t))
            && parsed.as_ref().map_or(true, |(words, _)| {
                words
                    .iter()
                    .all(|w| w.begin_ms.is_none() || w.begin_ms == Some(times[0]))
            });
        let owns = !translation;
        if owns {
            last.clear();
        }
        for &t in &times {
            let mut line = Line {
                begin_ms: Some(t),
                agent: agent.clone(),
                background: shift_words(&background, t, times[0]),
                ..Line::default()
            };
            match &parsed {
                Some((words, end)) => {
                    // A line stamped at several times repeats its word
                    // stamps relative to the first. One that cannot be
                    // held is no time.
                    line.words = shift_words(words, t, times[0]);
                    line.end_ms = end.and_then(|v| shift(v, t, times[0]));
                }
                None => line.words = crate::lyrics::model::split_words(text),
            }
            if owns {
                last.push((entries.len(), t, times[0]));
            }
            entries.push((t, entries.len(), line));
        }
        if owns {
            last_times = times;
            last_agent = agent;
        }
    }

    entries.sort_by_key(|(t, seq, _)| (*t, *seq));
    if is_untimed(&entries) {
        // Text stamped all on one time is read as text, as the renderer
        // shows it: every line kept, in file order, none of it a
        // translation of the first.
        entries.sort_by_key(|(_, seq, _)| *seq);
        doc.lines = entries
            .into_iter()
            .map(|(_, _, line)| Line {
                agent: line.agent.clone(),
                background: line
                    .background
                    .iter()
                    .map(|w| Word {
                        begin_ms: None,
                        end_ms: None,
                        ..w.clone()
                    })
                    .collect(),
                ..Line::from_text(&line.text())
            })
            .collect();
        return doc;
    }
    for (t, _, line) in entries {
        if let Some(prev) = doc.lines.last_mut() {
            // Another singer on the same stamp is a duet, not a
            // translation: those carry no singer of their own.
            if prev.begin_ms == Some(t)
                && (line.agent.is_none() || line.agent == prev.agent)
                && line
                    .words
                    .iter()
                    .all(|w| w.begin_ms.is_none() || w.begin_ms == Some(t))
            {
                prev.translations.push(Translation {
                    lang: None,
                    text: line.text(),
                });
                prev.background.extend(line.background);
                continue;
            }
        }
        doc.lines.push(line);
    }
    for e in ends {
        if let Some(line) = doc
            .lines
            .iter_mut()
            .rev()
            // Strictly before: a line starting at that very stamp is the
            // one after the silence, not the one it ends.
            .find(|l| l.begin_ms.is_some_and(|b| b < e))
        {
            if line.end_ms.is_none() {
                line.end_ms = Some(e);
            }
        }
    }
    if offset != 0 {
        apply_offset(&mut doc, offset);
    }
    doc
}

/// The document with every word stamp written `<mm:ss.xx>`, whichever
/// brackets its source used. Nothing is copied when all of them already are.
pub fn angle_word_stamps(content: &str) -> Cow<'_, str> {
    if !content
        .lines()
        .any(|line| !bracket_word_stamps(line).is_empty())
    {
        return Cow::Borrowed(content);
    }
    let mut out = String::with_capacity(content.len() + content.len() / 8);
    for line in content.lines() {
        angle_line(line, &mut out);
        out.push('\n');
    }
    Cow::Owned(out)
}

/// Whether a word of `line` is stamped in brackets. A stamp with nothing
/// after it, or only backing vocals, says where the line ends.
pub(crate) fn has_bracket_words(line: &str) -> bool {
    times_a_word(line, &bracket_word_stamps(line))
}

fn times_a_word(line: &str, stamps: &[(usize, usize)]) -> bool {
    stamps.iter().enumerate().any(|(i, &(_, end))| {
        let next = stamps.get(i + 1).map_or(line.len(), |&(start, _)| start);
        !without_background(&line[end..next]).trim().is_empty()
    })
}

fn angle_line(line: &str, out: &mut String) {
    let stamps = bracket_word_stamps(line);
    let (body, opening) = opening_stamps(line);
    let (Some(stamp), false) = (opening, stamps.is_empty()) else {
        out.push_str(line);
        return;
    };
    let mut angled = String::with_capacity(line.len() - body);
    let mut from = body;
    for (start, end) in stamps {
        angled.push_str(&line[from..start]);
        angled.push('<');
        angled.push_str(&line[start + 1..end - 1]);
        angled.push('>');
        from = end;
    }
    angled.push_str(&line[from..]);
    out.push_str(&line[..body]);
    // The text before the first word stamp is sung from the line's own
    // stamp: these sources write that one once for both. A singer's marker
    // and backing vocals open the text, and stay in front of it.
    let sung = sung_from(&angled);
    let (text, _) = take_background(&angled[sung..]);
    let untimed_lead = parse_word_stamps(&text).is_some_and(|(words, _)| {
        words.first().is_some_and(|w| w.begin_ms.is_none())
            && words.iter().any(|w| w.begin_ms.is_some())
    });
    out.push_str(&angled[..sung]);
    if untimed_lead {
        out.push('<');
        out.push_str(stamp);
        out.push('>');
    }
    out.push_str(&angled[sung..]);
}

/// Where the words of a line's text start, past the singer's marker and
/// the `[bg: … ]` parts that open it.
fn sung_from(text: &str) -> usize {
    let mut rest = text.trim_start();
    let mut marked = false;
    loop {
        if let Some((_, tail)) = rest
            .strip_prefix(BACKGROUND_OPEN)
            .and_then(|inner| inner.split_once(']'))
        {
            rest = tail.trim_start();
        } else if let Some((id, _)) = voice_marker(rest).filter(|_| !marked) {
            marked = true;
            rest = rest[id.len() + 1..].trim_start();
        } else {
            return text.len() - rest.len();
        }
    }
}

/// The stamps in brackets past the ones `line` opens with, as byte ranges,
/// brackets included. None in a line that opens with no stamp.
fn bracket_word_stamps(line: &str) -> Vec<(usize, usize)> {
    let (body, opening) = opening_stamps(line);
    let mut stamps = Vec::new();
    if opening.is_none() {
        return stamps;
    }
    // From each closing bracket back to the nearest opening one, so a line
    // of unclosed brackets is read once.
    let mut at = body;
    while let Some(close) = line[at..].find(']').map(|i| at + i) {
        if let Some(open) = line[at..close].rfind('[').map(|i| at + i) {
            if parse_lrc_time(&line[open + 1..close]).is_some() {
                stamps.push((open, close + 1));
            }
        }
        at = close + 1;
    }
    stamps
}

/// Where the text of `line` starts, past the stamps it opens with, and the
/// first of them, the one its word stamps are written for. `[bg: … ]` parts
/// between two of those stamps are passed over, as [`parse`] does.
fn opening_stamps(line: &str) -> (usize, Option<&str>) {
    let mut rest = line;
    let mut body = line;
    let mut first = None;
    while let Some((tag, tail)) = rest
        .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .strip_prefix('[')
        .and_then(|after| after.split_once(']'))
    {
        if parse_lrc_time(tag).is_some() {
            first.get_or_insert(tag);
            body = tail;
        } else if !tag
            .strip_prefix(BACKGROUND_TAG)
            .is_some_and(|inner| !inner.contains('['))
        {
            break;
        }
        rest = tail;
    }
    (line.len() - body.len(), first)
}

/// `v` written for a line stamped at `t0`, moved to its copy at `t`. One
/// that cannot be held is no time.
fn shift(v: u64, t: u64, t0: u64) -> Option<u64> {
    v.checked_add(t).map(|s| s.saturating_sub(t0))
}

fn shift_words(words: &[Word], t: u64, t0: u64) -> Vec<Word> {
    words
        .iter()
        .map(|w| Word {
            begin_ms: w.begin_ms.and_then(|v| shift(v, t, t0)),
            end_ms: w.end_ms.and_then(|v| shift(v, t, t0)),
            ..w.clone()
        })
        .collect()
}

/// Backing vocals sung over the line before: every copy of it, at that
/// copy's time. Before any line, they wait for the first.
fn attach_background(
    entries: &mut [(u64, usize, Line)],
    last: &[(usize, u64, u64)],
    pending: &mut Vec<Word>,
    words: Vec<Word>,
) {
    if last.is_empty() {
        pending.extend(words);
        return;
    }
    for &(index, t, t0) in last {
        let shifted = shift_words(&words, t, t0);
        entries[index].2.background.extend(shifted);
    }
}

/// What opens a `[bg: … ]` part, inside its bracket.
const BACKGROUND_TAG: &str = "bg:";
/// The same with its bracket, as a line's text holds it.
const BACKGROUND_OPEN: &str = "[bg:";

/// Take the `[bg: … ]` parts out of a line's text: the text without them,
/// and what each held. One left open is text.
fn take_background(text: &str) -> (Cow<'_, str>, Vec<&str>) {
    if !text.contains(BACKGROUND_OPEN) {
        return (Cow::Borrowed(text), Vec::new());
    }
    let mut kept = String::new();
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find(BACKGROUND_OPEN) {
        let inner = &rest[open + BACKGROUND_OPEN.len()..];
        let Some(close) = inner.find(']') else {
            break;
        };
        kept.push_str(&rest[..open]);
        parts.push(inner[..close].trim());
        rest = &inner[close + 1..];
    }
    kept.push_str(rest);
    (Cow::Owned(kept), parts)
}

/// `text` without its `[bg: … ]` parts.
pub fn without_background(text: &str) -> Cow<'_, str> {
    take_background(text).0
}

/// The words of `[bg: … ]` parts, stamped where they are.
fn background_words(parts: &[&str]) -> Vec<Word> {
    let mut words = Vec::new();
    for part in parts {
        match parse_word_stamps(part) {
            Some((mut stamped, end)) => {
                if let (Some(end), Some(w)) = (end, stamped.last_mut()) {
                    w.end_ms.get_or_insert(end);
                }
                words.append(&mut stamped);
            }
            None => words.extend(crate::lyrics::model::split_words(part)),
        }
    }
    words
}

/// A singer's marker opening a line's text, `v` and one to four digits
/// and a colon (`v1:`, `v1000:`): the id, and the text after it.
fn voice_marker(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let digits = text
        .strip_prefix('v')?
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    if !(1..=4).contains(&digits) {
        return None;
    }
    let tail = text[1 + digits..].strip_prefix(':')?;
    Some((&text[..1 + digits], tail.trim()))
}

/// Whether `text` is a singer's marker and nothing else.
pub fn is_voice_marker(text: &str) -> bool {
    voice_marker(text).is_some_and(|(_, tail)| tail.is_empty())
}

fn starts_with_word_stamp(text: &str) -> bool {
    text.strip_prefix('<')
        .and_then(|inner| inner.split_once('>'))
        .is_some_and(|(stamp, _)| parse_lrc_time(stamp).is_some())
}

/// Whether the file marks its singers throughout: at least half of its
/// stamped lines with text open on a marker. A line whose marker sits
/// right before a word stamp is one wherever it is — no lyric is written
/// that way — but a plain lyric may open on `v2:` once; a file does not
/// do it on every other line by chance. Half rather than all, because a
/// translation on its original's stamp carries no marker.
fn marks_voices(raws: &[Raw]) -> bool {
    let mut sung = 0usize;
    let mut marked = 0usize;
    for raw in raws {
        let Raw::Stamped { text, .. } = raw else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        sung += 1;
        if voice_marker(text).is_some() {
            marked += 1;
        }
    }
    marked > 0 && marked * 2 >= sung
}

/// The id of the singer marked `id`, declared when it is new: from
/// `v1000` an ensemble, as TTML numbers them, below it one person. Past
/// [`MAX_SPEAKERS`] a new voice stays unattributed.
fn agent_id(agents: &mut Vec<Agent>, id: &str) -> Option<String> {
    if !agents.iter().any(|a| a.id == id) {
        if agents.len() >= MAX_SPEAKERS {
            return None;
        }
        let number: u32 = id[1..].parse().unwrap_or(0);
        agents.push(Agent {
            id: id.to_string(),
            kind: if number >= 1000 {
                AgentKind::Group
            } else {
                AgentKind::Person
            },
            name: None,
        });
    }
    Some(id.to_string())
}

/// Stamped text that is not timed: two lines or more, every one on the
/// same time — what sources that have no timing write (`[00:00.00]` on
/// each line), and what the renderer shows as plain text. Read as a line
/// and its translations, all but the first line would be lost to a save
/// in plain text. Unfolding loses nothing even when it guesses wrong (a
/// lone line with translations on its stamp keeps them as lines), so the
/// rule stays this narrow: counting lines per time would take the
/// translations of a short lyric for untimed text.
fn is_untimed(entries: &[(u64, usize, Line)]) -> bool {
    // Word stamps are timing only at two times or more, as the renderer
    // counts them: every word stamped where its line starts is not.
    let word_times: std::collections::HashSet<u64> = entries
        .iter()
        .flat_map(|(_, _, l)| l.words.iter().filter_map(|w| w.begin_ms))
        .collect();
    entries.len() >= 2 && word_times.len() < 2 && entries.iter().all(|(t, _, _)| *t == entries[0].0)
}

fn read_tag(doc: &mut Document, offset: &mut i64, key: &str, value: &str) {
    if value.is_empty() {
        return;
    }
    let value = value.to_string();
    match key.to_ascii_lowercase().as_str() {
        "ti" => doc.metadata.title = Some(value),
        "ar" => doc.metadata.artist = Some(value),
        "al" => doc.metadata.album = Some(value),
        "au" => doc.metadata.songwriters.push(value),
        "la" | "lang" => doc.metadata.language = Some(value),
        "offset" => *offset = value.trim_start_matches('+').parse().unwrap_or(0),
        _ => {}
    }
}

/// `[offset:+500]` shows the lyrics 500 ms sooner. Worked out wide, so no
/// offset the file states can wrap a time; one pushed past what a time
/// can hold is dropped.
fn apply_offset(doc: &mut Document, offset: i64) {
    let shift = |v: &mut Option<u64>| {
        if let Some(t) = *v {
            *v = u64::try_from((i128::from(t) - i128::from(offset)).max(0)).ok();
        }
    };
    for line in &mut doc.lines {
        shift(&mut line.begin_ms);
        shift(&mut line.end_ms);
        for word in line.words.iter_mut().chain(&mut line.background) {
            shift(&mut word.begin_ms);
            shift(&mut word.end_ms);
        }
    }
}

/// Split Enhanced LRC text into stamped units. `None` when the text has no
/// word stamp at all. The second value is a trailing stamp with nothing
/// after it: where the line ends. A stamp closing a word before one was
/// sung is stale, and ends nothing.
fn parse_word_stamps(text: &str) -> Option<(Vec<Word>, Option<u64>)> {
    let mut segments: Vec<(Option<u64>, &str)> = Vec::new();
    let mut current: Option<u64> = None;
    let mut start = 0;
    let mut search = 0;
    while let Some(rel) = text[search..].find('<') {
        let open = search + rel;
        let stamp = text[open + 1..].find('>').and_then(|close| {
            parse_lrc_time(&text[open + 1..open + 1 + close]).map(|t| (t, close))
        });
        match stamp {
            Some((t, close)) => {
                segments.push((current, &text[start..open]));
                current = Some(t);
                start = open + close + 2;
                search = start;
            }
            None => search = open + 1,
        }
    }
    segments.push((current, &text[start..]));
    if segments.iter().all(|(t, _)| t.is_none()) {
        return None;
    }

    let mut words: Vec<Word> = Vec::new();
    let mut line_end = None;
    // The latest time a word begins at so far.
    let mut latest = None;
    let last = segments.len() - 1;
    for (k, (stamp, segment)) in segments.into_iter().enumerate() {
        if segment.trim().is_empty() {
            let stamp = stamp.filter(|&t| latest.map_or(true, |begin| t >= begin));
            if let Some(prev) = words.last_mut() {
                if !segment.is_empty() {
                    prev.joined = false;
                }
                if let Some(t) = stamp {
                    if prev.end_ms.is_none() && (k == last || !segment.is_empty()) {
                        prev.end_ms = Some(t);
                    }
                }
            }
            if k == last {
                line_end = stamp;
            }
            continue;
        }
        if segment.starts_with(char::is_whitespace) {
            if let Some(prev) = words.last_mut() {
                prev.joined = false;
            }
        }
        latest = latest.max(stamp);
        let pieces: Vec<&str> = segment.split_whitespace().collect();
        for (p, piece) in pieces.iter().enumerate() {
            words.push(Word {
                text: (*piece).to_string(),
                begin_ms: if p == 0 { stamp } else { None },
                end_ms: None,
                joined: p + 1 == pieces.len() && !segment.ends_with(char::is_whitespace),
            });
        }
    }
    if let Some(w) = words.last_mut() {
        w.joined = false;
    }
    Some((words, line_end))
}

/// What to write.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WriteOptions {
    /// Enhanced LRC: stamp every word. Needs every word synced.
    pub enhanced: bool,
    /// `mm:ss.xxx` instead of the `mm:ss.xx` most players expect.
    pub millis: bool,
    /// Translations as same-timestamp lines.
    pub translations: bool,
    /// `[ti:]`, `[ar:]`, `[al:]`, `[au:]` header tags.
    pub metadata: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        WriteOptions {
            enhanced: false,
            millis: false,
            translations: false,
            metadata: true,
        }
    }
}

/// Write LRC, or Enhanced LRC with [`WriteOptions::enhanced`].
pub fn write(doc: &Document, options: &WriteOptions) -> Result<String, ExportError> {
    let units = if options.enhanced {
        Units::Words
    } else {
        Units::Lines
    };
    let lines = resolve(doc, units)?;
    let stamp = |ms: u64| format_lrc_time(ms, options.millis);
    let mut out = String::new();

    if options.metadata {
        let m = &doc.metadata;
        for (key, value) in [("ti", &m.title), ("ar", &m.artist), ("al", &m.album)] {
            if let Some(v) = value {
                out.push_str(&format!("[{key}:{}]\n", one_line(v)));
            }
        }
        if !m.songwriters.is_empty() {
            out.push_str(&format!("[au:{}]\n", one_line(&m.songwriters.join(", "))));
        }
    }

    for (k, r) in lines.iter().enumerate() {
        out.push('[');
        out.push_str(&stamp(r.begin));
        out.push(']');
        match &r.words {
            Some(spans) => {
                for (word, span) in r.line.words.iter().zip(spans) {
                    out.push('<');
                    out.push_str(&stamp(span.begin));
                    out.push('>');
                    out.push_str(&word.text);
                    if !word.joined {
                        out.push(' ');
                    }
                }
                out.push('<');
                out.push_str(&stamp(r.end.unwrap_or(r.begin)));
                out.push('>');
            }
            None => out.push_str(&r.line.text()),
        }
        out.push('\n');
        if options.translations {
            for t in &r.line.translations {
                out.push_str(&format!("[{}]{}\n", stamp(r.begin), one_line(&t.text)));
            }
        }
        // Plain LRC can only say a line ended early with an empty line.
        if r.words.is_none() {
            let next = lines.get(k + 1).map(|n| n.begin);
            if let Some(end) = r.end {
                if next.map_or(true, |n| end < n) {
                    out.push_str(&format!("[{}]\n", stamp(end)));
                }
            }
        }
    }
    Ok(out)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(doc: &Document) -> Vec<String> {
        doc.lines.iter().map(Line::text).collect()
    }

    #[test]
    fn reads_singers_and_backing_vocals_as_converters_write_them() {
        let doc = parse(
            "[00:01.00]v1:<00:01.00>la <00:01.50>la <00:02.00>
[bg:<00:02.10>ooh <00:02.60>ah <00:03.00>]
[00:03.00]v2:<00:03.00>da <00:03.40>da <00:04.00>
[00:05.00]v1000:<00:05.00>all <00:05.60>
",
        );
        assert_eq!(texts(&doc), ["la la", "da da", "all"]);
        let ids: Vec<_> = doc.agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["v1", "v2", "v1000"]);
        assert_eq!(doc.agents[0].kind, AgentKind::Person);
        assert_eq!(doc.agents[2].kind, AgentKind::Group);
        let agents: Vec<_> = doc.lines.iter().map(|l| l.agent.as_deref()).collect();
        assert_eq!(agents, [Some("v1"), Some("v2"), Some("v1000")]);
        let bg = &doc.lines[0].background;
        assert_eq!(crate::lyrics::model::join_words(bg), "ooh ah");
        assert_eq!(bg[0].begin_ms, Some(2100));
        assert_eq!(bg[1].begin_ms, Some(2600));
        assert_eq!(bg[1].end_ms, Some(3000));
        assert!(doc.lines[1].background.is_empty());
        // The lead keeps its own words and end.
        assert_eq!(doc.lines[0].words.len(), 2);
        assert_eq!(doc.lines[0].end_ms, Some(2000));
    }

    #[test]
    fn reads_backing_vocals_inside_the_line_and_spaced_markers() {
        let doc = parse(
            "[00:01.00]v2: <00:01.00>la <00:01.50>la <00:02.00> [bg: <00:01.20>ooh <00:01.80>]
[00:03.00][bg:<00:02.90>ah <00:03.20>]v1:<00:03.00>da <00:03.50>
",
        );
        assert_eq!(texts(&doc), ["la la", "da"]);
        assert_eq!(doc.lines[0].agent.as_deref(), Some("v2"));
        assert_eq!(doc.lines[0].background[0].text, "ooh");
        assert_eq!(doc.lines[0].background[0].end_ms, Some(1800));
        assert_eq!(doc.lines[1].agent.as_deref(), Some("v1"));
        assert_eq!(doc.lines[1].background[0].begin_ms, Some(2900));
    }

    #[test]
    fn backing_vocals_alone_join_a_line() {
        // Before any line: the first one. Stamped with nothing else: the
        // line before, as TTML backing vocals alone in a `<p>` do.
        let doc = parse(
            "[bg:<00:00.50>hey <00:00.90>]
[00:01.00]v1:<00:01.00>la <00:01.50>
[00:02.00][bg:<00:02.00>ooh <00:02.40>]
[00:03.00]v1:<00:03.00>da <00:03.50>
",
        );
        assert_eq!(texts(&doc), ["la", "da"]);
        let bg: Vec<_> = doc.lines[0]
            .background
            .iter()
            .map(|w| w.text.as_str())
            .collect();
        assert_eq!(bg, ["hey", "ooh"]);
        assert!(doc.lines[1].background.is_empty());
    }

    #[test]
    fn backing_vocals_follow_every_copy_of_their_line() {
        let doc = parse(
            "[00:01.00][00:10.00]v1:<00:01.00>la <00:01.50>
[bg:<00:01.20>ooh <00:01.40>]
",
        );
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].background[0].begin_ms, Some(1200));
        assert_eq!(doc.lines[1].background[0].begin_ms, Some(10_200));
        assert_eq!(doc.lines[1].background[0].end_ms, Some(10_400));
    }

    #[test]
    fn a_line_timed_file_marked_throughout_has_singers() {
        let doc = parse(
            "[00:01.00]v1:one
[00:01.00]uno
[00:03.00]v2:two
[00:03.00]v1:three
[00:05.00]v1:four
",
        );
        // A translation carries no marker; another singer on the stamp
        // is a duet.
        assert_eq!(texts(&doc), ["one", "two", "three", "four"]);
        assert_eq!(doc.lines[0].translations[0].text, "uno");
        assert_eq!(doc.lines[1].agent.as_deref(), Some("v2"));
        assert_eq!(doc.lines[2].agent.as_deref(), Some("v1"));
        assert!(doc.lines[1].translations.is_empty());
    }

    #[test]
    fn backing_vocals_after_a_translation_are_the_line_s() {
        // Original, its translation on the stamp, then the backing vocals:
        // the order a converter writes them in.
        let doc = parse(
            "[00:01.00]v1:<00:01.00>la <00:01.50>la <00:02.00>
[00:01.00]uno
[bg:<00:01.20>ooh <00:01.80>]
[00:03.00]v1:<00:03.00>da <00:03.50>
",
        );
        assert_eq!(texts(&doc), ["la la", "da"]);
        assert_eq!(doc.lines[0].translations[0].text, "uno");
        assert_eq!(doc.lines[0].background[0].text, "ooh");
        // A translation of one copy of a line stamped twice: the backing
        // vocals are still the line's, on both copies.
        let doc = parse(
            "[00:01.00][00:10.00]v1:one
[00:01.00]uno
[bg:<00:01.20>ah <00:01.40>]
[00:20.00]v1:two
",
        );
        assert_eq!(texts(&doc), ["one", "one", "two"]);
        assert_eq!(doc.lines[1].background[0].begin_ms, Some(10_200));
        // Backing vocals inside the translation's own line follow it into
        // the line it translates.
        let doc = parse(
            "[00:01.00]v1:one
[00:01.00]uno [bg:ah]
[00:03.00]v1:two
",
        );
        assert_eq!(doc.lines[0].translations[0].text, "uno");
        assert_eq!(doc.lines[0].background[0].text, "ah");
    }

    #[test]
    fn text_that_only_looks_like_a_marker_stays_text() {
        // One line of a plain lyric opening on `v2:` is a lyric.
        let doc = parse(
            "[00:01.00]v2: the second one
[00:03.00]first line
[00:05.00]next line
",
        );
        assert_eq!(texts(&doc)[0], "v2: the second one");
        assert!(doc.agents.is_empty());
        // Nor are these markers, word-stamped or not: five digits, a
        // capital, no colon. A `[bg:` left open is text too.
        for line in [
            "[00:01.00]v12345:<00:01.00>la <00:01.50>",
            "[00:01.00]V1:<00:01.00>la <00:01.50>",
            "[00:01.00]v1 <00:01.00>la <00:01.50>",
            "[00:01.00]vv1:<00:01.00>la <00:01.50>",
        ] {
            let doc = parse(&format!("{line}\n[00:03.00]<00:03.00>da <00:03.50>\n"));
            assert!(doc.agents.is_empty(), "{line}");
            assert!(doc.lines[0].agent.is_none(), "{line}");
            assert_ne!(doc.lines[0].text(), "la", "{line}");
        }
        let doc = parse("[00:01.00]la [bg: la\n[00:03.00]da\n");
        assert_eq!(texts(&doc)[0], "la [bg: la");
        assert!(doc.lines[0].background.is_empty());
    }

    #[test]
    fn singers_are_bounded() {
        let mut src = String::new();
        for n in 1..=(MAX_SPEAKERS + 5) {
            src.push_str(&format!(
                "[00:{:02}.{:02}]v{n}:<00:00.00>la\n",
                n / 100,
                n % 100
            ));
        }
        let doc = parse(&src);
        assert_eq!(doc.agents.len(), MAX_SPEAKERS);
        let last = doc.lines.last().unwrap();
        assert!(last.agent.is_none());
        assert_eq!(last.text(), "la");
    }

    #[test]
    fn the_offset_moves_backing_vocals_too() {
        let doc = parse(
            "[offset:+500]
[00:02.00]v1:<00:02.00>la <00:02.50>
[bg:<00:02.20>ooh <00:02.40>]
",
        );
        assert_eq!(doc.lines[0].begin_ms, Some(1500));
        assert_eq!(doc.lines[0].background[0].begin_ms, Some(1700));
        assert_eq!(doc.lines[0].background[0].end_ms, Some(1900));
    }

    #[test]
    fn a_line_ends_where_its_last_backing_vocals_stop() {
        // Inside the line, 4 to 5 s; on their own line after it, 2 to 3 s:
        // the line ends with the later, not with the one written last.
        let src = "[00:01.00]v1:<00:01.00>la <00:02.00> [bg:<00:04.00>ooh <00:05.00>]
[bg:<00:02.00>ah <00:03.00>]
[00:06.00]v1:<00:06.00>da <00:06.50>
";
        let options = WriteOptions {
            enhanced: true,
            metadata: false,
            ..WriteOptions::default()
        };
        assert_eq!(
            write(&parse(src), &options).unwrap(),
            "[00:01.00]<00:01.00>la <00:05.00>
[00:06.00]<00:06.00>da <00:06.50>
"
        );
    }

    #[test]
    fn singers_and_backing_vocals_are_not_written() {
        // What LRC has no standard for is left out on export: the lines
        // come back without their markers and without the backing vocals.
        let src = "[00:01.00]v1:<00:01.00>la <00:01.50>la <00:02.00>
[bg:<00:02.10>ooh <00:02.60>]
[00:03.00]v2:<00:03.00>da <00:03.50>
";
        let options = WriteOptions {
            enhanced: true,
            metadata: false,
            ..WriteOptions::default()
        };
        // The closing stamp is the line's end, which `resolve` carries to
        // where its backing vocals stop.
        assert_eq!(
            write(&parse(src), &options).unwrap(),
            "[00:01.00]<00:01.00>la <00:01.50>la <00:02.60>
[00:03.00]<00:03.00>da <00:03.50>
"
        );
    }

    #[test]
    fn reads_plain_lrc_with_tags_and_offset() {
        let doc = parse("[ti:Song]\n[ar:Band]\n[offset:+200]\n[00:01.00]one two\nnot a lyric\n[00:03.00]three\n");
        assert_eq!(doc.metadata.title.as_deref(), Some("Song"));
        assert_eq!(doc.metadata.artist.as_deref(), Some("Band"));
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].begin_ms, Some(800));
        assert_eq!(doc.lines[0].text(), "one two");
        assert_eq!(doc.lines[1].begin_ms, Some(2800));
    }

    #[test]
    fn repeated_stamps_become_separate_lines_in_order() {
        let doc = parse("[00:10.00][00:01.00]hook\n[00:05.00]verse\n");
        let begins: Vec<_> = doc.lines.iter().map(|l| l.begin_ms.unwrap()).collect();
        assert_eq!(begins, vec![1000, 5000, 10_000]);
    }

    #[test]
    fn empty_stamp_ends_the_previous_line() {
        let doc = parse("[00:01.00]one\n[00:02.50]\n[00:04.00]two\n");
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].end_ms, Some(2500));
        assert_eq!(doc.lines[1].end_ms, None);
    }

    #[test]
    fn an_empty_stamp_ends_the_line_before_not_the_one_starting_there() {
        let doc = parse(
            "[00:01.00]one
[00:02.50]
[00:02.50]two
",
        );
        assert_eq!(doc.lines[0].end_ms, Some(2500));
        assert_eq!(doc.lines[1].end_ms, None);
    }

    #[test]
    fn text_stamped_all_on_one_time_keeps_every_line() {
        let doc = parse(
            "[00:00.00]one
[00:00.00]two
[00:00.00]three
",
        );
        let texts: Vec<String> = doc.lines.iter().map(Line::text).collect();
        assert_eq!(texts, ["one", "two", "three"]);
        assert!(doc.lines.iter().all(|l| l.begin_ms.is_none()));
        assert!(doc.lines.iter().all(|l| l.translations.is_empty()));
        // Words stamped where their line starts are no timing either.
        let doc = parse(
            "[00:00.00]<00:00.00>one
[00:00.00]<00:00.00>two
",
        );
        assert_eq!(doc.lines.len(), 2);
        // Words at two times or more are: the lines stay timed.
        let doc = parse(
            "[00:00.00]<00:01.00>a <00:01.50>b
[00:00.00]<00:03.00>c
",
        );
        assert_eq!(doc.lines[0].words[1].begin_ms, Some(1500));
    }

    #[test]
    fn a_line_with_two_translations_round_trips() {
        let src = "[00:01.00]original
[00:01.00]first
[00:01.00]second
[00:04.00]next
";
        let doc = parse(src);
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].translations.len(), 2);
        let options = WriteOptions {
            translations: true,
            ..WriteOptions::default()
        };
        assert_eq!(write(&doc, &options).unwrap(), src);
    }

    #[test]
    fn stamps_too_large_to_hold_do_not_panic() {
        // A huge minute count is no stamp: the line is not read.
        assert!(parse(
            "[99999999999999999:00.00]x
"
        )
        .lines
        .is_empty());
        // Word stamps repeated on a second line time would overflow.
        let doc = parse(
            "[307445734561825:00.00][00:01.00]<307445734561825:00.00>x <307445734561825:00.50>
",
        );
        assert_eq!(doc.lines.len(), 2);
        // The offset is worked out wide: neither extreme wraps a time.
        let doc = parse(
            "[offset:-9223372036854775808]
[307445734561825:00.00]x
[00:02.00]y
",
        );
        assert_eq!(doc.lines[0].begin_ms, Some(9_223_372_036_854_777_808));
        assert_eq!(doc.lines[1].begin_ms, None);
        let doc = parse(
            "[offset:9223372036854775807]
[00:01.00]x
[00:02.00]y
",
        );
        assert_eq!(doc.lines[0].begin_ms, Some(0));
    }

    #[test]
    fn same_stamp_is_a_translation() {
        let doc = parse("[00:01.00]original\n[00:01.00]translated\n[00:02.00]next\n");
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].translations[0].text, "translated");
    }

    #[test]
    fn reads_word_stamps_and_syllables() {
        let doc =
            parse("[00:01.00]<00:01.00>beau<00:01.20>ti<00:01.40>ful <00:02.00>day <00:02.80>\n");
        let l = &doc.lines[0];
        assert_eq!(l.text(), "beautiful day");
        assert_eq!(l.words.len(), 4);
        assert!(l.words[0].joined && l.words[1].joined && !l.words[2].joined);
        assert_eq!(l.words[3].begin_ms, Some(2000));
        assert_eq!(l.words[3].end_ms, Some(2800));
        assert_eq!(l.end_ms, Some(2800));
    }

    #[test]
    fn reads_word_stamps_in_brackets() {
        let doc = parse(
            "\u{feff}[00:01.000]\u{9006}[00:01.500]\u{5149} [00:02.000]\u{767d}[00:02.600]
[00:03.000]la [00:03.400]la[00:04.000]
",
        );
        assert_eq!(doc.lines.len(), 2);
        let l = &doc.lines[0];
        assert_eq!(l.text(), "\u{9006}\u{5149} \u{767d}");
        let begins: Vec<_> = l.words.iter().map(|w| w.begin_ms).collect();
        assert_eq!(begins, [Some(1000), Some(1500), Some(2000)]);
        assert_eq!(l.end_ms, Some(2600));
        // Written back, they take the usual brackets.
        let options = WriteOptions {
            enhanced: true,
            ..WriteOptions::default()
        };
        assert_eq!(
            write(&doc, &options).unwrap().lines().last(),
            Some("[00:03.00]<00:03.00>la <00:03.40>la <00:04.00>")
        );
    }

    #[test]
    fn a_line_repeated_at_several_times_keeps_its_stamps_in_front() {
        let doc = parse("[00:10.00] [00:01.00]hook\n[00:05.00]verse\n");
        let begins: Vec<_> = doc.lines.iter().map(|l| l.begin_ms.unwrap()).collect();
        assert_eq!(begins, vec![1000, 5000, 10_000]);
        assert!(!has_bracket_words("[00:10.00] [00:01.00]hook"));
        // Word stamps in brackets are written for the first of the times.
        let doc = parse("[00:01.00][00:10.00]la[00:01.50]la[00:02.00]\n");
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[1].words[0].begin_ms, Some(10_000));
        assert_eq!(doc.lines[1].words[1].begin_ms, Some(10_500));
        assert_eq!(doc.lines[1].end_ms, Some(11_000));
        // Backing vocals between two of the stamps part nothing.
        let doc = parse("[00:01.00][bg:ah][00:10.00]hook\n[00:05.00]verse\n");
        let begins: Vec<_> = doc.lines.iter().map(|l| l.begin_ms.unwrap()).collect();
        assert_eq!(begins, vec![1000, 5000, 10_000]);
        assert_eq!(doc.lines[2].text(), "hook");
    }

    #[test]
    fn markers_stay_in_front_of_words_stamped_in_brackets() {
        let doc = parse(
            "[00:01.00][bg:ah]v1:la[00:01.50]la[00:02.00]
[00:03.00]v2:da[00:03.50]da[00:04.00]
",
        );
        assert_eq!(doc.lines[0].agent.as_deref(), Some("v1"));
        assert_eq!(doc.lines[0].text(), "lala");
        assert_eq!(doc.lines[1].agent.as_deref(), Some("v2"));
        assert_eq!(doc.lines[1].words[1].begin_ms, Some(3500));
        // The first word is sung from the line's stamp, marker or not, and
        // backing vocals stamped in brackets are no words of the line.
        assert_eq!(doc.lines[0].words[0].begin_ms, Some(1000));
        assert_eq!(doc.lines[1].words[0].begin_ms, Some(3000));
        let options = WriteOptions {
            enhanced: true,
            ..WriteOptions::default()
        };
        assert!(write(&doc, &options).is_ok());
        let doc = parse("[00:01.00][bg:[00:01.20]ooh[00:01.40]]la[00:02.00]la[00:03.00]\n");
        assert_eq!(doc.lines[0].words[0].begin_ms, Some(1000));
        assert_eq!(doc.lines[0].background[0].begin_ms, Some(1200));
        let doc = parse("[00:01.00]la la[bg:[00:01.20]ooh[00:01.40]]\n");
        assert_eq!(doc.lines[0].words[0].begin_ms, None);
        // Lines all on one time keep the timing their words give.
        let doc = parse("[00:00.00]v1:a[00:05.00]b[00:06.00]\n[00:00.00]v2:c[00:05.00]d\n");
        assert_eq!(doc.lines[0].words[1].begin_ms, Some(5000));
        // One marker in a longer text is a singer's here too.
        let doc = parse("[00:01.00]a\n[00:02.00]b\n[00:03.00]v2:c[00:04.00]d\n[00:05.00]e\n");
        assert_eq!(doc.lines[2].agent.as_deref(), Some("v2"));
        assert_eq!(doc.lines[2].text(), "cd");
        // Brackets that close nothing are text.
        assert!(!has_bracket_words("[00:01.00]la [[[ la"));
        assert!(has_bracket_words("[00:01.00]la [x[00:01.50]la"));
    }

    #[test]
    fn a_closing_stamp_in_brackets_ends_the_line() {
        let src = "[00:01.00]one two[00:02.50]\n[00:04.00]three [chorus]\n";
        assert!(!src.lines().any(has_bracket_words));
        let doc = parse(src);
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].text(), "one two");
        assert_eq!(doc.lines[0].end_ms, Some(2500));
        assert_eq!(doc.lines[1].text(), "three [chorus]");
        // Backing vocals after it are no word it stamps.
        assert!(!has_bracket_words("[00:01.00]la[00:05.00][bg:ah]"));
        assert!(has_bracket_words("[00:01.00]la[00:05.00][bg:ah]la"));
    }

    #[test]
    fn a_closing_stamp_before_the_last_word_ends_nothing() {
        for src in [
            "[00:01.00]one[00:04.00]two[00:03.00]\n[00:05.00]next\n",
            "[00:01.00]<00:01.00>one<00:04.00>two<00:03.00>\n[00:05.00]next\n",
        ] {
            let doc = parse(src);
            assert_eq!(doc.lines[0].words[1].begin_ms, Some(4000));
            assert_eq!(doc.lines[0].words[1].end_ms, None);
            assert_eq!(doc.lines[0].end_ms, None);
        }
    }

    #[test]
    fn plain_round_trip() {
        let src = "[ti:Song]\n[00:01.00]one two\n[00:02.50]\n[00:04.00]three\n";
        let out = write(&parse(src), &WriteOptions::default()).unwrap();
        assert_eq!(out, src);
    }

    #[test]
    fn enhanced_round_trip() {
        let src = "[00:01.00]<00:01.00>beau<00:01.20>ti<00:01.40>ful <00:02.00>day <00:02.80>\n";
        let options = WriteOptions {
            enhanced: true,
            ..WriteOptions::default()
        };
        assert_eq!(write(&parse(src), &options).unwrap(), src);
    }

    #[test]
    fn enhanced_needs_every_word() {
        let doc = parse("[00:01.00]one two\n");
        let options = WriteOptions {
            enhanced: true,
            ..WriteOptions::default()
        };
        assert_eq!(
            write(&doc, &options).unwrap_err(),
            ExportError::UnsyncedWord { line: 0, word: 1 }
        );
    }

    #[test]
    fn translations_are_written_on_request() {
        // A second line on a time of its own: a lone line on one stamp is
        // read as untimed text (see `is_untimed`).
        let src = "[00:01.00]original\n[00:01.00]translated\n[00:03.00]next\n";
        let options = WriteOptions {
            translations: true,
            ..WriteOptions::default()
        };
        assert_eq!(write(&parse(src), &options).unwrap(), src);
    }
}
