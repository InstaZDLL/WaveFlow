//! Write the portable WaveFlow v1 profile format from a GPUI snapshot.

mod artwork;
mod database;
#[cfg(test)]
mod tests;

use std::{
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context as _, Result};
use serde::Serialize;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

use crate::{
    library::{Settings, Track},
    profile_migration::{History, ARCHIVE_VERSION, DATABASE_ENTRY, MAX_DATABASE_BYTES},
};

pub(crate) const NATIVE_EXTRAS: &str = "waveflow_native.portable.v1";

pub(crate) struct Snapshot {
    pub settings: Settings,
    pub tracks: Vec<Track>,
    pub history: History,
}

#[derive(Serialize)]
struct Manifest<'a> {
    archive_version: u32,
    app_version: &'static str,
    profile_name: &'a str,
    source_profile_id: u64,
    exported_at: String,
}

/// Blocking. Build a fresh profile database so there are no foreign triggers,
/// live WAL pages or credentials from a Tauri archive in the exported bytes.
pub(crate) fn write(target: &Path, snapshot: Snapshot) -> Result<()> {
    ensure!(
        target
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("waveflow")),
        "Choose a file name ending in .waveflow"
    );
    ensure!(
        !snapshot.settings.transient,
        "Temporary sessions cannot be exported"
    );
    let work = tempfile::tempdir().context("Could not prepare the profile archive")?;
    let db_path = work.path().join(DATABASE_ENTRY);
    let mut assets = artwork::Bundle::new(work.path());
    let exported_at = chrono::Utc::now();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime
        .block_on(database::write(
            &db_path,
            &snapshot,
            &mut assets,
            exported_at.timestamp_millis(),
        ))
        .context("Could not build the archive database")?;
    ensure!(
        fs::metadata(&db_path)?.len() <= MAX_DATABASE_BYTES,
        "The profile database is too large to export"
    );
    let manifest = Manifest {
        archive_version: ARCHIVE_VERSION,
        app_version: env!("CARGO_PKG_VERSION"),
        profile_name: snapshot.settings.name(),
        source_profile_id: snapshot.settings.profile_id,
        exported_at: exported_at.to_rfc3339(),
    };
    let avatar = artwork::avatar(snapshot.settings.avatar.as_deref())?;
    waveflow_core::atomic_write::write_with(target, |file| -> Result<()> {
        let mut zip = ZipWriter::new(file);
        let stored = SimpleFileOptions::default().unix_permissions(0o600);
        let deflated = stored.compression_method(CompressionMethod::Deflated);
        zip.start_file("manifest.json", deflated)?;
        zip.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
        zip.start_file(
            DATABASE_ENTRY,
            deflated.large_file(fs::metadata(&db_path)?.len() >= u64::from(u32::MAX)),
        )?;
        io::copy(&mut File::open(&db_path)?, &mut zip)?;
        if let Some(bytes) = avatar {
            zip.start_file("avatar.png", stored)?;
            zip.write_all(&bytes)?;
        }
        for (name, path) in assets.files() {
            zip.start_file(name, stored)?;
            io::copy(&mut File::open(path)?, &mut zip)?;
        }
        zip.finish()?;
        Ok(())
    })
    .context("Could not save the WaveFlow profile archive")
}

pub(crate) fn portable_path(path: &Path) -> Result<&str> {
    let path = path
        .to_str()
        .context("A music file or folder name is not valid Unicode")?;
    ensure!(
        crate::profile_migration::local_path(path).is_some(),
        "The profile contains an invalid music path"
    );
    Ok(path)
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct NativeExtras {
    pub recent: Vec<PathBuf>,
    pub undated: Vec<PathBuf>,
    pub lyrics: std::collections::BTreeMap<PathBuf, String>,
    pub colour: Option<String>,
}
