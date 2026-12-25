//! The mirrored catalogue and the reconciliation of local tracks with the
//! server's: the walk, its stats, the links and the playlist conversion.

use crate::{error::AppResult, state::AppState};

/// Scan the local library for conservative M5 reconciliation matches.
///
/// Only exact, unique full-file BLAKE3 matches are linked automatically.
/// Duplicate groups are returned for explicit confirmation.
#[tauri::command]
pub async fn remote_reconcile_scan(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> AppResult<crate::remote::reconciliation::ReconciliationReport> {
    let pool = state.require_profile_pool().await?;
    crate::remote::reconciliation::discover_with_progress(&pool, app).await
}

/// Walk the server's catalogue into the projection so both sources can be
/// browsed from one library.
///
/// Incremental: an album whose track count is unchanged is not fetched. Safe
/// to run repeatedly, and safe to cancel — see
/// [`remote_cancel_catalogue_mirror`].
#[tauri::command]
pub async fn remote_mirror_catalogue(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> AppResult<crate::remote::mirror::MirrorReport> {
    crate::remote::mirror::mirror_catalogue(&state, app).await
}

/// Ask an in-flight [`remote_mirror_catalogue`] to stop. Returns whether a
/// walk was actually running. Whatever was committed stays: the next walk
/// resumes from what is missing rather than starting over.
#[tauri::command]
pub fn remote_cancel_catalogue_mirror() -> bool {
    crate::remote::mirror::request_cancel()
}

/// What the mirror currently holds, for the settings card.
#[tauri::command]
pub async fn remote_catalogue_stats(
    state: tauri::State<'_, AppState>,
) -> AppResult<crate::remote::mirror::CatalogueStats> {
    let pool = state.require_profile_pool().await?;
    crate::remote::mirror::stats(&pool).await
}

/// Drop the mirrored catalogue, keeping every row the user data still needs.
///
/// Refused while a walk owns the slot: the two write the same rows, and
/// interleaving them leaves albums deleted with their tracks still flagged.
#[tauri::command]
pub async fn remote_clear_catalogue(state: tauri::State<'_, AppState>) -> AppResult<()> {
    let pool = state.require_profile_pool().await?;
    crate::remote::mirror::clear(&pool).await
}

/// Ask an in-flight [`remote_reconcile_scan`] to stop. Returns whether a scan
/// was actually running; a stray click before/after a scan is a no-op.
#[tauri::command]
pub fn remote_cancel_reconcile_scan() -> bool {
    crate::remote::reconciliation::request_cancel()
}

/// The counters at the top of the reconciliation card, from one aggregate
/// query: no link is loaded.
#[tauri::command]
pub async fn remote_reconciliation_summary(
    state: tauri::State<'_, AppState>,
) -> AppResult<crate::remote::reconciliation::ReconciliationSummary> {
    let pool = state.require_profile_pool().await?;
    crate::remote::reconciliation::summary(&pool).await
}

/// One page of links, either those that need a decision or all of them,
/// filtered by title. At most 500 rows, whatever `limit` asks.
#[tauri::command]
pub async fn remote_reconciliation_link_page(
    state: tauri::State<'_, AppState>,
    scope: crate::remote::reconciliation::LinkScope,
    query: String,
    offset: i64,
    limit: i64,
) -> AppResult<crate::remote::reconciliation::LinkPage> {
    let pool = state.require_profile_pool().await?;
    crate::remote::reconciliation::link_page(&pool, scope, &query, offset, limit).await
}

/// The pool of the profile the card showed when the user acted: required,
/// so no caller can leave a write of the reconciliation to whichever profile
/// is active when it starts — a link names a local track by its id, which
/// means another track, or none, in another profile. Another profile active
/// is said to the user in their language, not as the bare `ProfileChanged`
/// other commands let the UI swallow on a switch.
async fn pinned_pool(
    state: &AppState,
    expected_profile_id: i64,
    kind: crate::error::ShownKind,
    message: &'static str,
) -> AppResult<crate::state::ProfilePool> {
    state
        .require_profile_pool_for(Some(expected_profile_id))
        .await
        .map_err(|error| match error {
            crate::error::AppError::ProfileChanged { .. } => {
                crate::error::AppError::shown(kind, message)
            }
            other => other,
        })
}

/// [`pinned_pool`], for a copy: a bulk action, a link's heart or rating, a
/// playlist conversion (`ReconciliationProfileChanged`).
async fn copy_pool(
    state: &AppState,
    expected_profile_id: i64,
) -> AppResult<crate::state::ProfilePool> {
    pinned_pool(
        state,
        expected_profile_id,
        crate::error::ShownKind::ReconciliationProfileChanged,
        "another profile became active: nothing was copied",
    )
    .await
}

/// [`pinned_pool`], for a decision on a link: confirming, refusing, its
/// playback preference, removing it (`ReconciliationLinkProfileChanged`).
pub(super) async fn link_pool(
    state: &AppState,
    expected_profile_id: i64,
) -> AppResult<crate::state::ProfilePool> {
    pinned_pool(
        state,
        expected_profile_id,
        crate::error::ShownKind::ReconciliationLinkProfileChanged,
        "another profile became active: nothing was changed",
    )
    .await
}

/// What a bulk action would change, counted from the same definition the
/// write uses, and the server account they were counted against, which
/// the write takes back. Writes nothing. `expected_profile_id` is the
/// profile the card shows; another one active answers
/// `ReconciliationProfileChanged`.
#[tauri::command]
pub async fn remote_preview_reconciliation_bulk(
    state: tauri::State<'_, AppState>,
    action: crate::remote::reconciliation::BulkAction,
    expected_profile_id: i64,
) -> AppResult<crate::remote::reconciliation::BulkPreview> {
    let pool = copy_pool(&state, expected_profile_id).await?;
    crate::remote::reconciliation::preview_bulk(&pool, action).await
}

/// Apply a bulk action to every confirmed link it changes.
///
/// `expected_profile_id` is the profile whose preview the user confirmed:
/// the copy writes into that profile or nowhere
/// (`ReconciliationProfileChanged`), never into one that became active in
/// between. `binding` is the server account the preview gave: a batch
/// that finds another one stops before writing
/// (`ReconciliationBindingChanged`), the batches before it kept.
///
/// Announces itself in the task registry, which can stop it between two
/// batches; what was committed stays. What it moved locally is told in
/// one event, never one per track: `track:liked-bulk-changed` for hearts,
/// `track:bulk-updated` for ratings. The outbound queue is pushed until it
/// is empty when the server side moved.
#[tauri::command]
pub async fn remote_apply_reconciliation_bulk(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    action: crate::remote::reconciliation::BulkAction,
    expected_profile_id: i64,
    binding: String,
) -> AppResult<crate::remote::reconciliation::BulkOutcome> {
    let _slot = crate::remote::reconciliation::claim_slot()?;
    let pool = copy_pool(&state, expected_profile_id).await?;
    let task = crate::tasks::start(
        &app,
        crate::tasks::TaskKind::ReconcileBulk,
        0,
        crate::tasks::Cancellation::Flag,
    );
    let cancelled = || task.as_ref().is_some_and(|task| task.is_cancelling());
    let progress = |current: u64, total: u64| {
        if let Some(task) = &task {
            task.progress(current, total);
        }
    };
    let result =
        crate::remote::reconciliation::apply_bulk(&pool, action, &binding, &cancelled, &progress)
            .await;
    let applied = match &result {
        Ok(outcome) => outcome.applied,
        Err(failure) => failure.applied,
    };
    // Whatever the batches committed, even when a later one failed or the
    // task was stopped: the views and the queue must follow what is in the
    // database.
    let local_moved = applied.local.added + applied.local.changed + applied.local.removed;
    match action {
        crate::remote::reconciliation::BulkAction::Favorites { .. } if local_moved > 0 => {
            crate::commands::track::emit_liked_bulk_changed(
                &app,
                applied.local.added,
                applied.local.removed,
            );
        }
        // A rating shows on every track list and in the search results,
        // which follow `track:updated`: one grouped event for all of them.
        crate::remote::reconciliation::BulkAction::Ratings { .. } if local_moved > 0 => {
            crate::commands::track::emit_tracks_bulk_updated(&app, local_moved);
        }
        _ => {}
    }
    if applied.touches_server() {
        crate::remote::drain::spawn_until_settled(app, expected_profile_id);
    }
    result.map_err(|failure| failure.error)
}

/// Confirm a candidate pair of the scan. `expected_profile_id` is the profile
/// the scan ran on: another one active answers
/// `ReconciliationLinkProfileChanged` and links nothing. The same pin holds
/// for every write below, each with the profile whose rows the card showed.
#[tauri::command]
pub async fn remote_confirm_reconciliation(
    state: tauri::State<'_, AppState>,
    local_track_id: i64,
    remote_track_id: String,
    expected_profile_id: i64,
) -> AppResult<()> {
    let pool = link_pool(&state, expected_profile_id).await?;
    crate::remote::reconciliation::confirm_exact(&pool, local_track_id, &remote_track_id).await
}

#[tauri::command]
pub async fn remote_reject_reconciliation(
    state: tauri::State<'_, AppState>,
    local_track_id: i64,
    remote_track_id: String,
    expected_profile_id: i64,
) -> AppResult<()> {
    let pool = link_pool(&state, expected_profile_id).await?;
    crate::remote::reconciliation::reject_exact(&pool, local_track_id, &remote_track_id).await
}

#[tauri::command]
pub async fn remote_set_reconciliation_preference(
    state: tauri::State<'_, AppState>,
    local_track_id: i64,
    preference: String,
    expected_profile_id: i64,
) -> AppResult<()> {
    let pool = link_pool(&state, expected_profile_id).await?;
    crate::remote::reconciliation::set_playback_preference(&pool, local_track_id, &preference).await
}

#[tauri::command]
pub async fn remote_remove_reconciliation_link(
    state: tauri::State<'_, AppState>,
    local_track_id: i64,
    expected_profile_id: i64,
) -> AppResult<()> {
    let pool = link_pool(&state, expected_profile_id).await?;
    crate::remote::reconciliation::remove_link(&pool, local_track_id).await
}

#[tauri::command]
pub async fn remote_copy_reconciliation_favorite(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    local_track_id: i64,
    direction: String,
    expected_profile_id: i64,
) -> AppResult<()> {
    let pool = copy_pool(&state, expected_profile_id).await?;
    let local_changed =
        crate::remote::reconciliation::copy_favorite(&pool, local_track_id, &direction).await?;
    // The server's heart copied here is a like like any other: the
    // sidebar's count and every heart on this track follow it (#1066).
    if let Some(liked) = local_changed {
        crate::commands::track::emit_liked_changed(&app, local_track_id, liked);
    }
    if direction == "local_to_server" {
        crate::remote::drain::spawn(app);
    }
    Ok(())
}

#[tauri::command]
pub async fn remote_copy_reconciliation_rating(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    local_track_id: i64,
    direction: String,
    expected_profile_id: i64,
) -> AppResult<()> {
    let pool = copy_pool(&state, expected_profile_id).await?;
    crate::remote::reconciliation::copy_rating(&pool, local_track_id, &direction).await?;
    if direction == "local_to_server" {
        crate::remote::drain::spawn(app);
    }
    Ok(())
}

/// Preview an explicit playlist conversion. No rows are written; every source
/// position is returned with its reconciliation status so the UI can require a
/// deliberate confirmation. `order` is the order a local playlist's page shows
/// its tracks in, absent for the stored one.
#[tauri::command]
pub async fn remote_preview_playlist_conversion(
    state: tauri::State<'_, AppState>,
    direction: String,
    source_id: String,
    order: Option<Vec<i64>>,
) -> AppResult<crate::remote::reconciliation::PlaylistConversionPreview> {
    let pool = state.require_profile_pool().await?;
    crate::remote::reconciliation::preview_playlist_conversion(
        &pool,
        &direction,
        &source_id,
        order.as_deref(),
    )
    .await
}

/// What a conversion wrote, and where it stands on the server when that is
/// where it goes.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ConvertedPlaylist {
    #[serde(flatten)]
    result: crate::remote::reconciliation::PlaylistConversionResult,
    push: Option<super::projection::PlaylistPush>,
}

/// Convert a playlist the user confirmed on its preview. The backend rebuilds
/// the preview inside the write transaction and refuses the copy
/// (`PlaylistPreviewChanged`) when its `fingerprint` is no longer
/// `previewed`, so what is copied is what was shown. `expected_profile_id` is
/// the profile the preview was read on: another one active answers
/// `ReconciliationProfileChanged` and converts nothing. `order` is the one
/// that was previewed.
#[tauri::command]
pub async fn remote_convert_playlist(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    direction: String,
    source_id: String,
    expected_profile_id: i64,
    order: Option<Vec<i64>>,
    previewed: String,
) -> AppResult<ConvertedPlaylist> {
    let pool = copy_pool(&state, expected_profile_id).await?;
    let result = crate::remote::reconciliation::convert_playlist(
        &pool,
        &direction,
        &source_id,
        order.as_deref(),
        &previewed,
    )
    .await;
    // A server playlist whose list is in doubt is one the queue settles.
    if result.is_err() && direction == "server_to_local" {
        crate::remote::drain::spawn(app.clone());
    }
    let result = result?;
    let mut push = None;
    if let Some(queued) = &result.queued {
        push = Some(
            super::projection::push_playlist(
                app,
                &pool,
                expected_profile_id,
                queued.binding.as_deref().unwrap_or_default(),
                &queued.operations,
            )
            .await?,
        );
    } else if let Ok(playlist_id) = result.destination_id.parse::<i64>() {
        crate::commands::playlist_cover::maybe_regen_auto_cover(
            &pool,
            &state.paths,
            expected_profile_id,
            playlist_id,
        )
        .await;
    }
    Ok(ConvertedPlaylist { result, push })
}
