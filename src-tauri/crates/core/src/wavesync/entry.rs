//! What the queue holds: a track somebody put in it, described without
//! saying where it lives.

use serde::{Deserialize, Serialize};

use super::{EntryId, ParticipantId, Refusal, MAX_FILE_BYTES};

/// Longest title or album kept, in characters.
const MAX_TITLE_CHARS: usize = 512;
/// Most bytes JSON writes for an entry's title, its album and all its
/// credits together: with them a whole queue's snapshot fits in one text
/// frame ([`super::wire::MAX_TEXT_FRAME`]), whatever its script (a test
/// holds the two together).
const MAX_TITLE_JSON: usize = 640;
const MAX_ALBUM_JSON: usize = 448;
const MAX_CREDITS_JSON: usize = 640;
/// Longest single credit kept, in characters.
const MAX_ARTIST_CHARS: usize = 256;
/// Most credits kept for one entry.
const MAX_ARTISTS: usize = 16;
/// Longest codec name accepted, in bytes.
const MAX_CODEC_BYTES: usize = 16;
/// A day: longer is not a track anybody queues.
const MAX_DURATION_MS: u64 = 24 * 60 * 60 * 1000;
/// The highest PCM rate the decoder plays.
const MAX_SAMPLE_RATE: u32 = 768_000;
/// 7.1, the widest layout the output mixes.
const MAX_CHANNELS: u16 = 8;

/// Codec names an entry may not carry yet (RFC-010 Decision 6): a stream
/// read by range does not reach the DSD pipeline.
const UNSHAREABLE_CODECS: &[&str] = &["dsd", "dsf", "dff"];

/// One track in the queue.
///
/// Everything here is shown to every participant, so it is what the owner
/// chooses to say about the track: never a path, a folder, a file name or a
/// library id. The bytes are read through [`EntryId`] only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: EntryId,
    /// Who added it, and whose machine serves its bytes. Set by the host
    /// from the connection the entry arrived on, whatever the guest sent.
    pub owner: ParticipantId,
    pub title: String,
    /// The credits, in order, one name each (never a joined string).
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: u64,
    /// The container or codec, lowercase (`flac`, `mp3`, `opus`, …): what
    /// the listener's probe is told to expect.
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// The file's size in bytes, which every ranged read is checked against.
    pub size: u64,
    /// The whole-file BLAKE3, hex, when the owner computed it: how a listener
    /// that holds the same file plays its own copy (RFC-006's rule).
    pub full_hash: Option<String>,
    /// The track's ReplayGain, so that every participant normalises it the
    /// same way.
    pub gain: Option<Gain>,
    /// The owner's name for the entry's cover, when it has one: the
    /// listeners ask the owner for its bytes ([`super::frame::Frame::Cover`]),
    /// and the entries of one owner that share a key share a picture
    /// ([`super::cover::valid_key`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
}

/// ReplayGain values, as the owner read them from the file.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Gain {
    pub track_gain_db: Option<f32>,
    pub track_peak: Option<f32>,
    pub album_gain_db: Option<f32>,
    pub album_peak: Option<f32>,
}

impl Entry {
    /// An entry of the host's own play queue, as it is shown: its text cleaned
    /// the way [`Self::admitted`] cleans it, its owner the host. Nothing is
    /// refused: the queue is the host's, and what cannot be streamed (DSD, a
    /// track on a share) is listed all the same and refused when read.
    pub(super) fn mirrored(mut self, owner: ParticipantId) -> Self {
        self.owner = owner;
        self.tidy_text();
        // The host's own extension, kept to what an entry may name.
        self.codec = self
            .codec
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .flat_map(|c| c.to_lowercase())
            .take(MAX_CODEC_BYTES)
            .collect();
        self.gain = self.gain.map(Gain::finite);
        self.cover = self.cover.filter(|k| super::cover::valid_key(k));
        self
    }

    /// The entry as the host keeps it: its owner set to whoever sent it, its
    /// text cut to the caps and stripped of control characters, its numbers
    /// checked. A peer's entry is hostile input, and it is about to be shown
    /// on every other screen.
    pub(super) fn admitted(mut self, owner: ParticipantId) -> Result<Self, Refusal> {
        self.owner = owner;
        self.tidy_text();
        if self.title.is_empty() {
            return Err(Refusal::InvalidEntry);
        }

        if self.codec.is_empty()
            || self.codec.len() > MAX_CODEC_BYTES
            || !self
                .codec
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return Err(Refusal::InvalidEntry);
        }
        if UNSHAREABLE_CODECS.contains(&self.codec.as_str()) {
            return Err(Refusal::NotShareable);
        }
        if self.size == 0 {
            return Err(Refusal::InvalidEntry);
        }
        if self.size > MAX_FILE_BYTES {
            return Err(Refusal::TooLarge);
        }
        if self.duration_ms == 0
            || self.duration_ms > MAX_DURATION_MS
            || self.sample_rate == 0
            || self.sample_rate > MAX_SAMPLE_RATE
            || self.channels == 0
            || self.channels > MAX_CHANNELS
        {
            return Err(Refusal::InvalidEntry);
        }
        if let Some(hash) = &self.full_hash {
            if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(Refusal::InvalidEntry);
            }
        }
        self.gain = self.gain.map(Gain::finite);
        // A key that is not one is dropped, not the entry: it goes without
        // a picture.
        self.cover = self.cover.filter(|k| super::cover::valid_key(k));
        Ok(self)
    }
}

impl Entry {
    /// The text cleaned and cut: to the caps in characters, then to what JSON
    /// writes of it, the credits kept in order while they fit. A first credit
    /// longer than the whole room (a long name in a script of three bytes a
    /// character) is cut to it rather than dropped with every other: an
    /// entry keeps its first artist.
    fn tidy_text(&mut self) {
        self.title = fit_json(clean(&self.title, MAX_TITLE_CHARS), MAX_TITLE_JSON);
        let mut room = MAX_CREDITS_JSON;
        let mut kept = Vec::new();
        let credits = self
            .artists
            .iter()
            .map(|a| clean(a, MAX_ARTIST_CHARS))
            .filter(|a| !a.is_empty())
            .take(MAX_ARTISTS);
        for credit in credits {
            match room.checked_sub(json_len(&credit)) {
                Some(left) => {
                    room = left;
                    kept.push(credit);
                }
                None => {
                    if kept.is_empty() {
                        kept.push(fit_json(credit, room));
                    }
                    break;
                }
            }
        }
        self.artists = kept;
        self.album = self
            .album
            .as_deref()
            .map(|a| fit_json(clean(a, MAX_TITLE_CHARS), MAX_ALBUM_JSON))
            .filter(|a| !a.is_empty());
    }
}

/// What JSON writes of a char of cleaned text: control characters are gone,
/// so only a quote and a backslash take more than their bytes.
fn json_width(c: char) -> usize {
    c.len_utf8() + usize::from(matches!(c, '"' | '\\'))
}

fn json_len(text: &str) -> usize {
    text.chars().map(json_width).sum()
}

/// `text` cut at a character so that JSON writes at most `max` bytes of it.
fn fit_json(text: String, max: usize) -> String {
    let mut used = 0;
    let mut end = 0;
    for (at, c) in text.char_indices() {
        used += json_width(c);
        if used > max {
            return text[..end].trim_end().to_string();
        }
        end = at + c.len_utf8();
    }
    text
}

impl Gain {
    /// The same values with anything not finite dropped: a NaN gain would
    /// turn a listener's whole track into NaN samples before the clamp.
    fn finite(self) -> Self {
        let keep = |v: Option<f32>| v.filter(|v| v.is_finite());
        Self {
            track_gain_db: keep(self.track_gain_db),
            track_peak: keep(self.track_peak),
            album_gain_db: keep(self.album_gain_db),
            album_peak: keep(self.album_peak),
        }
    }
}

/// `text` trimmed, without control characters, cut to `max` characters.
pub(super) fn clean(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max)
        .collect::<String>()
        .trim_end()
        .to_string()
}
