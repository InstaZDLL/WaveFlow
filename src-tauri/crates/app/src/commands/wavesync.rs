//! WaveSync (RFC-010): thin wrappers over [`crate::wavesync::WaveSync`].

use tauri::AppHandle;

use crate::error::AppResult;
use crate::wavesync::{Discovered, EndReason, View, WaveSync};

#[tauri::command]
pub fn wavesync_get_view(ws: tauri::State<'_, WaveSync>) -> View {
    ws.view()
}

#[tauri::command]
pub async fn wavesync_start(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
    name: String,
    display_name: String,
    approval: bool,
) -> AppResult<View> {
    ws.start(&app, &name, &display_name, approval).await
}

#[tauri::command]
pub async fn wavesync_discover(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
) -> AppResult<Vec<Discovered>> {
    ws.discover(&app).await
}

#[tauri::command]
pub async fn wavesync_join(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
    target: String,
    fingerprint: Option<String>,
    code: Option<String>,
    display_name: String,
) -> AppResult<View> {
    ws.join(
        &app,
        &target,
        fingerprint.as_deref(),
        code.as_deref(),
        &display_name,
    )
    .await
}

/// Leave the session joined, or end the one hosted.
#[tauri::command]
pub fn wavesync_leave(app: AppHandle, ws: tauri::State<'_, WaveSync>) {
    let reason = if ws.view().role == Some("host") {
        EndReason::Ended
    } else {
        EndReason::Left
    };
    ws.end(&app, reason);
}

#[tauri::command]
pub fn wavesync_dismiss(app: AppHandle, ws: tauri::State<'_, WaveSync>) {
    ws.dismiss(&app);
}

#[tauri::command]
pub fn wavesync_approve(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
    request: u32,
    accept: bool,
) -> AppResult<()> {
    ws.approve(&app, request, accept)
}

#[tauri::command]
pub fn wavesync_new_code(app: AppHandle, ws: tauri::State<'_, WaveSync>) -> AppResult<()> {
    ws.new_code(&app)
}

#[tauri::command]
pub fn wavesync_remove_participant(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
    participant: u32,
) -> AppResult<()> {
    ws.remove_participant(&app, participant)
}

/// The host's switch: every guest may control the playback, or only the host.
#[tauri::command]
pub fn wavesync_set_rights(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
    everyone_controls_playback: bool,
) -> AppResult<()> {
    ws.set_rights(&app, everyone_controls_playback)
}

/// Take a guest's track out of the shared queue: one's own on a guest, any
/// guest's on the host.
#[tauri::command]
pub async fn wavesync_remove(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
    entry: String,
) -> AppResult<()> {
    ws.remove(&app, &entry).await
}

/// Play `entry` of the shared queue: the host's own queue row, on the host.
#[tauri::command]
pub async fn wavesync_play_entry(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
    entry: String,
) -> AppResult<()> {
    ws.play_entry(&app, &entry).await
}

/// The host offers the session to the guest `participant`, who has 30 s to
/// take it (lot 7).
#[tauri::command]
pub fn wavesync_offer_hand_over(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
    participant: u32,
) -> AppResult<()> {
    ws.offer_hand_over(&app, participant)
}

/// A guest's answer to the host's offer to host the session.
#[tauri::command]
pub async fn wavesync_answer_hand_over(
    app: AppHandle,
    ws: tauri::State<'_, WaveSync>,
    accept: bool,
) -> AppResult<()> {
    ws.answer_hand_over(&app, accept).await
}

/// Forget, on the host, that the last offer was not taken.
#[tauri::command]
pub fn wavesync_dismiss_hand_over(app: AppHandle, ws: tauri::State<'_, WaveSync>) {
    ws.dismiss_hand_over(&app);
}
