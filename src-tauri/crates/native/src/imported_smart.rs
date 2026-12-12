//! Tauri archives carry both the saved table and the original smart rules.
//! Evaluate custom rules against the native library. Built-in generators keep
//! the membership of their Tauri export.

use std::{
    cmp::Reverse,
    collections::{hash_map::RandomState, BTreeMap, HashSet},
    hash::BuildHasher,
    path::{Path, PathBuf},
};
use waveflow_core::smart_playlists::{
    custom::{CustomRules, CustomSort, Predicate, RuleNode},
    SmartPlaylistRules,
};

use crate::library::{credit_names, Library, Track};

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct ImportedSmart {
    pub raw: Option<String>,
}

#[derive(Default, serde::Deserialize, serde::Serialize, Clone)]
pub(crate) struct ArchiveMetadata {
    pub genres: BTreeMap<i64, String>,
    pub added: BTreeMap<PathBuf, (i64, i64)>,
    #[serde(default)]
    pub folders: Vec<(PathBuf, PathBuf)>,
    #[serde(default)]
    pub analysis: BTreeMap<PathBuf, Analysis>,
}

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
pub(crate) struct Analysis {
    pub bpm: Option<f64>,
    pub cutoff_hz: Option<f64>,
}

impl ArchiveMetadata {
    pub fn is_empty(&self) -> bool {
        self.genres.is_empty()
            && self.added.is_empty()
            && self.folders.is_empty()
            && self.analysis.is_empty()
    }
}

#[derive(Default)]
pub(crate) struct Plays {
    pub count: i64,
    pub latest: i64,
}

pub(crate) struct Evaluation<'a> {
    pub library: &'a Library,
    pub liked: HashSet<&'a Path>,
    pub rating: &'a BTreeMap<PathBuf, u8>,
    pub plays: &'a BTreeMap<&'a Path, Plays>,
    pub archive: &'a ArchiveMetadata,
    pub now: i64,
}

impl ImportedSmart {
    pub fn custom_rules(&self) -> Option<CustomRules> {
        let SmartPlaylistRules::Custom { rules } =
            serde_json::from_str(self.raw.as_deref()?).ok()?
        else {
            return None;
        };
        Some(rules)
    }

    pub fn label(&self) -> String {
        if let Some(rules) = self.custom_rules() {
            format!("Imported rules · {}", rule_label(&rules.tree))
        } else {
            "Saved tracks from Tauri".into()
        }
    }
}

pub(crate) fn rule_label(node: &RuleNode) -> String {
    match node {
        RuleNode::All { children } | RuleNode::Any { children } if children.is_empty() => {
            if matches!(node, RuleNode::All { .. }) {
                "Entire library"
            } else {
                "No tracks"
            }
            .into()
        }
        RuleNode::All { children } => format!("All of {} conditions", children.len()),
        RuleNode::Any { children } => format!("Any of {} conditions", children.len()),
        RuleNode::Not { .. } => "Excluded condition".into(),
        RuleNode::Leaf { .. } => "1 condition".into(),
    }
}

pub(crate) fn needs_analysis(node: &RuleNode) -> bool {
    match node {
        RuleNode::All { children } | RuleNode::Any { children } => {
            children.iter().any(needs_analysis)
        }
        RuleNode::Not { child } => needs_analysis(child),
        RuleNode::Leaf { predicate } => matches!(
            predicate,
            Predicate::BpmMin { .. } | Predicate::BpmMax { .. } | Predicate::FakeLossless
        ),
    }
}

impl Evaluation<'_> {
    pub fn count(&self, rules: &CustomRules) -> (usize, usize) {
        let total = self
            .library
            .tracks
            .iter()
            .filter(|track| self.matches(&rules.tree, track))
            .count();
        (total, total.min(result_limit(rules)))
    }

    pub fn materialize(&self, rules: &CustomRules) -> Vec<PathBuf> {
        let mut tracks: Vec<_> = self
            .library
            .tracks
            .iter()
            .filter(|track| self.matches(&rules.tree, track))
            .collect();
        let added = |track: &Track| {
            self.archive
                .added
                .get(&track.path)
                .copied()
                .unwrap_or_default()
        };
        match rules.sort.as_ref().unwrap_or(&CustomSort::AddedDesc) {
            CustomSort::AddedDesc => tracks.sort_by_key(|t| Reverse(added(t))),
            CustomSort::AddedAsc => tracks.sort_by_key(|t| added(t)),
            CustomSort::YearDesc => tracks.sort_by(|a, b| {
                (Reverse(a.year.unwrap_or(0)), &a.title, added(a).1).cmp(&(
                    Reverse(b.year.unwrap_or(0)),
                    &b.title,
                    added(b).1,
                ))
            }),
            CustomSort::YearAsc => tracks.sort_by(|a, b| {
                (a.year.unwrap_or(9999), &a.title, added(a).1).cmp(&(
                    b.year.unwrap_or(9999),
                    &b.title,
                    added(b).1,
                ))
            }),
            CustomSort::TitleAsc => {
                tracks.sort_by(|a, b| (&a.title, added(a).1).cmp(&(&b.title, added(b).1)))
            }
            CustomSort::ArtistAsc => tracks.sort_by(|a, b| {
                (a.primary_artist(), &a.title, added(a).1).cmp(&(
                    b.primary_artist(),
                    &b.title,
                    added(b).1,
                ))
            }),
            CustomSort::Random => {
                let random = RandomState::new();
                tracks.sort_by_cached_key(|track| random.hash_one(&track.path));
            }
        }
        tracks
            .into_iter()
            .take(result_limit(rules))
            .map(|track| track.path.clone())
            .collect()
    }

    fn matches(&self, node: &RuleNode, track: &Track) -> bool {
        match node {
            RuleNode::All { children } => children.iter().all(|child| self.matches(child, track)),
            RuleNode::Any { children } => children.iter().any(|child| self.matches(child, track)),
            RuleNode::Not { child } => !self.matches(child, track),
            RuleNode::Leaf { predicate } => self.predicate(predicate, track),
        }
    }

    fn predicate(&self, predicate: &Predicate, track: &Track) -> bool {
        let match_text = |text: &str, needle: &str| {
            text.to_ascii_lowercase()
                .contains(&needle.trim().to_ascii_lowercase())
        };
        let plays = self.plays.get(track.path.as_path());
        let cutoff = |days: i64| {
            self.now
                .saturating_sub(days.max(0).saturating_mul(86_400_000))
        };
        match predicate {
            Predicate::TitleContains { value } => match_text(&track.title, value),
            Predicate::ArtistContains { value } => {
                credit_names(&track.artist).any(|name| match_text(name, value))
            }
            Predicate::AlbumContains { value } => {
                !track.album.is_empty() && match_text(&track.album, value)
            }
            Predicate::GenreIs { value } => self.archive.genres.get(value).is_some_and(|name| {
                track
                    .genres
                    .iter()
                    .any(|genre| name.eq_ignore_ascii_case(genre))
            }),
            Predicate::YearMin { value } => {
                track.year.is_some_and(|year| i64::from(year) >= *value)
            }
            Predicate::YearMax { value } => {
                track.year.is_some_and(|year| i64::from(year) <= *value)
            }
            Predicate::DurationMinMs { value } => track.duration >= (*value).max(0) as u64,
            Predicate::DurationMaxMs { value } => *value >= 0 && track.duration <= *value as u64,
            Predicate::Format { value } => matches_format(track, value),
            Predicate::HiRes => {
                track.sample_rate.is_some_and(|rate| rate >= 88_200)
                    || track.bit_depth.is_some_and(|depth| depth >= 24)
            }
            Predicate::Liked => self.liked.contains(track.path.as_path()),
            Predicate::RatingMin { value } => self
                .rating
                .get(&track.path)
                .is_some_and(|stars| i64::from(*stars) * 51 >= (*value).clamp(1, 255)),
            Predicate::PlayCountMin { value } => plays.map_or(0, |plays| plays.count) >= *value,
            Predicate::PlayCountMax { value } => plays.map_or(0, |plays| plays.count) <= *value,
            Predicate::PlayedInLastDays { value } => {
                plays.is_some_and(|plays| plays.latest >= cutoff(*value))
            }
            Predicate::AddedInLastDays { value } => self
                .archive
                .added
                .get(&track.path)
                .is_some_and(|(added, _)| *added >= cutoff(*value)),
            Predicate::SampleRateMin { value } => track
                .sample_rate
                .is_some_and(|rate| i64::from(rate) >= *value),
            Predicate::BitDepthMin { value } => track
                .bit_depth
                .is_some_and(|depth| i64::from(depth) >= *value),
            Predicate::DiscNumberIs { value } => track.disc > 0 && i64::from(track.disc) == *value,
            Predicate::PathContains { value } => {
                let value = value.replace('\\', "/");
                match_text(&track.path.to_string_lossy().replace('\\', "/"), &value)
                    || self.archive.folders.iter().any(|(original, replacement)| {
                        track.path.strip_prefix(replacement).is_ok_and(|suffix| {
                            match_text(
                                &original.join(suffix).to_string_lossy().replace('\\', "/"),
                                &value,
                            )
                        })
                    })
            }
            Predicate::BpmMin { value } => self
                .archive
                .analysis
                .get(&track.path)
                .and_then(|a| a.bpm)
                .is_some_and(|bpm| bpm >= *value),
            Predicate::BpmMax { value } => self
                .archive
                .analysis
                .get(&track.path)
                .and_then(|a| a.bpm)
                .is_some_and(|bpm| bpm <= *value),
            Predicate::FakeLossless => {
                use waveflow_core::analysis::bandwidth::{LOSSY_CUTOFF_HZ, NYQUIST_MARGIN_HZ};
                let rate = track.sample_rate.map(f64::from);
                let cutoff = self
                    .archive
                    .analysis
                    .get(&track.path)
                    .and_then(|a| a.cutoff_hz);
                (matches!(
                    track.codec.as_deref(),
                    Some("FLAC" | "WAV" | "AIFF" | "PCM" | "APE" | "WavPack" | "ALAC")
                ) || (track.codec.as_deref() == Some("AAC") && track.bit_depth.is_some()))
                    && cutoff.zip(rate).is_some_and(|(cutoff, rate)| {
                        cutoff <= LOSSY_CUTOFF_HZ.min(rate / 2. - NYQUIST_MARGIN_HZ)
                    })
            }
            Predicate::TagPresent { key } => track
                .smart_tags
                .iter()
                .any(|(tag, _)| tag.eq_ignore_ascii_case(key.trim())),
            Predicate::TagContains { key, value } => track
                .smart_tags
                .iter()
                .any(|(tag, text)| tag.eq_ignore_ascii_case(key.trim()) && match_text(text, value)),
        }
    }
}

fn result_limit(rules: &CustomRules) -> usize {
    rules.limit.unwrap_or(5_000).clamp(1, 5_000) as usize
}

fn matches_format(track: &Track, format: &str) -> bool {
    let Some(codec) = track.codec.as_ref() else {
        return false;
    };
    let ext = track
        .path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let is_codec = |expected: &str| codec.eq_ignore_ascii_case(expected);
    let is_ext = |expected: &str| ext.eq_ignore_ascii_case(expected);
    match format.to_ascii_uppercase().as_str() {
        "" => false,
        "OGG" => is_codec("Vorbis"),
        "AAC" => is_codec("AAC") && track.bit_depth.is_none(),
        "ALAC" => is_codec("ALAC") || (is_codec("AAC") && track.bit_depth.is_some()),
        "DSF" => is_ext("dsf"),
        "DFF" => is_ext("dff"),
        "WAV" => is_codec("WAV") || (is_codec("PCM") && is_ext("wav")),
        "AIFF" => is_codec("AIFF") || (is_codec("PCM") && (is_ext("aif") || is_ext("aiff"))),
        other => is_codec(other),
    }
}
