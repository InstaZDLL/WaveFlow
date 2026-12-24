use super::*;
use crate::remote::reconciliation::tests::pool;

/// The profile's server account, written once: every bulk action is
/// counted against it and every batch checks it.
async fn bind_account(pool: &SqlitePool, account: &str) {
    sqlx::query(
        "INSERT INTO remote_binding
                (id, server_url, flavour, account_id, device_id, cursor, created_at, updated_at)
             VALUES (1, 'https://music.test', 'waveflow', ?, 'device', 0, 0, 0)
         ON CONFLICT(id) DO UPDATE SET account_id = excluded.account_id",
    )
    .bind(account)
    .execute(pool)
    .await
    .unwrap();
}

/// The identity a preview would hand the write.
async fn bound(pool: &SqlitePool) -> String {
    let mut conn = pool.acquire().await.unwrap();
    binding_identity(&mut conn).await.unwrap().unwrap()
}

/// No action ever reads a file, so a link needs no file behind it: the
/// rows are written directly, as the last "Find matches" would have left
/// them. The profile is bound to an account on the first one.
async fn seed_link(pool: &SqlitePool, id: i64, status: &str) {
    if bound_none(pool).await {
        bind_account(pool, "account").await;
    }
    sqlx::query(
        "INSERT INTO track
                (id, library_id, file_path, file_hash, file_size, file_modified,
                 title, duration_ms, added_at, is_available)
             VALUES (?, 1, ?, ?, 10, 0, ?, 0, 0, 1)",
    )
    .bind(id)
    .bind(format!("/nowhere/{id}.flac"))
    .bind(format!("scan-{id}"))
    .bind(format!("Track {id:05}"))
    .execute(pool)
    .await
    .unwrap();
    let hash = format!("{id:064x}");
    // A link is stale here because the server's file moved; one whose local
    // file did is made so by `only_the_local_file_changed`.
    let on_the_server = if status == "stale" {
        format!("{id:0>64}", id = format!("beef{id}"))
    } else {
        hash.clone()
    };
    sqlx::query(
        "INSERT INTO remote_track (remote_id, title, size, full_hash, cached_at)
             VALUES (?, ?, 10, ?, 0)",
    )
    .bind(format!("r{id}"))
    .bind(format!("Server {id:05}"))
    .bind(&on_the_server)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO remote_track_link
                (local_track_id, remote_track_id, method, verified_full_hash,
                 status, playback_preference, confirmed_at, verified_at)
             VALUES (?, ?, 'exact_full_hash', ?, ?, 'local_first', 0, 0)",
    )
    .bind(id)
    .bind(format!("r{id}"))
    .bind(&hash)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

async fn like_local(pool: &SqlitePool, id: i64) {
    sqlx::query("INSERT INTO liked_track (track_id, liked_at) VALUES (?, 1)")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

async fn star_remote(pool: &SqlitePool, id: i64) {
    sqlx::query(
        "INSERT INTO remote_favorite (entity_type, entity_id, starred_at) VALUES ('track', ?, 1)",
    )
    .bind(format!("r{id}"))
    .execute(pool)
    .await
    .unwrap();
}

async fn rate_local(pool: &SqlitePool, id: i64, popm: i64) {
    sqlx::query("UPDATE track SET rating = ? WHERE id = ?")
        .bind(popm)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

async fn rate_remote(pool: &SqlitePool, id: i64, stars: i64) {
    sqlx::query(
        "INSERT INTO remote_rating (entity_type, entity_id, rating, updated_at)
             VALUES ('track', ?, ?, 1)",
    )
    .bind(format!("r{id}"))
    .bind(stars)
    .execute(pool)
    .await
    .unwrap();
}

/// `(local liked, remote starred, local POPM, remote stars)` of a link.
async fn state(pool: &SqlitePool, id: i64) -> (bool, bool, Option<i64>, Option<i64>) {
    let row = sqlx::query(
        "SELECT EXISTS(SELECT 1 FROM liked_track WHERE track_id = ?) AS lf,
                EXISTS(SELECT 1 FROM remote_favorite
                        WHERE entity_type = 'track' AND entity_id = ?) AS rf,
                (SELECT rating FROM track WHERE id = ?) AS lr,
                (SELECT rating FROM remote_rating
                  WHERE entity_type = 'track' AND entity_id = ?) AS rr",
    )
    .bind(id)
    .bind(format!("r{id}"))
    .bind(id)
    .bind(format!("r{id}"))
    .fetch_one(pool)
    .await
    .unwrap();
    (
        row.get::<i64, _>("lf") != 0,
        row.get::<i64, _>("rf") != 0,
        row.get("lr"),
        row.get("rr"),
    )
}

async fn queued(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM remote_mutation")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn bound_none(pool: &SqlitePool) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM remote_binding")
        .fetch_one(pool)
        .await
        .unwrap()
        == 0
}

async fn apply(pool: &SqlitePool, action: BulkAction) -> BulkOutcome {
    let binding = bound(pool).await;
    apply_bulk(pool, action, &binding, &|| false, &|_, _| {})
        .await
        .map_err(|failure| failure.error)
        .unwrap()
}

/// A small library with one link of every kind the actions tell apart.
///
/// 1: liked here only · 2: starred there only · 3: both · 4: neither ·
/// 5: rated 4★ here only · 6: rated 2★ there only · 7: 5★ here, 1★ there ·
/// 8: liked here only, but stale · 9: liked here only, file unavailable.
async fn library() -> SqlitePool {
    let pool = pool().await;
    for id in 1..=9 {
        seed_link(&pool, id, if id == 8 { "stale" } else { "confirmed" }).await;
    }
    like_local(&pool, 1).await;
    star_remote(&pool, 2).await;
    like_local(&pool, 3).await;
    star_remote(&pool, 3).await;
    rate_local(&pool, 5, 204).await;
    rate_remote(&pool, 6, 2).await;
    rate_local(&pool, 7, 255).await;
    rate_remote(&pool, 7, 1).await;
    like_local(&pool, 8).await;
    like_local(&pool, 9).await;
    sqlx::query("UPDATE track SET is_available = 0 WHERE id = 9")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

fn every_action() -> Vec<BulkAction> {
    let mut actions = Vec::new();
    for direction in [
        FavoriteDirection::LocalToServer,
        FavoriteDirection::ServerToLocal,
        FavoriteDirection::Merge,
    ] {
        actions.push(BulkAction::Favorites { direction });
    }
    for direction in [CopyDirection::LocalToServer, CopyDirection::ServerToLocal] {
        for overwrite in [false, true] {
            actions.push(BulkAction::Ratings {
                direction,
                overwrite,
            });
        }
    }
    for preference in [Preference::LocalFirst, Preference::ServerFirst] {
        actions.push(BulkAction::Preference { preference });
    }
    actions
}

#[tokio::test]
async fn the_summary_counts_without_loading_a_link() {
    let pool = library().await;
    sqlx::query("UPDATE remote_track_link SET playback_preference = 'server_first' WHERE local_track_id = 4")
        .execute(&pool)
        .await
        .unwrap();
    let summary = summary(&pool).await.unwrap();
    assert_eq!(
        summary,
        ReconciliationSummary {
            links: 9,
            confirmed: 8,
            stale: 1,
            // 1 and 2 — not 8 (stale) nor 9 (no file): no copy can act on them.
            favorites_differ: 2,
            // 5, 6, 7.
            ratings_differ: 3,
            preference_overrides: 1,
            // 1, 2, 4 (preference), 5, 6, 7, 8 (stale).
            needs_decision: 7,
            default_preference: "local_first".into(),
        }
    );

    // The default moves with the profile's setting, and so does what an
    // override is.
    sqlx::query(
        "INSERT INTO profile_setting (key, value, value_type, updated_at)
             VALUES (?, 'server_first', 'string', 0)",
    )
    .bind(PREFERENCE_KEY)
    .execute(&pool)
    .await
    .unwrap();
    let summary = super::summary(&pool).await.unwrap();
    assert_eq!(summary.default_preference, "server_first");
    assert_eq!(summary.preference_overrides, 8);
}

#[tokio::test]
async fn the_preview_is_what_the_write_does() {
    for action in every_action() {
        let pool = library().await;
        let preview = preview_bulk(&pool, action).await.unwrap();
        assert_eq!(preview.binding, bound(&pool).await);
        let outcome = apply(&pool, action).await;
        assert!(!outcome.cancelled);
        assert_eq!(preview.counts, outcome.applied, "{action:?}");
        // Nothing left to do for the same action: one walk settles it.
        assert_eq!(
            preview_bulk(&pool, action).await.unwrap().counts,
            BulkCounts::default(),
            "{action:?} left work behind"
        );
        // Every server-side value written is one queued mutation.
        assert_eq!(
            queued(&pool).await as u64,
            outcome.applied.server.added
                + outcome.applied.server.changed
                + outcome.applied.server.removed,
            "{action:?}"
        );
    }
}

#[tokio::test]
async fn a_direction_makes_the_target_equal_to_the_source() {
    let pool = library().await;
    let outcome = apply(
        &pool,
        BulkAction::Favorites {
            direction: FavoriteDirection::LocalToServer,
        },
    )
    .await;
    assert_eq!(
        outcome.applied.server,
        SideCounts {
            added: 1,
            changed: 0,
            removed: 1
        }
    );
    assert!(state(&pool, 1).await.1, "added on the server");
    assert!(!state(&pool, 2).await.1, "removed from the server");
    assert!(state(&pool, 3).await.1, "already equal, untouched");

    let pool = library().await;
    apply(
        &pool,
        BulkAction::Favorites {
            direction: FavoriteDirection::ServerToLocal,
        },
    )
    .await;
    assert!(!state(&pool, 1).await.0, "removed here");
    assert!(state(&pool, 2).await.0, "added here");
}

#[tokio::test]
async fn merge_adds_on_both_sides_and_removes_nothing() {
    let pool = library().await;
    let outcome = apply(
        &pool,
        BulkAction::Favorites {
            direction: FavoriteDirection::Merge,
        },
    )
    .await;
    assert_eq!(outcome.applied.local.removed, 0);
    assert_eq!(outcome.applied.server.removed, 0);
    assert_eq!(outcome.applied.local.added, 1);
    assert_eq!(outcome.applied.server.added, 1);
    let (local, remote, ..) = state(&pool, 1).await;
    assert!(local && remote);
    let (local, remote, ..) = state(&pool, 2).await;
    assert!(local && remote);
    let (local, remote, ..) = state(&pool, 4).await;
    assert!(!local && !remote, "a favourite nowhere stays nowhere");
}

#[tokio::test]
async fn filling_gaps_never_overwrites_a_rating() {
    let pool = library().await;
    let outcome = apply(
        &pool,
        BulkAction::Ratings {
            direction: CopyDirection::LocalToServer,
            overwrite: false,
        },
    )
    .await;
    // Only 5 had a gap on the server; 7 has 1★ there and keeps it, and
    // 6's server rating is not cleared by an unrated local track.
    assert_eq!(
        outcome.applied.server,
        SideCounts {
            added: 1,
            changed: 0,
            removed: 0
        }
    );
    assert_eq!(state(&pool, 5).await.3, Some(4));
    assert_eq!(state(&pool, 6).await.3, Some(2));
    assert_eq!(state(&pool, 7).await.3, Some(1));

    let outcome = apply(
        &pool,
        BulkAction::Ratings {
            direction: CopyDirection::ServerToLocal,
            overwrite: false,
        },
    )
    .await;
    assert_eq!(outcome.applied.local.added, 1);
    assert_eq!(state(&pool, 6).await.2, Some(102), "2★ as POPM");
    assert_eq!(state(&pool, 7).await.2, Some(255), "5★ here is kept");
}

#[tokio::test]
async fn overwriting_clears_with_an_unrated_source() {
    let pool = library().await;
    let outcome = apply(
        &pool,
        BulkAction::Ratings {
            direction: CopyDirection::LocalToServer,
            overwrite: true,
        },
    )
    .await;
    assert_eq!(
        outcome.applied.server,
        SideCounts {
            added: 1,
            changed: 1,
            removed: 1
        }
    );
    assert_eq!(state(&pool, 6).await.3, None);
    assert_eq!(state(&pool, 7).await.3, Some(5));
}

#[tokio::test]
async fn stale_and_unavailable_links_are_left_alone() {
    let pool = library().await;
    for action in every_action() {
        if matches!(action, BulkAction::Preference { .. }) {
            continue;
        }
        apply(&pool, action).await;
    }
    // 8 is stale and 9 has no file: liked here, never starred there.
    assert_eq!(state(&pool, 8).await, (true, false, None, None));
    assert_eq!(state(&pool, 9).await, (true, false, None, None));
    let queued_for_them: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM remote_mutation
          WHERE payload LIKE '%\"r8\"%' OR payload LIKE '%\"r9\"%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(queued_for_them, 0);
}

/// What a *Find matches* leaves of a link whose local file was rewritten,
/// by a rating for one: stale, with the server still holding its proof.
async fn only_the_local_file_changed(pool: &SqlitePool, id: i64) {
    sqlx::query("UPDATE remote_track_link SET status = 'stale' WHERE local_track_id = ?")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_link_whose_local_file_alone_changed_is_carried_across() {
    let pool = library().await;
    for id in [1, 5] {
        only_the_local_file_changed(&pool, id).await;
    }
    let page = link_page(&pool, LinkScope::All, "", 0, 10).await.unwrap();
    let judged = |id: i64| {
        let row = page.rows.iter().find(|r| r.local_track_id == id).unwrap();
        (row.status.as_str(), row.server_side, row.actionable)
    };
    assert_eq!(judged(1), ("stale", ServerSide::Holds, true));
    assert_eq!(judged(8), ("stale", ServerSide::Changed, false));
    assert_eq!(judged(2), ("confirmed", ServerSide::Holds, true));

    apply(
        &pool,
        BulkAction::Favorites {
            direction: FavoriteDirection::LocalToServer,
        },
    )
    .await;
    apply(
        &pool,
        BulkAction::Ratings {
            direction: CopyDirection::LocalToServer,
            overwrite: false,
        },
    )
    .await;

    assert_eq!(state(&pool, 1).await, (true, true, None, None));
    assert_eq!(state(&pool, 5).await, (false, false, Some(204), Some(4)));
    assert_eq!(state(&pool, 8).await, (true, false, None, None));
    let status: String =
        sqlx::query_scalar("SELECT status FROM remote_track_link WHERE local_track_id = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "stale", "a copy proves nothing about the bytes");
}

/// A search or an album opened reads the server's new digest without the feed
/// that would mark the link: it is confirmed still, and no longer holds.
#[tokio::test]
async fn a_link_not_marked_yet_is_judged_on_the_servers_digest() {
    let pool = library().await;
    let before = summary(&pool).await.unwrap();
    sqlx::query("UPDATE remote_track SET full_hash = ? WHERE remote_id = 'r1'")
        .bind("a".repeat(64))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM remote_track WHERE remote_id = 'r4'")
        .execute(&pool)
        .await
        .unwrap();

    let after = summary(&pool).await.unwrap();
    assert_eq!(
        (after.confirmed, after.stale),
        (before.confirmed - 2, before.stale + 2)
    );
    let page = link_page(&pool, LinkScope::NeedsDecision, "", 0, 10)
        .await
        .unwrap();
    let judged = |id: i64| {
        let row = page.rows.iter().find(|r| r.local_track_id == id).unwrap();
        (row.status.as_str(), row.server_side, row.actionable)
    };
    assert_eq!(judged(1), ("confirmed", ServerSide::Changed, false));
    assert_eq!(judged(4), ("confirmed", ServerSide::Absent, false));

    apply(
        &pool,
        BulkAction::Favorites {
            direction: FavoriteDirection::LocalToServer,
        },
    )
    .await;
    assert_eq!(state(&pool, 1).await, (true, false, None, None));
}

#[tokio::test]
async fn the_preference_is_set_on_every_link_stale_ones_included() {
    let pool = library().await;
    let outcome = apply(
        &pool,
        BulkAction::Preference {
            preference: Preference::ServerFirst,
        },
    )
    .await;
    assert_eq!(outcome.applied.links, 9);
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM remote_track_link WHERE playback_preference != 'server_first'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(left, 0);
    assert_eq!(queued(&pool).await, 0, "a preference is local only");
}

#[tokio::test]
async fn a_stop_keeps_the_batches_already_written_and_nothing_after() {
    let pool = pool().await;
    let count = BATCH * 2 + 37;
    for id in 1..=count {
        seed_link(&pool, id, "confirmed").await;
        like_local(&pool, id).await;
    }
    let action = BulkAction::Favorites {
        direction: FavoriteDirection::LocalToServer,
    };

    let binding = bound(&pool).await;

    // Stopped before it starts: nothing.
    let outcome = apply_bulk(&pool, action, &binding, &|| true, &|_, _| {})
        .await
        .map_err(|failure| failure.error)
        .unwrap();
    assert!(outcome.cancelled);
    assert_eq!(outcome.applied, BulkCounts::default());
    assert_eq!(queued(&pool).await, 0);

    // Stopped while the first batch waited for the write lock: the stop
    // is read again once the lock is held, and that batch is not written.
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let after_the_lock = || asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1;
    let outcome = apply_bulk(&pool, action, &binding, &after_the_lock, &|_, _| {})
        .await
        .map_err(|failure| failure.error)
        .unwrap();
    assert!(outcome.cancelled);
    assert_eq!(outcome.applied, BulkCounts::default());
    assert_eq!(queued(&pool).await, 0);

    // Stopped once the first batch is written: that batch, whole, and
    // nothing more.
    let stop = std::sync::atomic::AtomicBool::new(false);
    let cancelled = || stop.load(std::sync::atomic::Ordering::SeqCst);
    let progress = |visited: u64, _total: u64| {
        if visited > 0 {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    };
    let outcome = apply_bulk(&pool, action, &binding, &cancelled, &progress)
        .await
        .map_err(|failure| failure.error)
        .unwrap();
    assert!(outcome.cancelled);
    assert_eq!(outcome.applied.links, BATCH as u64);
    assert_eq!(queued(&pool).await, BATCH);
    let starred: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_favorite")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(starred, BATCH);

    // Run again, it finishes what is left, and only that.
    let outcome = apply(&pool, action).await;
    assert_eq!(outcome.applied.links, (count - BATCH) as u64);
    assert_eq!(queued(&pool).await, count);
}

#[tokio::test]
async fn another_account_signed_in_since_the_preview_writes_nothing() {
    let pool = library().await;
    let action = BulkAction::Favorites {
        direction: FavoriteDirection::Merge,
    };
    let preview = preview_bulk(&pool, action).await.unwrap();
    bind_account(&pool, "someone-else").await;
    let failure = apply_bulk(&pool, action, &preview.binding, &|| false, &|_, _| {})
        .await
        .unwrap_err();
    assert!(
        matches!(
            failure.error,
            AppError::Shown {
                kind: ShownKind::ReconciliationBindingChanged,
                ..
            }
        ),
        "{:?}",
        failure.error
    );
    assert_eq!(failure.applied, BulkCounts::default());
    assert_eq!(queued(&pool).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_change_between_batches_keeps_what_was_written() {
    let pool = pool().await;
    let count = BATCH + 20;
    for id in 1..=count {
        seed_link(&pool, id, "confirmed").await;
        like_local(&pool, id).await;
    }
    let action = BulkAction::Favorites {
        direction: FavoriteDirection::LocalToServer,
    };
    let binding = bound(&pool).await;
    // Once the first batch is committed, another account signs in: the
    // next batch reads it under the lock and stops before writing.
    let progress = |visited: u64, _total: u64| {
        if visited == BATCH as u64 {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(bind_account(&pool, "someone-else"));
            });
        }
    };
    let failure = apply_bulk(&pool, action, &binding, &|| false, &progress)
        .await
        .unwrap_err();
    assert!(matches!(
        failure.error,
        AppError::Shown {
            kind: ShownKind::ReconciliationBindingChanged,
            ..
        }
    ));
    // What the first batch committed is told, so the events still go out.
    assert_eq!(failure.applied.links, BATCH as u64);
    assert_eq!(failure.applied.server.added, BATCH as u64);
    assert_eq!(queued(&pool).await, BATCH);
}

/// The profile migrations on a file, with two connections and WAL like
/// the app's pool: one can hold the write lock while the other waits.
async fn shared_file_pool(dir: &std::path::Path) -> SqlitePool {
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
    let options = SqliteConnectOptions::new()
        .filename(dir.join("data.db"))
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(std::time::Duration::from_secs(10));
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO library (id, name, created_at, updated_at) VALUES (1, 'Test', 0, 0)")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
async fn a_stop_asked_while_another_writer_holds_the_lock_writes_nothing() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let pool = shared_file_pool(dir.path()).await;
    for id in 1..=10 {
        seed_link(&pool, id, "confirmed").await;
        like_local(&pool, id).await;
    }

    // Another writer holds the lock for the whole first batch's wait.
    let mut holder = pool.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *holder)
        .await
        .unwrap();

    let polled = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let binding = bound(&pool).await;
    let run = {
        let pool = pool.clone();
        let polled = Arc::clone(&polled);
        let stop = Arc::clone(&stop);
        tokio::spawn(async move {
            let cancelled = move || {
                polled.fetch_add(1, Ordering::SeqCst);
                stop.load(Ordering::SeqCst)
            };
            let action = BulkAction::Favorites {
                direction: FavoriteDirection::LocalToServer,
            };
            apply_bulk(&pool, action, &binding, &cancelled, &|_, _| {})
                .await
                .map_err(|failure| failure.error)
        })
    };

    // The check before the batch has passed: from here the copy is at, or
    // on its way to, the lock. A stop asked now can only be seen after it.
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while polled.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the copy never started");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    stop.store(true, Ordering::SeqCst);
    sqlx::query("COMMIT").execute(&mut *holder).await.unwrap();
    drop(holder);

    let outcome = run.await.unwrap().unwrap();
    assert!(outcome.cancelled);
    assert_eq!(outcome.applied, BulkCounts::default());
    assert_eq!(queued(&pool).await, 0);
    let starred: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_favorite")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        starred, 0,
        "the batch that waited for the lock is not written"
    );
}

#[tokio::test]
async fn progress_reaches_its_total() {
    let pool = pool().await;
    for id in 1..=(BATCH + 3) {
        seed_link(&pool, id, "confirmed").await;
        star_remote(&pool, id).await;
    }
    let seen = std::sync::Mutex::new(Vec::new());
    let progress = |current: u64, total: u64| seen.lock().unwrap().push((current, total));
    let binding = bound(&pool).await;
    apply_bulk(
        &pool,
        BulkAction::Favorites {
            direction: FavoriteDirection::ServerToLocal,
        },
        &binding,
        &|| false,
        &progress,
    )
    .await
    .map_err(|failure| failure.error)
    .unwrap();
    let total = (BATCH + 3) as u64;
    assert_eq!(
        seen.into_inner().unwrap(),
        vec![(0, total), (BATCH as u64, total), (total, total)]
    );
}

#[tokio::test]
async fn the_sql_stars_are_the_rust_stars() {
    let pool = pool().await;
    seed_link(&pool, 1, "confirmed").await;
    let sql = format!("SELECT {LOCAL_STARS} FROM track t WHERE t.id = 1");
    for popm in [None, Some(-3), Some(0), Some(1), Some(300)]
        .into_iter()
        .chain((0..=255).map(Some))
    {
        sqlx::query("UPDATE track SET rating = ? WHERE id = 1")
            .bind(popm)
            .execute(&pool)
            .await
            .unwrap();
        let in_sql: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.clone()))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(in_sql, i64::from(popm_to_stars(popm)), "POPM {popm:?}");
    }
    for stars in 1..=5 {
        assert_eq!(popm_to_stars(stars_to_popm(Some(stars))), stars as u8);
    }
}

#[tokio::test]
async fn a_new_link_takes_the_profiles_default_preference() {
    let pool = pool().await;
    sqlx::query(
        "INSERT INTO profile_setting (key, value, value_type, updated_at)
             VALUES (?, 'server_first', 'string', 0)",
    )
    .bind(PREFERENCE_KEY)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO track
                (id, library_id, file_path, file_hash, file_size, file_modified,
                 title, duration_ms, added_at, is_available)
             VALUES (1, 1, '/x.flac', 'scan', 10, 0, 'X', 0, 0, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let hash = "a".repeat(64);
    sqlx::query(
        "INSERT INTO remote_track (remote_id, title, size, full_hash, cached_at)
             VALUES ('r1', 'X', 10, ?, 0)",
    )
    .bind(&hash)
    .execute(&pool)
    .await
    .unwrap();
    let link = super::super::link_exact(&pool, 1, "r1", &hash)
        .await
        .unwrap();
    assert_eq!(link, super::super::ExactLink::Written);
    let preference: String = sqlx::query_scalar(
        "SELECT playback_preference FROM remote_track_link WHERE local_track_id = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(preference, "server_first");
}

#[tokio::test]
async fn the_details_page_is_bounded_and_searchable() {
    let pool = library().await;
    let page = link_page(&pool, LinkScope::NeedsDecision, "", 0, 3)
        .await
        .unwrap();
    assert_eq!(page.total, 6, "1, 2, 5, 6, 7, 8");
    assert_eq!(
        page.rows
            .iter()
            .map(|row| row.local_track_id)
            .collect::<Vec<_>>(),
        vec![1, 2, 5]
    );
    let next = link_page(&pool, LinkScope::NeedsDecision, "", 3, 3)
        .await
        .unwrap();
    assert_eq!(
        next.rows
            .iter()
            .map(|row| row.local_track_id)
            .collect::<Vec<_>>(),
        vec![6, 7, 8]
    );

    // Searched by either title; a wildcard is a character.
    let found = link_page(&pool, LinkScope::All, "server 00004", 0, 10)
        .await
        .unwrap();
    assert_eq!(found.total, 1);
    assert_eq!(found.rows[0].local_track_id, 4);
    assert_eq!(
        link_page(&pool, LinkScope::All, "%", 0, 10)
            .await
            .unwrap()
            .total,
        0
    );

    // Asked for more than a page holds, it answers a page.
    for id in 10..=(10 + MAX_PAGE) {
        seed_link(&pool, id, "confirmed").await;
    }
    let all = link_page(&pool, LinkScope::All, "", 0, 100_000)
        .await
        .unwrap();
    assert_eq!(all.rows.len() as i64, MAX_PAGE);
    assert_eq!(all.total, 9 + MAX_PAGE + 1);
}

/// What 50 000 links cost to carry across, and what they leave in the
/// outbound queue. Not run by default: a measurement, not a check.
///
/// `cargo test -p waveflow --release -- --ignored bulk_cost --nocapture`
#[tokio::test]
#[ignore]
async fn bulk_cost_on_fifty_thousand_links() {
    let pool = pool().await;
    // The rows below are written directly, not through `seed_link`: the
    // account every bulk action is counted against is bound here.
    bind_account(&pool, "account").await;
    let count = 50_000;
    let mut tx = pool.begin().await.unwrap();
    for id in 1..=count {
        let hash = format!("{id:064x}");
        sqlx::query(
            "INSERT INTO track
                    (id, library_id, file_path, file_hash, file_size, file_modified,
                     title, duration_ms, added_at, is_available)
                 VALUES (?, 1, ?, 'scan', 10, 0, ?, 0, 0, 1)",
        )
        .bind(id)
        .bind(format!("/nowhere/{id}.flac"))
        .bind(format!("Track {id}"))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO remote_track (remote_id, title, size, full_hash, cached_at)
                 VALUES (?, 'S', 10, ?, 0)",
        )
        .bind(format!("r{id}"))
        .bind(&hash)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO remote_track_link
                    (local_track_id, remote_track_id, method, verified_full_hash,
                     status, playback_preference, confirmed_at, verified_at)
                 VALUES (?, ?, 'exact_full_hash', ?, 'confirmed', 'local_first', 0, 0)",
        )
        .bind(id)
        .bind(format!("r{id}"))
        .bind(&hash)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("INSERT INTO liked_track (track_id, liked_at) VALUES (?, 1)")
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    let started = Instant::now();
    let summary = summary(&pool).await.unwrap();
    println!("summary: {:?} in {:?}", summary, started.elapsed());
    let started = Instant::now();
    let page = link_page(&pool, LinkScope::NeedsDecision, "", 25_000, 200)
        .await
        .unwrap();
    println!(
        "page at offset 25 000: {} rows of {} in {:?}",
        page.rows.len(),
        page.total,
        started.elapsed()
    );
    let action = BulkAction::Favorites {
        direction: FavoriteDirection::LocalToServer,
    };
    let started = Instant::now();
    let preview = preview_bulk(&pool, action).await.unwrap().counts;
    println!("preview: {:?} in {:?}", preview, started.elapsed());
    let started = Instant::now();
    let outcome = apply(&pool, action).await;
    println!("apply: {:?} in {:?}", outcome, started.elapsed());
    let (rows, bytes): (i64, i64) =
        sqlx::query_as("SELECT count(*), coalesce(sum(length(payload)), 0) FROM remote_mutation")
            .fetch_one(&pool)
            .await
            .unwrap();
    println!("queue: {rows} mutations, {bytes} bytes of payload");
    // What one drain pass reads of that queue before it sends anything.
    let started = Instant::now();
    let mut conn = pool.acquire().await.unwrap();
    let batch = crate::remote::mutation::pending(&mut conn, 100)
        .await
        .unwrap();
    drop(conn);
    println!(
        "drain read: {} queued mutations in {:?}",
        batch.len(),
        started.elapsed()
    );
    assert_eq!(rows, count);
}
