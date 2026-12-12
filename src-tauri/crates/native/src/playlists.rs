//! Playlists are kept in the native profile. Track paths survive rescans,
//! unlike the transient row indices used by the library and the transport.

use anyhow::{ensure, Result};
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
};
use waveflow_core::playlist_import::m3u;

pub type PlaylistId = u64;
pub const REFERENCE_TITLE: &str = "Studio Sessions";
pub const REFERENCE_DESCRIPTION: &str = "A selection from the Studio fixture.";
const MAX_M3U_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmartField {
    All,
    Artist,
    Genre,
    Album,
    Liked,
    Rating,
    Lossless,
}

impl SmartField {
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "Entire library",
            Self::Artist => "Artist contains",
            Self::Genre => "Genre contains",
            Self::Album => "Album contains",
            Self::Liked => "Liked tracks",
            Self::Rating => "Rating at least",
            Self::Lossless => "Lossless",
        }
    }

    pub const fn needs_value(self) -> bool {
        matches!(
            self,
            Self::Artist | Self::Genre | Self::Album | Self::Rating
        )
    }

    pub fn valid(self, value: &str) -> bool {
        match self {
            Self::Rating => value
                .trim()
                .parse::<u8>()
                .is_ok_and(|value| (1..=5).contains(&value)),
            field if field.needs_value() => !value.trim().is_empty(),
            _ => true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmartSort {
    #[default]
    Library,
    Title,
    Artist,
    NewestYear,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SmartRule {
    pub field: SmartField,
    pub value: String,
    #[serde(default)]
    pub sort: SmartSort,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) imported: Option<crate::imported_smart::ImportedSmart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) custom: Option<waveflow_core::smart_playlists::custom::CustomRules>,
}

impl SmartRule {
    pub(crate) fn rules(&self) -> Option<waveflow_core::smart_playlists::custom::CustomRules> {
        self.custom
            .clone()
            .or_else(|| self.imported.as_ref()?.custom_rules())
    }

    pub(crate) fn legacy_rules(
        &self,
        genres: &std::collections::BTreeMap<i64, String>,
    ) -> waveflow_core::smart_playlists::custom::CustomRules {
        use waveflow_core::smart_playlists::custom::{
            CustomRules, CustomSort, Predicate, RuleNode,
        };
        use Predicate as P;
        let text = self.value.clone();
        let leaf = |predicate| RuleNode::Leaf { predicate };
        let tree = match self.field {
            SmartField::All => RuleNode::default(),
            SmartField::Artist => leaf(P::ArtistContains { value: text }),
            SmartField::Album => leaf(P::AlbumContains { value: text }),
            SmartField::Liked => leaf(P::Liked),
            SmartField::Rating => leaf(P::RatingMin {
                value: text.parse::<i64>().unwrap_or(1) * 51,
            }),
            SmartField::Genre => RuleNode::Any {
                children: genres
                    .iter()
                    .filter(|(_, name)| name.to_lowercase().contains(&text.to_lowercase()))
                    .map(|(&id, _)| leaf(P::GenreIs { value: id }))
                    .collect(),
            },
            SmartField::Lossless => RuleNode::Any {
                children: ["FLAC", "ALAC", "WAV", "AIFF", "WavPack", "APE"]
                    .into_iter()
                    .map(|format| {
                        leaf(P::Format {
                            value: format.into(),
                        })
                    })
                    .collect(),
            },
        };
        let sort = match self.sort {
            SmartSort::Library => CustomSort::AddedAsc,
            SmartSort::Title => CustomSort::TitleAsc,
            SmartSort::Artist => CustomSort::ArtistAsc,
            SmartSort::NewestYear => CustomSort::YearDesc,
        };
        CustomRules {
            tree,
            sort: Some(sort),
            limit: self.limit.map(|n| n as i64),
        }
    }

    pub fn summary(&self) -> String {
        if let Some(custom) = &self.custom {
            crate::imported_smart::rule_label(&custom.tree)
        } else if let Some(imported) = &self.imported {
            imported.label()
        } else if self.field.needs_value() {
            format!("{} · {}", self.field.label(), self.value)
        } else {
            self.field.label().into()
        }
    }

    fn matching<'a>(
        &self,
        library: &'a crate::library::Library,
        liked: &[PathBuf],
        ratings: &'a std::collections::BTreeMap<PathBuf, u8>,
    ) -> impl Iterator<Item = &'a crate::library::Track> {
        let field = self.field;
        let valid = field.valid(&self.value);
        let filter = self.value.trim().to_lowercase();
        let minimum = filter.parse::<u8>().unwrap_or(6);
        let liked: HashSet<_> = if field == SmartField::Liked {
            liked.iter().cloned().collect()
        } else {
            HashSet::new()
        };
        library.tracks.iter().filter(move |t| {
            valid
                && match field {
                    SmartField::All => true,
                    SmartField::Artist => t.artist.to_lowercase().contains(&filter),
                    SmartField::Genre => t
                        .genres
                        .iter()
                        .any(|genre| genre.to_lowercase().contains(&filter)),
                    SmartField::Album => t.album.to_lowercase().contains(&filter),
                    SmartField::Liked => liked.contains(&t.path),
                    SmartField::Rating => ratings.get(&t.path).copied().unwrap_or(0) >= minimum,
                    SmartField::Lossless => t.lossless(),
                }
        })
    }

    pub fn matched_count(
        &self,
        library: &crate::library::Library,
        liked: &[PathBuf],
        ratings: &std::collections::BTreeMap<PathBuf, u8>,
    ) -> usize {
        self.matching(library, liked, ratings)
            .take(self.limit.unwrap_or(usize::MAX))
            .count()
    }

    pub fn materialize(
        &self,
        library: &crate::library::Library,
        liked: &[PathBuf],
        ratings: &std::collections::BTreeMap<PathBuf, u8>,
    ) -> Vec<PathBuf> {
        let mut tracks: Vec<_> = self.matching(library, liked, ratings).collect();
        match self.sort {
            SmartSort::Library => {}
            SmartSort::Title => tracks.sort_by_cached_key(|t| t.title.to_lowercase()),
            SmartSort::Artist => {
                tracks.sort_by_cached_key(|t| (t.artist.to_lowercase(), t.title.to_lowercase()))
            }
            SmartSort::NewestYear => tracks.sort_by_key(|t| std::cmp::Reverse(t.year)),
        }
        tracks
            .into_iter()
            .take(self.limit.unwrap_or(usize::MAX))
            .map(|t| t.path.clone())
            .collect()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistLook {
    pub icon: String,
    pub color: Option<u32>,
    pub cover: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Playlist {
    pub id: PlaylistId,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub tracks: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart: Option<SmartRule>,
    #[serde(default)]
    pub look: PlaylistLook,
}

impl Playlist {
    pub fn append(&mut self, incoming: impl IntoIterator<Item = PathBuf>) -> usize {
        let old = self.tracks.len();
        let mut seen: HashSet<_> = self.tracks.iter().cloned().collect();
        self.tracks.extend(
            incoming
                .into_iter()
                .filter(|path| seen.insert(path.clone())),
        );
        self.tracks.len() - old
    }

    pub fn move_track(&mut self, index: usize, offset: isize) -> bool {
        let Some(target) = index.checked_add_signed(offset) else {
            return false;
        };
        if index >= self.tracks.len() || target >= self.tracks.len() {
            return false;
        }
        self.tracks.swap(index, target);
        true
    }
}

pub fn export(list: &Playlist, path: &Path) -> Result<()> {
    waveflow_core::atomic_write::write_bytes(path, m3u8(list)?.as_bytes())?;
    Ok(())
}

fn m3u8(list: &Playlist) -> Result<String> {
    let mut data = format!(
        "#EXTM3U\n#PLAYLIST:{}\n",
        list.name.replace(['\r', '\n'], " ")
    );
    for path in &list.tracks {
        let path = std::path::absolute(path)?;
        if let Some(line) = path
            .to_str()
            .filter(|line| !line.contains(['\r', '\n']) && line.trim() == *line)
        {
            data.push_str(line);
        } else {
            let url = reqwest::Url::from_file_path(&path)
                .map_err(|()| anyhow::anyhow!("A track path cannot be represented in M3U8."))?;
            data.push_str(url.as_str());
        }
        data.push('\n');
    }
    Ok(data)
}

/// Old native profiles stored only (name, paths) tuples for saved queues.
pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<Playlist>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Named(Playlist),
        Queue(String, Vec<PathBuf>),
    }

    let input = Vec::<Stored>::deserialize(de)?;
    let mut reserved: HashSet<_> = input
        .iter()
        .filter_map(|entry| match entry {
            Stored::Named(list) if list.id > 0 => Some(list.id),
            _ => None,
        })
        .collect();
    let mut kept = HashSet::new();
    let mut next = 1;
    Ok(input
        .into_iter()
        .map(|entry| {
            let mut playlist = match entry {
                Stored::Named(playlist) => playlist,
                Stored::Queue(name, tracks) => Playlist {
                    id: 0,
                    name,
                    description: String::new(),
                    tracks,
                    smart: None,
                    look: PlaylistLook::default(),
                },
            };
            if playlist.id == 0 || !kept.insert(playlist.id) {
                while !reserved.insert(next) {
                    next += 1;
                }
                playlist.id = next;
                next += 1;
            }
            playlist
        })
        .collect())
}

pub struct Imported {
    pub name: String,
    pub paths: Vec<PathBuf>,
    pub skipped: usize,
}

pub fn import(path: &Path) -> Result<Imported> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_M3U_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_M3U_BYTES,
        "Playlist exceeds 4 MiB."
    );
    let text = std::str::from_utf8(&bytes)?;
    ensure!(
        !text.lines().any(|line| line.starts_with("#EXT-X-")),
        "This is an HLS stream, not a local music playlist."
    );
    let mut imported = decode_m3u(path, text);
    ensure!(
        !imported.paths.is_empty(),
        "No local track paths were found."
    );
    // Resolve symlinks and parent directories when the file exists. Leave
    // unavailable entries as paths so a later library scan can find them.
    let mut seen = HashSet::new();
    for local in &mut imported.paths {
        if let Ok(resolved) = local.canonicalize() {
            *local = resolved;
        }
    }
    imported.paths.retain(|local| seen.insert(local.clone()));
    Ok(imported)
}

fn decode_m3u(file: &Path, text: &str) -> Imported {
    let parsed = m3u::parse(text);
    let parent = file.parent().unwrap_or_else(|| Path::new("."));
    let name = parsed
        .name
        .or_else(|| {
            file.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Imported playlist".into());
    let mut paths = Vec::new();
    let mut skipped = 0;
    for entry in parsed.entries {
        let raw = PathBuf::from(&entry.path);
        let local = if entry.path.starts_with("//") || entry.path.starts_with(r"\\") {
            None
        } else if raw.is_absolute() {
            Some(raw)
        } else if let Ok(url) = reqwest::Url::parse(&entry.path) {
            // Leave streams and network file URLs to the separate Web Radio feature.
            if url.scheme() == "file" && url.host_str().is_none_or(|host| host == "localhost") {
                url.to_file_path().ok()
            } else {
                None
            }
        } else {
            Some(parent.join(raw))
        };
        if let Some(path) = local {
            paths.push(path);
        } else {
            skipped += 1;
        }
    }
    Imported {
        name,
        paths,
        skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Settings;

    #[test]
    fn old_saved_queues_get_stable_unique_ids_without_losing_tracks() {
        let mut settings: Settings = serde_json::from_str(r#"{"playlists":[["Saved",["one.flac","two.flac"]],{"id":1,"name":"Named","tracks":[]}]}"#).unwrap();
        assert_ne!(settings.playlists[0].id, settings.playlists[1].id);
        assert_eq!(settings.playlists[0].name, "Saved");
        assert_eq!(
            settings.playlists[0].tracks,
            [PathBuf::from("one.flac"), PathBuf::from("two.flac")]
        );
        let old_id = settings.playlists[0].id;
        settings.playlists.remove(0);
        settings.next_playlist_id = old_id + 1;
        let id = settings
            .create_playlist("Later".into(), String::new(), vec![])
            .unwrap();
        let data = serde_json::to_vec(&settings).unwrap();
        let reloaded: Settings = serde_json::from_slice(&data).unwrap();
        assert_eq!(reloaded.playlist(id).unwrap().name, "Later");
        assert!(reloaded.playlist(old_id).is_none());
    }

    #[test]
    fn import_resolves_local_paths_in_order_and_leaves_remote_links_out() {
        let imported = decode_m3u(Path::new("/music/lists/mix.m3u8"),
            "\u{feff}#EXTM3U\n#PLAYLIST:Fixture\n../first.flac\nhttps://example.org/audio\nfile:///music/last%20song.flac\n//server/share.wav");
        assert_eq!(imported.name, "Fixture");
        assert_eq!(
            imported.paths,
            [
                PathBuf::from("/music/lists/../first.flac"),
                PathBuf::from("/music/last song.flac")
            ]
        );
        assert_eq!(imported.skipped, 2);
    }

    #[test]
    fn appending_deduplicates_without_sorting_and_move_checks_bounds() {
        let mut list = Playlist {
            id: 1,
            name: String::new(),
            description: String::new(),
            tracks: vec![PathBuf::from("z")],
            smart: None,
            look: PlaylistLook::default(),
        };
        assert_eq!(list.append(["a", "z", "b", "a"].map(PathBuf::from)), 2);
        assert!(!list.move_track(0, -1));
        assert!(list.move_track(1, 1));
        assert_eq!(list.tracks, ["z", "b", "a"].map(PathBuf::from));
    }

    #[test]
    fn exported_m3u8_can_be_read_back_in_order() {
        let paths = vec![
            PathBuf::from("/Library/Music/z.flac"),
            PathBuf::from("/Library/Music/a song.flac"),
        ];
        let list = Playlist {
            id: 1,
            name: "First\nSecond".into(),
            description: String::new(),
            tracks: paths.clone(),
            smart: None,
            look: PlaylistLook::default(),
        };
        let restored = decode_m3u(Path::new("/tmp/list.m3u8"), &m3u8(&list).unwrap());
        assert_eq!(restored.name, "First Second");
        assert_eq!(restored.paths, paths);
    }

    #[test]
    fn smart_lists_sort_before_applying_the_track_limit() {
        let library = crate::library::Library {
            tracks: [
                ("z", "Zebra", Some(2015)),
                ("a", "Alpha", Some(2025)),
                ("b", "Beta", None),
            ]
            .into_iter()
            .map(|(path, title, year)| crate::library::Track {
                path: PathBuf::from(path),
                title: title.to_owned(),
                year,
                artist: "Fixture".into(),
                album: "Fixture".into(),
                album_artist: "Fixture".into(),
                genres: vec![],
                smart_tags: vec![],
                number: 0,
                disc: 0,
                duration: 0,
                cover: None,
                artist_image: None,
                codec: None,
                sample_rate: None,
                bit_depth: None,
                bitrate_kbps: None,
                channels: None,
            })
            .collect(),
            ..Default::default()
        };
        let old: SmartRule =
            serde_json::from_str(r#"{"field":"Artist","value":"fixture"}"#).unwrap();
        assert_eq!(old.sort, SmartSort::Library);
        assert_eq!(old.matched_count(&library, &[], &Default::default()), 3);
        let sorted = SmartRule {
            sort: SmartSort::Title,
            limit: Some(1),
            ..old
        };
        assert_eq!(
            sorted.materialize(&library, &[], &Default::default()),
            [PathBuf::from("a")]
        );
        assert_eq!(sorted.matched_count(&library, &[], &Default::default()), 1);
    }
}
