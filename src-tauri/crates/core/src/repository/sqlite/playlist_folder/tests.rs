use std::str::FromStr;

use sqlx::pool::PoolConnection;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::Sqlite;

use super::*;

/// The real migrations with `foreign_keys` on: which rows a delete takes
/// with it is what these tests are about.
async fn conn() -> PoolConnection<Sqlite> {
    let options = crate::repository::sqlite::collation::register(
        SqliteConnectOptions::from_str(":memory:")
            .unwrap()
            .foreign_keys(true),
    );
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO playlist (id, name, created_at, updated_at) VALUES (1, 'P1', 0, 7), (2, 'P2', 0, 7);
         INSERT INTO remote_playlist (remote_id, name, is_public, created_at, updated_at)
         VALUES ('r1', 'R1', 0, 0, 0), ('r2', 'R2', 0, 0, 0);",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.acquire().await.unwrap()
}

async fn folder_of(conn: &mut SqliteConnection, playlist: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT folder_id FROM playlist WHERE id = ?")
        .bind(playlist)
        .fetch_one(conn)
        .await
        .unwrap()
}

async fn parents(conn: &mut SqliteConnection) -> Vec<(i64, Option<i64>)> {
    list(conn)
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.id, f.parent_id))
        .collect()
}

async fn filed_remote(conn: &mut SqliteConnection) -> Vec<(String, i64)> {
    sqlx::query_as("SELECT remote_id, folder_id FROM remote_playlist_folder ORDER BY remote_id")
        .fetch_all(conn)
        .await
        .unwrap()
}

fn remote(id: &str) -> PlaylistRef {
    PlaylistRef::Remote { id: id.into() }
}

#[tokio::test]
async fn deleting_a_folder_moves_its_content_up_and_deletes_no_playlist() {
    let mut conn = conn().await;
    let outer = create(&mut conn, "Outer", None, 1).await.unwrap();
    let middle = create(&mut conn, "Middle", Some(outer), 1).await.unwrap();
    let inner = create(&mut conn, "Inner", Some(middle), 1).await.unwrap();
    file_playlist(&mut conn, &PlaylistRef::Local { id: 1 }, Some(middle))
        .await
        .unwrap();
    file_playlist(&mut conn, &PlaylistRef::Local { id: 2 }, Some(inner))
        .await
        .unwrap();
    file_playlist(&mut conn, &remote("r1"), Some(middle))
        .await
        .unwrap();

    delete(&mut conn, middle).await.unwrap();

    assert_eq!(
        parents(&mut conn).await,
        [(outer, None), (inner, Some(outer))]
    );
    assert_eq!(folder_of(&mut conn, 1).await, Some(outer));
    assert_eq!(folder_of(&mut conn, 2).await, Some(inner));
    assert_eq!(filed_remote(&mut conn).await, [("r1".to_owned(), outer)]);

    // From the top level, the content lands at the top level.
    delete(&mut conn, outer).await.unwrap();
    assert_eq!(parents(&mut conn).await, [(inner, None)]);
    assert_eq!(folder_of(&mut conn, 1).await, None);
    assert!(filed_remote(&mut conn).await.is_empty());
    let playlists: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM playlist) + (SELECT COUNT(*) FROM remote_playlist)",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(playlists, 4);
}

#[tokio::test]
async fn a_folder_is_never_moved_into_its_own_branch() {
    let mut conn = conn().await;
    let a = create(&mut conn, "A", None, 1).await.unwrap();
    let b = create(&mut conn, "B", Some(a), 1).await.unwrap();
    let c = create(&mut conn, "C", Some(b), 1).await.unwrap();
    let other = create(&mut conn, "Other", None, 1).await.unwrap();
    let before = parents(&mut conn).await;

    for target in [a, b, c] {
        assert!(move_to(&mut conn, a, Some(target), 2).await.is_err());
    }
    assert!(move_to(&mut conn, a, Some(999), 2).await.is_err());
    assert_eq!(parents(&mut conn).await, before);

    move_to(&mut conn, c, Some(a), 2).await.unwrap();
    move_to(&mut conn, a, Some(other), 2).await.unwrap();
    move_to(&mut conn, b, None, 2).await.unwrap();
    assert_eq!(
        parents(&mut conn).await,
        [(a, Some(other)), (b, None), (c, Some(a)), (other, None)]
    );
}

/// A loop cannot be made from here; one that is there anyway must not hang
/// the next move.
#[tokio::test]
async fn a_loop_already_in_the_tree_does_not_hang_a_move() {
    let mut conn = conn().await;
    let a = create(&mut conn, "A", None, 1).await.unwrap();
    let b = create(&mut conn, "B", Some(a), 1).await.unwrap();
    let c = create(&mut conn, "C", None, 1).await.unwrap();
    sqlx::query("UPDATE playlist_folder SET parent_id = ? WHERE id = ?")
        .bind(b)
        .bind(a)
        .execute(&mut *conn)
        .await
        .unwrap();

    move_to(&mut conn, c, Some(b), 2).await.unwrap();
    move_to(&mut conn, a, None, 2).await.unwrap();
    assert_eq!(
        parents(&mut conn).await,
        [(a, None), (b, Some(a)), (c, Some(b))]
    );
}

#[tokio::test]
async fn filing_a_playlist_is_not_an_edit_of_it() {
    let mut conn = conn().await;
    let folder = create(&mut conn, "  Mixes  ", None, 1).await.unwrap();
    file_playlist(&mut conn, &PlaylistRef::Local { id: 1 }, Some(folder))
        .await
        .unwrap();
    let updated_at: i64 = sqlx::query_scalar("SELECT updated_at FROM playlist WHERE id = 1")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(updated_at, 7);
    assert_eq!(list(&mut conn).await.unwrap()[0].name, "Mixes");

    file_playlist(&mut conn, &PlaylistRef::Local { id: 1 }, None)
        .await
        .unwrap();
    assert_eq!(folder_of(&mut conn, 1).await, None);
    // Neither a playlist nor a folder that is not there.
    assert!(
        file_playlist(&mut conn, &PlaylistRef::Local { id: 99 }, Some(folder))
            .await
            .is_err()
    );
    assert!(file_playlist(&mut conn, &remote("gone"), Some(folder))
        .await
        .is_err());
    assert!(
        file_playlist(&mut conn, &PlaylistRef::Local { id: 1 }, Some(999))
            .await
            .is_err()
    );
    assert!(create(&mut conn, "   ", None, 1).await.is_err());
    assert!(rename(&mut conn, folder, " ", 1).await.is_err());
}

#[tokio::test]
async fn the_place_of_a_server_playlist_outlives_the_rows_of_its_projection() {
    let mut conn = conn().await;
    let folder = create(&mut conn, "F", None, 1).await.unwrap();
    let other = create(&mut conn, "G", None, 1).await.unwrap();
    for (id, place) in [("r1", folder), ("r2", folder), ("r1", other)] {
        file_playlist(&mut conn, &remote(id), Some(place))
            .await
            .unwrap();
    }
    sqlx::raw_sql(
        "DELETE FROM remote_playlist;
         INSERT INTO remote_playlist (remote_id, name, is_public, created_at, updated_at)
         VALUES ('r1', 'R1', 0, 0, 0);",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    prune_remote(&mut conn).await.unwrap();
    assert_eq!(filed_remote(&mut conn).await, [("r1".to_owned(), other)]);

    carry_remote(&mut conn, "r1", "server-id").await.unwrap();
    assert_eq!(
        filed_remote(&mut conn).await,
        [("server-id".to_owned(), other)]
    );
}
