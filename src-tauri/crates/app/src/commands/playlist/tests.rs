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
