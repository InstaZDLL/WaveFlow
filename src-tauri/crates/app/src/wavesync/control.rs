//! The transport during a session: one playback, the host's.
//!
//! - **On a guest**, nothing plays on its own: a play, a pause, a seek, a
//!   skip, from the player bar, a media key, the tray or MPD, is sent to the
//!   host as a request ([`guest_control`]), which the host turns down unless
//!   it lets everyone control the playback. Starting something of its own (a
//!   track, an album, a station, a file) is refused outright
//!   ([`refuse_own_playback`]).
//! - **On the host**, a guest's request that the session allows is carried
//!   out by the host's own player ([`carry_out`]), and the mirror publishes
//!   what came of it: the guests hear the result, not the request.

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};
use waveflow_core::wavesync::{Action, EntryId};

use super::{Session, WaveSync};
use crate::audio::AudioEngine;
use crate::error::{AppError, AppResult, ShownKind};
use crate::state::AppState;

/// What a control surface asked for.
#[derive(Debug, Clone, Copy)]
pub enum Control {
    Play,
    Pause,
    Toggle,
    Seek(u64),
    Next,
    Previous,
}

/// The session `generation` this machine follows as a guest, once it is in.
fn following(app: &AppHandle) -> Option<(u64, bool)> {
    let ws = app.try_state::<WaveSync>()?;
    let inner = ws.lock();
    match inner.session.as_ref() {
        Some(Session::Guest(side)) if side.replica.is_some() => {
            let playing = side
                .replica
                .as_ref()
                .is_some_and(|r| r.state().anchor().playing);
            Some((inner.generation, playing))
        }
        _ => None,
    }
}

/// Whether this machine is a guest in a session right now, from the moment
/// the session is installed, before the host's first state has come: then
/// its player is the host's.
fn is_guest(app: &AppHandle) -> bool {
    app.try_state::<WaveSync>()
        .is_some_and(|ws| matches!(ws.lock().session, Some(Session::Guest(_))))
}

/// On a guest, send `control` to the host and say what came of it; `None`
/// when no session is followed, and the control is this machine's own.
pub async fn guest_control(app: &AppHandle, control: Control) -> Option<AppResult<()>> {
    let (generation, playing) = following(app)?;
    Some(send_control(app, generation, playing, control).await)
}

/// Send `control` to the host of the session `generation`, which `playing`
/// says the state of when it was pressed.
async fn send_control(
    app: &AppHandle,
    generation: u64,
    playing: bool,
    control: Control,
) -> AppResult<()> {
    let action = match control {
        Control::Play => Action::Play { entry: None },
        Control::Pause => Action::Pause,
        Control::Toggle if playing => Action::Pause,
        Control::Toggle => Action::Play { entry: None },
        Control::Seek(position_ms) => Action::Seek { position_ms },
        Control::Next => Action::Next,
        Control::Previous => Action::Previous,
    };
    let ws = app.state::<WaveSync>();
    let result = match ws.request(generation, action).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(AppError::shown(
            ShownKind::WavesyncNoAnswer,
            "The host did not answer.",
        )),
        // The session's switch is off: say who controls it, rather than
        // that something is not allowed.
        Err(AppError::Shown {
            kind: ShownKind::WavesyncNotAllowed,
            ..
        }) => Err(AppError::shown(
            ShownKind::WavesyncHostControls,
            "Only the host controls the playback in this session.",
        )),
        Err(err) => Err(err),
    };
    result.inspect_err(|err| notify(app, err))
}

/// Say why a control was not carried out, whichever surface it came from:
/// a media key or the tray has nowhere to show an error of its own.
pub(super) fn notify(app: &AppHandle, err: &AppError) {
    let _ = app.emit(NOTICE_EVENT, err);
}

/// Sent with an [`AppError`] when a control of a guest's was turned down.
pub const NOTICE_EVENT: &str = "wavesync:notice";

/// [`guest_control`] for a surface that does not wait (a media key, the
/// tray): `true` when a session took the control.
pub fn forward_if_following(app: &AppHandle, control: Control) -> bool {
    // The session it was pressed in: one joined meanwhile is not sent it.
    let Some((generation, playing)) = following(app) else {
        return false;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = send_control(&app, generation, playing, control).await {
            tracing::debug!(%err, "wavesync: a control was not carried out");
        }
    });
    true
}

/// Refuse to start this machine's own playback while it follows a host.
pub fn refuse_own_playback(app: &AppHandle) -> AppResult<()> {
    if is_guest(app) {
        let err = AppError::shown(
            ShownKind::WavesyncListening,
            "You are listening to the host's session: leave it to play your own music.",
        );
        notify(app, &err);
        return Err(err);
    }
    Ok(())
}

/// Refuse a change of speed or transposition while a session holds them, on
/// the host as on a guest: everyone hears the session as the source is, and
/// the user's own settings come back when it ends.
pub fn refuse_time_change(app: &AppHandle) -> AppResult<()> {
    let held = app.try_state::<Arc<AudioEngine>>().is_some_and(|engine| {
        engine
            .shared()
            .session_time_held
            .load(std::sync::atomic::Ordering::Acquire)
    });
    if held {
        let err = AppError::shown(
            ShownKind::WavesyncTimeHeld,
            "A WaveSync session plays at normal speed and pitch: leave it to change them.",
        );
        notify(app, &err);
        return Err(err);
    }
    Ok(())
}

/// On the host: carry out a guest's request the session allows.
pub(super) async fn carry_out(app: &AppHandle, action: Action) -> AppResult<()> {
    const LABEL: &str = "wavesync";
    match action {
        Action::Play { entry: None } => crate::player_actions::play_and_wait(app).await,
        Action::Play { entry: Some(entry) } => play_entry(app, entry).await,
        Action::Pause => {
            crate::player_actions::pause(app);
            Ok(())
        }
        // The host's own seek: its media card and its presence follow.
        Action::Seek { position_ms } => crate::player_actions::seek(app, position_ms).await,
        Action::Next => moved(crate::player_actions::next(app, LABEL).await),
        Action::Previous => moved(crate::player_actions::previous(app, LABEL).await),
        _ => Ok(()),
    }
}

/// A move that moved nothing (the end of the queue, repeat off) is not
/// answered as done.
fn moved(moved: crate::player_actions::Moved) -> AppResult<()> {
    match moved {
        crate::player_actions::Moved::Nothing => Err(AppError::shown(
            ShownKind::WavesyncEntryGone,
            "There is nothing to move to.",
        )),
        _ => Ok(()),
    }
}

/// Play the queue row `entry` names, from the host's own queue.
pub(super) async fn play_entry(app: &AppHandle, entry: EntryId) -> AppResult<()> {
    // The gesture's intent, claimed before anything is awaited: a choice made
    // while this one waits is newer and wins (#632).
    let intent = app.state::<Arc<AudioEngine>>().next_load_intent();
    // A guest's track in the host's queue.
    match super::guests::play_now(app, entry, intent).await {
        Some(true) => return Ok(()),
        Some(false) => {
            return Err(AppError::shown(
                ShownKind::WavesyncOwnerUnreachable,
                "That track's owner does not answer.",
            ))
        }
        None => {}
    }
    let gone = || {
        AppError::shown(
            ShownKind::WavesyncEntryGone,
            "That track is no longer in the queue.",
        )
    };
    // The row, not its index: the queue may be reordered before the jump.
    let row = {
        let ws = app.state::<WaveSync>();
        let inner = ws.lock();
        match inner.session.as_ref() {
            Some(Session::Host(side)) => side.mirrored.row_of(entry),
            _ => None,
        }
    };
    let row = row.ok_or_else(gone)?;
    let state = app.state::<AppState>();
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    match crate::player_actions::play_row_with(app, &pool, profile_id, row, "wavesync", intent)
        .await
    {
        crate::player_actions::Moved::Track => Ok(()),
        // Gone meanwhile, or a newer choice took the player: either way
        // this one did not start.
        _ => Err(gone()),
    }
}

impl WaveSync {
    /// Play `entry` of the shared queue: on the host, its own queue row; on a
    /// guest, a request the host carries out when the session allows it.
    pub async fn play_entry(&self, app: &AppHandle, entry: &str) -> AppResult<()> {
        let entry: EntryId = entry.parse().map_err(|_| {
            AppError::shown(
                ShownKind::WavesyncEntryGone,
                "That track is no longer in the queue.",
            )
        })?;
        let (generation, hosting) = {
            let inner = self.lock();
            match inner.session {
                Some(Session::Host(_)) => (inner.generation, true),
                Some(Session::Guest(_)) => (inner.generation, false),
                None => {
                    return Err(AppError::shown(
                        ShownKind::WavesyncNoSession,
                        "No WaveSync session is running.",
                    ))
                }
            }
        };
        if hosting {
            return play_entry(app, entry).await;
        }
        match self
            .request(generation, Action::Play { entry: Some(entry) })
            .await?
        {
            true => Ok(()),
            false => Err(AppError::shown(
                ShownKind::WavesyncNoAnswer,
                "The host did not answer.",
            )),
        }
    }
}
