use super::*;

/// The repo's profile migrations, tracks 1 to 3.
async fn pool() -> sqlx::SqlitePool {
    use sqlx::sqlite::SqliteConnectOptions;
    use std::str::FromStr;
    let opts = SqliteConnectOptions::from_str(":memory:")
        .unwrap()
        .foreign_keys(true);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO library (id, name, created_at, updated_at) VALUES (1, 'l', 0, 0);
         INSERT INTO artist (id, name, canonical_name) VALUES (1, 'a', 'a');",
    )
    .execute(&pool)
    .await
    .unwrap();
    for id in 1..=3_i64 {
        sqlx::query(
            "INSERT INTO track (id, library_id, file_path, file_hash, file_size,
                                file_modified, title, primary_artist, duration_ms, added_at)
             VALUES (?, 1, ?, ?, 1, 0, 't', 1, 1000, 0)",
        )
        .bind(id)
        .bind(format!("/l/{id}.flac"))
        .bind(format!("h{id}"))
        .execute(&pool)
        .await
        .unwrap();
    }
    pool
}

/// The race of a step that waits for its ticket: track 1 ends while Next
/// is minting; Next then loads track 2 and moves the cursor; the end of
/// track 1, whose intent is newer than Next's, must not move it again.
#[tokio::test]
async fn an_end_overtaken_by_a_step_does_not_move_the_queue() {
    let pool = pool().await;
    queue::fill_queue(
        &pool,
        "album",
        None,
        &[1, 2, 3],
        0,
        false,
        queue::UserQueue::Drop,
    )
    .await
    .unwrap();
    assert!(ended_still_current(&pool, 1).await);

    // Next landed on track 2 first.
    queue::commit_index(&pool, 1).await.unwrap();

    assert!(!ended_still_current(&pool, 1).await);
    assert!(ended_still_current(&pool, 2).await);
}

/// Nothing queued: the end decides nothing here, as before.
#[tokio::test]
async fn an_end_with_no_queue_is_not_held_back() {
    let pool = pool().await;
    assert!(ended_still_current(&pool, 1).await);
}
