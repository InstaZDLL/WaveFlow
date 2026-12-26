//! A setting command writes into the profile its control was acted on, or
//! nowhere (issue #996). Driven through AutoMix's command body, on a
//! profile slot of the test's own: an `AppState` cannot be built here.

use std::{
    future::{poll_fn, Future},
    pin::{pin, Pin},
    task::Poll,
    time::Duration,
};

use sqlx::SqlitePool;
use tokio::sync::RwLock;
use waveflow_core::parametric_eq::{EqProfile, ParametricEq};

use super::*;
use crate::{
    audio::{eq::EqShared, state::SharedPlayback},
    error::{AppError, AppResult},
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

/// What the rows of profile `id` put back into an engine that knows nothing.
async fn kept(
    slot: &RwLock<Option<ActiveProfile>>,
    id: i64,
    pool: &SqlitePool,
) -> (bool, [f32; 6], bool, ParametricEq, Vec<EqProfile>) {
    let eq = EqShared::new();
    restore_eq(slot, id, pool, &eq).await;
    held(&eq)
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
    for _ in 0..stop {
        if poll_fn(|cx| Poll::Ready(first.as_mut().poll(cx).is_ready())).await {
            return false;
        }
        // The database answers from a thread of its own.
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let done = tokio::time::timeout(Duration::from_millis(200), second.as_mut()).await;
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
    save_eq(
        slot,
        Some(1),
        ("audio.eq_parametric", row, SettingType::Json),
        || eq.set_parametric(preamp(db)),
    )
    .await
    .unwrap();
}

async fn save_advanced(slot: &RwLock<Option<ActiveProfile>>, eq: &EqShared, on: bool) {
    save_eq(slot, Some(1), bool_row("audio.eq_advanced", on), || {
        eq.set_advanced(on)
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
async fn the_equalizer_change_saved_last_is_the_one_that_plays() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let eq = EqShared::new();
    let (mut tried, mut stop) = (0, 1);
    loop {
        let more = [
            falling_in(
                save_parametric(&slot, &eq, -1.0),
                save_parametric(&slot, &eq, -2.0),
                stop,
            )
            .await,
            falling_in(
                save_advanced(&slot, &eq, true),
                save_advanced(&slot, &eq, false),
                stop,
            )
            .await,
            falling_in(save_band(&slot, &eq, 3.0), save_band(&slot, &eq, 6.0), stop).await,
        ];
        assert_eq!(held(&eq), kept(&slot, 1, &a).await, "stopped at {stop}");
        if more == [false; 3] {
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
        let eq = EqShared::new();
        save_parametric(&slot, &eq, -1.0).await;
        save_advanced(&slot, &eq, false).await;
        save_band(&slot, &eq, 3.0).await;
        let changes = async {
            save_parametric(&slot, &eq, -2.0).await;
            save_advanced(&slot, &eq, true).await;
            save_band(&slot, &eq, 6.0).await;
        };
        let more = falling_in(restore_eq(&slot, 1, &a, &eq), changes, stop).await;
        if !more {
            break;
        }
        let (_, bands, advanced, parametric, _) = held(&eq);
        assert_eq!(
            (bands[0], advanced, parametric),
            (6.0, true, preamp(-2.0)),
            "stopped at {stop}"
        );
        assert_eq!(held(&eq), kept(&slot, 1, &a).await);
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
        let eq = EqShared::new();
        save_parametric(&slot, &eq, -1.0).await;
        save_advanced(&slot, &eq, true).await;
        save_band(&slot, &eq, 3.0).await;
        let switch = async {
            *slot.write().await = Some(ActiveProfile::for_test(2, b.clone()));
            restore_eq(&slot, 2, &b, &eq).await;
        };
        let more = falling_in(restore_eq(&slot, 1, &a, &eq), switch, stop).await;
        if !more {
            break;
        }
        assert_eq!(held(&eq), held(&EqShared::new()), "stopped at {stop}");
        // And one that only starts then.
        restore_eq(&slot, 1, &a, &eq).await;
        assert_eq!(held(&eq), held(&EqShared::new()));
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
    let eq = EqShared::new();
    change_bands(&slot, &eq, Some(2), |eq| eq.set_band_db(0, -4.0))
        .await
        .unwrap();
    let (eq, slot) = (&eq, &slot);
    let before = held(eq);
    let left_with = rows(&a).await;

    // What was active when they were asked for, and what they name.
    for (active, expected) in [(Some(1), Some(1)), (Some(1), None), (None, None)] {
        let changes: [Pin<Box<dyn Future<Output = AppResult<()>> + '_>>; 3] = [
            Box::pin(change_bands(slot, eq, expected, |eq| {
                eq.set_band_db(0, 6.0);
                eq.set_enabled(true);
            })),
            Box::pin(save_eq(
                slot,
                expected,
                bool_row("audio.eq_advanced", true),
                || eq.set_advanced(true),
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
            let turn = EQ_TURN.lock().await;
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
            assert_eq!(held(eq), before, "{case}");
            assert_eq!(kept(slot, 2, &b).await, before, "{case}");
        }
    }
    assert_eq!(rows(&a).await, left_with);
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
