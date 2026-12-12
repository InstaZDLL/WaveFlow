use crate::library::Settings;
use anyhow::{anyhow, ensure, Context as _, Result};
use serde::Deserialize;
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering::Relaxed},
    Arc,
};
use waveflow_core::plugin::{
    manifest::{self, Manifest},
    runtime::{self, TrackQuery},
    store, PluginPaths,
};

const REGISTRIES: [&str; 4] = [
    "https://waveflow.app/api/plugins/registry",
    "https://download.waveflow.app/plugins/registry.json",
    "https://raw.githubusercontent.com/InstaZDLL/waveflow-plugins/main/registry.json",
    "https://cdn.jsdelivr.net/gh/InstaZDLL/waveflow-plugins@main/registry.json",
];

#[derive(Clone, Debug, Deserialize)]
pub struct Extension {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Value,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub world: String,
    #[serde(default)]
    pub official: bool,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    asset: Option<String>,
    #[serde(default)]
    download_url: Option<String>,
    #[serde(default)]
    blake3: String,
    #[serde(default)]
    min_app_version: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Permissions {
    pub http: Vec<String>,
    pub storage_read: bool,
    pub storage_state: bool,
    pub library_read_artists: bool,
}

impl Extension {
    pub fn description(&self) -> &str {
        self.description
            .as_str()
            .or_else(|| self.description.get("en")?.as_str())
            .unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct Registry {
    schema_version: u32,
    #[serde(default)]
    plugins: Vec<Extension>,
}

fn supported(registry: Registry) -> Result<Vec<Extension>> {
    ensure!(registry.schema_version == 1, "Unsupported catalogue format");
    Ok(registry.plugins)
}

pub fn fetch() -> Result<Vec<Extension>> {
    let client = super::http()?;
    for endpoint in REGISTRIES {
        if let Ok(plugins) = client
            .get(endpoint)
            .send()
            .map_err(anyhow::Error::from)
            .and_then(|response| super::json(response, 1024 * 1024))
            .and_then(supported)
        {
            return Ok(plugins);
        }
    }
    Err(anyhow!(
        "The WaveFlow extension catalogue is temporarily unavailable."
    ))
}

pub fn paths(settings: &Settings) -> Result<PluginPaths> {
    ensure!(
        !settings.transient,
        "A temporary library cannot install extensions."
    );
    let config = settings
        .path()
        .ok_or_else(|| anyhow!("No configuration directory"))?;
    Ok(PluginPaths::from_app_data(
        &config.with_file_name("extensions"),
    ))
}

pub fn installed(paths: &PluginPaths) -> Vec<Manifest> {
    let Ok(dirs) = std::fs::read_dir(&paths.plugins_root) else {
        return vec![];
    };
    let mut manifests = dirs
        .flatten()
        .filter(|dir| dir.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|dir| {
            let id = dir.file_name().into_string().ok()?;
            if id.starts_with('.') || waveflow_core::plugin::is_bundled_plugin(&id) {
                return None;
            }
            let manifest = Manifest::load_from_path(&paths.manifest_path(&id).ok()?).ok()?;
            (manifest.plugin.id == id && paths.wasm_path(&id).is_ok_and(|path| path.is_file()))
                .then_some(manifest)
        })
        .collect::<Vec<_>>();
    manifests.sort_by(|a, b| a.plugin.name.cmp(&b.plugin.name));
    manifests
}

fn identifier(raw: &str) -> bool {
    !raw.is_empty()
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+'))
        && !matches!(raw, "." | "..")
}

impl Extension {
    pub fn compatible(&self) -> bool {
        // The runtime and registry compatibility track the shared WaveFlow app release.
        fn semver(raw: &str) -> Vec<u32> {
            raw.split('-')
                .next()
                .unwrap_or(raw)
                .split('.')
                .take(3)
                .map(|value| value.parse().unwrap_or_default())
                .collect()
        }
        let base = include_str!("../../../app/tauri.conf.json");
        let release = serde_json::from_str::<Value>(base)
            .ok()
            .and_then(|value| value["version"].as_str().map(str::to_owned))
            .unwrap_or_default();
        self.min_app_version
            .as_deref()
            .is_none_or(|min| semver(&release) >= semver(min))
    }

    fn archives(&self) -> Result<Vec<reqwest::Url>> {
        use waveflow_core::artwork::motion_cache::is_safe_motion_url;
        ensure!(
            identifier(&self.id) && identifier(&self.version),
            "Invalid extension id or version"
        );
        let mirror = format!(
            "https://download.waveflow.app/plugins/{0}/{0}-v{1}.zip",
            self.id, self.version
        );
        let main = if let Some(url) = &self.download_url {
            ensure!(is_safe_motion_url(url), "Invalid archive URL");
            url.clone()
        } else {
            let (owner, repo) = self
                .repo
                .split_once('/')
                .context("Invalid registry repository")?;
            ensure!(
                identifier(owner) && identifier(repo),
                "Invalid registry repository"
            );
            let default = format!("{}-v{}.zip", self.id, self.version);
            let asset = self.asset.as_ref().unwrap_or(&default);
            ensure!(identifier(asset), "Invalid registry archive name");
            format!(
                "https://github.com/{owner}/{repo}/releases/download/v{}/{asset}",
                self.version
            )
        };
        let mut sources = vec![reqwest::Url::parse(&main)?];
        if main != mirror {
            sources.push(reqwest::Url::parse(&mirror)?);
        }
        Ok(sources)
    }

    pub fn can_install(&self) -> bool {
        self.compatible()
            && self.blake3.len() == 64
            && self.blake3.bytes().all(|byte| byte.is_ascii_hexdigit())
            && self.archives().is_ok()
    }
}

pub fn install(paths: &PluginPaths, entry: &Extension, cancel: &AtomicBool) -> Result<()> {
    ensure!(
        entry.can_install(),
        "This extension archive is unavailable for this build"
    );
    ensure!(
        !waveflow_core::plugin::is_bundled_plugin(&entry.id) && entry.id != "release-radar",
        "This extension is built in"
    );
    for url in entry.archives()? {
        ensure!(!cancel.load(Relaxed), "Installation cancelled");
        let result = super::on_network(
            async {
                let (response, _) = super::open(url, None).await?;
                super::read(response, store::MAX_ARCHIVE_BYTES).await
            },
            45,
        );
        if let Ok(bytes) = result {
            ensure!(!cancel.load(Relaxed), "Installation cancelled");
            return Ok(store::install(
                paths,
                &entry.id,
                &bytes,
                &entry.blake3,
                &entry.version,
                &entry.world,
            )?);
        }
    }
    Err(anyhow!("The extension archive could not be downloaded"))
}

pub fn uninstall(paths: &PluginPaths, id: &str) -> Result<()> {
    ensure!(
        !waveflow_core::plugin::is_bundled_plugin(id) && id != "release-radar",
        "This extension is built in"
    );
    // Keep saved extension options in the profile when reinstalling.
    std::fs::remove_dir_all(paths.plugin_dir(id)?)?;
    Ok(())
}

pub fn provides_lyrics(manifest: &Manifest) -> bool {
    matches!(
        manifest.plugin.world.as_str(),
        "waveflow:metadata/v2" | "waveflow:metadata/v3"
    ) && manifest.plugin.provides(manifest::functions::LYRICS)
}

pub fn lyrics(
    paths: PluginPaths,
    providers: Vec<manifest::PluginMetadata>,
    query: TrackQuery,
    cancel: Arc<AtomicBool>,
) -> Option<crate::library::LoadedLyrics> {
    let flag = cancel.clone();
    let runtime = runtime::PluginRuntime::new_with_offline_probe(
        runtime::RuntimeConfig::default(),
        Arc::new(move || flag.load(Relaxed)),
    )
    .ok()?;
    let ticker = runtime.clone();
    let finished = Arc::new(AtomicBool::new(false));
    let done = finished.clone();
    let thread = std::thread::Builder::new()
        .name("waveflow-plugin-epoch".into())
        .spawn(move || {
            while !done.load(Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(10));
                ticker.tick_epoch();
            }
        })
        .ok()?;
    let doc = providers
        .into_iter()
        .take_while(|_| !cancel.load(Relaxed))
        .find_map(|provider| {
            let bundle = if provider.world == "waveflow:metadata/v3" {
                runtime::metadata_v3_lyrics(&runtime, &paths, &provider.id, &query)
            } else {
                runtime::metadata_v2_lyrics(
                    &runtime,
                    &paths,
                    &provider.id,
                    &query.artist,
                    &query.title,
                )
            }
            .ok()
            .flatten()?;
            crate::library::LoadedLyrics::parse(&bundle.primary.content, provider.name).ok()
        });
    finished.store(true, Relaxed);
    let _ = thread.join();
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_checks_schema_and_reads_permissions() {
        let payload = r#"{"schema_version":1,"plugins":[{"id":"test","name":"Test","description":"An extension","permissions":{"http":["waveflow.app"],"library_read_artists":true},"package":"ignored.wasm"}]}"#;
        let parsed = supported(serde_json::from_str(payload).unwrap()).unwrap();
        assert_eq!(parsed[0].description(), "An extension");
        assert_eq!(parsed[0].permissions.http, ["waveflow.app"]);
        assert!(parsed[0].permissions.library_read_artists);
        assert!(!parsed[0].permissions.storage_read);
        assert!(
            supported(serde_json::from_str(r#"{"schema_version":2,"plugins":[]}"#).unwrap())
                .is_err()
        );
    }
}
