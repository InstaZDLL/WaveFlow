//! The sleep timer's commands: thin wrappers over `crate::sleep_timer`,
//! which keeps the deadline and the fade so they run with no page open.

use tauri::AppHandle;

use crate::error::AppResult;
use crate::sleep_timer::{self, Status};

/// The timer as the interface shows it; changes follow on
/// `sleep-timer:changed`.
#[tauri::command]
pub fn sleep_timer_get() -> Status {
    sleep_timer::status()
}

/// Fade out and pause in `minutes`. Replaces whatever was armed.
#[tauri::command]
pub fn sleep_timer_set_duration(app: AppHandle, minutes: f64) -> AppResult<()> {
    sleep_timer::set_duration(&app, minutes);
    Ok(())
}

/// Pause when the current track ends. Replaces whatever was armed.
#[tauri::command]
pub fn sleep_timer_set_end_of_track(app: AppHandle) -> AppResult<()> {
    sleep_timer::set_end_of_track(&app);
    Ok(())
}

/// Disarm; a fade under way stops and the volume comes back.
#[tauri::command]
pub fn sleep_timer_cancel(app: AppHandle) -> AppResult<()> {
    sleep_timer::cancel(&app);
    Ok(())
}
