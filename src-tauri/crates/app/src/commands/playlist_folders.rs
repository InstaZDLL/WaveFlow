//! Folders the playlists are filed in.
//!
//! The rows, their rules and their writes live in
//! [`waveflow_core::repository::sqlite::playlist_folder`]. Nothing here is
//! queued for a server: the tree belongs to the profile, on this device.
//!
//! Every write that reads the tree first runs in one write transaction
//! (`ProfilePool::begin` takes the lock), so two windows moving folders at
//! once cannot close a loop between the check and the write.

use chrono::Utc;
use waveflow_core::repository::sqlite::playlist_folder::{self, PlaylistFolder, PlaylistRef};

use crate::error::AppResult;
use crate::state::AppState;

fn now_millis() -> i64 {
    Utc::now().timestamp_millis()
}

/// The folders. Which one a playlist is in comes with the playlist: a
/// `folder_id` on the library's and on the server's alike.
#[tauri::command]
pub async fn list_playlist_folders(
    state: tauri::State<'_, AppState>,
) -> AppResult<Vec<PlaylistFolder>> {
    let pool = state.require_profile_pool().await?;
    let mut conn = pool.acquire().await?;
    Ok(playlist_folder::list(&mut conn).await?)
}

/// Create a folder and return its id.
#[tauri::command]
pub async fn create_playlist_folder(
    state: tauri::State<'_, AppState>,
    name: String,
    parent_id: Option<i64>,
) -> AppResult<i64> {
    let pool = state.require_profile_pool().await?;
    let mut tx = pool.begin().await?;
    let id = playlist_folder::create(&mut tx, &name, parent_id, now_millis()).await?;
    tx.commit().await?;
    Ok(id)
}

#[tauri::command]
pub async fn rename_playlist_folder(
    state: tauri::State<'_, AppState>,
    folder_id: i64,
    name: String,
) -> AppResult<()> {
    let pool = state.require_profile_pool().await?;
    let mut conn = pool.acquire().await?;
    playlist_folder::rename(&mut conn, folder_id, &name, now_millis()).await?;
    Ok(())
}

/// Delete a folder. Its folders and playlists move up to its parent: no
/// playlist is ever deleted here.
#[tauri::command]
pub async fn delete_playlist_folder(
    state: tauri::State<'_, AppState>,
    folder_id: i64,
) -> AppResult<()> {
    let pool = state.require_profile_pool().await?;
    let mut tx = pool.begin().await?;
    playlist_folder::delete(&mut tx, folder_id).await?;
    tx.commit().await?;
    Ok(())
}

/// Move a folder into another, or to the top level. Refused into itself or
/// a folder it holds.
#[tauri::command]
pub async fn move_playlist_folder(
    state: tauri::State<'_, AppState>,
    folder_id: i64,
    parent_id: Option<i64>,
) -> AppResult<()> {
    let pool = state.require_profile_pool().await?;
    let mut tx = pool.begin().await?;
    playlist_folder::move_to(&mut tx, folder_id, parent_id, now_millis()).await?;
    tx.commit().await?;
    Ok(())
}

#[tauri::command]
pub async fn set_playlist_folder_collapsed(
    state: tauri::State<'_, AppState>,
    folder_id: i64,
    collapsed: bool,
) -> AppResult<()> {
    let pool = state.require_profile_pool().await?;
    let mut conn = pool.acquire().await?;
    playlist_folder::set_collapsed(&mut conn, folder_id, collapsed).await?;
    Ok(())
}

/// File a playlist, of the library or of the server, in a folder, or put
/// it back at the top level.
#[tauri::command]
pub async fn move_playlist_to_folder(
    state: tauri::State<'_, AppState>,
    playlist: PlaylistRef,
    folder_id: Option<i64>,
) -> AppResult<()> {
    let pool = state.require_profile_pool().await?;
    let mut tx = pool.begin().await?;
    playlist_folder::file_playlist(&mut tx, &playlist, folder_id).await?;
    tx.commit().await?;
    Ok(())
}
