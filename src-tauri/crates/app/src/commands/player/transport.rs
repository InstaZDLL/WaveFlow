//! Pause, resume, stop, seek, pause after the track, the A-B loop and the
//! output test tone.

use std::sync::Arc;

use tauri::{AppHandle, Emitter};

use crate::{
    audio::{engine::AudioCmd, AudioEngine},
    error::AppResult,
};

/// Pause the current track. No-op if nothing is playing.
#[tauri::command]
pub async fn player_pause(
    app: AppHandle,
    engine: tauri::State<'_, Arc<AudioEngine>>,
) -> AppResult<()> {
    if let Some(result) =
        crate::wavesync::guest_control(&app, crate::wavesync::Control::Pause).await
    {
        return result;
    }
    engine.send(AudioCmd::Pause)
}

/// A-B loop snapshot returned to the frontend so the UI can render the
/// current loop state on mount (and after a track change clears it).
#[derive(Debug, Clone, serde::Serialize)]
pub struct AbLoopSnapshot {
    pub a_ms: Option<u64>,
    pub b_ms: Option<u64>,
}

/// Configure the A-B loop. Pass `None` for either endpoint to clear
/// only that side; passing both as `None` disarms the loop entirely.
/// The decoder ignores the loop unless `a_ms < b_ms` and both are set,
/// so a partially-configured loop just sits as a tentative bookmark
/// until the user sets the second point.
///
/// Emits `player:ab-loop` with the new snapshot so every open view
/// (player bar, fullscreen player, lyrics overlay) can re-render.
#[tauri::command]
pub async fn player_set_ab_loop(
    app: AppHandle,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    a_ms: Option<u64>,
    b_ms: Option<u64>,
) -> AppResult<AbLoopSnapshot> {
    use std::sync::atomic::Ordering;
    let shared = engine.shared();
    if let Some(a) = a_ms {
        shared.loop_a_ms.store(a, Ordering::Release);
    }
    if let Some(b) = b_ms {
        shared.loop_b_ms.store(b, Ordering::Release);
    }
    if a_ms.is_none() && b_ms.is_none() {
        shared.clear_ab_loop();
    }
    let snap = current_ab_loop(shared);
    let _ = app.emit("player:ab-loop", snap.clone());
    Ok(snap)
}

/// Drop both A-B loop endpoints. Same effect as calling
/// `player_set_ab_loop(None, None)` — exposed as a separate command
/// so the UI's "Clear" button has a self-documenting call site.
#[tauri::command]
pub async fn player_clear_ab_loop(
    app: AppHandle,
    engine: tauri::State<'_, Arc<AudioEngine>>,
) -> AppResult<AbLoopSnapshot> {
    Ok(clear_ab_loop(&app, engine.shared()))
}

/// Drop both A-B loop endpoints and tell every open view, which holds its
/// own copy of them: the button, and the marks on the progress bar. For the
/// command above and for the decoder, which drops a loop it cannot wrap (the
/// seek back to A refused by the stream and by its file).
pub(crate) fn clear_ab_loop(
    app: &AppHandle,
    shared: &crate::audio::state::SharedPlayback,
) -> AbLoopSnapshot {
    shared.clear_ab_loop();
    let snap = AbLoopSnapshot {
        a_ms: None,
        b_ms: None,
    };
    let _ = app.emit("player:ab-loop", snap.clone());
    snap
}

#[tauri::command]
pub async fn player_get_ab_loop(
    engine: tauri::State<'_, Arc<AudioEngine>>,
) -> AppResult<AbLoopSnapshot> {
    Ok(current_ab_loop(engine.shared()))
}

fn current_ab_loop(shared: &crate::audio::state::SharedPlayback) -> AbLoopSnapshot {
    use std::sync::atomic::Ordering;
    let a = shared.loop_a_ms.load(Ordering::Acquire);
    let b = shared.loop_b_ms.load(Ordering::Acquire);
    AbLoopSnapshot {
        a_ms: if a > 0 { Some(a) } else { None },
        b_ms: if b > 0 { Some(b) } else { None },
    }
}

/// Resume a paused track. No-op if already playing.
#[tauri::command]
pub async fn player_resume(
    app: AppHandle,
    engine: tauri::State<'_, Arc<AudioEngine>>,
) -> AppResult<()> {
    if let Some(result) = crate::wavesync::guest_control(&app, crate::wavesync::Control::Play).await
    {
        return result;
    }
    engine.send(AudioCmd::Resume)
}

/// Stop playback entirely. The current track ends, the decoder goes
/// back to Idle, and the queue cursor is left untouched (advance/restore
/// is caller's responsibility in checkpoint 10).
#[tauri::command]
pub async fn player_stop(engine: tauri::State<'_, Arc<AudioEngine>>) -> AppResult<()> {
    engine.send(AudioCmd::Stop)
}

/// Play the output test tone from Settings: a beep on the left, on the
/// right, then on both, at the output's own format. Progress arrives as
/// `player:test-tone` events. A track in progress is set aside and picked
/// back up by Play.
#[tauri::command]
pub async fn player_play_test_tone(engine: tauri::State<'_, Arc<AudioEngine>>) -> AppResult<()> {
    engine.play_test_tone()
}

/// Seek the current track to an absolute position in milliseconds.
#[tauri::command]
pub async fn player_seek(app: AppHandle, ms: u64) -> AppResult<()> {
    crate::player_actions::seek(&app, ms).await
}
