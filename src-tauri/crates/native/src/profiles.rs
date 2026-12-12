use anyhow::{ensure, Context as _, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

use crate::{
    library::Settings,
    profile_migration::{history_db::LEGACY_FILE, Import, DATABASE_ENTRY},
    theme::Rgb,
};

#[derive(Clone, Copy)]
pub struct ProfileColor {
    pub id: &'static str,
    pub swatch: Rgb,
    pub bright: Rgb,
}

impl ProfileColor {
    const fn new(id: &'static str, swatch: u32, bright: u32) -> Self {
        const fn rgb(value: u32) -> Rgb {
            Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
        }
        Self {
            id,
            swatch: rgb(swatch),
            bright: rgb(bright),
        }
    }
}

pub const PROFILE_COLORS: [ProfileColor; 10] = [
    ProfileColor::new("emerald", 0x00bc7d, 0x00d492),
    ProfileColor::new("violet", 0x8e51ff, 0xa684ff),
    ProfileColor::new("sky", 0x00a6f4, 0x00bcff),
    ProfileColor::new("amber", 0xfe9a00, 0xffb900),
    ProfileColor::new("red", 0xfb2c36, 0xff6467),
    ProfileColor::new("indigo", 0x615fff, 0x7c86ff),
    ProfileColor::new("lime", 0x7ccf00, 0x9ae600),
    ProfileColor::new("orange", 0xff6900, 0xff8904),
    ProfileColor::new("rose", 0xff2056, 0xff637e),
    ProfileColor::new("teal", 0x00bba7, 0x00d5be),
];

pub fn color(id: Option<&str>) -> ProfileColor {
    PROFILE_COLORS
        .iter()
        .copied()
        .find(|color| Some(color.id) == id)
        .unwrap_or(PROFILE_COLORS[0])
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Catalogue {
    pub active: u64,
    pub ids: Vec<u64>,
    next_id: u64,
}

impl Default for Catalogue {
    fn default() -> Self {
        Self {
            active: 0,
            ids: vec![0],
            next_id: 1,
        }
    }
}

impl Catalogue {
    fn path() -> Result<PathBuf> {
        Ok(Settings::path_for(0)
            .context("No configuration directory")?
            .with_file_name("profiles.json"))
    }

    pub fn load() -> Result<Self> {
        let bytes = match std::fs::read(Self::path()?) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.into()),
        };
        let mut catalogue: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            catalogue.ids.contains(&catalogue.active)
                && catalogue.ids.iter().all(|&id| id < catalogue.next_id),
            "Invalid profile catalogue"
        );
        catalogue.mark_active(catalogue.active);
        Ok(catalogue)
    }

    fn mark_active(&mut self, id: u64) {
        self.ids.retain(|&other| other != id);
        self.ids.insert(0, id);
        self.active = id;
    }

    fn save(&self) -> Result<()> {
        let path = Self::path()?;
        std::fs::create_dir_all(path.parent().context("Invalid configuration directory")?)?;
        waveflow_core::atomic_write::write_bytes(&path, &serde_json::to_vec(self)?)?;
        Ok(())
    }

    pub fn activate(&self, id: u64, current: &Settings) -> Result<Settings> {
        ensure!(self.ids.contains(&id), "Profile no longer exists");
        let settings = Settings::read_profile(id)?;
        current.save()?;
        let mut next = self.clone();
        next.mark_active(id);
        next.save()?;
        Ok(settings)
    }

    pub fn create(&self, name: &str, color_id: &str, current: &Settings) -> Result<Settings> {
        let name = name.trim();
        ensure!(!name.is_empty(), "Enter a profile name");
        ensure!(
            !self.ids.iter().any(|&id| {
                Settings::read_profile(id)
                    .is_ok_and(|profile| profile.name().eq_ignore_ascii_case(name))
            }),
            "This profile name is already in use"
        );
        let mut next = self.clone();
        let id = next.next_id;
        next.next_id = id.checked_add(1).context("No profile IDs left")?;
        next.mark_active(id);
        let settings = Settings {
            profile_id: id,
            profile_name: Some(name.to_owned()),
            profile_color_id: Some(color(Some(color_id)).id.to_owned()),
            theme: current.theme.clone(),
            accent_palette: current.accent_palette.clone(),
            offline: current.offline,
            ..Default::default()
        };
        current.save()?;
        settings.save()?;
        next.save()?;
        Ok(settings)
    }

    pub fn delete(&mut self, id: u64) -> Result<()> {
        ensure!(
            id != self.active && self.ids.contains(&id),
            "Choose an inactive profile"
        );
        let path = Settings::path_for(id).context("No configuration directory")?;
        let mut next = self.clone();
        next.ids.retain(|&other| other != id);
        next.save()?;
        *self = next;
        // Profile zero comes from the original single-profile release. Its
        // parent also holds the catalogue and the other profiles.
        if id == 0 {
            remove_if_present(std::fs::remove_file(&path))?;
            remove_if_present(std::fs::remove_file(path.with_file_name(LEGACY_FILE)))?;
            for suffix in ["", "-journal", "-wal", "-shm"] {
                remove_if_present(std::fs::remove_file(
                    path.with_file_name(format!("{DATABASE_ENTRY}{suffix}")),
                ))?;
            }
            remove_if_present(std::fs::remove_file(path.with_file_name("avatar.png")))?;
            remove_if_present(std::fs::remove_dir_all(
                path.with_file_name("playlist-covers"),
            ))?;
            remove_if_present(std::fs::remove_dir_all(path.with_file_name("extensions")))?;
            remove_if_present(std::fs::remove_dir_all(
                path.with_file_name("podcast-audio"),
            ))?;
        } else {
            remove_if_present(std::fs::remove_dir_all(
                path.parent().context("Invalid profile directory")?,
            ))?;
        }
        Ok(())
    }

    /// Publish an import only once its files are all in place. The imported
    /// profile starts inactive, so an already open library stays open.
    pub(crate) fn import_profile(
        mut self,
        mut archive: Import,
        remaps: Vec<(PathBuf, PathBuf)>,
        offline: bool,
    ) -> Result<String> {
        let base = archive.name.trim();
        let base = if base.is_empty() {
            "Imported profile"
        } else {
            base
        };
        let used: Vec<String> = self
            .ids
            .iter()
            .filter_map(|&id| {
                Settings::read_profile(id)
                    .ok()
                    .map(|settings| settings.name().to_owned())
            })
            .collect();
        let mut name = base.to_owned();
        for suffix in 2.. {
            if !used
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&name))
            {
                break;
            }
            name = format!("{base} ({suffix})");
        }
        let (id, directory) = loop {
            let id = self.next_id;
            self.next_id = id.checked_add(1).context("No profile IDs left")?;
            let path = Settings::path_for(id).context("No configuration directory")?;
            let directory = path
                .parent()
                .context("Invalid profile directory")?
                .to_path_buf();
            fs::create_dir_all(directory.parent().context("Invalid profiles directory")?)?;
            match fs::create_dir(&directory) {
                Ok(()) => break (id, directory),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        };

        let published = (|| {
            let database = directory.join("tauri-profile.sqlite");
            fs::copy(archive.database_path(), database)
                .context("Could not retain the source profile database")?;
            let settings = &mut archive.settings;
            settings.profile_id = id;
            settings.profile_name = Some(name.clone());
            settings.offline = offline;
            remap_library(settings, &remaps);
            if let Some(avatar) = archive.avatar.take() {
                let path = directory.join("avatar.png");
                waveflow_core::atomic_write::write_bytes(&path, &avatar)?;
                settings.avatar = Some(path);
            }
            if !archive.covers.is_empty() {
                let covers = directory.join("playlist-covers");
                fs::create_dir(&covers)?;
                for cover in archive.covers {
                    if let Some(playlist) = settings
                        .playlists
                        .iter_mut()
                        .find(|playlist| playlist.id == cover.playlist_id)
                    {
                        let path = covers.join(format!("{}.png", playlist.id));
                        waveflow_core::atomic_write::write_bytes(&path, &cover.png)?;
                        playlist.look.cover = Some(path);
                    }
                }
            }
            for event in &mut archive.history.events {
                event.path = remap_path(&event.path, &remaps);
            }
            for path in &mut archive.history.undated {
                *path = remap_path(path, &remaps);
            }
            waveflow_core::atomic_write::write_bytes(
                &directory.join(LEGACY_FILE),
                &serde_json::to_vec(&archive.history)?,
            )?;
            settings.save()?;
            self.ids.push(id);
            self.save()?;
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = published {
            // Only this operation could have created this directory. Nothing
            // in the catalogue refers to it until the final atomic write.
            let _ = fs::remove_dir_all(&directory);
            return Err(error);
        }
        Ok(name)
    }
}

fn remap_library(settings: &mut Settings, remaps: &[(PathBuf, PathBuf)]) {
    for path in settings
        .folders
        .iter_mut()
        .chain(&mut settings.liked)
        .chain(&mut settings.recent)
    {
        *path = remap_path(path, remaps);
    }
    let mut seen = std::collections::HashSet::new();
    settings.folders.retain(|path| {
        path.is_absolute()
            && !waveflow_core::network_locator::is_locator_path(path)
            && seen.insert(path.clone())
    });
    for playlist in &mut settings.playlists {
        for path in &mut playlist.tracks {
            *path = remap_path(path, remaps);
        }
    }
    settings.ratings = std::mem::take(&mut settings.ratings)
        .into_iter()
        .map(|(path, rating)| (remap_path(&path, remaps), rating))
        .collect();
    settings.moods = std::mem::take(&mut settings.moods)
        .into_iter()
        .map(|(path, moods)| (remap_path(&path, remaps), moods))
        .collect();
    settings.lyrics_overrides = std::mem::take(&mut settings.lyrics_overrides)
        .into_iter()
        .map(|(path, text)| (remap_path(&path, remaps), text))
        .collect();
    let metadata = &mut settings.archive_playlist_metadata;
    metadata.added = std::mem::take(&mut metadata.added)
        .into_iter()
        .map(|(path, added)| (remap_path(&path, remaps), added))
        .collect();
    metadata.folders = remaps.to_vec();
    metadata.analysis = std::mem::take(&mut metadata.analysis)
        .into_iter()
        .map(|(path, analysis)| (remap_path(&path, remaps), analysis))
        .collect();
}

/// Pick the most specific folder a user remapped. Match Windows absolute
/// paths and UNC roots even when the archive is opened on Linux or macOS.
pub(crate) fn remap_path(path: &Path, remaps: &[(PathBuf, PathBuf)]) -> PathBuf {
    remaps
        .iter()
        .filter_map(|(source, destination)| {
            let (depth, tail) = remap_suffix(path, source)?;
            let path = if tail.as_os_str().is_empty() {
                destination.clone()
            } else {
                destination.join(tail)
            };
            Some((depth, path))
        })
        .max_by_key(|(depth, _)| *depth)
        .map_or_else(|| path.to_owned(), |(_, path)| path)
}

fn remap_suffix(path: &Path, root: &Path) -> Option<(usize, PathBuf)> {
    let windows_path = |path: &Path| -> Option<String> {
        let value = path.to_str()?;
        (value.starts_with("\\\\") || value.as_bytes().get(1) == Some(&b':'))
            .then(|| value.replace('\\', "/"))
    };
    if let Some(root) = windows_path(root) {
        let path = windows_path(path)?;
        let root: Vec<_> = root.split('/').filter(|part| !part.is_empty()).collect();
        let path: Vec<_> = path.split('/').filter(|part| !part.is_empty()).collect();
        let (prefix, suffix) = path.split_at_checked(root.len())?;
        if prefix
            .iter()
            .zip(&root)
            .any(|(a, b)| !a.eq_ignore_ascii_case(b))
        {
            return None;
        }
        let mut tail = PathBuf::new();
        for part in suffix {
            // Feed each normal component to PathBuf. Refuse drive prefixes
            // and parent traversal rather than escaping the chosen folder.
            if part.contains(':')
                || !matches!(
                    Path::new(part).components().next(),
                    Some(Component::Normal(_))
                )
            {
                return None;
            }
            tail.push(part);
        }
        return Some((root.len(), tail));
    }
    let tail = path.strip_prefix(root).ok()?;
    if tail
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some((root.components().count(), tail.to_owned()))
}

fn remove_if_present(result: std::io::Result<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remap_preserves_relative_paths_and_uses_the_deepest_folder() {
        let remaps = vec![
            (PathBuf::from("/original"), PathBuf::from("/replacement")),
            (PathBuf::from("/original/Albums"), PathBuf::from("/discs")),
            (PathBuf::from(r"C:\Music"), PathBuf::from("/collection")),
        ];
        for (original, expected) in [
            ("/original", "/replacement"),
            ("/original/Albums/a.flac", "/discs/a.flac"),
            ("/original2/a.flac", "/original2/a.flac"),
            (r"c:\MUSIC\Set\a.flac", "/collection/Set/a.flac"),
            (r"C:\Music\..\other", r"C:\Music\..\other"),
        ] {
            assert_eq!(
                remap_path(Path::new(original), &remaps),
                PathBuf::from(expected)
            );
        }
    }
}
