//! Simultaneous audio outputs: the commands, and the row the devices are
//! kept in.
//!
//! One `profile_setting` row, `audio.extra_outputs`: the devices the user
//! selected or adjusted, each with its volume and delay, the deselected and
//! the disconnected ones included. The switch that turns them on is not in
//! it, and is nowhere else either: it is the session's, off at every launch
//! and after every profile switch (`audio::extra_outputs`).

use std::sync::Arc;

use tokio::sync::RwLock;
use waveflow_core::playback::fan_out::{Change, Choices, Refused};

use crate::{
    audio::{
        extra_outputs::{ExtraOutputs, Snapshot},
        AudioEngine,
    },
    error::{AppError, AppResult},
    state::{lease_profile, while_profile_is, ActiveProfile, AppState},
};

use super::*;

const KEY: &str = "audio.extra_outputs";

/// Held by whatever takes these devices from their row to the engine or
/// back, over the whole way: the row is read, changed and written again, so
/// of two changes at once the second must start from the first's, and a
/// restore must not put back what it read before a change.
///
/// Taken before the profile lock, which is only ever held under it for a
/// moment, as the equalizer's turn is.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Wait for the turn of a change to the profile `expected`, or to the one
/// active as the change is asked for. Settled before the wait: a profile
/// read after it is the next one's.
async fn turn_for(
    slot: &RwLock<Option<ActiveProfile>>,
    expected: Option<i64>,
) -> AppResult<(tokio::sync::MutexGuard<'static, ()>, i64)> {
    let profile_id = match expected {
        Some(id) => id,
        None => lease_profile(slot, None).await?.1,
    };
    Ok((TURN.lock().await, profile_id))
}

/// The devices of the profile `pool` is, as stored. A row that cannot be
/// read fails the change: writing back what was read as nothing would
/// forget every device's volume and delay.
async fn stored(pool: &sqlx::SqlitePool) -> AppResult<Choices> {
    let row: Option<String> = sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = ?")
        .bind(KEY)
        .fetch_optional(pool)
        .await?;
    Ok(Choices::parse(row.as_deref().unwrap_or("[]")))
}

/// Hand `choices`, and the switch when it moves, to the engine while
/// `profile_id` is still the active profile; one left in the meantime
/// refuses the change, which its row has taken or not.
async fn apply(
    slot: &RwLock<Option<ActiveProfile>>,
    profile_id: i64,
    outputs: &Arc<ExtraOutputs>,
    choices: Choices,
    enabled: Option<bool>,
) -> AppResult<Snapshot> {
    let applied = while_profile_is(slot, Some(profile_id), || {
        outputs.apply(Some(choices), enabled);
        outputs.snapshot()
    })
    .await;
    match applied {
        Some(snapshot) => Ok(snapshot),
        // Left since the lease: the same refusal, a moment later.
        None => lease_profile(slot, Some(profile_id))
            .await
            .map(|_| outputs.snapshot()),
    }
}

/// Where the simultaneous outputs stand: the switch, what blocks them, and
/// each device with what it is doing.
#[tauri::command]
pub fn player_get_extra_outputs(engine: tauri::State<'_, Arc<AudioEngine>>) -> Snapshot {
    engine.shared().extra_outputs.snapshot()
}

/// Turn the simultaneous outputs on or off. Not saved: the switch is this
/// session's, so that music only ever reaches another device because it was
/// asked for since the launch.
#[tauri::command]
pub async fn player_set_extra_outputs_enabled(
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    enabled: bool,
    expected_profile_id: Option<i64>,
) -> AppResult<Snapshot> {
    let (_turn, profile_id) = turn_for(&state.profile, expected_profile_id).await?;
    // Read again rather than trusted from the engine: these are the devices
    // of the profile the switch was flipped in, or the change is refused.
    let choices = {
        let (pool, _) = lease_profile(&state.profile, Some(profile_id)).await?;
        stored(&pool).await?
    };
    apply(
        &state.profile,
        profile_id,
        &engine.shared().extra_outputs,
        choices,
        Some(enabled),
    )
    .await
}

/// Select or deselect one device, or change its volume (0 to 100) or its
/// delay in milliseconds. Each part is optional, and a device keeps what it
/// is not told to change, deselected and disconnected ones included.
///
/// Selecting a device that was not turns the outputs on: ticking it is
/// asking to hear it. Deselecting the last one turns them off.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn player_set_extra_output(
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    device_id: String,
    name: Option<String>,
    selected: Option<bool>,
    volume: Option<u8>,
    delay_ms: Option<u32>,
    expected_profile_id: Option<i64>,
) -> AppResult<Snapshot> {
    let (_turn, profile_id) = turn_for(&state.profile, expected_profile_id).await?;
    let newly_selected;
    let choices = {
        let (pool, _) = lease_profile(&state.profile, Some(profile_id)).await?;
        let mut choices = stored(&pool).await?;
        newly_selected = selected == Some(true)
            && !choices
                .get(&device_id)
                .is_some_and(|choice| choice.selected);
        let change = Change {
            selected,
            volume,
            delay_ms,
        };
        choices
            .change(&device_id, name.as_deref().unwrap_or(""), change)
            .map_err(|refused| {
                // The interface offers neither: it stops at the limit, and
                // only lists devices that have a name.
                AppError::Other(match refused {
                    Refused::TooMany => "too many simultaneous outputs".into(),
                    Refused::BadDevice => "not an output device".into(),
                })
            })?;
        // Saved before the engine gets it: a change the database refuses
        // is not heard either.
        write_setting(&*pool, KEY, choices.to_json(), SettingType::Json).await?;
        choices
    };
    apply(
        &state.profile,
        profile_id,
        &engine.shared().extra_outputs,
        choices,
        newly_selected.then_some(true),
    )
    .await
}

/// Forget every device, with its volume and delay, and turn the outputs
/// off: the Settings page's reset.
#[tauri::command]
pub async fn player_reset_extra_outputs(
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, Arc<AudioEngine>>,
    expected_profile_id: Option<i64>,
) -> AppResult<Snapshot> {
    let (_turn, profile_id) = turn_for(&state.profile, expected_profile_id).await?;
    {
        let (pool, _) = lease_profile(&state.profile, Some(profile_id)).await?;
        write_setting(&*pool, KEY, "[]", SettingType::Json).await?;
    }
    apply(
        &state.profile,
        profile_id,
        &engine.shared().extra_outputs,
        Choices::default(),
        Some(false),
    )
    .await
}

/// Give the engine the devices of profile `profile_id`, unless another
/// profile is active by then. A profile that was not the active one comes
/// with the switch off ([`ExtraOutputs::load_profile`]).
pub(super) async fn restore(
    slot: &RwLock<Option<ActiveProfile>>,
    profile_id: i64,
    pool: &sqlx::SqlitePool,
    outputs: &Arc<ExtraOutputs>,
) {
    let _turn = TURN.lock().await;
    // A row that cannot be read is no device selected, never the last
    // profile's.
    let choices = stored(pool).await.unwrap_or_else(|err| {
        tracing::warn!(%err, "reading the simultaneous outputs failed, none selected");
        Choices::default()
    });
    while_profile_is(slot, Some(profile_id), || {
        outputs.load_profile(profile_id, choices)
    })
    .await;
}
