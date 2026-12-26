use chrono::Utc;
use serde::Serialize;

use waveflow_core::repository::{
    library::{LibraryDraft, LibraryRepository, LibraryUpdate},
    sqlite::{
        library::{delete_conn, insert_conn, update_conn},
        SqliteLibraryRepository,
    },
};

use crate::{
    commands::scan::{scan_folder_inner, ScanSummary},
    error::{AppError, AppResult},
    state::{AppState, Leased},
    watcher::{apply_toggle, WatcherManager},
};
// `Library` + input DTOs moved to `waveflow_core::domain::library` in the
// Phase 1.a refactor. Re-exported so existing call sites keep resolving.
// `LibraryFolder` moved alongside them in step 5.b.
pub use waveflow_core::domain::library::{
    CreateLibraryInput, Library, LibraryFolder, UpdateLibraryInput,
};

/// Aggregate result returned by `rescan_library` — summed across every
/// registered folder. `folders` is the number of folders walked so the UI
/// can tell the user "3 dossiers, 129 titres rafraîchis".
#[derive(Debug, Serialize, Default)]
pub struct RescanSummary {
    pub library_id: i64,
    pub folders: u32,
    pub scanned: u32,
    pub added: u32,
    pub updated: u32,
    pub skipped: u32,
    /// Files kept out for being shorter than the profile's minimum.
    pub too_short: u32,
    pub errors: u32,
    pub removed: u32,
    pub moved: u32,
    /// Set when a folder scan was stopped from the task bar. The walk
    /// gives up at that point, so the counters describe the folders it
    /// got through, not the library.
    pub cancelled: bool,
}

fn now_millis() -> i64 {
    Utc::now().timestamp_millis()
}

/// Build a library repository over the active profile's pool.
///
/// The repository is wrapped in [`Leased`] so the profile pool stays
/// open for as long as the caller holds it (issue #332) — a repo built
/// from a bare `SqlitePool` clone would let a concurrent profile switch
/// close the pool mid-command.
async fn library_repo(state: &AppState) -> AppResult<Leased<SqliteLibraryRepository>> {
    let (pool, lease) = state.require_profile_pool().await?.into_parts();
    Ok(Leased::new(SqliteLibraryRepository::new(pool), lease))
}

/// List every library in the active profile's database, most-recently-updated
/// first, with track / album / folder counts.
#[tauri::command]
pub async fn list_libraries(state: tauri::State<'_, AppState>) -> AppResult<Vec<Library>> {
    Ok(library_repo(&state).await?.list_all_with_counts().await?)
}

/// How many listening events are attached to the tracks in a folder.
///
/// Feeds the delete confirmation so removing a folder isn't a blind
/// action (issue #367). Since the history now survives the delete and is
/// re-attached on the next scan, the number is there to inform rather
/// than to frighten — the copy that renders it says as much.
#[tauri::command]
pub async fn count_folder_play_events(
    state: tauri::State<'_, AppState>,
    folder_id: i64,
) -> AppResult<i64> {
    let pool = state.require_profile_pool().await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM play_event pe
           JOIN track t ON t.id = pe.track_id
          WHERE t.folder_id = ?",
    )
    .bind(folder_id)
    .fetch_one(&*pool)
    .await?;
    Ok(count)
}

/// Create a new library in the active profile. The UI is expected to follow
/// this call with [`add_folder_to_library`] + scan to actually populate it.
#[tauri::command]
pub async fn create_library(
    state: tauri::State<'_, AppState>,
    input: CreateLibraryInput,
) -> AppResult<Library> {
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::Other("library name cannot be empty".into()));
    }
    let color_id = input.color_id.unwrap_or_else(|| "emerald".to_string());
    let icon_id = input.icon_id.unwrap_or_else(|| "library".to_string());
    let now = now_millis();

    let draft = LibraryDraft {
        name: name.clone(),
        description: input.description.clone(),
        color_id: color_id.clone(),
        icon_id: icon_id.clone(),
        now_ms: now,
    };

    // Atomic write + outbox enqueue. Same shape as `create_playlist`
    // — the library INSERT, canonical-id mapping and outbox row all
    // land in a single tx so a crash mid-create rolls back cleanly.
    let pool = state.require_profile_pool().await?;
    let mut tx = pool.begin().await?;
    let id = insert_conn(&mut tx, &draft).await?;
    let canonical = crate::sync::canonical::ensure_local_library(&mut tx, id).await?;
    let stamp = crate::sync::hooks::enqueue_op_in_tx(
        &mut tx,
        &crate::sync::hooks::PendingOpDraft {
            entity: "library".into(),
            entity_id: canonical,
            field: None,
            op: "insert".into(),
            payload: Some(serde_json::json!({
                "name": name,
                "description": input.description,
                "color_id": color_id,
                "icon_id": icon_id,
            })),
        },
    )
    .await?;
    // Phase B.0a — stamp the library row with the same HLC + origin
    // the queue row carries on the wire + bump the local digest
    // counter. Only fires when `enqueue_op_in_tx` actually wrote
    // (signed-in + Hybrid mode); local-only / signed-out installs
    // leave the row's `payload_hash` NULL until they enable sync.
    // Read the canonical fields BACK from the row (rather than
    // re-using `input` verbatim) so a future normalisation inside
    // `insert_conn` can't silently desync the desktop's hash from
    // what the server computes on the same payload. See
    // `payload::library::fields_from_row` for the rationale.
    if let Some(stamp) = stamp {
        let fields = crate::sync::payload::library::fields_from_row(&mut tx, id)
            .await?
            .ok_or_else(|| {
                AppError::Other(format!("library {id} vanished mid-create transaction"))
            })?;
        crate::sync::payload::library::stamp_in_tx(&mut tx, id, fields, stamp).await?;
    }
    tx.commit().await?;
    state.drain.notify();

    Ok(Library {
        id,
        // Single-tenant: the desktop's `library` table has no
        // `profile_id` column. The `0` sentinel matches what
        // `#[sqlx(default)]` would yield from a SELECT that omits
        // the column anyway, so writing it explicitly keeps the
        // round-trip consistent.
        profile_id: 0,
        name,
        description: input.description,
        color_id,
        icon_id,
        created_at: now,
        updated_at: now,
        track_count: 0,
        album_count: 0,
        artist_count: 0,
        genre_count: 0,
        folder_count: 0,
    })
}

/// Partial update of an existing library. Only the fields present in
/// `input` are written — the others are preserved. Bumps `updated_at` so
/// any listener keyed on that column (e.g. the track/albums views) will
/// auto-refresh.
#[tauri::command]
pub async fn update_library(
    state: tauri::State<'_, AppState>,
    library_id: i64,
    input: UpdateLibraryInput,
) -> AppResult<()> {
    let trimmed_name = input.name.as_ref().map(|s| s.trim().to_string());
    if let Some(name) = &trimmed_name {
        if name.is_empty() {
            return Err(AppError::Other("library name cannot be empty".into()));
        }
    }

    let patch = LibraryUpdate {
        name: trimmed_name.clone(),
        description: input.description.clone(),
        color_id: input.color_id.clone(),
        icon_id: input.icon_id.clone(),
    };

    // Same atomic pattern as `update_playlist`: existence check +
    // write + per-field outbox ops in one tx so a concurrent delete
    // between the legacy pre-tx `exists()` probe and the UPDATE
    // can't slip a stale enqueue past.
    let pool = state.require_profile_pool().await?;
    let mut tx = pool.begin().await?;
    let updated = update_conn(&mut tx, library_id, &patch, now_millis()).await?;
    if !updated {
        return Err(AppError::Other(format!(
            "library {library_id} not found in active profile"
        )));
    }
    let entity_id = crate::sync::canonical::ensure_local_library(&mut tx, library_id).await?;
    // Track the latest stamp returned by the per-field enqueue
    // loop. The desktop emits one `set` op per changed field, but
    // the library row's `payload_hash` reflects its WHOLE post-
    // update state — so we stamp once after the loop with the HLC
    // from the last enqueue. Re-stamping per-field would compute
    // intermediate hashes that the server's apply never sees.
    let mut last_stamp: Option<crate::sync::hooks::EnqueuedStamp> = None;
    for (field, value) in [
        ("name", trimmed_name.map(serde_json::Value::String)),
        (
            "description",
            input.description.map(serde_json::Value::String),
        ),
        ("color_id", input.color_id.map(serde_json::Value::String)),
        ("icon_id", input.icon_id.map(serde_json::Value::String)),
    ] {
        if let Some(value) = value {
            let stamp = crate::sync::hooks::enqueue_op_in_tx(
                &mut tx,
                &crate::sync::hooks::PendingOpDraft {
                    entity: "library".into(),
                    entity_id: entity_id.clone(),
                    field: Some(field.into()),
                    op: "set".into(),
                    payload: Some(serde_json::json!({ "value": value })),
                },
            )
            .await?;
            if stamp.is_some() {
                last_stamp = stamp;
            }
        }
    }
    // Phase B.0a — stamp the row with the post-update full state.
    // Read the row's WHOLE field set back via `fields_from_row`;
    // the user may have edited only a subset, and the canonical
    // fields the hash covers include the unmutated columns too.
    if let Some(stamp) = last_stamp {
        let fields = crate::sync::payload::library::fields_from_row(&mut tx, library_id)
            .await?
            .ok_or_else(|| {
                AppError::Other(format!(
                    "library {library_id} vanished mid-update transaction"
                ))
            })?;
        crate::sync::payload::library::stamp_in_tx(&mut tx, library_id, fields, stamp).await?;
    }
    tx.commit().await?;
    state.drain.notify();
    Ok(())
}

/// Delete a library. The `ON DELETE CASCADE` on `library_folder` and
/// `track` walks the transitive graph (tracks → track_artist / track_genre
/// / lyrics / track_analysis / playlist_track / liked_track / play_event /
/// queue_item / scrobble_queue) so the caller only has to issue the one
/// DELETE and the DB takes care of the rest.
#[tauri::command]
pub async fn delete_library(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    library_id: i64,
) -> AppResult<()> {
    let pool = state.require_profile_pool().await?;
    let mut tx = pool.begin().await?;
    let emptied = touch_playlists_holding(
        &mut tx,
        "SELECT DISTINCT pt.playlist_id FROM playlist_track pt \
         JOIN track t ON t.id = pt.track_id WHERE t.library_id = ?",
        library_id,
    )
    .await?;
    // Resolve canonical BEFORE the DELETE — the row (and its
    // mapping) are gone after.
    let canonical = crate::sync::canonical::canonical_for_local(
        &mut tx,
        crate::sync::canonical::ENTITY_LIBRARY,
        library_id,
    )
    .await?;
    if !delete_conn(&mut tx, library_id).await? {
        return Err(AppError::Other(format!(
            "library {library_id} not found in active profile"
        )));
    }
    let entity_id = if let Some(ref c) = canonical {
        crate::sync::canonical::drop_mapping(&mut tx, crate::sync::canonical::ENTITY_LIBRARY, c)
            .await?;
        c.clone()
    } else {
        library_id.to_string()
    };
    let stamp = crate::sync::hooks::enqueue_op_in_tx(
        &mut tx,
        &crate::sync::hooks::PendingOpDraft {
            entity: "library".into(),
            entity_id,
            field: None,
            op: "delete".into(),
            payload: None,
        },
    )
    .await?;
    // Phase B.0a — the row is gone, so there's no `payload_hash` to
    // recompute; just bump the digest counter so the next digest
    // endpoint hit sees the entity-set has changed.
    if stamp.is_some() {
        crate::sync::payload::bump_digest_in_tx(&mut tx, "library").await?;
    }
    tx.commit().await?;
    state.drain.notify();
    tracing::info!(library_id, "library deleted");
    // The library's tracks left every playlist with their rows, as a
    // removed folder's do: a custom smart playlist at its limit takes the
    // next matches from the libraries that remain.
    crate::commands::smart_playlists::refresh_custom_after_change(&pool, Some(&app)).await;
    announce_playlists(&app, &pool, &emptied).await;
    Ok(())
}

/// The playlists holding at least one of the tracks `sql` selects by
/// `id`, read in the transaction that deletes those tracks, before the
/// delete, and their `updated_at` bumped in it. Their `playlist_track`
/// rows leave by cascade, which nothing else announces: the refresh
/// after it only says which custom smart playlists it rewrote, and a
/// playlist left with fewer tracks or none is not one of them. An open
/// playlist view refetches on its `updated_at`, which the cascade leaves
/// as it was.
pub(crate) async fn touch_playlists_holding(
    tx: &mut sqlx::SqliteConnection,
    sql: &'static str,
    id: i64,
) -> AppResult<Vec<i64>> {
    let playlist_ids: Vec<i64> = sqlx::query_scalar(sql)
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| AppError::Other(format!("list playlists holding the deleted tracks: {e}")))?;
    let now = chrono::Utc::now().timestamp_millis();
    for playlist_id in &playlist_ids {
        sqlx::query("UPDATE playlist SET updated_at = ? WHERE id = ?")
            .bind(now)
            .bind(playlist_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Other(format!("touch playlist {playlist_id}: {e}")))?;
    }
    Ok(playlist_ids)
}

/// Compose again the auto-covers of the playlists [`touch_playlists_holding`]
/// found, then emit `playlist:changed` for each, once the delete has
/// committed, so the sidebar's counts and covers and an open playlist
/// follow it. The refresh of the custom smart playlists recomposes only
/// the ones it rewrote, and one whose rules found nothing to take the
/// deleted tracks' place is not among them, though its first tracks may
/// be gone, or all of them (#1173).
pub(crate) async fn announce_playlists(
    app: &tauri::AppHandle,
    pool: &sqlx::SqlitePool,
    playlist_ids: &[i64],
) {
    use tauri::Emitter;
    if !playlist_ids.is_empty() {
        crate::commands::smart_playlists::regen_covers_of_pool(app, pool, playlist_ids).await;
    }
    for playlist_id in playlist_ids {
        let _ = app.emit(
            crate::commands::playlist_import::EVENT_PLAYLIST_CHANGED,
            *playlist_id,
        );
    }
}

/// Re-scan every folder registered under a library. Folders are processed
/// sequentially — the per-file `(modified, hash)` skip inside
/// [`scan_folder_inner`] keeps re-scans cheap when nothing has changed.
#[tauri::command]
pub async fn rescan_library(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    library_id: i64,
    // Same escape hatch `scan_folder` has carried since issue #366:
    // an external tagger can rewrite tags while preserving the file's
    // mtime (Mp3tag's "preserve modification time" is on by default),
    // and the `(mtime, size)` fast path then skips the file forever.
    // Until this existed the bypass was reachable per folder only, so
    // the library-wide button users actually reach for could never see
    // those edits (issue #457). Opt-in: a deep pass re-hashes and
    // re-reads every file.
    deep: Option<bool>,
) -> AppResult<RescanSummary> {
    let deep = deep.unwrap_or(false);
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    let artwork_dir = state.paths.profile_artwork_dir(profile_id);
    let repo = SqliteLibraryRepository::new(pool.clone());

    let folder_ids = repo.list_folder_ids(library_id).await?;

    let mut total = RescanSummary {
        library_id,
        ..Default::default()
    };

    for folder_id in folder_ids {
        match scan_folder_inner(&pool, &artwork_dir, folder_id, Some(&app), deep).await {
            Ok(summary) => {
                total.folders += 1;
                let ScanSummary {
                    scanned,
                    added,
                    updated,
                    skipped,
                    too_short,
                    errors,
                    removed,
                    moved,
                    cancelled,
                    ..
                } = summary;
                total.scanned += scanned;
                total.added += added;
                total.updated += updated;
                total.skipped += skipped;
                total.too_short += too_short;
                total.errors += errors;
                total.removed += removed;
                total.moved += moved;
                // `cancelled` used to be dropped by the `..` here, and
                // the loop walked on to the next folder. Stopping a
                // library-wide rescan then killed one folder and
                // started the next, so on a library of many folders
                // the button did nothing the user could see.
                if cancelled {
                    total.cancelled = true;
                    break;
                }
            }
            Err(err) => {
                tracing::warn!(folder_id, error = %err, "rescan folder failed");
                total.errors += 1;
            }
        }
    }

    // Bump library.updated_at so the UI (keyed on this field) re-renders
    // the track/album lists, even when individual folder scans noop'd.
    repo.touch_updated_at(library_id, now_millis()).await?;

    // Phase 4.d.0.3: wake the sync drain so the track ops the
    // folder scans enqueued ship immediately. Matches the
    // notify-after-CRUD convention every other command in this
    // file already follows.
    state.drain.notify();

    // Same rule as the import path below and the single-folder scan
    // in `commands/scan/`: a stop is not a cue to start the longest
    // job in the app.
    if total.added > 0 && !total.cancelled {
        crate::commands::analysis::maybe_auto_analyze(&app);
    }
    // After any finished rescan: see `scan::folder::scan_folder`.
    if !total.cancelled {
        crate::commands::enrichment::maybe_run(&app);
    }

    Ok(total)
}

/// Register an absolute filesystem path as a folder of an existing library.
///
/// Returns the `library_folder.id` so the caller can immediately trigger a
/// scan on it. A folder that overlaps one already in any library of the
/// profile -- the same folder, one under it or one holding it -- is refused
/// with [`AppError::FolderOverlap`]: both would claim the tracks they
/// share, and removing either could delete tracks the other still shows.
#[tauri::command]
pub async fn add_folder_to_library(
    state: tauri::State<'_, AppState>,
    library_id: i64,
    path: String,
) -> AppResult<i64> {
    if path.trim().is_empty() {
        return Err(AppError::Other("folder path cannot be empty".into()));
    }
    // A share comes in through `network_source_add`, which knows its source.
    if waveflow_core::network_locator::is_locator(&path) {
        return Err(AppError::Other("not a folder on this machine".into()));
    }
    let repo = library_repo(&state).await?;

    // Validate the library exists to return a precise error rather than a
    // foreign-key constraint failure.
    if !repo.exists(library_id).await? {
        return Err(AppError::Other(format!(
            "library {library_id} does not exist in active profile"
        )));
    }

    let pool = state.require_profile_pool().await?;
    insert_checked_folder(&pool, library_id, &path).await
}

/// Record a library folder after the overlap rule. A share's folder comes
/// through here too: its locator compares by components like any path, and two
/// folders of one share carry the same source id.
pub(crate) async fn insert_checked_folder(
    pool: &sqlx::SqlitePool,
    library_id: i64,
    path: &str,
) -> AppResult<i64> {
    let folders = all_folder_paths(pool).await?;
    if let Some((relation, existing)) = waveflow_core::scanner::folders::overlap(
        std::path::Path::new(path),
        folders.iter().map(|(_, folder)| folder.as_path()),
    ) {
        return Err(AppError::FolderOverlap {
            relation,
            existing: crate::netlib::display_path(&existing),
        });
    }
    Ok(SqliteLibraryRepository::new(pool.clone())
        .insert_folder(library_id, path)
        .await?)
}

/// Every library folder of the profile, in every library.
async fn all_folder_paths(pool: &sqlx::SqlitePool) -> AppResult<Vec<(i64, std::path::PathBuf)>> {
    let rows: Vec<(i64, String)> = sqlx::query_as("SELECT id, path FROM library_folder")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, path)| (id, std::path::PathBuf::from(path)))
        .collect())
}

/// List every folder for a library, with its watch flag. Returned
/// straight from `library_folder` so toggling reflects on next fetch
/// without going through the heavier `list_folders` aggregation.
#[tauri::command]
pub async fn list_library_folders(
    state: tauri::State<'_, AppState>,
    library_id: i64,
) -> AppResult<Vec<LibraryFolder>> {
    Ok(library_repo(&state).await?.list_folders(library_id).await?)
}

/// Add files dropped on the window to a library: copy them into the folder
/// WaveFlow manages under the user's music, then scan it
/// ([`crate::drop_import`] holds the rules). Never registers the folder
/// they came from, which made dropping one file from `Music` add all of it.
///
/// The copy reports in the task status bar and can be stopped there; the
/// scan that follows reports as any scan does.
#[tauri::command]
pub async fn import_dropped(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    library_id: i64,
    paths: Vec<String>,
) -> AppResult<crate::drop_import::DropImportSummary> {
    use crate::drop_import::{self, DropImportSummary};

    let managed = drop_import::managed_folder()
        .ok_or_else(|| AppError::Other("no music folder to copy into".into()))?;
    let mut summary = DropImportSummary {
        folder: managed.to_string_lossy().into_owned(),
        ..Default::default()
    };
    if paths.is_empty() {
        return Ok(summary);
    }
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    let artwork_dir = state.paths.profile_artwork_dir(profile_id);
    let repo = SqliteLibraryRepository::new(pool.clone());

    if !repo.exists(library_id).await? {
        return Err(AppError::Other(format!(
            "library {library_id} does not exist in active profile"
        )));
    }

    // Settled before a byte is copied: a library folder inside the managed
    // one is an overlap the drop cannot resolve, and copying first would
    // leave files no folder indexes.
    let folders = all_folder_paths(&pool).await?;
    let indexing = waveflow_core::scanner::folders::indexing_folder(&managed, &folders).map_err(
        |(relation, existing)| AppError::FolderOverlap {
            relation,
            existing: existing.to_string_lossy().into_owned(),
        },
    )?;

    // The rule the scan applies, asked before the copy: a file it would keep
    // out is not put in the user's music folder for no view to show.
    let min_duration = crate::commands::scan::MinDuration::load(&pool).await?;
    let held = if min_duration.is_on() {
        crate::commands::scan::Held::load(&pool).await?
    } else {
        Default::default()
    };

    let dropped: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
    let library: Vec<std::path::PathBuf> = folders.into_iter().map(|(_, path)| path).collect();
    let copy_app = app.clone();
    let copy_managed = managed.clone();
    let report = tokio::task::spawn_blocking(move || {
        // Announced before the walk, which can take a while on a large
        // folder: with no row the status bar showed nothing, and nothing
        // could stop it. The registry's own flag stops the walk and the
        // copy, as it does a scan; the total is known once the walk is done.
        let task = crate::tasks::start(
            &copy_app,
            crate::tasks::TaskKind::DropImport,
            0,
            crate::tasks::Cancellation::Flag,
        );
        let should_stop = || task.as_ref().is_some_and(|t| t.is_cancelling());
        let mut plan = drop_import::plan(&dropped, &copy_managed, &library, &should_stop);
        let too_short = if plan.stopped {
            0
        } else {
            drop_import::leave_short_out(
                &mut plan,
                &copy_managed,
                min_duration,
                &held,
                &should_stop,
            )
        };
        let mut out = DropImportSummary {
            in_library: plan.in_library,
            refused: plan.refused,
            too_short,
            errors: plan.read_errors,
            truncated: plan.truncated,
            cancelled: plan.stopped,
            ..Default::default()
        };
        if out.cancelled || plan.copies.is_empty() {
            return out;
        }
        let total = plan.copies.len() as u64;
        for (done, copy) in plan.copies.iter().enumerate() {
            if should_stop() {
                out.cancelled = true;
                break;
            }
            if let Some(task) = &task {
                task.progress(done as u64, total);
                if let Some(name) = copy.from.file_name() {
                    task.detail(name.to_string_lossy());
                }
            }
            drop_import::apply(copy, &mut out);
        }
        out
    })
    .await
    .map_err(|err| AppError::Other(format!("drop import: {err}")))?;
    let folder = std::mem::take(&mut summary.folder);
    summary = DropImportSummary { folder, ..report };

    // Nothing in the managed folder, nothing to index. Files already there
    // are scanned too: they may not be indexed (the folder was removed from
    // the library, then the same files dropped again), and a scan passes
    // over unchanged files cheaply. A stopped copy still scans: what it
    // wrote is complete, and leaving it unindexed would hide files the user
    // can see in the folder.
    if summary.copied == 0 && summary.already_copied == 0 {
        return Ok(summary);
    }
    let folder_id = match indexing {
        Some(id) => id,
        None => {
            repo.insert_or_get_folder(library_id, &summary.folder)
                .await?
        }
    };
    let scan = scan_folder_inner(&pool, &artwork_dir, folder_id, Some(&app), false).await?;
    let fresh = scan.added > 0 && !scan.cancelled;
    summary.scan = Some(scan);

    repo.touch_updated_at(library_id, now_millis()).await?;
    // Wake the sync drain so the new tracks ship without waiting on its
    // idle poll.
    state.drain.notify();
    // Not after a stop: answering one with the library-wide analysis
    // sweep, the longest job in the app, is the opposite of what was asked.
    if fresh && !summary.cancelled {
        crate::commands::analysis::maybe_auto_analyze(&app);
        crate::commands::enrichment::maybe_run(&app);
    }
    Ok(summary)
}

/// Remove a folder from a library. Detaches the in-memory watcher,
/// deletes every track that lives under this folder (so the library
/// counts and FTS index stay consistent), then drops the folder row
/// itself. The schema's `track.folder_id ON DELETE SET NULL` would
/// otherwise leave orphan tracks with `library_id` still set —
/// matching the disk would then require a full rescan.
///
/// Emits `library:rescanned` so every consumer view (LibraryContext,
/// FolderList, sidebar counts) refreshes without new wiring.
#[tauri::command]
pub async fn remove_folder_from_library(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    watcher: tauri::State<'_, std::sync::Arc<WatcherManager>>,
    folder_id: i64,
) -> AppResult<()> {
    let pool = state.require_profile_pool().await?;
    remove_folder_inner(&app, &state, &watcher, &pool, folder_id).await
}

/// Takes the pool rather than resolving it: a caller removing several folders
/// must not end up removing the next one's id from another profile.
pub(crate) async fn remove_folder_inner(
    app: &tauri::AppHandle,
    state: &AppState,
    watcher: &WatcherManager,
    pool: &sqlx::SqlitePool,
    folder_id: i64,
) -> AppResult<()> {
    use tauri::Emitter;

    // Detach the watcher first so a midway notify event doesn't try
    // to write back into a row we're about to delete.
    watcher.unwatch(folder_id);

    // Phase 4.d.0 follow-up: capture `(library_id, file_path)` for
    // every track in the folder BEFORE the DELETE so we can enqueue
    // matching per-track sync ops inside the same transaction. Same
    // pattern as `commands/duplicates.rs::move_tracks_to_trash`. Without
    // this loop, the server would keep ghost rows for the removed
    // tracks until the parent library is dropped — folder removal
    // isn't its own sync entity, so the desktop has to emit per-row
    // deletes from here. Bypassing `delete_folder_with_tracks` (which
    // is a 2-statement DELETE without paths) lets the SELECT live in
    // the same tx as the DELETE + emit chain so the three either all
    // land or all roll back.
    // It reads before it writes: a deferred transaction would fail at its
    // first write while another writer (a scan) holds the lock
    // (`db::lock_waiters::begin_write`).
    let mut tx = crate::db::lock_waiters::begin_write(pool).await?;
    let tracks: Vec<(i64, String)> =
        sqlx::query_as("SELECT library_id, file_path FROM track WHERE folder_id = ?")
            .bind(folder_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| AppError::Other(format!("list tracks in folder {folder_id}: {e}")))?;
    let emptied = touch_playlists_holding(
        &mut tx,
        "SELECT DISTINCT pt.playlist_id FROM playlist_track pt \
         JOIN track t ON t.id = pt.track_id WHERE t.folder_id = ?",
        folder_id,
    )
    .await?;

    sqlx::query("DELETE FROM track WHERE folder_id = ?")
        .bind(folder_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Other(format!("delete tracks in folder {folder_id}: {e}")))?;

    for (library_id, file_path) in &tracks {
        crate::sync::track_emit::emit_track_delete_in_tx(&mut tx, *library_id, file_path).await?;
    }

    sqlx::query("DELETE FROM library_folder WHERE id = ?")
        .bind(folder_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Other(format!("delete folder {folder_id}: {e}")))?;

    tx.commit().await?;

    // Nudge the drain so the per-track delete ops ship before the
    // idle poll wakes up — matches every other sync-emitting command.
    state.drain.notify();

    // The folder's tracks left every playlist with their rows; a custom
    // smart playlist at its limit takes the next matches in their place.
    crate::commands::smart_playlists::refresh_custom_after_change(pool, Some(app)).await;
    announce_playlists(app, pool, &emptied).await;

    let _ = app.emit("library:rescanned", ());
    Ok(())
}

/// Toggle whether a folder is watched for filesystem changes. Updates
/// `library_folder.is_watched` and arms or disarms the in-memory
/// watcher so the change takes effect without restarting the app.
#[tauri::command]
pub async fn set_folder_watched(
    state: tauri::State<'_, AppState>,
    watcher: tauri::State<'_, std::sync::Arc<WatcherManager>>,
    folder_id: i64,
    enable: bool,
) -> AppResult<()> {
    let pool = state.require_profile_pool().await?;
    apply_toggle(&watcher, &pool, folder_id, enable).await
}
