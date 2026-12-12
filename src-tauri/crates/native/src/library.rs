//! The native library reads music directly, leaving Tauri's profile untouched.

use lofty::{
    file::{AudioFile, TaggedFileExt},
    tag::Accessor,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

use crate::playlists::{Playlist, PlaylistId};
use waveflow_core::{lyrics, scanner::extract};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsLocalization {
    #[default]
    Off,
    Romanization,
    Translation,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum LyricsFileChoice {
    Embedded,
    Sidecar(lyrics::Format),
}

pub struct LoadedLyrics {
    pub document: lyrics::Document,
    pub format: lyrics::Format,
    pub source: String,
    pub raw: String,
}

impl LoadedLyrics {
    pub fn parse(text: &str, source: impl Into<String>) -> Result<Self, lyrics::ParseError> {
        let (format, document) = lyrics::parse_any(text)?;
        Ok(Self {
            document,
            format,
            source: source.into(),
            raw: text.to_owned(),
        })
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folders: Vec<PathBuf>,
    pub liked: Vec<PathBuf>,
    pub recent: Vec<PathBuf>,
    #[serde(deserialize_with = "crate::playlists::deserialize")]
    pub playlists: Vec<Playlist>,
    pub next_playlist_id: PlaylistId,
    #[serde(skip_serializing_if = "crate::imported_smart::ArchiveMetadata::is_empty")]
    pub(crate) archive_playlist_metadata: crate::imported_smart::ArchiveMetadata,
    pub theme: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface_language: Option<String>,
    pub accent_palette: Option<String>,
    pub volume: Option<u8>,
    pub single_click_play: bool,
    pub immersive_fullscreen: bool,
    pub immersive_side_panel: Option<bool>,
    pub immersive_spectrum: Option<bool>,
    pub mini_floating: Option<bool>,
    pub lyrics_follow: Option<bool>,
    pub lyrics_localization: LyricsLocalization,
    pub(crate) lyrics_reaction_ms: u16,
    pub(crate) lyrics_overrides: BTreeMap<PathBuf, String>,
    pub(crate) lyrics_files: BTreeMap<PathBuf, LyricsFileChoice>,
    pub avatar: Option<PathBuf>,
    pub offline: bool,
    pub output_device: Option<String>,
    pub playback_speed: Option<f32>,
    pub keep_pitch: Option<bool>,
    pub transpose: i8,
    pub eq_enabled: bool,
    pub eq_preset: String,
    pub profile_name: Option<String>,
    pub profile_color_id: Option<String>,
    pub ratings: BTreeMap<PathBuf, u8>,
    pub moods: BTreeMap<PathBuf, Vec<String>>,
    pub extensions_enabled: BTreeMap<String, bool>,
    pub podcast_channels: Vec<crate::online::podcasts::Channel>,
    #[serde(default = "podcast_country")]
    pub podcast_country: String,
    pub radio_stations: Vec<crate::online::radio::Station>,
    pub radio_favorites: Vec<crate::online::radio::Station>,
    pub radar_releases: Vec<crate::online::radar::Release>,
    pub radar_checked: Option<String>,
    pub radar_pending: Vec<String>,
    #[serde(skip)]
    pub transient: bool,
    #[serde(skip)]
    pub profile_id: u64,
}

pub(crate) fn podcast_country() -> String {
    "CH".into()
}

impl Settings {
    pub fn lyrics(&self, track: &Track) -> Option<LoadedLyrics> {
        self.lyrics_override(&track.path)
            .or_else(|| track.file_lyrics(self.lyrics_files.get(&track.path).copied()))
    }

    pub fn lyrics_override(&self, path: &Path) -> Option<LoadedLyrics> {
        self.lyrics_overrides
            .get(path)
            .and_then(|text| LoadedLyrics::parse(text, "Profile lyrics").ok())
    }

    pub fn set_lyrics_override(
        &mut self,
        path: PathBuf,
        text: Option<String>,
    ) -> anyhow::Result<()> {
        let previous = match text {
            Some(text) => self.lyrics_overrides.insert(path.clone(), text),
            None => self.lyrics_overrides.remove(&path),
        };
        if let Err(error) = self.save() {
            if let Some(previous) = previous {
                self.lyrics_overrides.insert(path, previous);
            } else {
                self.lyrics_overrides.remove(&path);
            }
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn set_lyrics_file(
        &mut self,
        path: PathBuf,
        choice: LyricsFileChoice,
    ) -> anyhow::Result<()> {
        let previous_file = self.lyrics_files.insert(path.clone(), choice);
        let previous_override = self.lyrics_overrides.remove(&path);
        if let Err(error) = self.save() {
            if let Some(previous) = previous_file {
                self.lyrics_files.insert(path.clone(), previous);
            } else {
                self.lyrics_files.remove(&path);
            }
            if let Some(previous) = previous_override {
                self.lyrics_overrides.insert(path, previous);
            }
            return Err(error);
        }
        Ok(())
    }

    pub fn playlist(&self, id: PlaylistId) -> Option<&Playlist> {
        self.playlists.iter().find(|list| list.id == id)
    }

    pub fn playlist_mut(&mut self, id: PlaylistId) -> Option<&mut Playlist> {
        self.playlists.iter_mut().find(|list| list.id == id)
    }

    pub fn create_playlist(
        &mut self,
        name: String,
        description: String,
        tracks: Vec<PathBuf>,
    ) -> anyhow::Result<PlaylistId> {
        let id = self
            .playlists
            .iter()
            .map(|list| list.id.saturating_add(1))
            .max()
            .unwrap_or(1)
            .max(self.next_playlist_id);
        self.next_playlist_id = id
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("No playlist IDs left"))?;
        self.playlists.push(Playlist {
            id,
            name,
            description,
            tracks,
            smart: None,
            look: crate::playlists::PlaylistLook::default(),
        });
        Ok(id)
    }

    pub fn immersive_panel(&self) -> bool {
        self.immersive_side_panel.unwrap_or(true)
    }
    pub fn float_mini(&self) -> bool {
        self.mini_floating.unwrap_or(true)
    }
    pub fn follow_lyrics(&self) -> bool {
        self.lyrics_follow.unwrap_or(true)
    }
    pub fn name(&self) -> &str {
        self.profile_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("Default")
    }

    pub fn avatar_destination(&self) -> Option<PathBuf> {
        Some(self.path()?.with_file_name("avatar.png"))
    }

    pub fn path(&self) -> Option<PathBuf> {
        Self::path_for(self.profile_id)
    }

    pub(crate) fn path_for(profile: u64) -> Option<PathBuf> {
        let root = dirs::config_dir()?.join("waveflow-native");
        Some(if profile == 0 {
            root.join("studio.json")
        } else {
            root.join("profiles")
                .join(profile.to_string())
                .join("studio.json")
        })
    }

    pub fn load() -> Self {
        let id = crate::profiles::Catalogue::load()
            .unwrap_or_default()
            .active;
        Self::read_profile(id).unwrap_or(Self {
            profile_id: id,
            ..Self::default()
        })
    }

    pub fn read_profile(id: u64) -> anyhow::Result<Self> {
        let path =
            Self::path_for(id).ok_or_else(|| anyhow::anyhow!("No configuration directory"))?;
        let mut settings: Self = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if id == 0 && error.kind() == std::io::ErrorKind::NotFound => {
                Self::default()
            }
            Err(error) => return Err(error.into()),
        };
        settings.profile_id = id;
        Ok(settings)
    }

    pub fn save(&self) -> anyhow::Result<()> {
        if !self.transient {
            if let Some(path) = self.path() {
                std::fs::create_dir_all(path.parent().unwrap())?;
                waveflow_core::atomic_write::write_bytes(&path, &serde_json::to_vec(self)?)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genres: Vec<String>,
    pub smart_tags: Vec<(String, String)>,
    pub year: Option<u32>,
    pub number: u32,
    pub disc: u32,
    pub duration: u64,
    pub cover: Option<PathBuf>,
    pub artist_image: Option<PathBuf>,
    pub path: PathBuf,
    pub codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    pub channels: Option<u8>,
}

pub fn credit_names(credit: &str) -> impl Iterator<Item = &str> {
    credit
        .split("; ")
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

pub fn credit_display(credit: &str) -> String {
    credit.replace("; ", ", ")
}

impl Track {
    pub fn artist_display(&self) -> String {
        credit_display(&self.artist)
    }

    pub fn primary_artist(&self) -> &str {
        credit_names(&self.artist).next().unwrap_or(&self.artist)
    }

    pub fn lossless(&self) -> bool {
        matches!(
            self.codec.as_deref(),
            Some("FLAC" | "ALAC" | "WAV" | "AIFF" | "WavPack" | "APE")
        )
    }

    pub(crate) fn file_lyrics(&self, choice: Option<LyricsFileChoice>) -> Option<LoadedLyrics> {
        use crate::lyrics_storage::{extension, read_embedded};

        let embedded = || LoadedLyrics::parse(&read_embedded(&self.path)?, "Embedded lyrics").ok();
        let sidecar = |ext: &str| {
            let text = std::fs::read_to_string(self.path.with_extension(ext)).ok()?;
            LoadedLyrics::parse(&text, "Local lyrics file").ok()
        };
        let preferred = match choice {
            Some(LyricsFileChoice::Embedded) => embedded(),
            Some(LyricsFileChoice::Sidecar(format)) => sidecar(extension(format)),
            None => None,
        };
        preferred
            .or_else(|| {
                ["ttml", "lrc", "srt", "vtt", "txt"]
                    .into_iter()
                    .find_map(sidecar)
            })
            .or_else(embedded)
    }
}

#[derive(Clone, Debug)]
pub struct Album {
    pub first: usize,
    pub tracks: Vec<usize>,
}

#[derive(Default)]
pub struct Library {
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub artists: BTreeMap<String, Vec<usize>>,
    pub(crate) album_by_track: Vec<usize>,
    pub genres: BTreeMap<String, Vec<usize>>,
    pub years: BTreeMap<u32, Vec<usize>>,
    pub rejected: usize,
}

impl Library {
    pub fn scan(folders: &[PathBuf]) -> Self {
        let mut library = Self::default();
        let artwork = dirs::cache_dir().map(|p| p.join("waveflow-native/artwork"));
        let mut paths = folders
            .iter()
            .flat_map(|folder| {
                WalkDir::new(folder)
                    .into_iter()
                    .flatten()
                    .filter(|entry| {
                        entry.file_type().is_file() && extract::is_scannable_audio(entry.path())
                    })
                    .map(|entry| entry.into_path())
            })
            .collect::<Vec<_>>();
        paths.sort_unstable();
        paths.dedup();
        let mut albums: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for path in paths {
            let Some(track) = read_track(path, artwork.as_deref()) else {
                library.rejected += 1;
                continue;
            };
            let id = library.tracks.len();
            albums
                .entry((track.album.clone(), track.album_artist.clone()))
                .or_default()
                .push(id);
            for name in credit_names(&track.artist) {
                library.artists.entry(name.to_owned()).or_default().push(id);
            }
            for genre in &track.genres {
                library.genres.entry(genre.clone()).or_default().push(id);
            }
            if let Some(year) = track.year {
                library.years.entry(year).or_default().push(id);
            }
            library.tracks.push(track);
        }
        library.album_by_track.resize(library.tracks.len(), 0);
        library.albums = albums
            .into_values()
            .enumerate()
            .map(|(album, mut tracks)| {
                tracks.sort_by_key(|&id| (library.tracks[id].disc, library.tracks[id].number));
                for &id in &tracks {
                    library.album_by_track[id] = album;
                }
                Album {
                    first: tracks[0],
                    tracks,
                }
            })
            .collect();
        library
    }

    pub fn album_for(&self, track: usize) -> Option<usize> {
        self.album_by_track.get(track).copied()
    }

    pub fn discography(&self, ids: &[usize]) -> Vec<usize> {
        let mut albums: Vec<_> = ids.iter().filter_map(|&id| self.album_for(id)).collect();
        albums.sort_unstable();
        albums.dedup();
        albums.sort_by_key(|&id| std::cmp::Reverse(self.tracks[self.albums[id].first].year));
        albums
    }

    pub fn artist_tracks(&self, name: &str) -> Vec<usize> {
        self.artists.get(name).cloned().unwrap_or_else(|| {
            self.tracks
                .iter()
                .enumerate()
                .filter_map(|(id, track)| {
                    (track.artist == name || track.album_artist == name).then_some(id)
                })
                .collect()
        })
    }

    pub fn artist_image(&self, name: &str) -> Option<&Path> {
        self.artists.get(name)?.iter().find_map(|&id| {
            let track = self.tracks.get(id)?;
            (track.primary_artist() == name)
                .then_some(track.artist_image.as_deref())
                .flatten()
        })
    }

    pub fn track_at(&self, path: &Path) -> Option<usize> {
        self.tracks
            .binary_search_by(|track| track.path.as_path().cmp(path))
            .ok()
    }

    pub fn matching_paths(&self, paths: &[PathBuf]) -> Vec<usize> {
        paths
            .iter()
            .filter_map(|path| self.track_at(path))
            .collect()
    }
}

fn read_track(path: PathBuf, artwork: Option<&Path>) -> Option<Track> {
    let file = extract::read_tagged_file(&path).ok()?;
    if extract::undecodable_stream(&file.file_type()).is_some() {
        return None;
    }
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let properties = file.properties();
    let dir = path.parent()?;
    let names = std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect::<Vec<_>>();
    let cover = extract::pick_folder_cover(names.iter().map(String::as_str))
        .map(|name| dir.join(name))
        .or_else(|| {
            let cache = artwork?;
            let embedded = extract::extract_cover(tag?, cache)?;
            Some(cache.join(format!("{}.{}", embedded.hash, embedded.format)))
        });
    let artist = tag
        .and_then(extract::extract_artists)
        .unwrap_or_else(|| "Unknown Artist".into());
    let primary = credit_names(&artist)
        .next()
        .unwrap_or(&artist)
        .to_lowercase();
    let artist_image = [Some(dir), dir.parent()]
        .into_iter()
        .flatten()
        .find_map(|dir| extract::find_artist_image_in_dir(dir, &primary));
    Some(Track {
        title: tag
            .and_then(|t| t.title())
            .map(|s| s.into_owned())
            .unwrap_or_else(|| {
                path.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            }),
        album: tag
            .and_then(|t| t.album())
            .map(|s| s.into_owned())
            .unwrap_or_else(|| "Unknown Album".into()),
        album_artist: tag
            .and_then(extract::extract_album_artist)
            .unwrap_or_else(|| artist.clone()),
        artist,
        genres: tag
            .and_then(|t| t.genre())
            .map(|g| waveflow_core::scanner::canonical::split_genres([g.as_ref()]))
            .unwrap_or_default(),
        smart_tags: waveflow_core::scanner::extra_tags::read_concrete_tags_already_checked(&path)
            .map(|tags| tags.extra)
            .unwrap_or_default(),
        year: tag.and_then(|t| t.date()).map(|date| u32::from(date.year)),
        number: tag.and_then(|t| t.track()).unwrap_or(0),
        disc: tag.and_then(|t| t.disk()).unwrap_or(0),
        duration: properties.duration().as_millis() as u64,
        cover,
        artist_image,
        codec: extract::file_type_label(file.file_type()),
        sample_rate: properties.sample_rate(),
        bit_depth: properties.bit_depth(),
        bitrate_kbps: properties.audio_bitrate().filter(|&value| value > 0),
        channels: properties.channels().filter(|&value| value > 0),
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_credits_have_separate_links_but_comma_names_stay_intact() {
        assert_eq!(
            credit_names("Tame Impala; JENNIE").collect::<Vec<_>>(),
            ["Tame Impala", "JENNIE"]
        );
        assert_eq!(
            credit_names("Tyler, The Creator").collect::<Vec<_>>(),
            ["Tyler, The Creator"]
        );
    }

    #[test]
    fn old_settings_can_be_read_with_new_fields() {
        let settings: Settings =
            serde_json::from_str(r#"{"theme":"midnight","volume":35}"#).unwrap();
        assert_eq!(settings.theme, "midnight");
        assert_eq!(settings.volume, Some(35));
        assert!(settings.playlists.is_empty());
        assert!(!settings.transient);
    }

    #[test]
    fn empty_library_does_not_match_missing_files() {
        let library = Library::scan(&[]);
        assert!(library.tracks.is_empty());
        assert!(library
            .matching_paths(&[PathBuf::from("missing.wav")])
            .is_empty());
    }

    #[test]
    fn lyrics_lookup_reads_fresh_sidecar_and_keeps_profile_edit_separate() {
        let dir = tempfile::tempdir().unwrap();
        let track = Track {
            title: "Test".into(),
            artist: String::new(),
            album: String::new(),
            album_artist: String::new(),
            genres: Vec::new(),
            smart_tags: Vec::new(),
            year: None,
            number: 0,
            disc: 0,
            duration: 2000,
            cover: None,
            artist_image: None,
            path: dir.path().join("Test.flac"),
            codec: None,
            sample_rate: None,
            bit_depth: None,
            bitrate_kbps: None,
            channels: None,
        };
        let sidecar = track.path.with_extension("lrc");
        std::fs::write(&sidecar, "[00:00.00]Before").unwrap();
        let mut settings = Settings {
            transient: true,
            ..Default::default()
        };
        assert_eq!(
            settings.lyrics(&track).unwrap().document.lines[0].text(),
            "Before"
        );
        std::fs::write(&sidecar, "[00:00.00]After").unwrap();
        assert_eq!(
            settings.lyrics(&track).unwrap().document.lines[0].text(),
            "After"
        );

        settings
            .set_lyrics_override(track.path.clone(), Some("Edited".into()))
            .unwrap();
        assert_eq!(
            settings.lyrics(&track).unwrap().document.lines[0].text(),
            "Edited"
        );
        assert_eq!(
            std::fs::read_to_string(&sidecar).unwrap(),
            "[00:00.00]After"
        );
        settings
            .set_lyrics_override(track.path.clone(), None)
            .unwrap();
        assert_eq!(
            settings.lyrics(&track).unwrap().document.lines[0].text(),
            "After"
        );
    }
}
