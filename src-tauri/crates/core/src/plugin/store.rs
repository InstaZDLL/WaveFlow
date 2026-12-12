//! The same registry archive verifier serves both WaveFlow desktop shells.

use std::{
    io::{Cursor, Read, Seek},
    path::{Component, Path},
};

use super::{
    binfmt::{classify_wasm_binary, WasmBinaryKind},
    manifest::Manifest,
    PluginPaths,
};
use thiserror::Error;

pub const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_WASM_SIZE: usize = 50 * 1024 * 1024;
const MAX_MANIFEST_SIZE: usize = 256 * 1024;

#[derive(Debug, Error)]
pub enum InstallError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
}

pub fn install(
    paths: &PluginPaths,
    id: &str,
    bytes: &[u8],
    expected_blake3: &str,
    version: &str,
    world: &str,
) -> Result<(), InstallError> {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(InstallError::Invalid("Plugin archive is too large".into()));
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    let wasm = member(&mut archive, "plugin.wasm", MAX_WASM_SIZE)?;
    let manifest_bytes = member(&mut archive, "manifest.toml", MAX_MANIFEST_SIZE)?;
    let actual = blake3::hash(&wasm).to_hex();
    if actual.as_str() != expected_blake3 {
        return Err(InstallError::Invalid(format!(
            "blake3 mismatch for {id}: registry pins {expected_blake3}, download is {actual} — refusing"
        )));
    }
    let manifest = std::str::from_utf8(&manifest_bytes)
        .map_err(|error| InstallError::Invalid(error.to_string()))
        .and_then(|text| {
            Manifest::parse(text)
                .map_err(|error| InstallError::Invalid(format!("parse manifest: {error}")))
        })?;
    if (
        &*manifest.plugin.id,
        &*manifest.plugin.version,
        &*manifest.plugin.world,
    ) != (id, version, world)
    {
        return Err(InstallError::Invalid(
            "Plugin manifest does not match registry id, version or world".into(),
        ));
    }
    let kind = classify_wasm_binary(&wasm);
    if kind != WasmBinaryKind::Component {
        return Err(InstallError::Invalid(format!(
            "{id} {version}: plugin.wasm is {kind}, refusing to install — {}",
            kind.load_hint()
        )));
    }
    let destination = paths
        .plugin_dir(id)
        .map_err(|error| InstallError::Invalid(error.to_string()))?;
    std::fs::create_dir_all(&paths.plugins_root)?;
    let transaction = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(&paths.plugins_root)?;
    let staging = transaction.path().join("new");
    std::fs::create_dir(&staging)?;
    std::fs::write(staging.join("manifest.toml"), manifest_bytes)?;
    std::fs::write(staging.join("plugin.wasm"), wasm)?;
    let mut asset_total = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name()?.replace('\\', "/");
        let Some(name) = name.strip_prefix("assets/") else {
            continue;
        };
        let relative = Path::new(name);
        if name.is_empty()
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(InstallError::Invalid("Invalid plugin asset path".into()));
        }
        let target = staging.join("assets").join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        let remaining = MAX_ARCHIVE_BYTES as u64 - asset_total;
        asset_total += std::io::copy(&mut (&mut entry).take(remaining + 1), &mut output)?;
        if asset_total > MAX_ARCHIVE_BYTES as u64 {
            return Err(InstallError::Invalid("Plugin assets are too large".into()));
        }
    }
    let backup = transaction.path().join("previous");
    let had_previous = destination.try_exists()?;
    if had_previous {
        std::fs::rename(&destination, &backup)?;
    }
    if let Err(error) = std::fs::rename(&staging, &destination) {
        if had_previous {
            if let Err(rollback) = std::fs::rename(&backup, &destination) {
                let path = transaction.keep();
                return Err(InstallError::Invalid(format!(
                    "Install failed ({error}); restore from {} ({rollback})",
                    path.display()
                )));
            }
        }
        return Err(error.into());
    }
    Ok(())
}

fn member<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    limit: usize,
) -> Result<Vec<u8>, InstallError> {
    let member = archive
        .by_name(name)
        .map_err(|error| InstallError::Invalid(format!("read {name} from plugin zip: {error}")))?;
    let mut data = Vec::with_capacity(member.size().min(limit as u64) as usize);
    member.take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(InstallError::Invalid(format!(
            "{name} exceeds {limit} bytes — refusing"
        )));
    }
    Ok(data)
}
