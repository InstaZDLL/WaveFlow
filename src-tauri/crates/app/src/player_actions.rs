//! Player actions shared by every *non-frontend* control surface.
//!
//! The tray menu ([`crate::lib`]), the OS media keys and overlay — its
//! shuffle and repeat included ([`crate::media_controls`]), the taskbar
//! thumbnail buttons on Windows
//! (`crate::taskbar_buttons`), the system-wide shortcuts
//! ([`crate::global_shortcuts`]) and the MPD server ([`crate::mpd`]) all
//! need the same "advance the queue, tell the UI, hand the track to the
//! decoder" sequence that `commands::player` performs for the frontend.
//!
//! Before this module existed the sequence was copy-pasted twice —
//! `media_controls::spawn_next` was literally commented "Mirror of
//! `lib.rs::spawn_next`", and the two had drifted only in their log
//! strings. Adding MPD would have made it three copies, each free to
//! forget an emit and desync the UI, so the logic lives here once.
//!
//! Everything is `async` and awaits rather than spawning: callers on a
//! sync callback thread (souvlaki, the tray) wrap these in
//! `tauri::async_runtime::spawn` themselves, and callers already inside
//! a task (MPD) just await, which lets them report success back to
//! their client. [`play`] and [`toggle_play_pause`] are the exceptions:
//! a menu item, a window message or an OS-overlay callback calls them,
//! so they are sync and spawn the one branch that needs the database.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::RwLock;

use crate::{
    audio::{
        engine::{AudioCmd, LoadIntent},
        AudioEngine, PlayerState,
    },
    commands,
    error::{AppError, AppResult},
    queue::{self, Direction, QueueTrack},
    state::{ActiveProfile, AppState, ProfilePool},
};

/// Seek-to-start threshold for "previous", in milliseconds.
///
/// Past this point into a track, "previous" restarts the current track
/// instead of stepping back one — the rule Spotify, Apple Music and
/// every hardware transport share, so muscle memory carries over.
const PREVIOUS_RESTART_THRESHOLD_MS: u64 = 3000;

/// Outcome of a queue-moving action, so callers that must answer a
/// client (MPD) can tell "done" from "there was nothing to do".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// A new track was handed to the decoder.
    Track,
    /// The current track was restarted from 0 (the "previous" rule).
    Restarted,
    /// Nothing to move to — empty queue, or at an edge with repeat off.
    Nothing,
}

/// Start playing: resume a paused track, or load the resume point when
/// nothing is open. Never pauses.
///
/// The counterpart of [`toggle_play_pause`] for surfaces that expose a
/// *separate* Play button — the OS media overlay, MPD's `play` and
/// `pause 0` — where a toggle would pause a playing track instead of
/// doing nothing.
///
/// Those surfaces used to send `AudioCmd::Resume` straight to the engine.
/// The decoder only handles it inside the pause loop, so with nothing
/// open it was dropped and Play did nothing at all: after a launch, and
/// at the end of the queue (#609).
/// Sync wrapper for callback threads (souvlaki, the tray): spawns
/// [`play_and_wait`] and logs what it returns. A caller already inside a
/// task awaits that directly instead, and can answer its client.
///
/// While a music video is open the OS overlay shows the track paused, so
/// Play is the one button it offers: here it plays or pauses the clip,
/// where [`play_and_wait`]'s Play (MPD's) only ever plays it.
pub fn play(app: &AppHandle, label: &str) {
    if crate::wavesync::forward_if_following(app, crate::wavesync::Control::Play) {
        return;
    }
    if route_to_clip(app, ClipControl::Toggle) {
        return;
    }
    let app = app.clone();
    let label = label.to_owned();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = play_and_wait(&app).await {
            tracing::warn!(%err, "{label} play: failed");
        }
    });
}

/// Whether the main window is playing a track's music video (#1073).
///
/// The clip plays in the webview with its own sound while the track waits
/// paused. Without this, a play / pause pressed outside the window — a
/// media key, the tray, a taskbar button, a global shortcut — would start
/// the track under the video, or do nothing to the video at all, which on
/// a six-minute clip is not what anybody pressing Pause means. So while a
/// clip is open those reach it instead, as a `clip:control` event.
///
/// Next and previous are not rerouted: they move the queue, the track
/// starts, and the frontend closes the clip when it does.
static CLIP_OPEN: AtomicBool = AtomicBool::new(false);

pub fn set_clip_open(open: bool) {
    CLIP_OPEN.store(open, Ordering::Release);
}

/// Whether a music video is open, so something is audible while the track
/// waits paused under it. Read by the Linux sink watch, which pauses the
/// clip rather than nothing when the device under it goes away, and by
/// close-to-tray, which keeps the webview the clip plays in.
pub fn clip_is_open() -> bool {
    CLIP_OPEN.load(Ordering::Acquire)
}

/// What a surface asked of the clip, as the `clip:control` payload.
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum ClipControl {
    Play,
    Pause,
    Toggle,
    /// The clip closes: Stop ends the visit, and the track stops too.
    Stop,
}

/// Hand `control` to an open clip. `false` when none is open, or the event
/// could not be sent, and the caller drives the track as usual.
fn route_to_clip(app: &AppHandle, control: ClipControl) -> bool {
    if !CLIP_OPEN.load(Ordering::Acquire) {
        return false;
    }
    match app.emit("clip:control", control) {
        Ok(()) => true,
        Err(err) => {
            tracing::warn!(%err, "could not hand a control to the open clip");
            false
        }
    }
}

/// Stop, for the OS media overlay: an open clip closes (a `clip:control`
/// `stop`), and the track stops as it would without one.
pub fn stop(app: &AppHandle) {
    route_to_clip(app, ClipControl::Stop);
    if let Some(engine) = app.try_state::<Arc<AudioEngine>>() {
        let _ = engine.send(AudioCmd::Stop);
    }
}

/// Previous past [`PREVIOUS_RESTART_THRESHOLD_MS`]: the track starts over.
/// While a music video is open the track waits paused under it, and a seek
/// alone would leave it there with the clip still playing: Previous means
/// the music, so the track plays from its start and the clip gives way
/// (the frontend closes it when the track starts). Shared by the frontend's
/// command and the other surfaces.
///
/// The track starts through [`start_track`], not a bare `Resume`: an
/// output rebuild during the clip parks the paused track with nothing
/// loaded, the decoder drops a `Resume` then, and Previous did nothing —
/// the track stayed stopped and the clip stayed open. On a machine where
/// the sound server drops the stream each time a clip opens, that was the
/// usual case, not a rare one.
pub async fn restart_current(app: &AppHandle) -> AppResult<()> {
    if let Some(result) =
        crate::wavesync::guest_control(app, crate::wavesync::Control::Seek(0)).await
    {
        return result;
    }
    let engine = app.state::<Arc<AudioEngine>>();
    engine.seek(0)?;
    if CLIP_OPEN.load(Ordering::Acquire) {
        start_track(app).await?;
    }
    Ok(())
}

/// Seek the track to `ms`, for every surface (the player, MPD, the OS media
/// overlay). On a WaveSync guest it is a request to the host, whose position
/// is the session's: a seek of the guest's own would only be put back by its
/// follower. Otherwise the engine seeks, and the overlay and Discord are told,
/// since a seek changes no playback state and no state hook fires.
pub async fn seek(app: &AppHandle, ms: u64) -> AppResult<()> {
    if let Some(result) =
        crate::wavesync::guest_control(app, crate::wavesync::Control::Seek(ms)).await
    {
        return result;
    }
    let engine = app.state::<Arc<AudioEngine>>();
    engine.seek(ms)?;
    if let Some(controls) = app.try_state::<crate::media_controls::MediaControlsHandle>() {
        controls.update_playback(engine.shared().state(), ms);
    }
    if let Some(presence) = app.try_state::<crate::discord_presence::DiscordPresenceHandle>() {
        presence.update_playback(engine.shared().state(), ms);
    }
    Ok(())
}

/// Pause, for a surface with a separate Pause button (the OS media
/// overlay): the open clip's if there is one, else the track's.
pub fn pause(app: &AppHandle) {
    if crate::wavesync::forward_if_following(app, crate::wavesync::Control::Pause) {
        return;
    }
    if route_to_clip(app, ClipControl::Pause) {
        return;
    }
    if let Some(engine) = app.try_state::<Arc<AudioEngine>>() {
        let _ = engine.send(AudioCmd::Pause);
    }
}

/// [`play`]'s rule, awaited, so MPD can answer its client once the work
/// is done rather than once it is queued.
pub async fn play_and_wait(app: &AppHandle) -> AppResult<()> {
    if let Some(result) = crate::wavesync::guest_control(app, crate::wavesync::Control::Play).await
    {
        return result;
    }
    // The open music video's Play, for the overlay and MPD alike.
    if route_to_clip(app, ClipControl::Play) {
        return Ok(());
    }
    start_track(app).await
}

/// Play the track, whatever state it is in: resume a paused one, load the
/// session from where it was otherwise — a session an output rebuild
/// parked first, then the persisted resume point ([`resume_last`]). A bare
/// `AudioCmd::Resume` only ever reaches a paused track.
async fn start_track(app: &AppHandle) -> AppResult<()> {
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        return Ok(());
    };
    match engine.shared().state() {
        // Already playing, or a track is already on its way: Play is a
        // no-op here, not a restart.
        PlayerState::Playing | PlayerState::Loading => Ok(()),
        PlayerState::Paused => engine.send(AudioCmd::Resume),
        // No track open: `AudioCmd::Resume` would be dropped, so load the
        // persisted resume point instead — what the in-app Play button
        // does through `player_resume_last`.
        PlayerState::Idle | PlayerState::Ended => resume_last(app).await,
    }
}

/// Pause when playing, resume when paused, otherwise start the resume
/// point — the rule the in-app Play button follows.
///
/// Reads the engine's state (an atomic) at click time, so a surface can
/// offer one "play / pause" control instead of two stateful ones it would
/// have to keep in sync.
///
/// `AudioCmd::Resume` only reaches a paused track. From `Idle` or `Ended`
/// the decoder has no track open and drops it, which left this control
/// dead after launch and at the end of the queue; those states load the
/// persisted resume point through [`resume_last`] instead. `Loading` is
/// left alone: a track is already on its way.
pub fn toggle_play_pause(app: &AppHandle, label: &str) {
    if crate::wavesync::forward_if_following(app, crate::wavesync::Control::Toggle) {
        return;
    }
    if route_to_clip(app, ClipControl::Toggle) {
        return;
    }
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        return;
    };
    let cmd = match engine.shared().state() {
        PlayerState::Playing => AudioCmd::Pause,
        PlayerState::Paused => AudioCmd::Resume,
        PlayerState::Idle | PlayerState::Ended => {
            let app = app.clone();
            let label = label.to_owned();
            tauri::async_runtime::spawn(async move {
                if let Err(err) = resume_last(&app).await {
                    tracing::warn!(%err, "{label} play_pause: resume failed");
                }
            });
            return;
        }
        PlayerState::Loading => return,
    };
    if let Err(err) = engine.send(cmd) {
        tracing::warn!(%err, "{label} play_pause: send failed");
    }
}

/// Load the persisted last track at its saved position and play it — or,
/// when the track the engine is on ran to its end, that track from its
/// start ([`queue::resume_target`]).
///
/// Behind both the in-app Play button from idle
/// (`commands::player::player_resume_last`) and [`toggle_play_pause`].
pub async fn resume_last(app: &AppHandle) -> AppResult<()> {
    if let Some(result) = crate::wavesync::guest_control(app, crate::wavesync::Control::Play).await
    {
        return result;
    }
    let state = app.state::<AppState>();
    let engine = app.state::<Arc<AudioEngine>>();
    // One resume at a time (#609). Two Play events landing together — a
    // double tap on the OS overlay, a client sending `play` twice — both
    // read `Idle` and both land here, and each awaits the database below
    // before sending its `LoadAndPlay`, so the second would restart the
    // track the first just started. Guarding here rather than in `play`
    // covers every caller: the tray, the taskbar buttons and the in-app
    // button through `player_resume_last`.
    let Some(_resume) = engine.begin_resume() else {
        tracing::debug!("resume already in flight; ignoring this play");
        return Ok(());
    };
    // The intent starts here, not at the send below (#622). Everything
    // between the two is database work, and a Next pressed during it is a
    // newer choice than this resume — the guard above only stops a second
    // resume, not a different action.
    let intent = engine.next_load_intent();
    // A rebuild parked a session rather than resuming it (#611, #617).
    // That snapshot beats the persisted resume point: it is the very load
    // that was interrupted, radio stations and server tracks included —
    // neither of which the resume point can describe, since it only ever
    // names a library track. Nothing was relabelled when the session was
    // parked, so this needs no `track:changed` of its own either.
    if let Some(parked) = engine.peek_parked_resume() {
        let _publish = engine.lock_publish().await;
        if !engine.claim_dispatch(intent) {
            tracing::debug!("parked resume superseded by a newer playback intent; dropping it");
            return Ok(());
        }
        // Only now is it spent. Taking it before the claim looked
        // equivalent — a newer selection is playing something else
        // anyway — but a producer can claim and then give up without
        // loading (a queue step whose cursor write fails, for one), and
        // the park would be gone with nothing playing. The next Play
        // would then fall back to the persisted resume point, which is
        // always a library track: exactly the radio-comes-back-as-a-local-track
        // case #617 set out to fix.
        engine.clear_parked_resume();
        let previous = engine.shared().state();
        let published = engine
            .shared()
            .try_set_state(previous, PlayerState::Loading);
        let sent = engine.send(parked.into_command(intent));
        if sent.is_err() && published {
            engine
                .shared()
                .try_set_state(PlayerState::Loading, previous);
        }
        return sent;
    }
    // A channel's episodes are still the queue, stopped rather than finished:
    // the episode under the cursor picks up from its row, since the resume point
    // below only ever names a library track.
    if crate::podcast::playback::resume(app, intent).await? {
        return Ok(());
    }
    // One lock for both: two awaits could straddle a profile switch and
    // pair one profile's resume point with the other's id.
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    // A track that ran to its end starts over, whatever the stored point
    // says (#1109). Its id is this profile's: a profile switch clears the
    // engine's track before it swaps the pool.
    let finished = engine.shared().finished_track_id();
    let Some((track, position_ms)) = queue::resume_target(&pool, finished).await? else {
        return Err(AppError::Other("no resume point available".into()));
    };
    let path = commands::player::play_path(&state, &pool, profile_id, &track).await;
    let replay_gain = commands::player::fetch_replay_gain(&pool, track.id).await;
    // A Next pressed while this resume was in the database has already
    // claimed the dispatch, which means the load below would be dropped
    // (#622, #632). Publish nothing then: emitting the resumed track would
    // relabel the player bar over the track that is actually playing, and
    // `Loading` would strand every surface that gates on it. Claiming
    // rather than merely reading also stops a *later* resume-shaped
    // producer from publishing over this one.
    let _publish = engine.lock_publish().await;
    // Where the user dragged the bar while nothing was loaded (#1129), if
    // no other load has claimed the dispatch since. The marks are read
    // under the lock and before this resume's own claim, which would
    // otherwise make the seek look stale; the seek itself is taken only
    // once the claim is made, so a resume that is superseded there, or
    // failed before here, leaves it for the next, and a seek made in
    // between is the one taken. A seek is a choice and is taken as asked,
    // its last two seconds included, over the stored point and over a
    // finished track's start alike.
    let seek_marks = engine.idle_marks();
    if !engine.claim_dispatch(intent) {
        tracing::debug!("resume superseded by a newer playback intent; dropping it");
        return Ok(());
    }
    let position_ms = engine.take_held_seek(seek_marks).unwrap_or(position_ms);
    commands::player::emit_track_changed(app, &state.paths, &track, Some(profile_id));
    // The guard above can't cover the last stretch: once the command is in
    // the channel, the decoder still has to pick it up, and until it
    // transitions to `Loading` a Play landing in between reads `Idle` and
    // starts a second resume. Publishing `Loading` here closes that window
    // for every surface that gates on the state — `play`, the tray's
    // `toggle_play_pause` — and the decoder emits the matching
    // `player:state` a beat later. Restored if the send fails, so a dead
    // channel can't leave the player claiming to load forever.
    //
    // Conditional on the state not having moved since: the check above
    // closes the window that lasts as long as a database read, but the
    // decoder can still be handed a newer load in the instant that
    // follows, and a blind store would then overwrite the transition it
    // published for that other track.
    let previous = engine.shared().state();
    let published = engine
        .shared()
        .try_set_state(previous, PlayerState::Loading);
    let sent = engine.send(AudioCmd::LoadAndPlay {
        intent,
        path,
        start_ms: position_ms,
        track_id: track.id,
        duration_ms: track.duration_ms.max(0) as u64,
        source_type: "manual".into(),
        source_id: None,
        replay_gain,
    });
    if sent.is_err() && published {
        // Only ours to undo, and only while it is still what we wrote.
        engine
            .shared()
            .try_set_state(PlayerState::Loading, previous);
    }
    sent
}

/// Hand a track to the decoder and tell every listener about it.
///
/// This is the tail every action shares. `emit_track_changed` feeds the
/// UI, the OS overlay and Discord; `emit_queue_changed` makes the queue
/// panel re-read. Skipping either leaves a surface showing the previous
/// track, which is precisely the class of bug that duplicating this
/// sequence kept producing.
///
/// The caller holds the publish lock it claimed the dispatch and moved the
/// cursor under, and minted the track's server ticket before taking it
/// ([`commands::player::mint_ahead`]).
async fn load_and_play(
    app: &AppHandle,
    pool: &sqlx::SqlitePool,
    track: QueueTrack,
    profile_id: i64,
    intent: LoadIntent,
) {
    let engine = app.state::<Arc<AudioEngine>>();
    let state = app.state::<AppState>();
    let path = commands::player::path_now(pool, profile_id, &track).await;
    commands::player::emit_track_changed(app, &state.paths, &track, Some(profile_id));
    commands::player::emit_queue_changed(app);
    let replay_gain = commands::player::fetch_replay_gain(pool, track.id).await;
    let _ = engine.send(AudioCmd::LoadAndPlay {
        intent,
        path,
        start_ms: 0,
        track_id: track.id,
        duration_ms: track.duration_ms.max(0) as u64,
        source_type: "manual".into(),
        source_id: None,
        replay_gain,
    });
}

/// Step the queue one entry in `direction` and play what lands.
///
/// `label` only tags the log lines so a failure can be traced back to
/// the surface that triggered it (`"tray"`, `"mpd"`, …).
pub async fn step(app: &AppHandle, direction: Direction, label: &str) -> Moved {
    let control = match direction {
        Direction::Next => crate::wavesync::Control::Next,
        Direction::Previous => crate::wavesync::Control::Previous,
    };
    if crate::wavesync::guest_control(app, control).await.is_some() {
        return Moved::Nothing;
    }
    let state = app.state::<AppState>();
    // Claimed with the key press (#622), before the profile snapshot and
    // the queue advance below — a resume still preparing when this lands
    // is older than this step, however much faster it finishes.
    let intent = app.state::<Arc<AudioEngine>>().next_load_intent();
    // Hosting WaveSync: a guest's track may come next, or this may be the
    // way back from one.
    let turn = match direction {
        Direction::Next => crate::wavesync::Turn::Next,
        Direction::Previous => crate::wavesync::Turn::Previous,
    };
    if crate::wavesync::host_turn(app, turn, intent).await {
        return Moved::Track;
    }
    // One atomic snapshot: the pool and the profile id come from the same
    // read guard, so a profile switch can't slip a mismatched pair between
    // two separate `require_*` calls.
    let (pool, profile_id) = match state.require_profile_snapshot().await {
        Ok(pair) => pair,
        Err(err) => {
            tracing::warn!(%err, surface = label, "player action: no profile pool");
            return Moved::Nothing;
        }
    };
    let repeat = queue::read_repeat_mode(&pool).await;
    let engine = app.state::<Arc<AudioEngine>>();
    // Peeked, then committed only once this load has claimed the dispatch
    // (#632): a step whose load the decoder would drop must not leave the
    // cursor on a track nothing is playing. Held from before the peek to
    // past `load_and_play`, so the index cannot be committed onto a queue
    // somebody else replaced in between. A server ticket is minted before.
    commands::player::mint_ahead(
        &state,
        &pool,
        profile_id,
        queue::peek_step(&pool, direction, repeat),
    )
    .await;
    let _publish = engine.lock_publish().await;
    // Autoplay, as `player_next` does it: only a step forward grows the
    // queue, and a step that gives up — lost claim or failed read or
    // write — takes the batch back out.
    let topped_up = if matches!(direction, Direction::Next) {
        crate::autoplay::top_up_or_log(&pool, repeat, label).await
    } else {
        None
    };
    let (index, track) = match queue::peek_step(&pool, direction, repeat).await {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            crate::autoplay::undo_if_added(topped_up, &pool).await;
            return Moved::Nothing;
        }
        Err(err) => {
            tracing::warn!(%err, surface = label, "player action: advance failed");
            crate::autoplay::undo_if_added(topped_up, &pool).await;
            return Moved::Nothing;
        }
    };
    if !engine.claim_dispatch(intent) {
        tracing::debug!(surface = label, "step superseded by a newer selection");
        crate::autoplay::undo_if_added(topped_up, &pool).await;
        return Moved::Nothing;
    }
    if let Err(err) = queue::commit_index(&pool, index).await {
        tracing::warn!(%err, surface = label, "player action: cursor write failed");
        crate::autoplay::undo_if_added(topped_up, &pool).await;
        return Moved::Nothing;
    }
    load_and_play(app, &pool, track, profile_id, intent).await;
    Moved::Track
}

/// Advance to the next queue entry.
pub async fn next(app: &AppHandle, label: &str) -> Moved {
    if let Some(moved) = try_podcast_advance(app, Direction::Next, label).await {
        return moved;
    }
    if let Some(moved) = try_external_advance(app, Direction::Next, label).await {
        return moved;
    }
    #[cfg(feature = "sync_v2")]
    if let Some(moved) = try_remote_advance(app, Direction::Next, label).await {
        return moved;
    }
    step(app, Direction::Next, label).await
}

/// Go back, applying the [`PREVIOUS_RESTART_THRESHOLD_MS`] rule.
pub async fn previous(app: &AppHandle, label: &str) -> Moved {
    // A guest asks the host before looking at its own position: the rule is
    // the host's, applied to where the host is, which may be the other side
    // of the threshold.
    if crate::wavesync::guest_control(app, crate::wavesync::Control::Previous)
        .await
        .is_some()
    {
        return Moved::Nothing;
    }
    let engine = app.state::<Arc<AudioEngine>>();
    if engine.position_ms() > PREVIOUS_RESTART_THRESHOLD_MS {
        if let Err(err) = restart_current(app).await {
            tracing::warn!(%err, "{label} previous: restart failed");
        }
        return Moved::Restarted;
    }
    if let Some(moved) = try_podcast_advance(app, Direction::Previous, label).await {
        return moved;
    }
    if let Some(moved) = try_external_advance(app, Direction::Previous, label).await {
        return moved;
    }
    #[cfg(feature = "sync_v2")]
    if let Some(moved) = try_remote_advance(app, Direction::Previous, label).await {
        return moved;
    }
    step(app, Direction::Previous, label).await
}

/// Every volume the user set, counted. The sleep timer's fade sets the
/// engine's volume too, holding this lock for each step; a count that moved
/// since the fade began means the user chose a level, which the fade then
/// leaves alone. A count, not a comparison of levels: the decoder applies
/// queued volume commands late, so a level read back can be the fade's own.
static VOLUME_WRITES: std::sync::Mutex<u64> = std::sync::Mutex::new(0);

/// The user's volume writes, locked. Never held across an await.
pub(crate) fn volume_writes() -> std::sync::MutexGuard<'static, u64> {
    VOLUME_WRITES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Set the playback volume (`0.0..=1.0`, saturated) and tell every
/// window. Returns the value the engine was given.
///
/// Each window runs its own `PlayerContext` over one engine, so a change
/// that no `player:volume-changed` announces leaves the sliders showing a
/// volume the output no longer plays at — which is what MPD's `setvol`
/// did before it came through here. Persisted to
/// `profile_setting['player.volume']` (0-100) on a best-effort basis: a
/// profile pool that is gone does not undo the change.
pub async fn set_volume(app: &AppHandle, value: f32) -> AppResult<f32> {
    let engine = app.state::<Arc<AudioEngine>>();
    let clamped = value.clamp(0.0, 1.0);
    let (write, profile) = hear_volume(&app.state::<AppState>().profile, || {
        engine.send(AudioCmd::SetVolume(value))?;
        // Published now as well as by the decoder when it drains the
        // command (the same plain store): a second nudge read before that
        // — during a slow track open, say — would otherwise start from the
        // old value and three presses would move the volume one step.
        engine.shared().set_volume(clamped);
        Ok(())
    })
    .await?;
    // Emitted after the clamp so every listener adopts the value the
    // engine really got.
    let _ = app.emit(
        "player:volume-changed",
        commands::player::VolumeChangedPayload { volume: clamped },
    );

    if let Some((pool, profile_id)) = profile {
        if let Err(err) = save_volume(&pool, profile_id, clamped, write).await {
            tracing::warn!(%err, "player.volume not saved");
        }
    }
    Ok(clamped)
}

/// Have the user's volume heard through `hear`, and count it. Returns the
/// count, and the profile to save it into when one is active.
///
/// All under the profile lock a switch takes for writing, which it holds for
/// the swap alone: a level heard before the swap is saved into the profile
/// being left and gives way to the next one's, and one heard after it is the
/// next profile's. Read on its own, the profile could be the next one for a
/// level the last one was set to.
pub(crate) async fn hear_volume(
    slot: &RwLock<Option<ActiveProfile>>,
    hear: impl FnOnce() -> AppResult<()>,
) -> AppResult<(u64, Option<(ProfilePool, i64)>)> {
    let active = slot.read().await;
    // Counted under the lock the sleep timer's fade writes under, so the
    // fade sees this choice before its next step and leaves it.
    let mut writes = volume_writes();
    hear()?;
    *writes += 1;
    let profile = active.as_ref().map(|p| (p.lease(), p.profile_id));
    Ok((*writes, profile))
}

/// Save the level of the `write`th volume the user set, unless a later one
/// was asked to be saved in the same profile: of two at once, the last one
/// heard is the one kept, and a slider's moves do not queue up behind a busy
/// database.
///
/// In an order of its own, not the other settings' turn: the volume is
/// heard before it is saved, so what orders it is its count.
pub(crate) async fn save_volume(
    pool: &sqlx::SqlitePool,
    profile_id: i64,
    volume: f32,
    write: u64,
) -> sqlx::Result<()> {
    /// The newest write asked for in each profile. Kept when another one is
    /// saved into: a change made just before a switch may still be on its way.
    static NEWEST: std::sync::Mutex<BTreeMap<i64, u64>> = std::sync::Mutex::new(BTreeMap::new());
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let newest = || NEWEST.lock().unwrap_or_else(|e| e.into_inner());
    {
        let mut newest = newest();
        let latest = newest.entry(profile_id).or_default();
        *latest = write.max(*latest);
    }
    let _saving = ONE_AT_A_TIME.lock().await;
    if newest()
        .get(&profile_id)
        .is_some_and(|latest| *latest > write)
    {
        return Ok(());
    }
    sqlx::query(
        "UPDATE profile_setting
            SET value = ?, updated_at = ?
          WHERE key = 'player.volume'",
    )
    .bind(((volume * 100.0).round() as i64).to_string())
    .bind(chrono::Utc::now().timestamp_millis())
    .execute(pool)
    .await?;
    Ok(())
}

/// Move the volume by `delta` points of 100, the step the in-app arrow
/// keys take, from what the engine plays now.
pub async fn nudge_volume(app: &AppHandle, delta: i32, label: &str) {
    // One nudge at a time: each press is its own task, and two that read
    // the volume before either has written it would both land on the same
    // step.
    static NUDGE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one_at_a_time = NUDGE.lock().await;
    let current = {
        let engine = app.state::<Arc<AudioEngine>>();
        (engine.shared().volume() * 100.0).round() as i32
    };
    let next = (current + delta).clamp(0, 100);
    if next == current {
        return;
    }
    if let Err(err) = set_volume(app, next as f32 / 100.0).await {
        tracing::warn!(%err, surface = label, "player action: volume failed");
    }
}

/// Like or unlike the track playing now.
///
/// Only a library track has a heart: radio, a remote-queue track and a
/// file played without importing it all run under a negative sentinel id
/// (`current_track_id` is 0 when nothing is open), and the in-app ♥ is
/// hidden for them, so this does nothing there either.
pub async fn toggle_like_current(app: &AppHandle, label: &str) {
    let track_id = app
        .state::<Arc<AudioEngine>>()
        .shared()
        .current_track_id
        .load(std::sync::atomic::Ordering::Acquire);
    if track_id <= 0 {
        tracing::debug!(surface = label, "like: no library track playing");
        return;
    }
    if let Err(err) = commands::track::toggle_like(app, track_id).await {
        tracing::warn!(%err, surface = label, "player action: like failed");
    }
}

/// Turn shuffle on or off, for a surface that can only say which — the OS
/// media controls, MPD's `random`. Returns whether anything changed.
///
/// Turning it on picks the grouping the listener last chose, as the
/// player's own button does. Asking for the state already in force does
/// nothing: going through [`commands::player::set_shuffle_mode`] again
/// would re-shuffle the queue under the listener, and an MPRIS client may
/// write `Shuffle` with the value it just read.
///
/// The mode is saved before anyone is told; then every window and the OS
/// overlay hear the mode in force through
/// [`commands::player::emit_options_changed`] — changed or not, so a
/// client that asked is answered either way.
pub async fn set_shuffle(app: &AppHandle, on: bool) -> AppResult<bool> {
    let pool = app.state::<AppState>().require_profile_pool().await?;
    let engine = app.state::<Arc<AudioEngine>>();
    // Read and changed under the publish lock, as the player's own toggle:
    // two requests at once both count from the state the other left.
    let changed = crate::audio::next_track::edit_queue(engine.lock_publish(), async {
        let current = queue::read_shuffle_mode(&pool).await;
        let remembered = queue::read_shuffle_grouping_preference(&pool).await;
        let Some(mode) = current.switched(on, remembered) else {
            return Ok(false);
        };
        commands::player::set_shuffle_mode(&pool, &engine, mode)
            .await
            .map(|()| true)
    })
    .await?;
    if changed {
        // Reordered in place: the queue panel refetches, and the decoder
        // re-reads what comes next.
        commands::player::emit_queue_changed(app);
        crate::audio::next_track::revise_soon(app);
    }
    commands::player::emit_options_changed(app, &pool).await;
    Ok(changed)
}

/// Put a repeat mode in force, for a surface that names it rather than
/// cycling — the OS media controls. Returns whether anything changed.
///
/// Same contract as [`set_shuffle`]: saved first, nothing done when it is
/// already the mode, everyone told the mode in force afterwards.
pub async fn set_repeat(app: &AppHandle, mode: queue::RepeatMode) -> AppResult<bool> {
    let pool = app.state::<AppState>().require_profile_pool().await?;
    let engine = app.state::<Arc<AudioEngine>>();
    // Under the publish lock, which a prefetch holds while it reads the
    // mode, so it never sends the next track by the mode this replaces.
    let changed = crate::audio::next_track::edit_queue(engine.lock_publish(), async {
        if queue::read_repeat_mode(&pool).await == mode {
            return Ok(false);
        }
        queue::write_repeat_mode(&pool, mode).await.map(|()| true)
    })
    .await?;
    if changed {
        // Repeat decides what follows the last track.
        crate::audio::next_track::revise_soon(app);
    }
    commands::player::emit_options_changed(app, &pool).await;
    Ok(changed)
}

/// When a channel's episodes are the queue, advance it instead of the local
/// one. Same contract as [`try_remote_advance`].
async fn try_podcast_advance(app: &AppHandle, direction: Direction, label: &str) -> Option<Moved> {
    if !app.state::<AppState>().podcast_playback.is_active() {
        return None;
    }
    let intent = app.state::<Arc<AudioEngine>>().next_load_intent();
    let step = crate::podcast::playback::Step::Asked(direction);
    match crate::podcast::playback::advance(app, step, intent).await {
        Ok(true) => Some(Moved::Track),
        Ok(false) => Some(Moved::Nothing),
        Err(err) => {
            tracing::warn!(%err, surface = label, "episode player action: advance failed");
            Some(Moved::Nothing)
        }
    }
}

/// When files played without importing them are the queue, advance it
/// instead of the local one. Same contract as [`try_remote_advance`].
async fn try_external_advance(app: &AppHandle, direction: Direction, label: &str) -> Option<Moved> {
    if !app.state::<AppState>().external_playback.is_active() {
        return None;
    }
    let intent = app.state::<Arc<AudioEngine>>().next_load_intent();
    match crate::external_playback::advance(app, direction, intent).await {
        Ok(true) => Some(Moved::Track),
        Ok(false) => Some(Moved::Nothing),
        Err(err) => {
            tracing::warn!(%err, surface = label, "file player action: advance failed");
            Some(Moved::Nothing)
        }
    }
}

/// When a remote play queue is active, advance it instead of the local
/// queue. Returns `Some(Moved)` when it handled the step, `None` to fall
/// through to the local `queue_item` path.
#[cfg(feature = "sync_v2")]
async fn try_remote_advance(app: &AppHandle, direction: Direction, label: &str) -> Option<Moved> {
    if !app.state::<AppState>().remote_playback.is_active() {
        return None;
    }
    // Claimed here, which is still the moment of the key press: everything
    // above it is a synchronous read. `advance` mints none of its own so
    // that a Next and an auto-advance are each ordered from their own
    // origin (#622).
    let intent = app.state::<Arc<AudioEngine>>().next_load_intent();
    match crate::remote::playback::advance(app, direction, intent).await {
        // A track was actually loaded.
        Ok(true) => Some(Moved::Track),
        // End of queue (repeat off) — the session stopped, nothing new plays —
        // or overtaken by something newer, which is what plays.
        Ok(false) => Some(Moved::Nothing),
        Err(err) => {
            tracing::warn!(%err, surface = label, "remote player action: advance failed");
            Some(Moved::Nothing)
        }
    }
}

/// Jump to queue row `row` (`queue_item.id`) wherever it stands at the
/// jump: its index is read under the publish lock, so a reorder between the
/// gesture and the jump still plays the row chosen, and a row taken out
/// meanwhile plays nothing. `intent` is the gesture's, claimed when it
/// started, before whatever it awaited.
pub async fn play_row_with(
    app: &AppHandle,
    pool: &sqlx::SqlitePool,
    profile_id: i64,
    row: i64,
    label: &str,
    intent: LoadIntent,
) -> Moved {
    if crate::wavesync::refuse_own_playback(app).is_err() {
        return Moved::Nothing;
    }
    let engine = app.state::<Arc<AudioEngine>>();
    // A server ticket minted before the lock, as for a step.
    let state = app.state::<AppState>();
    commands::player::mint_ahead(&state, pool, profile_id, async {
        match queue::row_index(pool, row).await? {
            Some((index, _)) => queue::peek_jump(pool, index).await,
            None => Ok(None),
        }
    })
    .await;
    let _publish = engine.lock_publish().await;
    let (index, track_id) = match queue::row_index(pool, row).await {
        Ok(Some(found)) => found,
        Ok(None) => return Moved::Nothing,
        Err(err) => {
            tracing::warn!(%err, surface = label, "player action: row lookup failed");
            return Moved::Nothing;
        }
    };
    let track = match queue::peek_jump(pool, index).await {
        Ok(Some((at, track))) if at == index && track.id == track_id => track,
        Ok(_) => return Moved::Nothing,
        Err(err) => {
            tracing::warn!(%err, surface = label, "player action: jump_to failed");
            return Moved::Nothing;
        }
    };
    if !engine.claim_dispatch(intent) {
        tracing::debug!(surface = label, "jump superseded by a newer selection");
        return Moved::Nothing;
    }
    if let Err(err) = queue::commit_index(pool, index).await {
        tracing::warn!(%err, surface = label, "player action: cursor write failed");
        return Moved::Nothing;
    }
    load_and_play(app, pool, track, profile_id, intent).await;
    Moved::Track
}

/// Jump to an absolute queue position and play it.
///
/// Mirrors `commands::player::player_jump_to_index`, which the frontend
/// uses for a double-click in the queue panel.
/// Jump to an absolute queue position and play it, driving an
/// already-held profile snapshot.
///
/// Mirrors `commands::player::player_jump_to_index` (which the frontend uses
/// for a double-click in the queue panel). The MPD `play` / `playid` / `seek`
/// / `seekid` handlers validate a position against the queue and then call
/// this with the SAME snapshot, so no reacquire can slip a different profile
/// in between the check and the jump.
pub async fn play_at_index_with(
    app: &AppHandle,
    pool: &sqlx::SqlitePool,
    profile_id: i64,
    position: i64,
    label: &str,
) -> Moved {
    if crate::wavesync::refuse_own_playback(app).is_err() {
        return Moved::Nothing;
    }
    let intent = app.state::<Arc<AudioEngine>>().next_load_intent();
    // Same as `step`: lock, peek, claim, then move the cursor (#632).
    let engine = app.state::<Arc<AudioEngine>>();
    let state = app.state::<AppState>();
    commands::player::mint_ahead(&state, pool, profile_id, queue::peek_jump(pool, position)).await;
    let _publish = engine.lock_publish().await;
    let (index, track) = match queue::peek_jump(pool, position).await {
        Ok(Some(pair)) => pair,
        Ok(None) => return Moved::Nothing,
        Err(err) => {
            tracing::warn!(%err, surface = label, "player action: jump_to failed");
            return Moved::Nothing;
        }
    };
    if !engine.claim_dispatch(intent) {
        tracing::debug!(surface = label, "jump superseded by a newer selection");
        return Moved::Nothing;
    }
    if let Err(err) = queue::commit_index(pool, index).await {
        tracing::warn!(%err, surface = label, "player action: cursor write failed");
        return Moved::Nothing;
    }
    load_and_play(app, pool, track, profile_id, intent).await;
    Moved::Track
}
