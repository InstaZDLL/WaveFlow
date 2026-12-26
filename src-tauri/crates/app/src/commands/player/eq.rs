//! The equalizer: its snapshot, its bands and presets, and their persistence.

use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::RwLock;
use waveflow_core::parametric_eq::{
    self, chain,
    text::{self, SkippedLine},
    EqProfile, ParametricEq,
};

use crate::{
    audio::{eq::EqShared, AudioEngine},
    error::{AppError, AppResult, ShownKind},
    state::{lease_profile, ActiveProfile, AppState},
};

use super::*;

// ─── Equalizer ──────────────────────────────────────────────────────

/// Snapshot returned by `player_get_eq` so the Settings view can
/// hydrate the curve + bypass + preset dropdown without three
/// round-trips. Also broadcast verbatim on `player:eq` after every
/// mutation so the popup + Settings stay in sync when both are open
/// (issue #166 — turning the EQ on from the player-bar popup left the
/// Settings card showing "off" until it was re-mounted).
#[derive(Debug, Clone, serde::Serialize)]
pub struct EqSnapshot {
    pub enabled: bool,
    pub bands_db: Vec<f32>,
    pub band_freqs: Vec<f32>,
    pub max_gain_db: f32,
    pub presets: Vec<EqPresetEntry>,
    /// Whether the parametric filters play in place of the six bands.
    pub advanced: bool,
    pub parametric: ParametricEq,
    /// The parametric settings the user named.
    pub profiles: Vec<EqProfile>,
    pub limits: ParametricLimits,
}

/// The bounds of a parametric setting, `[low, high]`, for the editor's
/// fields.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct ParametricLimits {
    pub filters: usize,
    pub freq_hz: (f64, f64),
    pub gain_db: (f64, f64),
    pub q: (f64, f64),
    pub preamp_db: (f64, f64),
    pub profiles: usize,
}

const LIMITS: ParametricLimits = ParametricLimits {
    filters: parametric_eq::MAX_FILTERS,
    freq_hz: parametric_eq::FREQ_HZ,
    gain_db: parametric_eq::GAIN_DB,
    q: parametric_eq::Q,
    preamp_db: parametric_eq::PREAMP_DB,
    profiles: MAX_PROFILES,
};

#[derive(Debug, Clone, serde::Serialize)]
pub struct EqPresetEntry {
    pub key: String,
    pub gains: Vec<f32>,
}

/// Build the same payload `player_get_eq` returns so the setters can
/// emit it on `player:eq`. Reading is atomic loads and two pointers, so
/// taking a fresh snapshot per mutation is cheap.
fn build_eq_snapshot(engine: &AudioEngine) -> EqSnapshot {
    let eq = &engine.shared().eq;
    let presets = crate::audio::eq::PRESETS
        .iter()
        .map(|(k, g)| EqPresetEntry {
            key: (*k).to_string(),
            gains: g.to_vec(),
        })
        .collect();
    EqSnapshot {
        enabled: eq.is_enabled(),
        bands_db: eq.read_bands_db().to_vec(),
        band_freqs: crate::audio::eq::BAND_FREQS.to_vec(),
        max_gain_db: crate::audio::eq::MAX_GAIN_DB,
        presets,
        advanced: eq.is_advanced(),
        parametric: (*eq.parametric()).clone(),
        profiles: eq.profiles().to_vec(),
        limits: LIMITS,
    }
}

/// Fire `player:eq` so every mounted EQ surface (Settings card +
/// player-bar popup) refreshes from the same snapshot. Errors are
/// silently dropped — emit only fails when the app is shutting down,
/// at which point a stale UI is irrelevant.
///
/// One at a time, the snapshot taken in the same turn: of two changes at
/// once, the last one sent holds both.
fn emit_eq(app: &AppHandle, engine: &AudioEngine) {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = app.emit("player:eq", build_eq_snapshot(engine));
}

#[tauri::command]
pub async fn player_get_eq(engine: tauri::State<'_, Arc<AudioEngine>>) -> AppResult<EqSnapshot> {
    Ok(build_eq_snapshot(&engine))
}

#[tauri::command]
pub async fn player_set_eq_enabled(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    enabled: bool,
) -> AppResult<()> {
    let previous = EqState::capture(engine.shared());
    engine.shared().eq.set_enabled(enabled);
    commit_eq(&app, &state, &engine, previous).await
}

#[tauri::command]
pub async fn player_set_eq_band(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    index: usize,
    gain_db: f32,
) -> AppResult<()> {
    let previous = EqState::capture(engine.shared());
    engine.shared().eq.set_band_db(index, gain_db);
    commit_eq(&app, &state, &engine, previous).await
}

#[tauri::command]
pub async fn player_set_eq_preset(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    preset_key: String,
) -> AppResult<()> {
    let Some(gains) = crate::audio::eq::preset_gains(&preset_key) else {
        return Err(AppError::Other(format!("unknown EQ preset: {preset_key}")));
    };
    let previous = EqState::capture(engine.shared());
    engine.shared().eq.set_all_bands_db(&gains);
    commit_eq(&app, &state, &engine, previous).await
}

/// The EQ as it was before a change, to put back if the change cannot
/// be saved.
struct EqState {
    enabled: bool,
    bands: Vec<f32>,
}

impl EqState {
    fn capture(shared: &crate::audio::state::SharedPlayback) -> Self {
        Self {
            enabled: shared.eq.is_enabled(),
            bands: shared.eq.read_bands_db().to_vec(),
        }
    }
}

/// Save an EQ change the engine has just applied, then tell every EQ
/// surface. The engine goes first here, unlike the other settings, because
/// it is what turns a preset into its six gains; so a change the database
/// refuses is undone in the engine instead, and the `player:eq` that
/// follows brings the controls back to it along with the error.
async fn commit_eq(
    app: &AppHandle,
    state: &AppState,
    engine: &AudioEngine,
    previous: EqState,
) -> AppResult<()> {
    let saved = persist_eq(state, engine.shared()).await;
    if saved.is_err() {
        let eq = &engine.shared().eq;
        eq.set_all_bands_db(&previous.bands);
        eq.set_enabled(previous.enabled);
    }
    emit_eq(app, engine);
    saved
}

/// Persist the EQ snapshot under two keys: `audio.eq_enabled` (bool)
/// and `audio.eq_bands` (JSON array of f32). Splitting the bypass
/// from the bands lets the user toggle the EQ off without losing
/// their custom curve.
async fn persist_eq(
    state: &AppState,
    shared: &crate::audio::state::SharedPlayback,
) -> AppResult<()> {
    let Ok(pool) = state.require_profile_pool().await else {
        return Ok(());
    };
    let enabled = shared.eq.is_enabled();
    let bands = shared.eq.read_bands_db();
    let bands_json = serde_json::to_string(&bands.to_vec()).unwrap_or_else(|_| "[]".into());
    persist_setting(
        &pool,
        "audio.eq_enabled",
        if enabled { "true" } else { "false" },
        SettingType::Bool,
    )
    .await?;
    persist_setting(&pool, "audio.eq_bands", &bands_json, SettingType::Json).await
}

// ─── Advanced equalizer ─────────────────────────────────────────────

/// The parametric setting, as [`ParametricEq`] in JSON.
pub(super) const KEY_PARAMETRIC: &str = "audio.eq_parametric";
/// Whether it plays in place of the six bands. Off by default.
pub(super) const KEY_ADVANCED: &str = "audio.eq_advanced";
/// The settings the user named, an array of [`EqProfile`].
pub(super) const KEY_PROFILES: &str = "audio.eq_profiles";

/// The most named settings kept: they travel in every `player:eq`.
const MAX_PROFILES: usize = 50;
/// The longest name, in characters.
const MAX_PROFILE_NAME: usize = 60;

/// Held by an edit of the named settings from its read of the list to the
/// write of it, so that of two at once neither is lost.
static PROFILE_EDITS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn json<T: Serialize>(value: &T) -> AppResult<String> {
    serde_json::to_string(value).map_err(|err| AppError::Other(format!("eq json: {err}")))
}

/// Let the parametric filters take the place of the six bands, or give it
/// back. Neither setting is touched.
#[tauri::command]
pub async fn player_set_eq_advanced(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    advanced: bool,
    expected_profile_id: Option<i64>,
) -> AppResult<()> {
    save_then_apply(
        &state.profile,
        expected_profile_id,
        &[bool_row(KEY_ADVANCED, advanced)],
        || {
            engine.shared().eq.set_advanced(advanced);
            Ok(())
        },
    )
    .await?;
    emit_eq(&app, &engine);
    Ok(())
}

/// Replace the whole parametric setting.
#[tauri::command]
pub async fn player_set_parametric_eq(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    setting: ParametricEq,
    expected_profile_id: Option<i64>,
) -> AppResult<()> {
    let setting = setting.sanitized();
    save_then_apply(
        &state.profile,
        expected_profile_id,
        &[(KEY_PARAMETRIC, json(&setting)?, SettingType::Json)],
        || {
            engine.shared().eq.set_parametric(setting);
            Ok(())
        },
    )
    .await?;
    emit_eq(&app, &engine);
    Ok(())
}

/// What `setting` does at the rate of the output, for the editor to draw.
/// The very filters the decoder runs, so the curve cannot disagree with
/// what is heard.
#[tauri::command]
pub async fn player_eq_response(
    engine: tauri::State<'_, Arc<AudioEngine>>,
    setting: ParametricEq,
) -> AppResult<chain::Response> {
    Ok(chain::response(&setting.sanitized(), output_rate(&engine)))
}

/// The rate the output runs at; a usual one before the first is opened.
fn output_rate(engine: &AudioEngine) -> f64 {
    match engine
        .shared()
        .sample_rate
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        0 => 48_000.0,
        rate => f64::from(rate),
    }
}

/// `name` as it is kept: one line, and not too long. `None` when nothing is
/// left of it.
fn profile_name(name: &str) -> Option<String> {
    let name: String = name
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_PROFILE_NAME)
        .collect();
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_string())
}

/// Profiles as they are kept, from a stored row: names and settings brought
/// into bounds.
pub(super) fn stored_profiles(raw: &str) -> Vec<EqProfile> {
    serde_json::from_str::<Vec<EqProfile>>(raw)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| {
            Some(EqProfile {
                name: profile_name(&p.name)?,
                setting: p.setting.sanitized(),
            })
        })
        .take(MAX_PROFILES)
        .collect()
}

/// `profiles` with `setting` under `name`, in place of the one of that name
/// if there is one. `None` when there is no room for another.
fn with_profile(
    profiles: &[EqProfile],
    name: String,
    setting: ParametricEq,
) -> Option<Vec<EqProfile>> {
    let mut profiles = profiles.to_vec();
    if let Some(same) = profiles.iter_mut().find(|p| p.name == name) {
        same.setting = setting;
    } else if profiles.len() < MAX_PROFILES {
        profiles.push(EqProfile { name, setting });
    } else {
        return None;
    }
    Some(profiles)
}

/// Change the named settings of the profile, and have the engine hold them.
///
/// They are read from their row, not from the engine: a restore that read
/// the row before the last edit puts the list of before it back there, and
/// the setting just named would be lost with the next one.
pub(super) async fn edit_profiles(
    slot: &RwLock<Option<ActiveProfile>>,
    eq: &EqShared,
    expected_profile_id: Option<i64>,
    edit: impl FnOnce(Vec<EqProfile>) -> AppResult<Vec<EqProfile>>,
) -> AppResult<()> {
    let _turn = PROFILE_EDITS.lock().await;
    let (kept, profile_id) = match lease_profile(slot, expected_profile_id).await {
        Ok((pool, id)) => {
            // An error is one here, not an empty list: it would be saved.
            let row: Option<String> =
                sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = ?")
                    .bind(KEY_PROFILES)
                    .fetch_optional(&*pool)
                    .await?;
            (stored_profiles(row.as_deref().unwrap_or("[]")), Some(id))
        }
        Err(AppError::NoActiveProfile) => (eq.profiles().to_vec(), None),
        Err(err) => return Err(err),
    };
    let profiles = edit(kept)?;
    save_then_apply(
        slot,
        profile_id,
        &[(KEY_PROFILES, json(&profiles)?, SettingType::Json)],
        || {
            eq.set_profiles(profiles);
            Ok(())
        },
    )
    .await
}

/// Keep a setting under a name.
#[tauri::command]
pub async fn player_save_eq_profile(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    name: String,
    setting: ParametricEq,
    expected_profile_id: Option<i64>,
) -> AppResult<()> {
    // The field does not submit an empty name, nor the button a list that
    // is full.
    let name =
        profile_name(&name).ok_or_else(|| AppError::Other("eq profile: empty name".into()))?;
    edit_profiles(
        &state.profile,
        &engine.shared().eq,
        expected_profile_id,
        |kept| {
            with_profile(&kept, name, setting.sanitized())
                .ok_or_else(|| AppError::Other("eq profile: list full".into()))
        },
    )
    .await?;
    emit_eq(&app, &engine);
    Ok(())
}

/// Forget the setting kept under a name. The one playing stays as it is.
#[tauri::command]
pub async fn player_delete_eq_profile(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    name: String,
    expected_profile_id: Option<i64>,
) -> AppResult<()> {
    edit_profiles(
        &state.profile,
        &engine.shared().eq,
        expected_profile_id,
        |mut kept| {
            kept.retain(|p| p.name != name);
            Ok(kept)
        },
    )
    .await?;
    emit_eq(&app, &engine);
    Ok(())
}

/// What a file holds, for the editor to take and to report on.
#[derive(Debug, Clone, Serialize)]
pub struct EqImport {
    pub setting: ParametricEq,
    /// The file's name without its extension, for the profile's name.
    pub name: Option<String>,
    pub skipped_count: usize,
    pub skipped: Vec<SkippedLine>,
}

/// Read a setting in the Equalizer APO / AutoEQ text format. Nothing is
/// applied: the editor does, as one more change of the user's.
#[tauri::command]
pub async fn player_read_eq_file(path: String) -> AppResult<EqImport> {
    tokio::task::spawn_blocking(move || read_eq_file(Path::new(&path)))
        .await
        .map_err(|err| AppError::Other(format!("eq file join: {err}")))?
}

/// Whether `path` names a text file, the only kind read or written here.
fn is_text(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("txt"))
}

fn read_eq_file(path: &Path) -> AppResult<EqImport> {
    let nothing = || {
        AppError::shown(
            ShownKind::EqFileNoFilter,
            "no filter this equalizer can use in this file",
        )
    };
    // The path comes from the webview: a text file and nothing else, by its
    // own name as by the one of what it leads to, and never a pipe or a
    // device, which would block.
    let target = std::fs::canonicalize(path)?;
    if !is_text(path) || !is_text(&target) || !std::fs::metadata(&target)?.is_file() {
        return Err(nothing());
    }
    // Bounded by the read itself, not by the reported length.
    let mut bytes = Vec::new();
    std::fs::File::open(&target)?
        .take(text::MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > text::MAX_BYTES {
        let max = crate::commands::media_file::human_bytes(text::MAX_BYTES as u64);
        return Err(AppError::shown(
            ShownKind::FileTooLarge,
            format!("file too large (max {max})"),
        )
        .with_param("max", max));
    }
    let file = text::parse(&waveflow_core::text_encoding::decode(&bytes));
    if file.setting.filters.is_empty() {
        return Err(nothing());
    }
    Ok(EqImport {
        setting: file.setting,
        name: path
            .file_stem()
            .and_then(|stem| profile_name(&stem.to_string_lossy())),
        skipped_count: file.skipped_count,
        skipped: file.skipped,
    })
}

/// Where an export to `path` goes: a text file and nothing else, since the
/// path comes from the webview as the one of an import does.
///
/// A name typed without the extension, which some save dialogs return as it
/// is, gets it; but not over a file that is there, which the dialog did not
/// ask about.
fn export_target(path: &Path) -> AppResult<PathBuf> {
    let refused = |why: &str| Err(AppError::Other(format!("eq file: {why}")));
    // The colon would name a stream inside another file on Windows.
    let named = path
        .file_name()
        .is_some_and(|name| !cfg!(windows) || !name.to_string_lossy().contains(':'));
    if !path.is_absolute() || !named {
        return refused("not a file to write to");
    }
    let mut target = path.to_path_buf();
    if !is_text(path) {
        target.as_mut_os_string().push(".txt");
        if target.symlink_metadata().is_ok() {
            return refused("this file already exists");
        }
    }
    // The write replaces a link rather than following it; anything else
    // that is no file is left alone.
    match target.symlink_metadata() {
        Ok(meta) if !meta.is_file() && !meta.is_symlink() => refused("not a file to write to"),
        _ => Ok(target),
    }
}

/// Write a setting in the same format, with the preamp in force.
#[tauri::command]
pub async fn player_write_eq_file(
    engine: tauri::State<'_, Arc<AudioEngine>>,
    path: String,
    setting: ParametricEq,
) -> AppResult<()> {
    let setting = setting.sanitized();
    let preamp_db = chain::response(&setting, output_rate(&engine)).preamp_db;
    let document = text::write(&setting, preamp_db);
    tokio::task::spawn_blocking(move || {
        let target = export_target(Path::new(&path))?;
        waveflow_core::atomic_write::write_bytes(&target, document.as_bytes())
            .map_err(|err| AppError::Other(format!("eq file write: {err}")))
    })
    .await
    .map_err(|err| AppError::Other(format!("eq file join: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "Preamp: -6 dB\nFilter 1: ON PK Fc 100 Hz Gain 3 dB Q 1\nCopy: L=R\n";

    #[test]
    fn a_file_is_read_with_its_name_and_what_it_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("My  Headphones ParametricEQ.TXT");
        std::fs::write(&path, FILE).unwrap();
        let read = read_eq_file(&path).unwrap();
        assert_eq!(read.name.as_deref(), Some("My Headphones ParametricEQ"));
        assert_eq!(read.setting.filters.len(), 1);
        assert_eq!(read.skipped_count, 1);
        assert_eq!(read.skipped[0].number, 3);
    }

    /// Notepad's "Unicode".
    #[test]
    fn a_file_in_utf_16_is_read_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("eq.txt");
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(FILE.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(read_eq_file(&path).unwrap().setting.filters.len(), 1);
    }

    #[test]
    fn a_file_that_is_no_preset_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let kind = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            serde_json::to_value(read_eq_file(&path).unwrap_err()).unwrap()["kind"].clone()
        };
        assert_eq!(kind("empty.txt", b""), "eq_file_no_filter");
        assert_eq!(kind("noise.txt", &[0xff; 5000]), "eq_file_no_filter");
        assert_eq!(kind("eq.db", FILE.as_bytes()), "eq_file_no_filter");
        assert_eq!(
            kind("huge.txt", &vec![b'#'; text::MAX_BYTES + 1]),
            "file_too_large"
        );
        std::fs::create_dir(dir.path().join("folder.txt")).unwrap();
        assert!(read_eq_file(&dir.path().join("folder.txt")).is_err());
        assert!(read_eq_file(&dir.path().join("missing.txt")).is_err());
    }

    #[test]
    fn an_export_writes_a_text_file_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        assert_eq!(export_target(&at("eq.TXT")).unwrap(), at("eq.TXT"));
        // The dialog asked before it returned a file that is there.
        std::fs::write(at("old.txt"), FILE).unwrap();
        assert_eq!(export_target(&at("old.txt")).unwrap(), at("old.txt"));
        // A name with no extension gets one, and so does one of another
        // kind: no file but a text one can be replaced.
        assert_eq!(export_target(&at("mine 1.5")).unwrap(), at("mine 1.5.txt"));
        assert_eq!(export_target(&at("data.db")).unwrap(), at("data.db.txt"));
        assert!(export_target(&at("old")).is_err());
        std::fs::create_dir(at("folder.txt")).unwrap();
        assert!(export_target(&at("folder.txt")).is_err());
        assert!(export_target(Path::new("eq.txt")).is_err());
        #[cfg(windows)]
        assert!(export_target(&at("app.exe:eq.txt")).is_err());
    }

    #[test]
    fn a_name_is_one_short_line() {
        assert_eq!(profile_name(" \t\n "), None);
        assert_eq!(profile_name(" a \n b\0c ").as_deref(), Some("a b c"));
        assert_eq!(profile_name(&"é".repeat(500)).unwrap().chars().count(), 60);
    }

    #[test]
    fn a_profile_replaces_the_one_of_its_name_and_the_list_has_an_end() {
        let setting = ParametricEq::default();
        let mut other = setting.clone();
        other.preamp.db = -3.0;
        let one = with_profile(&[], "A".into(), setting.clone()).unwrap();
        let again = with_profile(&one, "A".into(), other.clone()).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].setting, other);
        let mut full = Vec::new();
        for i in 0..MAX_PROFILES {
            full = with_profile(&full, i.to_string(), setting.clone()).unwrap();
        }
        assert!(with_profile(&full, "one more".into(), setting.clone()).is_none());
        assert!(with_profile(&full, "7".into(), other).is_some());
    }

    #[test]
    fn stored_profiles_are_brought_into_bounds() {
        assert_eq!(stored_profiles("not json"), vec![]);
        let read = stored_profiles(
            r#"[{"name":" ","setting":{"preamp":{"auto":true,"db":0},"filters":[]}},
                {"name":"B","setting":{"preamp":{"auto":false,"db":900},"filters":[]}}]"#,
        );
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].setting.preamp.db, parametric_eq::PREAMP_DB.1);
    }
}
