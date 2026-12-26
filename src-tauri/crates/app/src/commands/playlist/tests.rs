use super::*;
use crate::error::ShownKind;

/// A profile with playlist 10 holding `tracks` in that order: each an id, its
/// path and whether its file is there.
async fn profile(tracks: &[(i64, &str, bool)]) -> sqlx::SqlitePool {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(":memory:")
        .await
        .unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO library (id, name, created_at, updated_at) VALUES (1, 'Library', 0, 0);
         INSERT INTO playlist (id, name, created_at, updated_at) VALUES (10, 'Mix', 1, 1);",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (position, (id, path, available)) in tracks.iter().enumerate() {
        sqlx::query(
            "INSERT INTO track
                    (id, library_id, file_path, file_hash, file_size, file_modified,
                     title, duration_ms, added_at, is_available)
                 VALUES (?, 1, ?, ?, 10, 0, ?, 61000, 0, ?)",
        )
        .bind(id)
        .bind(path)
        .bind(format!("scan-{id}"))
        .bind(format!("Title {id}"))
        .bind(available)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO playlist_track (playlist_id, track_id, position, added_at)
                 VALUES (10, ?, ?, 1)",
        )
        .bind(id)
        .bind(position as i64)
        .execute(&pool)
        .await
        .unwrap();
    }
    pool
}

async fn exported(pool: &sqlx::SqlitePool, order: Option<&[i64]>) -> AppResult<Vec<String>> {
    let (text, count) = playlist_as_m3u(pool, 10, order).await?;
    let paths: Vec<String> = text
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(str::to_owned)
        .collect();
    assert_eq!(paths.len(), count);
    Ok(paths)
}

/// The page lists the track on the share, and names it in its order; a file
/// another player reads does not. The one whose drive is unplugged is on no
/// page, and stays in the file as before, after the others.
#[tokio::test]
async fn an_export_follows_the_shown_order_or_the_stored_one() {
    let pool = profile(&[
        (3, "/music/c.flac", true),
        (4, "/away/d.flac", false),
        (1, "/music/a.flac", true),
        (5, "wfnet://1/e.flac", true),
        (2, "/music/b.flac", true),
    ])
    .await;

    assert_eq!(
        exported(&pool, None).await.unwrap(),
        [
            "/music/c.flac",
            "/away/d.flac",
            "/music/a.flac",
            "/music/b.flac"
        ]
    );
    assert_eq!(
        exported(&pool, Some(&[1, 2, 5, 3])).await.unwrap(),
        [
            "/music/a.flac",
            "/music/b.flac",
            "/music/c.flac",
            "/away/d.flac"
        ]
    );
    let (text, _) = playlist_as_m3u(&pool, 10, Some(&[1, 2, 5, 3]))
        .await
        .unwrap();
    assert!(text.starts_with(
        "#EXTM3U\n#PLAYLIST:Mix\n#EXTINF:61,Title 1\n/music/a.flac\n#EXTINF:61,Title 2\n"
    ));
}

#[tokio::test]
async fn an_order_read_before_the_playlist_changed_exports_nothing() {
    let pool = profile(&[(1, "/music/a.flac", true), (2, "/music/b.flac", true)]).await;

    assert!(matches!(
        exported(&pool, Some(&[2])).await,
        Err(AppError::Shown {
            kind: ShownKind::PlaylistChanged,
            ..
        })
    ));
}

async fn stored(pool: &sqlx::SqlitePool) -> Vec<(i64, i64)> {
    sqlx::query_as(
        "SELECT track_id, position FROM playlist_track WHERE playlist_id = 10 ORDER BY position",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Taking back what an add put in leaves the playlist as it was, the tracks
/// it already held included: the add names what it inserted, not what it was
/// asked for.
#[tokio::test]
async fn an_add_taken_back_leaves_what_was_there_before() {
    let pool = profile(&[
        (1, "/music/a.flac", true),
        (2, "/music/b.flac", true),
        (3, "/music/c.flac", true),
        (4, "/music/d.flac", true),
    ])
    .await;
    let mut conn = pool.acquire().await.unwrap();
    remove_tracks_conn(&mut conn, 10, &[3, 4], 2).await.unwrap();
    assert_eq!(
        append_tracks_conn(&mut conn, 10, &[2, 3, 4, 3], 3)
            .await
            .unwrap(),
        [3, 4]
    );
    let removed = remove_tracks_conn(&mut conn, 10, &[3, 4, 99], 4)
        .await
        .unwrap();
    assert_eq!(removed, [4, 3]);
    drop(conn);
    assert_eq!(stored(&pool).await, [(1, 0), (2, 1)]);
}

#[tokio::test]
async fn removing_from_the_middle_keeps_the_positions_dense() {
    let pool = profile(&[
        (1, "/music/a.flac", true),
        (2, "/music/b.flac", true),
        (3, "/music/c.flac", true),
        (4, "/music/d.flac", true),
    ])
    .await;
    let mut conn = pool.acquire().await.unwrap();
    remove_tracks_conn(&mut conn, 10, &[1, 3], 2).await.unwrap();
    drop(conn);
    assert_eq!(stored(&pool).await, [(2, 0), (4, 1)]);
}

/// Counted once each however often the target names a track, and a smart
/// playlist is never offered as a place something is already in.
#[tokio::test]
async fn a_membership_counts_each_track_once_and_no_smart_playlist() {
    let pool = profile(&[(1, "/music/a.flac", true), (2, "/music/b.flac", true)]).await;
    sqlx::raw_sql(
        "INSERT INTO playlist (id, name, is_smart, created_at, updated_at)
         VALUES (11, 'Empty', 0, 1, 1), (12, 'Smart', 1, 1, 1);
         INSERT INTO playlist_track (playlist_id, track_id, position, added_at)
         VALUES (12, 1, 0, 1);",
    )
    .execute(&pool)
    .await
    .unwrap();
    let membership = membership_of(&pool, vec![1, 1, 2, 77]).await.unwrap();
    assert_eq!(membership.total, 3);
    assert_eq!(
        membership.playlists,
        [PlaylistHolding {
            playlist_id: 10,
            held: 2
        }]
    );
}

/// "New playlist" in the window makes the playlist, then fills it. A switch
/// between the two leaves the playlist of that number in the other profile as
/// it was, and the right profile takes the tracks.
#[cfg(feature = "sync_v2")]
#[tokio::test]
async fn an_add_for_a_profile_since_left_is_refused() {
    use crate::state::ActiveProfile;

    let tracks = [(1, "/music/a.flac", true), (2, "/music/b.flac", true)];
    let (a, b) = (profile(&tracks).await, profile(&tracks).await);
    for pool in [&a, &b] {
        sqlx::raw_sql(
            "INSERT INTO playlist (id, name, created_at, updated_at) VALUES (11, 'New', 1, 1)",
        )
        .execute(pool)
        .await
        .unwrap();
    }
    let held = |pool: sqlx::SqlitePool| async move {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM playlist_track WHERE playlist_id = 11")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let dir = tempfile::tempdir().unwrap();
    let app_db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    let state = AppState::for_test(dir.path().to_path_buf(), app_db).await;
    *state.profile.write().await = Some(ActiveProfile::for_test(2, b.clone()));

    let refused = add_tracks(&state, 11, &[1, 2], Some(1)).await;
    assert!(
        matches!(
            refused,
            Err(AppError::ProfileChanged {
                expected: 1,
                active: Some(2)
            })
        ),
        "unexpected outcome: {refused:?}",
    );
    assert_eq!(held(b).await, 0);

    *state.profile.write().await = Some(ActiveProfile::for_test(1, a.clone()));
    assert_eq!(
        add_tracks(&state, 11, &[1, 2], Some(1)).await.unwrap(),
        [1, 2]
    );
    assert_eq!(held(a).await, 2);
}
