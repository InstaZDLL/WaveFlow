//! Simultaneous audio outputs: the commands, and the row the devices are
//! kept in.
//!
//! One `profile_setting` row, `audio.extra_outputs`: the devices the user
//! selected or adjusted, each with its volume and delay, the deselected and
//! the disconnected ones included. The switch that turns them on is not in
//! it, and is nowhere else either: it is the session's, off at every launch
//! and after every profile switch (`audio::extra_outputs`).
//!
//! Turning the outputs off waits for nothing here: neither for the turn the
//! other changes take, nor for the database ([`set_enabled`]).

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
/// refuses the change, which its row has taken or not. `offs_seen` is the
/// engine's count of the times the outputs were turned off, read as the
/// change was asked for: turned off since, they are not turned on.
async fn apply(
    slot: &RwLock<Option<ActiveProfile>>,
    profile_id: i64,
    outputs: &Arc<ExtraOutputs>,
    choices: Choices,
    enabled: Option<bool>,
    offs_seen: u64,
) -> AppResult<Snapshot> {
    let applied = while_profile_is(slot, Some(profile_id), || {
        outputs.apply_for(profile_id, choices, enabled, offs_seen);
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

/// Turn the outputs on or off, for the profile `expected` or the one active
/// as it is asked.
///
/// Off is done in the engine at once, and is all there is to it: it waits
/// neither for the turn of a change that is reading or saving its devices,
/// nor for a database a scan keeps busy, and it reads nothing. A turn-on
/// that was asked for earlier and is still waiting does not turn them back
/// on when it lands ([`ExtraOutputs::apply_for`]).
pub(super) async fn set_enabled(
    slot: &RwLock<Option<ActiveProfile>>,
    outputs: &Arc<ExtraOutputs>,
    enabled: bool,
    expected: Option<i64>,
) -> AppResult<Snapshot> {
    if !enabled {
        let profile_id = match expected {
            Some(id) => id,
            None => lease_profile(slot, None).await?.1,
        };
        let off = while_profile_is(slot, Some(profile_id), || {
            outputs.turn_off();
            outputs.snapshot()
        })
        .await;
        return match off {
            Some(snapshot) => Ok(snapshot),
            // That profile was left, and its outputs went off with it.
            None => lease_profile(slot, Some(profile_id))
                .await
                .map(|_| outputs.snapshot()),
        };
    }
    // Read before the wait: an off that comes during it is the later word.
    let offs_seen = outputs.offs();
    let (_turn, profile_id) = turn_for(slot, expected).await?;
    // Read again rather than trusted from the engine: these are the devices
    // of the profile the switch was flipped in, or the change is refused.
    let choices = {
        let (pool, _) = lease_profile(slot, Some(profile_id)).await?;
        stored(&pool).await?
    };
    apply(slot, profile_id, outputs, choices, Some(true), offs_seen).await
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
    set_enabled(
        &state.profile,
        &engine.shared().extra_outputs,
        enabled,
        expected_profile_id,
    )
    .await
}

/// Select or deselect one device, or change its volume (0 to 100) or its
/// delay in milliseconds. Each part is optional, and a device keeps what it
/// is not told to change, deselected and disconnected ones included.
///
/// Selecting a device does not turn the outputs on, which only their switch
/// does: a device ticked last week must not start playing because another
/// one is ticked today. Deselecting the last one turns them off.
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
    let choices = {
        let (pool, _) = lease_profile(&state.profile, Some(profile_id)).await?;
        let mut choices = stored(&pool).await?;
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
        None,
        0,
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
        0,
    )
    .await
}

/// Give the engine the devices of profile `profile_id`, unless another
/// profile is active by then. A profile that was not the active one comes
/// with the switch off ([`ExtraOutputs::load_profile`]).
///
/// A row that cannot be read is no device selected, never the last
/// profile's, and is read again by the next restore
/// ([`ExtraOutputs::load_failed`]); if that profile's devices are the ones
/// held already, they stay.
pub(super) async fn restore(
    slot: &RwLock<Option<ActiveProfile>>,
    profile_id: i64,
    pool: &sqlx::SqlitePool,
    outputs: &Arc<ExtraOutputs>,
) {
    let _turn = TURN.lock().await;
    let read = stored(pool).await;
    if let Err(err) = &read {
        tracing::warn!(%err, "reading the simultaneous outputs failed");
    }
    while_profile_is(slot, Some(profile_id), || match read {
        Ok(choices) => outputs.load_profile(profile_id, choices),
        Err(_) => outputs.load_failed(profile_id),
    })
    .await;
}

/// What a profile switch runs in the swap itself, under the profile's write
/// lock (`switch_profile`): the outputs of the profile being left are off
/// once more. The switch silenced them as it began, but that profile was
/// still the active one until here, and a turn-on asked for in between was
/// taken; from the swap on none is, so the next profile never plays on the
/// last one's devices.
pub(crate) fn extra_outputs_left_in_swap(outputs: &Arc<ExtraOutputs>) {
    outputs.profile_left();
}

#[cfg(test)]
mod tests;
