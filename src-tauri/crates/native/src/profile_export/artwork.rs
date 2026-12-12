use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Cursor, Read as _},
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context as _, Result};
use image::{codecs::jpeg::JpegEncoder, ImageReader, Limits};
use waveflow_core::artwork::{avatar, metadata};

const IMAGE_BYTES: u64 = 24 * 1024 * 1024;
const MAX_SIDE: u32 = 1_200;

pub(super) struct Bundle {
    root: PathBuf,
    files: BTreeMap<String, PathBuf>,
    seen: BTreeMap<(bool, PathBuf), Option<String>>,
    playlist_bytes: usize,
}

impl Bundle {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            files: BTreeMap::new(),
            seen: BTreeMap::new(),
            playlist_bytes: 0,
        }
    }

    pub fn files(&self) -> impl Iterator<Item = (&str, &Path)> {
        self.files
            .iter()
            .map(|(name, path)| (name.as_str(), path.as_path()))
    }

    pub fn add(&mut self, path: Option<&Path>, playlist: bool) -> Result<Option<String>> {
        let Some(path) = path else {
            return Ok(None);
        };
        let key = (playlist, path.to_owned());
        if let Some(hash) = self.seen.get(&key) {
            return Ok(hash.clone());
        }
        let Some(bytes) = normalise(path)? else {
            self.seen.insert(key, None);
            return Ok(None);
        };
        let directory = if playlist {
            "metadata_artwork"
        } else {
            "artwork"
        };
        let folder = self.root.join(directory);
        fs::create_dir_all(&folder)?;
        let hash =
            metadata::store_bytes(&bytes, &folder, false).context("Could not stage artwork")?;
        let name = format!("{directory}/{hash}.jpg");
        if playlist && !self.files.contains_key(&name) {
            self.playlist_bytes += bytes.len();
            ensure!(
                self.playlist_bytes <= crate::profile_migration::MAX_COVERS_BYTES,
                "The playlist covers are too large for a portable profile"
            );
        }
        self.files
            .insert(name, metadata::path_for_hash(&folder, &hash));
        self.seen.insert(key, Some(hash.clone()));
        Ok(Some(hash))
    }
}

pub(super) fn avatar(path: Option<&Path>) -> Result<Option<Vec<u8>>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let Some(bytes) = read_image(path, avatar::MAX_AVATAR_SOURCE_BYTES)? else {
        return Ok(None);
    };
    Ok(Some(
        avatar::normalize_avatar(&bytes).context("Could not encode the profile picture")?,
    ))
}

fn read_image(path: &Path, max_bytes: u64) -> io::Result<Option<Vec<u8>>> {
    let metadata = match path.metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.len() > max_bytes {
        return Ok(None);
    }
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= max_bytes).then_some(bytes))
}

fn normalise(path: &Path) -> Result<Option<Vec<u8>>> {
    let Some(bytes) = read_image(path, IMAGE_BYTES)? else {
        return Ok(None);
    };
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(10_000);
    limits.max_image_height = Some(10_000);
    limits.max_alloc = Some(192 * 1024 * 1024);
    reader.limits(limits);
    let Ok(image) = reader.decode() else {
        return Ok(None);
    };
    let image = if image.width() > MAX_SIDE || image.height() > MAX_SIDE {
        image.thumbnail(MAX_SIDE, MAX_SIDE)
    } else {
        image
    };
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 87).encode_image(&image.to_rgb8())?;
    Ok(Some(jpeg))
}
