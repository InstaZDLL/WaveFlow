//! Persisting the player's settings per profile, restoring them into the
//! engine when a profile opens, and telling the windows they changed.

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::RwLock;

use crate::{
    audio::{engine::AudioCmd, replay_gain::GainMode, state::SharedPlayback, AudioEngine},
    error::{AppError, AppResult},
    queue::{self},
    state::{lease_profile, while_profile_is, ActiveProfile},
};

use super::*;

/// Repeat + shuffle, emitted so every frontend `PlayerContext` reflects an
/// options change — an external surface (an MPD client toggling `repeat` /
/// `random`, the OS media controls' shuffle and repeat buttons) has no other
/// way to reach the UI, and neither has the *other* window: `player:state`
/// carries only the play-state, and re-reading
/// `player_get_state` would re-apply every audio setting to the engine as a
/// side effect.
///
/// The in-app buttons still flip optimistically, so the window that pressed
/// one receives an echo of a value it already holds — a no-op. Unlike volume
/// these are discrete toggles with no debounce, so there's no stale echo to
/// guard against (#523).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OptionsChangedPayload {
    repeat_mode: String,
    shuffle: bool,
    /// `"off"` / `"tracks"` / `"albums"`. Sent alongside `shuffle`
    /// rather than instead of it: an MPD client can only ever say
    /// on or off, so the boolean stays the one it drives.
    shuffle_mode: String,
}

/// Tell the windows and the OS media controls the shuffle and repeat modes
/// in force. Every change of either passes through here, whichever surface
/// made it, which is what keeps the OS overlay's buttons in step with the
/// player's.
pub(crate) async fn emit_options_changed(app: &AppHandle, pool: &sqlx::SqlitePool) {
    let engine = app.state::<std::sync::Arc<AudioEngine>>();
    // Emitted before the lock the modes were read under is let go: two
    // changes in a row reach the windows in the order they reach the
    // overlay, rather than the older read's event landing last.
    let _publish = engine.lock_publish().await;
    let (mode, repeat) = hand_over_options(app, pool).await;
    let _ = app.emit(
        "player:options-changed",
        OptionsChangedPayload {
            repeat_mode: repeat.as_str().to_string(),
            shuffle: mode.is_on(),
            shuffle_mode: mode.as_str().to_string(),
        },
    );
}

/// Read the shuffle and repeat modes in force and hand them to the OS media
/// controls, under the publish lock every change of either is made under.
///
/// The overlay keeps the last state it was handed, so the order of the
/// hand-overs is what it ends up showing. Under the lock, a read that came
/// before a change is also handed over before it, so an older read never
/// lands last.
pub(crate) async fn publish_options(
    app: &AppHandle,
    pool: &sqlx::SqlitePool,
) -> (queue::ShuffleMode, queue::RepeatMode) {
    let engine = app.state::<std::sync::Arc<AudioEngine>>();
    let _publish = engine.lock_publish().await;
    hand_over_options(app, pool).await
}

/// The read and the hand-over of [`publish_options`], for a caller that
/// already holds the publish lock.
async fn hand_over_options(
    app: &AppHandle,
    pool: &sqlx::SqlitePool,
) -> (queue::ShuffleMode, queue::RepeatMode) {
    let repeat = queue::read_repeat_mode(pool).await;
    let mode = queue::read_shuffle_mode(pool).await;
    if let Some(controls) = app.try_state::<crate::media_controls::MediaControlsHandle>() {
        controls.update_options(mode.is_on(), repeat);
    }
    (mode, repeat)
}

/// Read a `profile_setting` row, logging a query failure rather than
/// swallowing it.
///
/// `None` covers both "no such row" and "the read failed": the callers
/// all resolve to their setting's default either way, deliberately. A
/// profile whose database cannot be read is better left on the neutral
/// defaults than on the settings of the profile before it — leaving the
/// atomic untouched is exactly the leak #698 is about. The warning is
/// what makes the difference visible in a diagnostics log.
pub(super) async fn read_setting(pool: &sqlx::SqlitePool, key: &str) -> Option<String> {
    match sqlx::query_scalar::<_, String>("SELECT value FROM profile_setting WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
    {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!(key, %err, "reading a profile setting failed, using its default");
            None
        }
    }
}

/// The markers the `value_type` CHECK of `profile_setting` and
/// `app_setting` accepts — and the only ones [`persist_setting`] can
/// write, so a marker the table refuses no longer compiles.
#[derive(Clone, Copy, Debug)]
pub(super) enum SettingType {
    Bool,
    Int,
    /// Anything else, decimals included: the table has no marker for
    /// them, and every reader parses the text back.
    Text,
    Json,
}

impl SettingType {
    pub(super) fn as_marker(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Text => "string",
            Self::Json => "json",
        }
    }
}

/// [`write_setting`] in a statement of its own, for a setting that is one
/// row and not saved in a turn: the output device and the exclusive mode.
pub(super) async fn persist_setting(
    pool: &sqlx::SqlitePool,
    key: &str,
    value: impl AsRef<str>,
    value_type: SettingType,
) -> AppResult<()> {
    write_setting(pool, key, value, value_type).await
}

/// Upsert one `profile_setting` row, and report a failure to the caller.
/// On whatever runs the statement: a transaction's connection, for rows
/// that are saved together or not at all.
///
/// A setting is saved **before** the engine gets it, and the error of the
/// write is returned: a value the database refuses then never reaches the
/// engine, and the control that asked rolls back to what both still hold.
/// It used to run after, with its error dropped — the pre-amp, the fallback
/// gain and the playback speed were written with a marker the table's
/// CHECK refuses, every write failed, and the switch, the engine and a
/// page reset all reported a success the next launch undid.
pub(super) async fn write_setting<'e>(
    executor: impl sqlx::SqliteExecutor<'e>,
    key: &str,
    value: impl AsRef<str>,
    value_type: SettingType,
) -> AppResult<()> {
    let result = sqlx::query(
        "INSERT INTO profile_setting (key, value, value_type, updated_at)
         VALUES (?, ?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            value_type = excluded.value_type,
            updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(value.as_ref())
    .bind(value_type.as_marker())
    .bind(chrono::Utc::now().timestamp_millis())
    .execute(executor)
    .await;
    if let Err(err) = &result {
        tracing::warn!(key, %err, "profile setting not saved");
    }
    result?;
    Ok(())
}

/// The `profile_setting` row of an on/off setting, spelled the way the
/// setters have always written it.
pub(super) fn bool_row(key: &'static str, enabled: bool) -> (&'static str, String, SettingType) {
    (
        key,
        if enabled { "true" } else { "false" }.to_string(),
        SettingType::Bool,
    )
}

/// Held by whatever takes an audio setting from its row to the engine or
/// from the engine to its row, over the whole way: of two changes at once,
/// the one saved last is the one that plays, and a restore never puts back
/// what it read before a change.
///
/// One turn for all of them, since a restore covers them all. Taken before
/// the profile lock, which is only ever held under it for a moment. A
/// profile switch takes the profile lock alone, then restores the next
/// profile's settings in a turn of its own.
///
/// Not reentrant: what runs in a turn already saves through
/// [`save_in_turn`], never through [`save_then_apply`], which takes one.
pub(super) static SETTING_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Wait for the turn of a change to the profile `expected`, or to the one
/// active as the change is asked for (`None` back: there was none). The
/// change then goes to that profile or fails: another one may be active by
/// the time the turn comes.
///
/// Its id only, never a lease over the wait: a switch waits for the leases
/// of the profile it leaves.
pub(super) async fn turn_for(
    slot: &RwLock<Option<ActiveProfile>>,
    expected: Option<i64>,
) -> (tokio::sync::MutexGuard<'static, ()>, Option<i64>) {
    let profile_id = match expected {
        Some(id) => Some(id),
        None => lease_profile(slot, None).await.ok().map(|(_, id)| id),
    };
    (SETTING_TURN.lock().await, profile_id)
}

/// Save a setting into the profile its control was acted on, then apply
/// it to the engine (issue #996), in a turn of its own ([`SETTING_TURN`]).
///
/// `expected` is that profile's id, as the frontend captured it when the
/// user acted:
///
/// - **`Some(id)`** — the pool is leased only if `id` is still the active
///   profile, checked under the lock a switch takes; otherwise the command
///   fails with [`AppError::ProfileChanged`](crate::error::AppError) and
///   neither saves nor applies anything. A switch landing between the
///   click and the command can no longer write one profile's choice into
///   the next one.
/// - **`None`** — whatever profile is active as the command is called, for
///   a caller with no profile in mind; one that is left before the turn
///   comes fails the same way. With none active at all the setting is
///   applied without being saved, the contract these commands have always
///   had.
pub(super) async fn save_then_apply(
    profile: &RwLock<Option<ActiveProfile>>,
    expected: Option<i64>,
    rows: &[(&str, String, SettingType)],
    apply: impl FnOnce() -> AppResult<()>,
) -> AppResult<()> {
    let (_turn, profile_id) = turn_for(profile, expected).await;
    save_in_turn(profile, profile_id, rows, apply).await
}

/// [`save_then_apply`] for a setting that needs a profile to be kept in:
/// with none active it fails, and nothing is applied.
pub(super) async fn save_to_profile_then_apply(
    profile: &RwLock<Option<ActiveProfile>>,
    expected: Option<i64>,
    rows: &[(&str, String, SettingType)],
    apply: impl FnOnce() -> AppResult<()>,
) -> AppResult<()> {
    let (_turn, profile_id) = turn_for(profile, expected).await;
    let profile_id = profile_id.ok_or(AppError::NoActiveProfile)?;
    save_in_turn(profile, Some(profile_id), rows, apply).await
}

/// [`save_then_apply`] for a change whose turn it is, `profile_id` as
/// [`turn_for`] gave it: with no profile it is applied without being saved,
/// unless one was opened in the meantime.
///
/// Saved first, all the rows or none, then applied: a value the database
/// refuses never reaches the engine. The lease is released before the
/// engine is touched, and the engine is touched only while the profile the
/// rows went into is still the active one ([`while_profile_is`]): a switch
/// that got in between has restored, or is about to restore, the next
/// profile's own values, and a stale command must not overwrite them. The
/// rows are saved either way — they belong to that profile.
pub(super) async fn save_in_turn(
    profile: &RwLock<Option<ActiveProfile>>,
    profile_id: Option<i64>,
    rows: &[(&str, String, SettingType)],
    apply: impl FnOnce() -> AppResult<()>,
) -> AppResult<()> {
    if profile_id.is_none() {
        return while_profile_is(profile, None, apply)
            .await
            .unwrap_or(Err(AppError::NoActiveProfile));
    }
    {
        let (pool, _) = lease_profile(profile, profile_id).await?;
        let mut tx = pool.begin().await?;
        for (key, value, value_type) in rows {
            write_setting(&mut *tx, key, value, *value_type).await?;
        }
        tx.commit().await?;
    }
    while_profile_is(profile, profile_id, apply)
        .await
        .unwrap_or(Ok(()))
}

/// Read a boolean `profile_setting`. `"true"` / `"1"` read as true and
/// `"false"` / `"0"` as false; a row that is missing, unreadable or
/// holds anything else resolves to `default`.
///
/// Exists so [`restore_profile_audio_settings`] can store every toggle
/// unconditionally: it runs again on a profile *switch*, and a setting
/// only written when its row exists keeps the previous profile's value
/// on a profile that never touched it (#698).
pub(super) async fn read_bool_setting(pool: &sqlx::SqlitePool, key: &str, default: bool) -> bool {
    read_setting(pool, key)
        .await
        .and_then(|v| match v.as_str() {
            // `"1"` / `"0"` are the older spelling, still on disk in
            // libraries that predate the current writers and still
            // accepted everywhere else that reads a boolean setting
            // (`plugins/`, `canvas.rs`, `profile_io/`, …). Reading
            // `"1"` as false would silently turn a setting off.
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            // Anything else is not an answer: keep the default rather
            // than read a typo as "off".
            _ => None,
        })
        .unwrap_or(default)
}

/// What [`restore_profile_audio_settings`] is run for.
#[derive(Clone, Copy)]
pub(crate) enum SettingsRestore {
    /// A launch or a profile switch: everything, whatever the engine holds.
    ///
    /// The volume comes back whatever the sleep timer's fade is doing, and
    /// counts as a level the user chose, so a fade under way leaves it alone
    /// and does not restore over it. Not over a level the user set once the
    /// profile was there: `volume_writes` is their count
    /// ([`crate::player_actions::volume_writes`]) as it became active.
    Activate { volume_writes: u64 },
    /// A page reading the player's state (a main window rebuilt from the
    /// tray, the mini-player): the profile's settings came back when it was
    /// activated, and two of them are left as they are.
    ///
    /// - The volume: a level the user set is heard before it is saved, and
    ///   the sleep timer's fade is never saved, so the row can be older than
    ///   what the engine holds.
    /// - The speed: a change made while a track plays is the decoder's to
    ///   apply, which moves the clock at the speed before it. Stored ahead of
    ///   its command, it would move the position.
    Rehydrate,
}

/// Restore the active profile's audio settings into the engine's
/// process-wide atomics.
///
/// Every setting resolves to its default when its row is missing or
/// unparseable, and is stored either way. That is
/// the whole point: this runs again on a profile *switch*, and a
/// value only written when its row exists keeps the previous
/// profile's setting on a profile that never chose one (#698).
///
/// Called from [`switch_profile`] as the pool is swapped — rather
/// than left to whichever `player_get_state` the frontend makes
/// next — because every getter reads these atomics and nothing
/// orders those reads against that call.
pub(crate) async fn restore_profile_audio_settings(
    slot: &RwLock<Option<ActiveProfile>>,
    profile_id: i64,
    pool: &sqlx::SqlitePool,
    engine: &AudioEngine,
    restore: SettingsRestore,
) {
    restore_settings(
        slot,
        profile_id,
        pool,
        engine.shared(),
        restore,
        // Refused only by a decoder that is gone, which plays nothing.
        |cmd| drop(engine.send(cmd)),
        |stored| {
            // The two that live outside `SharedPlayback`.
            engine.set_pause_on_device_loss(stored.pause_on_device_loss);
            crate::power::set_enabled(stored.keep_awake);
        },
    )
    .await;
    // The simultaneous outputs, in their own turn: this profile's devices,
    // and the switch off when it is not the profile that was active.
    super::extra_outputs::restore(slot, profile_id, pool, &engine.shared().extra_outputs).await;
}

/// [`restore_profile_audio_settings`] on the shared playback state rather
/// than on the engine, so a test can drive it: `send` hands a command to the
/// decoder, `apply_rest` applies what is not in the shared state.
///
/// In one turn ([`SETTING_TURN`]) from the first row read to the last value
/// applied: a change cannot fall in between and be undone. Applied in one
/// step, and only while `profile_id` is the active profile.
///
/// A profile that is activated has the settings of [`StoredSettings::queued`]
/// both stored, for the views that read them next, and sent: a change made in
/// the profile before it may still be in the decoder's queue, behind a track
/// slow to open, and would otherwise be applied over them.
pub(super) async fn restore_settings(
    slot: &RwLock<Option<ActiveProfile>>,
    profile_id: i64,
    pool: &sqlx::SqlitePool,
    shared: &SharedPlayback,
    restore: SettingsRestore,
    send: impl Fn(AudioCmd),
    apply_rest: impl FnOnce(&StoredSettings),
) {
    let _turn = SETTING_TURN.lock().await;
    let stored = StoredSettings::read(pool).await;
    while_profile_is(slot, Some(profile_id), || {
        if let SettingsRestore::Activate { volume_writes } = restore {
            {
                let mut writes = crate::player_actions::volume_writes();
                if *writes == volume_writes {
                    shared.set_volume(stored.volume);
                    send(AudioCmd::SetVolume(stored.volume));
                    *writes += 1;
                }
            }
            // The raw store and not `set_playback_speed`, which would also
            // rebase `samples_played` / `base_offset_ms` against a position
            // we haven't loaded yet, moving the resume point off the
            // persisted value. The first track's lazy resampler init picks
            // the speed up from there.
            shared.restore_user_speed(stored.speed);
            stored.queued().into_iter().for_each(&send);
        }
        apply_rest(&stored);
        stored.apply(shared);
    })
    .await;
}

/// The audio settings of a profile as its rows have them, each one at its
/// default when its row is missing or cannot be read. A hand-edited one is
/// brought into bounds, here or by the setter that takes it, where the mixer
/// or the resampler needs them.
pub(super) struct StoredSettings {
    volume: f32,
    normalize: bool,
    mono: bool,
    balance: i32,
    stereo_width: i32,
    crossfade_ms: u32,
    dsd_taps: u32,
    dsd_dop: bool,
    match_source_rate: bool,
    pause_on_device_loss: bool,
    keep_awake: bool,
    replaygain: bool,
    replaygain_preamp_db: f32,
    replaygain_fallback_db: f32,
    replaygain_prevent_clipping: bool,
    replaygain_mode: GainMode,
    gapless: bool,
    speed: f32,
    keep_pitch: bool,
    pitch_semitones: i32,
    eq: StoredEq,
    smart_crossfade: bool,
    dynamic_crossfade: bool,
    automix: bool,
    visualizer: bool,
}

impl StoredSettings {
    async fn read(pool: &sqlx::SqlitePool) -> Self {
        async fn parsed<T: std::str::FromStr>(pool: &sqlx::SqlitePool, key: &str) -> Option<T> {
            read_setting(pool, key).await.and_then(|v| v.parse().ok())
        }
        Self {
            // Full volume, not the level the profile before it chose, for a
            // profile that never moved the knob. An int 0-100.
            volume: parsed::<i64>(pool, "player.volume")
                .await
                .map_or(1.0, |v| (v.clamp(0, 100) as f32) / 100.0),
            normalize: read_bool_setting(pool, "audio.normalize", false).await,
            mono: read_bool_setting(pool, "audio.mono", false).await,
            // Both clamped by their setters.
            balance: parsed(pool, "audio.balance").await.unwrap_or(0),
            stereo_width: parsed(pool, "audio.stereo_width")
                .await
                .unwrap_or(i32::from(crate::audio::stereo::WIDTH_NEUTRAL)),
            crossfade_ms: parsed(pool, "audio.crossfade_ms").await.unwrap_or(0),
            dsd_taps: parsed(pool, "audio.dsd_precision")
                .await
                .filter(|t| DSD_TAPS_ALLOWED.contains(t))
                .unwrap_or(256),
            dsd_dop: read_bool_setting(pool, "audio.dsd_dop", false).await,
            match_source_rate: read_bool_setting(pool, "audio.match_source_rate", false).await,
            pause_on_device_loss: read_bool_setting(pool, "audio.pause_on_device_loss", true).await,
            keep_awake: read_bool_setting(pool, "playback.keep_awake", true).await,
            replaygain: read_bool_setting(pool, "audio.replaygain", false).await,
            replaygain_preamp_db: parsed(pool, "audio.replaygain_preamp")
                .await
                .map_or(0.0, clamp_replaygain_adjust),
            replaygain_fallback_db: parsed(pool, "audio.replaygain_fallback")
                .await
                .map_or(0.0, clamp_replaygain_adjust),
            replaygain_prevent_clipping: read_bool_setting(
                pool,
                "audio.replaygain_prevent_clipping",
                true,
            )
            .await,
            replaygain_mode: read_setting(pool, "audio.replaygain_mode")
                .await
                .map(|v| GainMode::from_setting(&v))
                .unwrap_or_default(),
            gapless: read_bool_setting(pool, "audio.gapless", true).await,
            // Clamped so a hand-edited row can't resurrect the rubato
            // instability range.
            speed: parsed::<f32>(pool, "audio.playback_speed")
                .await
                .filter(|s| s.is_finite())
                .map_or(1.0, |s| s.clamp(0.5, 2.0)),
            // A profile that never touched them keeps the pitch and does
            // not transpose.
            keep_pitch: read_setting(pool, "audio.keep_pitch")
                .await
                .map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("false")),
            pitch_semitones: parsed(pool, "audio.pitch_semitones").await.unwrap_or(0),
            eq: StoredEq::read(pool).await,
            smart_crossfade: read_bool_setting(pool, "audio.smart_crossfade", false).await,
            dynamic_crossfade: read_bool_setting(pool, "audio.dynamic_crossfade", false).await,
            automix: read_bool_setting(pool, "audio.automix", false).await,
            // Default ON so the spectrum is found without a trip to
            // Settings. The analysis runs on the decoder thread, up to ~30
            // FFTs and spectrum events a second (`EMIT_INTERVAL` in
            // `audio/spectrum.rs`); turning it off short-circuits it
            // entirely.
            visualizer: read_bool_setting(pool, "ui.visualizer", true).await,
        }
    }

    /// The settings a command changes through the decoder's queue, as the
    /// commands it takes them from. Not the volume, whose order is its own.
    fn queued(&self) -> [AudioCmd; 10] {
        [
            AudioCmd::SetNormalize(self.normalize),
            AudioCmd::SetMono(self.mono),
            AudioCmd::SetBalance(self.balance),
            AudioCmd::SetStereoWidth(self.stereo_width),
            AudioCmd::SetCrossfade(self.crossfade_ms),
            AudioCmd::SetReplayGain(self.replaygain),
            AudioCmd::SetGapless(self.gapless),
            AudioCmd::SetSpeed(self.speed),
            AudioCmd::SetKeepPitch(self.keep_pitch),
            AudioCmd::SetPitchSemitones(self.pitch_semitones),
        ]
    }

    /// Everything [`SharedPlayback`] holds but the volume and the speed,
    /// which [`restore_settings`] sees to.
    fn apply(self, shared: &SharedPlayback) {
        use std::sync::atomic::Ordering::Release;

        shared.normalize_enabled.store(self.normalize, Release);
        shared.mono_enabled.store(self.mono, Release);
        shared.stereo.set_balance(self.balance);
        shared.stereo.set_width(self.stereo_width);
        shared.crossfade_ms.store(self.crossfade_ms, Release);
        shared.dsd_taps.store(self.dsd_taps, Release);
        shared.dsd_dop_enabled.store(self.dsd_dop, Release);
        shared
            .match_source_rate
            .store(self.match_source_rate, Release);
        shared.replaygain_enabled.store(self.replaygain, Release);
        shared
            .replaygain_preamp_db_bits
            .store(self.replaygain_preamp_db.to_bits(), Release);
        shared
            .replaygain_fallback_db_bits
            .store(self.replaygain_fallback_db.to_bits(), Release);
        shared
            .replaygain_prevent_clipping
            .store(self.replaygain_prevent_clipping, Release);
        shared
            .replaygain_mode_bits
            .store(self.replaygain_mode.as_bits(), Release);
        shared.gapless_enabled.store(self.gapless, Release);
        shared.keep_pitch.store(self.keep_pitch, Release);
        shared.set_pitch_semitones(self.pitch_semitones);
        self.eq.apply(&shared.eq);
        shared
            .smart_crossfade_enabled
            .store(self.smart_crossfade, Release);
        shared
            .dynamic_crossfade_enabled
            .store(self.dynamic_crossfade, Release);
        shared.automix.enabled.store(self.automix, Release);
        shared.visualizer_enabled.store(self.visualizer, Release);
    }
}
