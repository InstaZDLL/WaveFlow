//! The commands of the simultaneous outputs, on a profile slot and an
//! engine half of the test's own: nothing here opens a device.

use std::time::Duration;

use sqlx::SqlitePool;

use super::*;

/// A profile database with the repo's migrations, and `devices` selected in
/// its row.
async fn profile_db(dir: &std::path::Path, name: &str, devices: &[&str]) -> SqlitePool {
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
    select(&pool, devices).await;
    pool
}

async fn select(pool: &SqlitePool, devices: &[&str]) {
    let rows: Vec<String> = devices
        .iter()
        .map(|id| format!(r#"{{"id": "{id}", "name": "{id}", "selected": true}}"#))
        .collect();
    write_setting(
        pool,
        KEY,
        format!("[{}]", rows.join(",")),
        SettingType::Json,
    )
    .await
    .unwrap();
}

fn selected(snapshot: &Snapshot) -> Vec<&str> {
    snapshot
        .outputs
        .iter()
        .filter(|output| output.selected)
        .map(|output| output.id.as_str())
        .collect()
}

/// Poll `pending` once: far enough for a command to read what it reads
/// first and reach its first wait.
async fn start<T>(pending: &mut (impl std::future::Future<Output = T> + Unpin)) -> Option<T> {
    tokio::select! {
        biased;
        done = pending => Some(done),
        () = std::future::ready(()) => None,
    }
}

/// What a test awaits while it holds [`TURN`] itself. The turn is one for
/// every test of this binary: a command that waited for it here would wait
/// for ever and hold all the others up with it, so the wait is bounded and
/// a defect is a test that fails, not a run that never ends.
async fn while_the_turn_is_held<T>(command: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(2), command)
        .await
        .expect("waited for a turn the test itself holds, or for the database")
}

#[tokio::test]
async fn off_waits_neither_for_its_turn_nor_for_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db", &["cable"]).await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let outputs = ExtraOutputs::for_test();
    restore(&slot, 1, &a, &outputs).await;
    let on = set_enabled(&slot, &outputs, true, Some(1)).await.unwrap();
    assert!(on.enabled);
    assert_eq!(outputs.copy_level(1.0), 1.0);

    // Another change is in its turn, and the database answers nothing.
    let turn = TURN.lock().await;
    a.close().await;
    let off = while_the_turn_is_held(set_enabled(&slot, &outputs, false, Some(1)))
        .await
        .unwrap();
    assert!(!off.enabled);
    assert_eq!(outputs.copy_level(1.0), 0.0);
    drop(turn);
}

#[tokio::test]
async fn a_turn_on_still_waiting_does_not_undo_an_off() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db", &["cable"]).await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let outputs = ExtraOutputs::for_test();
    restore(&slot, 1, &a, &outputs).await;

    // On is asked for, and waits behind another change.
    let turn = TURN.lock().await;
    let mut on = Box::pin(set_enabled(&slot, &outputs, true, Some(1)));
    assert!(start(&mut on).await.is_none());
    // Off is asked for meanwhile.
    while_the_turn_is_held(set_enabled(&slot, &outputs, false, Some(1)))
        .await
        .unwrap();
    drop(turn);
    // The first order gets its turn and its devices, and turns nothing on.
    let landed = on.await.unwrap();
    assert!(!landed.enabled);
    assert_eq!(outputs.copy_level(1.0), 0.0);
    // The next one does.
    assert!(
        set_enabled(&slot, &outputs, true, Some(1))
            .await
            .unwrap()
            .enabled
    );
}

#[tokio::test]
async fn off_is_for_the_profile_it_was_asked_in() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db", &["cable"]).await;
    let b = profile_db(dir.path(), "b.db", &["tv"]).await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(2, b.clone())));
    let outputs = ExtraOutputs::for_test();
    restore(&slot, 2, &b, &outputs).await;
    set_enabled(&slot, &outputs, true, Some(2)).await.unwrap();

    // Asked in a profile that was left since: refused, and the outputs of
    // the profile that is active play on.
    let refused = set_enabled(&slot, &outputs, false, Some(1)).await;
    assert!(
        matches!(
            refused,
            Err(AppError::ProfileChanged {
                expected: 1,
                active: Some(2)
            })
        ),
        "unexpected outcome: {refused:?}"
    );
    assert!(outputs.snapshot().enabled);
    drop(a);
}

#[tokio::test]
async fn devices_that_could_not_be_read_come_with_the_next_restore() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db", &["cable"]).await;
    let b = profile_db(dir.path(), "b.db", &["tv"]).await;
    let unreadable = profile_db(dir.path(), "closed.db", &[]).await;
    unreadable.close().await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let outputs = ExtraOutputs::for_test();
    restore(&slot, 1, &a, &outputs).await;
    set_enabled(&slot, &outputs, true, Some(1)).await.unwrap();

    // The next profile's row cannot be read: off, and none of the last
    // profile's devices.
    *slot.write().await = Some(ActiveProfile::for_test(2, b.clone()));
    restore(&slot, 2, &unreadable, &outputs).await;
    let snapshot = outputs.snapshot();
    assert!(!snapshot.enabled && snapshot.outputs.is_empty());
    assert_eq!(outputs.copy_level(1.0), 0.0);
    // The restore that reads it brings its devices, the switch still off.
    restore(&slot, 2, &b, &outputs).await;
    let snapshot = outputs.snapshot();
    assert_eq!(selected(&snapshot), ["tv"]);
    assert!(!snapshot.enabled);

    // Once they are held, a read that fails takes nothing away.
    set_enabled(&slot, &outputs, true, Some(2)).await.unwrap();
    restore(&slot, 2, &unreadable, &outputs).await;
    let snapshot = outputs.snapshot();
    assert_eq!(selected(&snapshot), ["tv"]);
    assert!(snapshot.enabled);
}

#[tokio::test]
async fn devices_turned_on_after_a_failed_read_are_not_turned_off_by_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db", &["cable"]).await;
    let unreadable = profile_db(dir.path(), "closed.db", &[]).await;
    unreadable.close().await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));
    let outputs = ExtraOutputs::for_test();
    restore(&slot, 1, &unreadable, &outputs).await;
    // The switch reads the row itself, which answers now.
    let on = set_enabled(&slot, &outputs, true, Some(1)).await.unwrap();
    assert!(on.enabled);
    // A window that reads the player's state again restores the profile:
    // its devices are the ones held, and the switch stays.
    restore(&slot, 1, &a, &outputs).await;
    let snapshot = outputs.snapshot();
    assert!(snapshot.enabled);
    assert_eq!(selected(&snapshot), ["cable"]);
}

/// The real swap, on a state of the test's own: what `switch_profile` runs
/// under the profile's write lock, and what it leaves of an order given
/// between its first step and the swap.
#[cfg(feature = "sync_v2")]
#[tokio::test]
async fn a_turn_on_asked_for_during_a_switch_does_not_reach_the_next_profile() {
    let dir = tempfile::tempdir().unwrap();
    let app_db = SqlitePool::connect("sqlite::memory:").await.unwrap();
    let state = AppState::for_test(dir.path().to_path_buf(), app_db).await;
    state.activate_profile(1).await.unwrap();
    let outputs = ExtraOutputs::for_test();
    {
        let (pool, _) = lease_profile(&state.profile, Some(1)).await.unwrap();
        select(&pool, &["cable"]).await;
        restore(&state.profile, 1, &pool, &outputs).await;
    }
    set_enabled(&state.profile, &outputs, true, Some(1))
        .await
        .unwrap();

    // The switch begins: silent at once.
    outputs.profile_left();
    assert_eq!(outputs.copy_level(1.0), 0.0);
    // The profile being left is still the active one, and an order to turn
    // its outputs on is taken.
    let between = set_enabled(&state.profile, &outputs, true, Some(1))
        .await
        .unwrap();
    assert!(between.enabled);

    // The swap turns them off again, in the same step.
    state
        .activate_profile_with(2, || extra_outputs_left_in_swap(&outputs))
        .await
        .unwrap();
    assert!(!outputs.snapshot().enabled);
    assert_eq!(outputs.copy_level(1.0), 0.0);
    // And from here an order for the profile left is refused.
    let late = set_enabled(&state.profile, &outputs, true, Some(1)).await;
    assert!(
        matches!(late, Err(AppError::ProfileChanged { .. })),
        "unexpected outcome: {late:?}"
    );
    assert_eq!(outputs.copy_level(1.0), 0.0);
}
