//! A write lands in the profile its gesture was made in, or nowhere. Driven
//! through the command bodies, on a profile slot of the test's own.

use sqlx::SqlitePool;

use super::*;
use crate::error::AppError;

/// A profile with one playlist, one folder and one folder inside it, whose
/// numbers are therefore the same in every profile made here.
async fn profile_db(dir: &std::path::Path, name: &str) -> SqlitePool {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.join(name))
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = SqlitePool::connect_with(options).await.unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO playlist (id, name, created_at, updated_at) VALUES (1, 'Mix', 1, 1);
         INSERT INTO playlist_folder (id, parent_id, name, created_at, updated_at)
         VALUES (1, NULL, 'Outer', 1, 1), (2, 1, 'Inner', 1, 1);",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

type FolderRow = (i64, Option<i64>, String, bool);

/// The folders, and where the playlist is.
async fn tree(pool: &SqlitePool) -> (Vec<FolderRow>, Option<i64>) {
    let folders =
        sqlx::query_as("SELECT id, parent_id, name, is_collapsed FROM playlist_folder ORDER BY id")
            .fetch_all(pool)
            .await
            .unwrap();
    let filed = sqlx::query_scalar("SELECT folder_id FROM playlist WHERE id = 1")
        .fetch_one(pool)
        .await
        .unwrap();
    (folders, filed)
}

fn assert_refused<T: std::fmt::Debug>(outcome: AppResult<T>) {
    assert!(
        matches!(
            outcome,
            Err(AppError::ProfileChanged {
                expected: 1,
                active: Some(2)
            })
        ),
        "unexpected outcome: {outcome:?}",
    );
}

/// "Move to › New folder": the folder is made, the profile changes, and the
/// playlist of the same number in the other profile stays where it is.
#[tokio::test]
async fn a_switch_between_the_new_folder_and_the_move_moves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let b = profile_db(dir.path(), "b.db").await;
    // The number the new folder gets in the first profile exists here too.
    sqlx::raw_sql(
        "INSERT INTO playlist_folder (id, name, created_at, updated_at) VALUES (3, 'Theirs', 1, 1)",
    )
    .execute(&b)
    .await
    .unwrap();
    let before = tree(&b).await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));

    let folder = create(&slot, Some(1), "New", None).await.unwrap();
    assert_eq!(folder, 3);
    *slot.write().await = Some(ActiveProfile::for_test(2, b.clone()));

    let playlist = PlaylistRef::Local { id: 1 };
    assert_refused(file(&slot, Some(1), &playlist, Some(folder)).await);
    assert_refused(move_folder(&slot, Some(1), 2, Some(folder)).await);
    assert_eq!(tree(&b).await, before);
}

#[tokio::test]
async fn no_write_reaches_a_profile_it_was_not_made_in() {
    let dir = tempfile::tempdir().unwrap();
    let b = profile_db(dir.path(), "b.db").await;
    let before = tree(&b).await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(2, b.clone())));

    assert_refused(create(&slot, Some(1), "New", None).await);
    assert_refused(rename(&slot, Some(1), 1, "Renamed").await);
    assert_refused(delete(&slot, Some(1), 1).await);
    assert_refused(set_collapsed(&slot, Some(1), 1, true).await);
    assert_eq!(tree(&b).await, before);
}

#[tokio::test]
async fn every_write_lands_in_the_profile_it_was_made_in() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile_db(dir.path(), "a.db").await;
    let slot = RwLock::new(Some(ActiveProfile::for_test(1, a.clone())));

    let folder = create(&slot, Some(1), "New", None).await.unwrap();
    file(&slot, Some(1), &PlaylistRef::Local { id: 1 }, Some(folder))
        .await
        .unwrap();
    move_folder(&slot, Some(1), 2, Some(folder)).await.unwrap();
    rename(&slot, Some(1), 2, "Renamed").await.unwrap();
    set_collapsed(&slot, Some(1), 2, true).await.unwrap();
    delete(&slot, Some(1), 1).await.unwrap();

    assert_eq!(
        tree(&a).await,
        (
            vec![
                (2, Some(folder), "Renamed".to_owned(), true),
                (folder, None, "New".to_owned(), false),
            ],
            Some(folder),
        )
    );
}
