use chrono::Utc;
use tauri::Emitter;

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use waveflow_core::repository::{
    profile::{ProfileDeleteOutcome, ProfileDraft, ProfileRepository},
    sqlite::SqliteProfileRepository,
};

use crate::{
    audio::{AudioCmd, AudioEngine},
    error::{AppError, AppResult},
    paths::AppPaths,
    state::AppState,
};
// `Profile` + `CreateProfileInput` moved to `waveflow_core::domain::profile`
// in the Phase 1.a refactor. Re-exported so existing call sites
// (`crate::commands::profile::Profile`) keep resolving.
pub use waveflow_core::domain::profile::{CreateProfileInput, Profile};

/// A profile as the interface receives it: the row, plus where its
/// picture is on disk when it has one.
///
/// The path is resolved here rather than stored: the row says *whether*
/// there is a picture (`avatar_hash`), the layout says *where*
/// ([`AppPaths::profile_avatar`]). The frontend loads it through the
/// asset protocol, keyed on the hash so a new picture is not served from
/// the webview's cache of the old one.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProfileView {
    #[serde(flatten)]
    pub profile: Profile,
    pub avatar_path: Option<String>,
}

impl ProfileView {
    pub fn new(paths: &AppPaths, profile: Profile) -> Self {
        let avatar_path = profile.avatar_hash.as_ref().map(|_| {
            paths
                .profile_avatar(profile.id)
                .to_string_lossy()
                .into_owned()
        });
        Self {
            profile,
            avatar_path,
        }
    }
}

fn now_millis() -> i64 {
    Utc::now().timestamp_millis()
}

fn profile_repo(state: &AppState) -> SqliteProfileRepository {
    SqliteProfileRepository::new(state.app_db.clone())
}

/// List every profile registered in `app.db`, most-recently-used first.
#[tauri::command]
pub async fn list_profiles(state: tauri::State<'_, AppState>) -> AppResult<Vec<ProfileView>> {
    Ok(profile_repo(&state)
        .list_all()
        .await?
        .into_iter()
        .map(|p| ProfileView::new(&state.paths, p))
        .collect())
}

/// Return the currently active profile (the one whose `data.db` is opened),
/// or `None` if no profile has been activated yet.
#[tauri::command]
pub async fn get_active_profile(
    state: tauri::State<'_, AppState>,
) -> AppResult<Option<ProfileView>> {
    let Some(profile_id) = ({
        let guard = state.profile.read().await;
        guard.as_ref().map(|p| p.profile_id)
    }) else {
        return Ok(None);
    };

    Ok(profile_repo(&state)
        .get(profile_id)
        .await?
        .map(|p| ProfileView::new(&state.paths, p)))
}

/// Create a new profile.
///
/// Steps:
/// 1. Insert the profile row in `app.db`.
/// 2. Materialize `profiles/<id>/` and `profiles/<id>/artwork/`.
/// 3. Open `profiles/<id>/data.db` once to run the initial migration, then
///    close it immediately (the caller can switch to it later via
///    [`switch_profile`]).
#[tauri::command]
pub async fn create_profile(
    state: tauri::State<'_, AppState>,
    input: CreateProfileInput,
) -> AppResult<ProfileView> {
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::Other("profile name cannot be empty".into()));
    }
    let color_id = input.color_id.unwrap_or_else(|| "emerald".to_string());
    let now = now_millis();

    let repo = profile_repo(&state);
    let draft = ProfileDraft {
        name: name.clone(),
        color_id: color_id.clone(),
        // A hash names a picture already stored for *this* profile, which
        // a profile being created cannot have: the picture is set
        // afterwards, through `set_profile_avatar`.
        avatar_hash: None,
        now_ms: now,
    };
    let profile_id = repo.insert(&draft).await?;

    // Wrap every post-insert step that can fail in a single async block,
    // and roll the profile row back if any of them error. Without this,
    // a failure to `mkdir` the profile dir or to open its `data.db`
    // leaves an orphan row in `app.db` that the profile picker would
    // still surface but couldn't activate.
    let rel_dir = AppPaths::profile_rel_dir(profile_id);
    let init = async {
        repo.set_data_dir(profile_id, &rel_dir).await?;
        state.paths.ensure_profile_dirs(profile_id)?;
        let pool =
            crate::db::profile_db::open(&state.paths.profile_db(profile_id), &state.paths.app_db)
                .await?;
        pool.close().await;
        // Phase 1.g.3 — plant the canonical UUID inside the post-insert
        // block so a failure here also rolls the row back. The next
        // drain pass needs this to be non-NULL to inject
        // `profile_canonical_id` into outbound ops.
        crate::db::profile_meta::ensure_canonical_id(&state.app_db, profile_id).await?;
        Ok::<(), AppError>(())
    }
    .await;
    if let Err(init_err) = init {
        if let Err(rollback_err) = sqlx::query("DELETE FROM profile WHERE id = ?")
            .bind(profile_id)
            .execute(&state.app_db)
            .await
        {
            tracing::warn!(
                profile_id,
                ?rollback_err,
                "rollback after failed profile init also failed; orphan row left in app.db"
            );
        }
        let _ = std::fs::remove_dir_all(state.paths.profile_dir(profile_id));
        return Err(init_err);
    }

    Ok(ProfileView {
        avatar_path: None,
        profile: Profile {
            id: profile_id,
            // Single-tenant: the desktop's `profile` table has no
            // `user_id` column. The `0` sentinel is what
            // `#[sqlx(default)]` would hand back from a `SELECT` that
            // omits the column anyway, so writing it explicitly here
            // keeps the round-trip consistent.
            user_id: 0,
            name,
            color_id,
            avatar_hash: None,
            data_dir: rel_dir,
            created_at: now,
            last_used_at: now,
        },
    })
}

/// Switch the active profile. Closes the current profile pool (if any),
/// opens the target profile's pool, and records it as `app.last_profile_id`
/// so the next startup can restore it.
#[tauri::command]
pub async fn switch_profile(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    watcher: tauri::State<'_, Arc<crate::watcher::WatcherManager>>,
    profile_id: i64,
) -> AppResult<ProfileView> {
    // One switch at a time, from the first step to the last, on success
    // and on failure alike. See [`AppState::profile_switch_lock`].
    let _switching = state.profile_switch_lock.clone().lock_owned().await;
    // A WaveSync session's entries are this profile's tracks: it ends here.
    crate::wavesync::profile_changing(&app);

    let repo = profile_repo(&state);
    let profile = repo
        .get(profile_id)
        .await?
        .ok_or(AppError::ProfileNotFound(profile_id))?;

    // Stop playback before swapping the pool — the queue references
    // track IDs from the old profile's database, which would become
    // dangling after the pool swap.
    let _ = engine.send(AudioCmd::Stop);
    engine
        .shared()
        .set_state(crate::audio::state::PlayerState::Idle);
    engine
        .shared()
        .current_track_id
        .store(0, std::sync::atomic::Ordering::Release);
    // The simultaneous outputs are the profile's being left: silent now and
    // closed, before the next profile is there to play anything on them.
    engine.shared().extra_outputs.profile_left();

    // Stop the previous profile's watchers before swapping pools so
    // their next scan can't race a stale pool reference.
    watcher.unwatch_all();

    // A seek held for the restored track of the profile being left (#1129)
    // would otherwise start the new profile's track at that position: it
    // goes in the swap itself, before a Play can read the new profile's
    // resume point, and not after the old pool has drained. None is held
    // from here to the end of the switch, on success and failure alike.
    let _no_seek_holds = engine.close_seek_holds();
    // And the levels the user set up to the swap: one more by the time the
    // settings are restored is the new profile's, and newer than its row.
    let volume_writes = AtomicU64::new(0);
    let on_swap = || {
        engine.drop_held_seek();
        volume_writes.store(*crate::player_actions::volume_writes(), Ordering::Release);
        // Off once more, now that no order can turn them on for the
        // profile being left.
        crate::commands::player::extra_outputs_left_in_swap(&engine.shared().extra_outputs);
    };
    if let Err(err) = state.activate_profile_with(profile_id, on_swap).await {
        // Nothing was swapped: the profile being left is still the
        // active one (a pre-migration copy the user would not go without
        // is one way here), and its folders are watched again.
        if let Ok(pool) = state.require_profile_pool().await {
            if let Err(restore_err) = watcher.restore_from_db(&pool).await {
                tracing::warn!(%restore_err, "watcher restore after a failed profile switch failed");
            }
        }
        return Err(err);
    }

    // The shares of the profile just left went in the swap (#1143); these
    // are the new profile's own. A reload that fails leaves none: its shares
    // read as down until a reload succeeds, never as the last profile's.
    if let Err(err) = crate::netlib::reload_active(&app).await {
        tracing::warn!(%err, "network sources: reload after a profile switch failed");
    }

    // Refresh the DLNA worker for the new profile if it's currently
    // serving — otherwise it keeps exposing the previous profile's
    // library over the LAN, and its pool becomes closed out from
    // under it moments later when `activate_profile` above drops the
    // old one (issue #399). `status().running` reflects the worker's
    // actual state rather than the persisted `dlna.enabled` flag, so
    // this can't accidentally start a server the user turned off.
    // `DlnaServer::start` restarts the whole worker (new listener,
    // new SSDP announce) — there's no lighter "just swap the pool"
    // path, see `dlna::mod`'s `WorkerState::start`.
    if state.dlna.status().await.running {
        match crate::commands::dlna::build_resources(&state).await {
            Ok(resources) => {
                let cfg = crate::dlna::config::load(&state.app_db)
                    .await
                    .unwrap_or_default();
                state.dlna.start(cfg, resources);
            }
            Err(err) => {
                // The worker is still holding the OLD profile's
                // `DlnaResources`, whose pool `activate_profile` above
                // already closed — left running, it would silently
                // fail every `/stream` and `/art` request instead of
                // picking up the new profile. Stop it rather than
                // leave a broken server behind.
                state.dlna.stop();
                tracing::warn!(%err, "DLNA resource refresh after profile switch failed");
            }
        }
    }

    // Re-arm watchers from the new profile's library_folder rows, and
    // restore the new profile's audio settings into the engine's
    // process-wide atomics. The restore belongs here rather than in
    // whichever `player_get_state` the frontend makes next: every
    // getter (`player_get_smart_crossfade`, `player_get_speed`,
    // `player_get_audio_settings`, …) reads those atomics, and nothing
    // orders those reads against that call — a view that re-read first
    // showed the profile we just left (#698).
    // Pinned to the profile this call is switching to (#485): two
    // switches in quick succession must not let the first one's restore
    // land after the second one's, which is the very leak this fixes.
    if let Ok(pool) = state.require_profile_pool_for(Some(profile_id)).await {
        crate::commands::player::restore_profile_audio_settings(
            &state.profile,
            profile_id,
            &pool,
            &engine,
            crate::commands::player::SettingsRestore::Activate {
                volume_writes: volume_writes.load(Ordering::Acquire),
            },
        )
        .await;
        if let Err(err) = watcher.restore_from_db(&pool).await {
            tracing::warn!(%err, "watcher restore after profile switch failed");
        }
        // The profile just opened may hold rows from an older analysis
        // version; nothing else re-measures them until a scan adds a file.
        crate::commands::analysis::maybe_auto_analyze(&app);
        // Same for the enrichment engine, when the opened profile has it on.
        crate::commands::enrichment::maybe_run(&app);
    }

    let now = now_millis();
    repo.touch_last_used(profile_id, now).await?;

    sqlx::query(
        "INSERT INTO app_setting (key, value, value_type, updated_at)
         VALUES ('app.last_profile_id', ?, 'int', ?)
         ON CONFLICT(key) DO UPDATE
            SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(profile_id.to_string())
    .bind(now)
    .execute(&state.app_db)
    .await?;

    Ok(ProfileView::new(
        &state.paths,
        Profile {
            last_used_at: now,
            ..profile
        },
    ))
}

/// Rename an existing profile in place. Trims and validates the new
/// name the same way [`create_profile`] does. Used by the onboarding
/// wizard so the auto-created "Default" profile can be renamed
/// without forcing a full create-then-rescan flow, and is safe to
/// call against the active profile (only `app.db` is touched, the
/// per-profile pool is untouched).
#[tauri::command]
pub async fn rename_profile(
    state: tauri::State<'_, AppState>,
    profile_id: i64,
    name: String,
) -> AppResult<ProfileView> {
    let trimmed = name.trim().to_string();
    if trimmed.is_empty() {
        return Err(AppError::Other("profile name cannot be empty".into()));
    }

    let repo = profile_repo(&state);
    if !repo.rename(profile_id, &trimmed).await? {
        return Err(AppError::ProfileNotFound(profile_id));
    }
    repo.get(profile_id)
        .await?
        .map(|p| ProfileView::new(&state.paths, p))
        .ok_or(AppError::ProfileNotFound(profile_id))
}

/// Close the active profile without activating a new one. Useful for a
/// "logout" flow.
#[tauri::command]
pub async fn deactivate_profile(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    watcher: tauri::State<'_, Arc<crate::watcher::WatcherManager>>,
) -> AppResult<()> {
    // Not in the middle of a switch, which would re-arm watchers on a
    // profile this closes.
    let _switching = state.profile_switch_lock.clone().lock_owned().await;
    crate::wavesync::profile_changing(&app);
    watcher.unwatch_all();
    state.deactivate_profile().await;
    Ok(())
}

/// Permanently delete a profile, its `data.db` and its on-disk artwork.
///
/// Guard rails:
/// - cannot delete the active profile (frontend must `switch_profile` first);
/// - cannot delete the last remaining profile (keeps the app usable).
///
/// After the row is removed, the profile directory is wiped from disk and the
/// `app.last_profile_id` setting is cleared if it pointed to this profile so
/// the next startup falls back to the most-recently-used remaining profile.
#[tauri::command]
pub async fn delete_profile(state: tauri::State<'_, AppState>, profile_id: i64) -> AppResult<()> {
    // Held to the end, so a switch cannot make this profile the active
    // one between the check below and the directory sweep.
    let _switching = state.profile_switch_lock.clone().lock_owned().await;
    let active_id = {
        let guard = state.profile.read().await;
        guard.as_ref().map(|p| p.profile_id)
    };
    if active_id == Some(profile_id) {
        return Err(AppError::Other(
            "cannot delete the active profile; switch to another profile first".into(),
        ));
    }

    // Held across the row removal *and* the directory sweep below.
    // `set_cache_location` takes the same lock, and the two read the
    // same list: it snapshots the profiles to copy, this one deletes
    // one of them. Interleaved, the copy recreates a deleted profile's
    // cache at the destination after the sweep has been past -- and
    // nothing enumerates a deleted profile afterwards, so it would stay
    // there for good. Both are rare and user-driven; serialising them
    // costs nothing anyone can perceive.
    let _serialized = state.cache_move_lock.clone().lock_owned().await;

    let repo = profile_repo(&state);
    match repo.delete_guarded(profile_id).await? {
        ProfileDeleteOutcome::Deleted => {}
        ProfileDeleteOutcome::WasLast => {
            return Err(AppError::Other(
                "cannot delete the last remaining profile".into(),
            ));
        }
        ProfileDeleteOutcome::NotFound => {
            return Err(AppError::ProfileNotFound(profile_id));
        }
    }

    // Clear the last-profile pointer if it referenced the deleted profile so
    // startup doesn't try to reopen a profile that no longer exists.
    sqlx::query(
        "DELETE FROM app_setting
          WHERE key = 'app.last_profile_id' AND value = ?",
    )
    .bind(profile_id.to_string())
    .execute(&state.app_db)
    .await?;

    // The caches can live outside the app-data tree since #619, and
    // `profile_dir` no longer covers them. Removed first and
    // best-effort: a deleted profile's artwork left on another drive is
    // exactly the disk usage the user moved it there to control.
    //
    // Plural, and asked for rather than derived here: a staged move and
    // a fallen-back session both leave a second copy under the
    // *configured* root while the app reads the active one, and after
    // this command nothing can enumerate a deleted profile any more.
    for cache_dir in crate::commands::storage::profile_cache_dirs_elsewhere(&state, profile_id)
        .await
        .into_iter()
        .filter(|dir| dir.exists())
    {
        let for_blocking = cache_dir.clone();
        // Both failures, not only the join: the inner `io::Error` is the
        // one that actually happens (a file held open, a permission),
        // and swallowing it would leave the directory behind with
        // nothing in the log to say why.
        match tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&for_blocking)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {}
            Ok(Err(err)) => tracing::warn!(
                profile_id,
                path = %cache_dir.display(),
                %err,
                "removing the profile's relocated cache directory failed"
            ),
            Err(join_err) => tracing::warn!(
                profile_id,
                path = %cache_dir.display(),
                %join_err,
                "relocated-cache removal task failed; the directory may be partially removed"
            ),
        }
    }

    let dir = state.paths.profile_dir(profile_id);
    if dir.exists() {
        // `remove_dir_all` walks the tree synchronously — on a profile
        // with a populated artwork cache that's enough I/O to noticeably
        // stall the tokio runtime. Push it off to the blocking pool so
        // the command (and every queued sibling) stays responsive.
        let dir_for_blocking = dir.clone();
        let removal =
            tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&dir_for_blocking)).await;
        match removal {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                // The DB row is already gone — log so the user can clean up
                // the stale directory manually, but don't fail the command.
                tracing::warn!(profile_id, path = %dir.display(), %err, "failed to remove profile directory");
            }
            Err(join_err) => {
                tracing::warn!(
                    profile_id,
                    path = %dir.display(),
                    %join_err,
                    "remove_dir_all join failed; directory may have been partially removed"
                );
            }
        }
    }

    Ok(())
}

/// Read a single key from the active profile's `profile_setting` table.
/// Returns `None` when the key is missing — the caller is responsible
/// for falling back to a default. Generic enough to back the UI's sort
/// memory and single-click toggle.
///
/// `expected_profile_id` pins the read to the profile the caller believes
/// is active (issue #485); see [`set_profile_setting`] for why the check
/// has to happen here. Omit it to read from whatever is active.
#[tauri::command]
pub async fn get_profile_setting(
    state: tauri::State<'_, AppState>,
    key: String,
    expected_profile_id: Option<i64>,
) -> AppResult<Option<String>> {
    let pool = state.require_profile_pool_for(expected_profile_id).await?;
    let value: Option<(String,)> =
        sqlx::query_as("SELECT value FROM profile_setting WHERE key = ?")
            .bind(&key)
            .fetch_optional(&*pool)
            .await?;
    Ok(value.map(|(v,)| v))
}

/// Announced after a `profile_setting` write so the *other* windows
/// re-read it. See [`set_profile_setting`].
#[derive(Clone, serde::Serialize)]
pub struct ProfileSettingChanged {
    /// The `profile_setting` key that was written.
    pub key: String,
    /// Label of the window that wrote it, so that window can ignore its
    /// own echo: it has already painted the value optimistically and
    /// told its own consumers through a `window` event.
    pub source: String,
}

/// The event [`set_profile_setting`] emits. The frontend bridge turns it
/// into the `window` event every preference hook already listens on.
pub const PROFILE_SETTING_CHANGED: &str = "profile-setting:changed";

/// Upsert a `profile_setting` row. `value_type` is the typed marker
/// stored alongside the raw string ("bool", "int", "json", ...).
///
/// `expected_profile_id` is the profile the caller believes is active.
/// When set, the write is refused with [`AppError::ProfileChanged`] if a
/// `switch_profile` happened in the meantime, instead of silently landing
/// in the new profile (issue #485). Callers that queue writes behind an
/// await — every preference hook does, to serialize them — must pass it:
/// their own JS-side guard runs before the IPC hop and cannot cover the
/// gap. Omit it for a fresh user action against whatever is active.
///
/// The write then announces itself (issue #741). A preference used to be
/// broadcast with `window.dispatchEvent`, which is per **document**: the
/// mini-player and the desktop-lyrics overlay are separate webviews, so
/// a setting changed in the main window never reached them until they
/// were reopened. The payload carries no profile id on purpose — the
/// read each hook runs in response pins its own `expected_profile_id`,
/// so a switch racing the event is refused one layer down.
#[tauri::command]
pub async fn set_profile_setting(
    app: tauri::AppHandle,
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    key: String,
    value: String,
    value_type: String,
    expected_profile_id: Option<i64>,
) -> AppResult<()> {
    let pool = state.require_profile_pool_for(expected_profile_id).await?;
    sqlx::query(
        r#"
        INSERT INTO profile_setting (key, value, value_type, updated_at)
        VALUES (?, ?, ?, strftime('%s','now')*1000)
        ON CONFLICT(key) DO UPDATE
           SET value = excluded.value,
               value_type = excluded.value_type,
               updated_at = excluded.updated_at
        "#,
    )
    .bind(&key)
    .bind(&value)
    .bind(&value_type)
    .execute(&*pool)
    .await?;
    // Best-effort, like every other emit here: a preference that landed
    // in the database must not be reported as a failed write because a
    // webview could not be told about it.
    let _ = app.emit(
        PROFILE_SETTING_CHANGED,
        ProfileSettingChanged {
            key,
            source: window.label().to_string(),
        },
    );
    Ok(())
}
