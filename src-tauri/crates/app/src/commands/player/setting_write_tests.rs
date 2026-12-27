//! A setting command writes into the profile its control was acted on, or
//! nowhere (issue #996), and what plays is what was saved, whatever falls
//! in between. Driven through AutoMix's command body and the helper the
//! others share, on a profile slot of the test's own: an `AppState` cannot
//! be built here.

use std::{
    future::{poll_fn, Future},
    pin::{pin, Pin},
    sync::atomic::Ordering,
    task::Poll,
    time::Duration,
};

use sqlx::SqlitePool;
use tokio::sync::RwLock;
use waveflow_core::parametric_eq::{EqProfile, ParametricEq};

use super::*;
use crate::{
    audio::{
        decoder::apply_setting, engine::AudioCmd, eq::EqShared, replay_gain::GainMode,
        state::SharedPlayback,
    },
    error::{AppError, AppResult},
    player_actions::{hear_volume, save_volume, volume_writes},
    state::{while_profile_is, ActiveProfile},
};

/// A profile database with the repo's migrations, `foreign_keys` on as on
/// every profile pool.
async fn profile_db(dir: &std::path::Path, name: &str) -> SqlitePool {
    use sqlx::sqlite::SqliteConnectOptions;
    use std::str::FromStr;
    let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", dir.join(name).display()))
        .unwrap()
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = SqlitePool::connect_with(opts).await.unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    pool
}

async fn automix_row(pool: &SqlitePool) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = 'audio.automix'")
        .fetch_optional(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_toggle_lands_in_the_profile_it_was_flipped_in() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let shared = SharedPlayback::new();

    set_automix(&slot, &shared, true, Some(1)).await.unwrap();

    assert_eq!(automix_row(&a).await.as_deref(), Some("true"));
    assert!(shared.automix.is_enabled());
}

#[tokio::test]
async fn a_toggle_for_a_profile_since_left_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let b = profile_db(dir.path(), "b.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let shared = SharedPlayback::new();

    // Flipped in profile 1; the switch to profile 2 lands before the
    // command reaches the pool.
    *slot.write().await = Some(ActiveProfile::for_test(2, b.clone()));
    let err = set_automix(&slot, &shared, true, Some(1))
        .await
        .unwrap_err();

    assert!(
        matches!(
            err,
            AppError::ProfileChanged {
                expected: 1,
                active: Some(2)
            }
        ),
        "unexpected error: {err}",
    );
    // Nothing written anywhere, and the engine keeps what profile 2's
    // restore put there.
    assert_eq!(automix_row(&b).await, None);
    assert_eq!(automix_row(&a).await, None);
    assert!(!shared.automix.is_enabled());
}

#[tokio::test]
async fn a_toggle_for_a_profile_since_closed_is_refused() {
    let slot = RwLock::new(None);
    let shared = SharedPlayback::new();

    let err = set_automix(&slot, &shared, true, Some(1))
        .await
        .unwrap_err();

    assert!(
        matches!(
            err,
            AppError::ProfileChanged {
                expected: 1,
                active: None
            }
        ),
        "unexpected error: {err}",
    );
    assert!(!shared.automix.is_enabled());
}

#[tokio::test]
async fn no_profile_in_mind_and_none_active_applies_without_saving() {
    // The contract the setters always had: a caller with no profile in
    // mind, with none open, still changes what plays.
    let slot = RwLock::new(None);
    let shared = SharedPlayback::new();

    set_automix(&slot, &shared, true, None).await.unwrap();

    assert!(shared.automix.is_enabled());
}

#[tokio::test]
async fn the_engine_step_runs_only_for_the_active_profile() {
    // The guard `save_then_apply` puts around the engine step, after the
    // save: once profile 2 is active, a step for profile 1 is skipped, so
    // a command that saved into profile 1 just before the switch cannot
    // overwrite profile 2's restore.
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let b = profile_db(dir.path(), "b.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a)));

    *slot.write().await = Some(ActiveProfile::for_test(2, b));

    assert_eq!(while_profile_is(&slot, Some(1), || ()).await, None);
    assert_eq!(while_profile_is(&slot, Some(2), || 7).await, Some(7));
    assert_eq!(while_profile_is(&slot, None, || ()).await, None);
}

/// Everything the engine holds of the equalizer.
fn held(eq: &EqShared) -> (bool, [f32; 6], bool, ParametricEq, Vec<EqProfile>) {
    (
        eq.is_enabled(),
        eq.read_bands_db(),
        eq.is_advanced(),
        (*eq.parametric()).clone(),
        eq.profiles().to_vec(),
    )
}

/// Everything the engine holds of the settings, but the volume.
fn playing(shared: &SharedPlayback) -> Vec<(&'static str, String)> {
    let on = |flag: &std::sync::atomic::AtomicBool| flag.load(Ordering::Acquire).to_string();
    let gain = shared.replay_gain_settings();
    vec![
        ("normalize", on(&shared.normalize_enabled)),
        ("mono", on(&shared.mono_enabled)),
        ("balance", shared.stereo.balance().to_string()),
        ("stereo_width", shared.stereo.width().to_string()),
        (
            "crossfade_ms",
            shared.crossfade_ms.load(Ordering::Acquire).to_string(),
        ),
        (
            "dsd_taps",
            shared.dsd_taps.load(Ordering::Acquire).to_string(),
        ),
        ("dsd_dop", on(&shared.dsd_dop_enabled)),
        ("match_source_rate", on(&shared.match_source_rate)),
        ("replaygain", on(&shared.replaygain_enabled)),
        ("replaygain_preamp", gain.preamp_db.to_string()),
        ("replaygain_fallback", gain.fallback_db.to_string()),
        ("prevent_clipping", gain.prevent_clipping.to_string()),
        ("replaygain_mode", gain.mode.as_setting().to_string()),
        ("gapless", on(&shared.gapless_enabled)),
        ("speed", shared.playback_speed().to_string()),
        ("keep_pitch", on(&shared.keep_pitch)),
        (
            "pitch_semitones",
            shared.pitch_semitones.load(Ordering::Acquire).to_string(),
        ),
        ("smart_crossfade", on(&shared.smart_crossfade_enabled)),
        ("dynamic_crossfade", on(&shared.dynamic_crossfade_enabled)),
        ("automix", shared.automix.is_enabled().to_string()),
        ("visualizer", on(&shared.visualizer_enabled)),
        ("eq", format!("{:?}", held(&shared.eq))),
    ]
}

/// What the engine holds for a profile that never touched a setting: what it
/// starts with, and the visualizer, which it starts without.
fn untouched() -> Vec<(&'static str, String)> {
    let shared = SharedPlayback::new();
    shared.visualizer_enabled.store(true, Ordering::Release);
    playing(&shared)
}

/// What a page opening does to the settings.
async fn restore(
    slot: &RwLock<Option<ActiveProfile>>,
    id: i64,
    pool: &SqlitePool,
    shared: &SharedPlayback,
) {
    let nothing_sent = |cmd| panic!("{cmd:?} sent");
    restore_settings(
        slot,
        id,
        pool,
        shared,
        SettingsRestore::Rehydrate,
        nothing_sent,
        |_| (),
    )
    .await;
}

/// The count of volume writes is the whole process's: held by whatever
/// moves it here.
static VOLUME_COUNT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What a launch or a switch does to them, the decoder's queue left aside.
async fn activate(
    slot: &RwLock<Option<ActiveProfile>>,
    id: i64,
    pool: &SqlitePool,
    shared: &SharedPlayback,
) {
    let _counting = VOLUME_COUNT.lock().await;
    let volume_writes = *volume_writes();
    let restore = SettingsRestore::Activate { volume_writes };
    restore_settings(slot, id, pool, shared, restore, |_| (), |_| ()).await;
}

/// What the rows of profile `id` put back into an engine that knows nothing.
async fn kept(
    slot: &RwLock<Option<ActiveProfile>>,
    id: i64,
    pool: &SqlitePool,
) -> Vec<(&'static str, String)> {
    let shared = SharedPlayback::new();
    activate(slot, id, pool, &shared).await;
    playing(&shared)
}

/// Every setting saved in a profile database.
async fn rows(pool: &SqlitePool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT key, value FROM profile_setting ORDER BY key")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Run `first` up to its `stop`th wait, then `second` to its end, or as far
/// as it goes while `first` stands still, then the rest. False when `first`
/// has no such wait: every place there is for `second` to fall in was tried.
async fn falling_in(first: impl Future, second: impl Future, stop: usize) -> bool {
    let (mut first, mut second) = (pin!(first), pin!(second));
    let mut waits = 0;
    let ended = poll_fn(|cx| {
        if first.as_mut().poll(cx).is_ready() {
            return Poll::Ready(true);
        }
        waits += 1;
        if waits == stop {
            Poll::Ready(false)
        } else {
            Poll::Pending
        }
    })
    .await;
    if ended {
        return false;
    }
    // The database answers from a thread of its own.
    tokio::time::sleep(Duration::from_millis(10)).await;
    let done = tokio::time::timeout(Duration::from_millis(100), second.as_mut()).await;
    first.await;
    if done.is_err() {
        second.await;
    }
    true
}

fn preamp(db: f64) -> ParametricEq {
    let mut setting = ParametricEq::default();
    setting.preamp.db = db;
    setting
}

async fn save_parametric(slot: &RwLock<Option<ActiveProfile>>, eq: &EqShared, db: f64) {
    let row = serde_json::to_string(&preamp(db)).unwrap();
    save_then_apply(
        slot,
        Some(1),
        &[("audio.eq_parametric", row, SettingType::Json)],
        || {
            eq.set_parametric(preamp(db));
            Ok(())
        },
    )
    .await
    .unwrap();
}

async fn save_advanced(slot: &RwLock<Option<ActiveProfile>>, eq: &EqShared, on: bool) {
    save_then_apply(slot, Some(1), &[bool_row("audio.eq_advanced", on)], || {
        eq.set_advanced(on);
        Ok(())
    })
    .await
    .unwrap();
}

/// Every setting the commands of `sound.rs` save, moved off its default
/// (`moved`) or put back to it, in one change.
async fn save_all(slot: &RwLock<Option<ActiveProfile>>, shared: &SharedPlayback, moved: bool) {
    let pick = |changed: &'static str, default: &'static str| {
        if moved { changed } else { default }.to_string()
    };
    let rows = [
        bool_row("audio.normalize", moved),
        bool_row("audio.mono", moved),
        ("audio.balance", pick("-40", "0"), SettingType::Int),
        ("audio.stereo_width", pick("150", "100"), SettingType::Int),
        ("audio.crossfade_ms", pick("4000", "0"), SettingType::Int),
        ("audio.dsd_precision", pick("2048", "256"), SettingType::Int),
        bool_row("audio.dsd_dop", moved),
        bool_row("audio.match_source_rate", moved),
        bool_row("audio.replaygain", moved),
        (
            "audio.replaygain_preamp",
            pick("-3.5", "0"),
            SettingType::Text,
        ),
        (
            "audio.replaygain_fallback",
            pick("-6", "0"),
            SettingType::Text,
        ),
        bool_row("audio.replaygain_prevent_clipping", !moved),
        (
            "audio.replaygain_mode",
            pick("album", "auto"),
            SettingType::Text,
        ),
        bool_row("audio.gapless", !moved),
        ("audio.playback_speed", pick("1.5", "1"), SettingType::Text),
        bool_row("audio.keep_pitch", !moved),
        ("audio.pitch_semitones", pick("-3", "0"), SettingType::Int),
        bool_row("audio.smart_crossfade", moved),
        bool_row("audio.dynamic_crossfade", moved),
        bool_row("ui.visualizer", !moved),
    ];
    save_then_apply(slot, Some(1), &rows, || {
        let store = |flag: &std::sync::atomic::AtomicBool, on| flag.store(on, Ordering::Release);
        let of = |changed: f32| if moved { changed } else { 0.0 };
        store(&shared.normalize_enabled, moved);
        store(&shared.mono_enabled, moved);
        shared.stereo.set_balance(if moved { -40 } else { 0 });
        shared.stereo.set_width(if moved { 150 } else { 100 });
        shared
            .crossfade_ms
            .store(if moved { 4_000 } else { 0 }, Ordering::Release);
        shared
            .dsd_taps
            .store(if moved { 2048 } else { 256 }, Ordering::Release);
        store(&shared.dsd_dop_enabled, moved);
        store(&shared.match_source_rate, moved);
        store(&shared.replaygain_enabled, moved);
        shared
            .replaygain_preamp_db_bits
            .store(of(-3.5).to_bits(), Ordering::Release);
        shared
            .replaygain_fallback_db_bits
            .store(of(-6.0).to_bits(), Ordering::Release);
        store(&shared.replaygain_prevent_clipping, !moved);
        let mode = GainMode::from_setting(if moved { "album" } else { "auto" });
        shared
            .replaygain_mode_bits
            .store(mode.as_bits(), Ordering::Release);
        store(&shared.gapless_enabled, !moved);
        shared.restore_user_speed(if moved { 1.5 } else { 1.0 });
        store(&shared.keep_pitch, !moved);
        shared.set_pitch_semitones(if moved { -3 } else { 0 });
        store(&shared.smart_crossfade_enabled, moved);
        store(&shared.dynamic_crossfade_enabled, moved);
        store(&shared.visualizer_enabled, !moved);
        Ok(())
    })
    .await
    .unwrap();
}

async fn save_band(slot: &RwLock<Option<ActiveProfile>>, eq: &EqShared, db: f32) {
    change_bands(slot, eq, Some(1), |eq| eq.set_band_db(0, db))
        .await
        .unwrap();
}

/// Two changes at once: what plays is what was saved, wherever the second
/// falls in the first.
#[tokio::test]
async fn the_change_saved_last_is_the_one_that_plays() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let shared = SharedPlayback::new();
    let eq = &shared.eq;
    let (mut tried, mut stop) = (0, 1);
    loop {
        let more = [
            falling_in(
                save_all(&slot, &shared, true),
                save_all(&slot, &shared, false),
                stop,
            )
            .await,
            falling_in(
                async { set_automix(&slot, &shared, true, Some(1)).await.unwrap() },
                async { set_automix(&slot, &shared, false, None).await.unwrap() },
                stop,
            )
            .await,
            falling_in(
                save_parametric(&slot, eq, -1.0),
                save_parametric(&slot, eq, -2.0),
                stop,
            )
            .await,
            falling_in(
                save_advanced(&slot, eq, true),
                save_advanced(&slot, eq, false),
                stop,
            )
            .await,
            falling_in(save_band(&slot, eq, 3.0), save_band(&slot, eq, 6.0), stop).await,
        ];
        assert_eq!(
            playing(&shared),
            kept(&slot, 1, &a).await,
            "stopped at {stop}"
        );
        if more == [false; 5] {
            break;
        }
        tried += 1;
        stop += 1;
    }
    assert!(tried > 1, "nothing was ever waited for");
}

/// `player_get_state` restores the settings every time a page asks for the
/// player's state, a change of them being made or not.
#[tokio::test]
async fn a_restore_does_not_put_back_what_a_change_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let mut stop = 1;
    loop {
        let shared = SharedPlayback::new();
        let eq = &shared.eq;
        save_all(&slot, &shared, false).await;
        set_automix(&slot, &shared, false, Some(1)).await.unwrap();
        save_parametric(&slot, eq, -1.0).await;
        save_advanced(&slot, eq, false).await;
        save_band(&slot, eq, 3.0).await;
        let changes = async {
            save_all(&slot, &shared, true).await;
            set_automix(&slot, &shared, true, Some(1)).await.unwrap();
            save_parametric(&slot, eq, -2.0).await;
            save_advanced(&slot, eq, true).await;
            save_band(&slot, eq, 6.0).await;
        };
        let more = falling_in(restore(&slot, 1, &a, &shared), changes, stop).await;
        if !more {
            break;
        }
        assert_eq!(
            playing(&shared),
            kept(&slot, 1, &a).await,
            "stopped at {stop}"
        );
        let (_, bands, advanced, parametric, _) = held(eq);
        assert_eq!(
            (bands[0], advanced, parametric),
            (6.0, true, preamp(-2.0)),
            "stopped at {stop}"
        );
        assert!(shared.automix.is_enabled());
        assert_eq!(shared.stereo.balance(), -40);
        stop += 1;
    }
    assert!(stop > 2, "nothing was ever waited for");
}

/// A restore that read the profile being left, once the next one is there.
#[tokio::test]
async fn a_restore_of_a_profile_since_left_puts_nothing_back() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let b = profile_db(dir.path(), "b.db").await;
    let mut stop = 1;
    loop {
        let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
        let shared = SharedPlayback::new();
        save_all(&slot, &shared, true).await;
        save_advanced(&slot, &shared.eq, true).await;
        save_band(&slot, &shared.eq, 3.0).await;
        let switch = async {
            *slot.write().await = Some(ActiveProfile::for_test(2, b.clone()));
            activate(&slot, 2, &b, &shared).await;
        };
        let more = falling_in(restore(&slot, 1, &a, &shared), switch, stop).await;
        if !more {
            break;
        }
        assert_eq!(playing(&shared), untouched(), "stopped at {stop}");
        // And one that only starts then.
        restore(&slot, 1, &a, &shared).await;
        assert_eq!(playing(&shared), untouched());
        stop += 1;
    }
    assert!(stop > 2, "nothing was ever waited for");
}

/// Changes that wait for their turn while the profile changes, whether they
/// name their profile or not: each is refused, and the profile that is there
/// by then keeps its rows and what plays.
#[tokio::test]
async fn a_change_that_waited_through_a_profile_switch_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let b = profile_db(dir.path(), "b.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(2, b.clone())));
    let shared = SharedPlayback::new();
    activate(&slot, 2, &b, &shared).await;
    change_bands(&slot, &shared.eq, Some(2), |eq| eq.set_band_db(0, -4.0))
        .await
        .unwrap();
    let (shared, eq, slot) = (&shared, &shared.eq, &slot);
    let before = playing(shared);
    let left_with = rows(&a).await;

    let match_rate = [bool_row("audio.match_source_rate", true)];
    // What was active when they were asked for, and what they name.
    for (active, expected) in [(Some(1), Some(1)), (Some(1), None), (None, None)] {
        let changes: [Pin<Box<dyn Future<Output = AppResult<()>> + '_>>; 4] = [
            Box::pin(change_bands(slot, eq, expected, |eq| {
                eq.set_band_db(0, 6.0);
                eq.set_enabled(true);
            })),
            Box::pin(set_automix(slot, shared, true, expected)),
            Box::pin(save_to_profile_then_apply(
                slot,
                expected,
                &match_rate,
                || {
                    shared.match_source_rate.store(true, Ordering::Release);
                    Ok(())
                },
            )),
            Box::pin(edit_profiles(slot, eq, expected, |mut kept| {
                kept.push(EqProfile {
                    name: "one".into(),
                    setting: Default::default(),
                });
                Ok(kept)
            })),
        ];
        for (nth, mut change) in changes.into_iter().enumerate() {
            let case = format!("change {nth}, {active:?} active, {expected:?} named");
            *slot.write().await = active.map(|id| ActiveProfile::for_test(id, a.clone()));
            let turn = SETTING_TURN.lock().await;
            let waits = poll_fn(|cx| Poll::Ready(change.as_mut().poll(cx).is_pending())).await;
            assert!(waits, "{case}");
            *slot.write().await = Some(ActiveProfile::for_test(2, b.clone()));
            drop(turn);

            let refused = change.await;
            match active {
                Some(_) => assert!(
                    matches!(
                        refused,
                        Err(AppError::ProfileChanged {
                            expected: 1,
                            active: Some(2)
                        })
                    ),
                    "{case}: {refused:?}"
                ),
                None => assert!(
                    matches!(refused, Err(AppError::NoActiveProfile)),
                    "{case}: {refused:?}"
                ),
            }
            assert_eq!(playing(shared), before, "{case}");
            assert_eq!(kept(slot, 2, &b).await, before, "{case}");
        }
    }
    assert_eq!(rows(&a).await, left_with);
}

/// What no profile would keep is not applied either.
#[tokio::test]
async fn a_setting_that_needs_a_profile_is_refused_without_one() {
    let slot = RwLock::new(None);
    let refused = save_to_profile_then_apply(
        &slot,
        None,
        &[bool_row("audio.match_source_rate", true)],
        || panic!("applied with no profile"),
    )
    .await;
    assert!(matches!(refused, Err(AppError::NoActiveProfile)));
}

/// The three ReplayGain knobs are three rows of one change: refused at the
/// second, it leaves the first as it was too, like what plays.
#[tokio::test]
async fn a_change_refused_halfway_leaves_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let shared = SharedPlayback::new();
    save_all(&slot, &shared, false).await;
    let before = rows(&a).await;
    sqlx::query(
        "CREATE TRIGGER refuse_fallback BEFORE INSERT ON profile_setting
         WHEN NEW.key = 'audio.replaygain_fallback'
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&a)
    .await
    .unwrap();
    let refused = save_then_apply(
        &slot,
        Some(1),
        &[
            ("audio.replaygain_preamp", "-3".into(), SettingType::Text),
            ("audio.replaygain_fallback", "-6".into(), SettingType::Text),
        ],
        || panic!("applied without being saved"),
    )
    .await;
    assert!(refused.is_err());
    assert_eq!(rows(&a).await, before);
}

async fn stored_volume(pool: &SqlitePool) -> String {
    sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = 'player.volume'")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The user's volume is heard before it is saved, and the sleep timer's
/// fade is never saved: a page opening then must not bring the row back. A
/// speed is stored by the decoder, once the clock has been moved at the one
/// before it.
#[tokio::test]
async fn a_page_opening_leaves_the_volume_and_the_speed_alone() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let shared = SharedPlayback::new();
    assert_eq!(stored_volume(&a).await, "80");
    shared.set_volume(0.3);
    let speed = [("audio.playback_speed", "1.5".into(), SettingType::Text)];
    save_then_apply(&slot, Some(1), &speed, || Ok(()))
        .await
        .unwrap();

    restore(&slot, 1, &a, &shared).await;

    assert_eq!(shared.volume(), 0.3);
    assert_eq!(shared.playback_speed(), 1.0);
}

/// A profile activated brings its volume, unless the user set another one
/// since it is there, saved yet or not.
#[tokio::test]
async fn an_activated_profile_brings_its_volume_but_not_over_a_newer_one() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let shared = SharedPlayback::new();
    let _counting = VOLUME_COUNT.lock().await;
    let count = || *volume_writes();
    let activate_at = |volume_writes| {
        let restore = SettingsRestore::Activate { volume_writes };
        restore_settings(&slot, 1, &a, &shared, restore, |_| (), |_| ())
    };
    // As `player_actions::set_volume` does it.
    let set = || {
        let mut writes = volume_writes();
        shared.set_volume(0.3);
        *writes += 1;
    };

    let before = count();
    activate_at(before).await;
    assert_eq!(shared.volume(), 0.8);
    // A fade under way takes it as the user's.
    assert_eq!(count(), before + 1);

    // Between the swap and the restore.
    let before = count();
    set();
    activate_at(before).await;
    assert_eq!(shared.volume(), 0.3);

    let mut stop = 1;
    while falling_in(activate_at(count()), async { set() }, stop).await {
        assert_eq!(shared.volume(), 0.3, "stopped at {stop}");
        stop += 1;
    }
    assert!(stop > 2, "nothing was ever waited for");
}

/// Changes of the profile being left that the decoder, busy opening a
/// track, only takes once the next profile's settings are there. It takes
/// them as the idle loop does ([`apply_setting`]), which is where the stop
/// of a switch leaves it.
#[tokio::test]
async fn a_change_still_queued_does_not_reach_the_next_profile() {
    let dir = tempfile::tempdir().unwrap();
    let b = profile_db(dir.path(), "b.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(2, b.clone())));
    let shared = SharedPlayback::new();
    let queue = std::sync::Mutex::new(vec![
        AudioCmd::SetVolume(0.1),
        AudioCmd::SetNormalize(true),
        AudioCmd::SetMono(true),
        AudioCmd::SetBalance(-40),
        AudioCmd::SetStereoWidth(150),
        AudioCmd::SetCrossfade(4_000),
        AudioCmd::SetReplayGain(true),
        AudioCmd::SetGapless(false),
        AudioCmd::SetSpeed(1.5),
        AudioCmd::SetKeepPitch(false),
        AudioCmd::SetPitchSemitones(-3),
    ]);

    let _counting = VOLUME_COUNT.lock().await;
    let volume_writes = *volume_writes();
    restore_settings(
        &slot,
        2,
        &b,
        &shared,
        SettingsRestore::Activate { volume_writes },
        |cmd| queue.lock().unwrap().push(cmd),
        |_| (),
    )
    .await;
    // There for a view that reads them at once.
    assert_eq!(playing(&shared), untouched());

    for cmd in queue.into_inner().unwrap() {
        assert!(apply_setting(&cmd, &shared));
    }
    assert_eq!(playing(&shared), untouched());
    assert_eq!(shared.volume(), 0.8);
}

/// Two levels set one after the other: the row keeps the second, whichever
/// is saved first.
#[tokio::test]
async fn the_volume_heard_last_is_the_one_kept() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let b = profile_db(dir.path(), "b.db").await;
    let mut write = 1;
    let mut stop = 1;
    while falling_in(
        async { save_volume(&a, 1, 0.2, write).await.unwrap() },
        async { save_volume(&a, 1, 0.6, write + 1).await.unwrap() },
        stop,
    )
    .await
    {
        assert_eq!(stored_volume(&a).await, "60", "stopped at {stop}");
        write += 2;
        stop += 1;
    }
    assert!(stop > 1, "nothing was ever waited for");
    // Nor does one that comes to the database after it.
    save_volume(&a, 1, 0.6, write + 3).await.unwrap();
    save_volume(&a, 1, 0.2, write + 2).await.unwrap();
    assert_eq!(stored_volume(&a).await, "60");
    // But a later one of another profile is no reason to lose it.
    save_volume(&b, 2, 0.4, write + 5).await.unwrap();
    save_volume(&a, 1, 0.5, write + 4).await.unwrap();
    assert_eq!(stored_volume(&a).await, "50");
    assert_eq!(stored_volume(&b).await, "40");
    // Nor a reason to forget it: an older one that comes after both is late
    // in its own profile still.
    save_volume(&b, 2, 0.7, write + 6).await.unwrap();
    save_volume(&a, 1, 0.2, write + 3).await.unwrap();
    assert_eq!(stored_volume(&a).await, "50");
    assert_eq!(stored_volume(&b).await, "70");
}

/// A volume belongs to the profile it was heard in, a switch right after it
/// included.
#[tokio::test]
async fn a_volume_is_saved_into_the_profile_it_was_heard_in() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let b = profile_db(dir.path(), "b.db").await;
    // Ids no other test saves a volume under: the newest write of each is kept
    // for the whole process.
    let slot = RwLock::new(Some(ActiveProfile::for_test(71, a.clone())));
    let _counting = VOLUME_COUNT.lock().await;
    let before = *volume_writes();

    let (write, profile) = hear_volume(&slot, || {
        assert!(slot.try_write().is_err(), "a switch could fall in here");
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(write, before + 1);
    *slot.write().await = Some(ActiveProfile::for_test(72, b.clone()));
    let (pool, profile_id) = profile.unwrap();
    save_volume(&pool, profile_id, 0.3, write).await.unwrap();

    assert_eq!(profile_id, 71);
    assert_eq!(stored_volume(&a).await, "30");
    assert_eq!(stored_volume(&b).await, "80");

    // Heard with no profile there, and one the engine refuses is not counted.
    *slot.write().await = None;
    let (write, profile) = hear_volume(&slot, || Ok(())).await.unwrap();
    assert!(profile.is_none());
    let refused = hear_volume(&slot, || Err(AppError::Other("gone".into()))).await;
    assert!(refused.is_err());
    assert_eq!(*volume_writes(), write);
}

/// A change of the six bands the database refuses is not kept by the engine
/// either.
#[tokio::test]
async fn a_band_that_cannot_be_saved_goes_back() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let eq = EqShared::new();
    save_band(&slot, &eq, 3.0).await;
    sqlx::query("DROP TABLE profile_setting")
        .execute(&a)
        .await
        .unwrap();
    let refused = change_bands(&slot, &eq, Some(1), |eq| {
        eq.set_band_db(0, 6.0);
        eq.set_enabled(true);
    })
    .await;
    assert!(refused.is_err());
    assert_eq!(eq.read_bands_db()[0], 3.0);
    assert!(!eq.is_enabled());
}

/// The switch and the bands are two rows of one change: refused at the
/// second, it leaves the first as it was too.
#[tokio::test]
async fn a_band_change_refused_halfway_leaves_both_rows() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let eq = EqShared::new();
    save_band(&slot, &eq, 3.0).await;
    let before = (held(&eq), rows(&a).await);
    sqlx::query(
        "CREATE TRIGGER refuse_bands BEFORE INSERT ON profile_setting
         WHEN NEW.key = 'audio.eq_bands'
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&a)
    .await
    .unwrap();
    let refused = change_bands(&slot, &eq, Some(1), |eq| {
        eq.set_band_db(0, 6.0);
        eq.set_enabled(true);
    })
    .await;
    assert!(refused.is_err());
    assert_eq!((held(&eq), rows(&a).await), before);
}

#[tokio::test]
async fn a_named_equalizer_setting_is_added_to_the_ones_kept() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let eq = EqShared::new();
    let add = |name: &str| {
        let named = EqProfile {
            name: name.into(),
            setting: Default::default(),
        };
        |mut kept: Vec<EqProfile>| {
            kept.push(named);
            Ok(kept)
        }
    };

    edit_profiles(&slot, &eq, Some(1), add("one"))
        .await
        .unwrap();
    // Whatever the engine holds.
    eq.set_profiles(Vec::new());
    edit_profiles(&slot, &eq, None, add("two")).await.unwrap();

    let names = |list: &[EqProfile]| list.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&eq.profiles()), ["one", "two"]);
    let row: String =
        sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = 'audio.eq_profiles'")
            .fetch_one(&a)
            .await
            .unwrap();
    assert_eq!(names(&stored_profiles(&row)), ["one", "two"]);

    // Named in a profile since left: written nowhere.
    let left = edit_profiles(&slot, &eq, Some(2), add("three")).await;
    assert!(matches!(left, Err(AppError::ProfileChanged { .. })));
    assert_eq!(eq.profiles().len(), 2);
}
