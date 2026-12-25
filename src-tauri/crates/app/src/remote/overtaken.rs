//! The playlists the user still has to be told another device changed first:
//! a removal or a move made here was dropped ([`super::mutation::drop_overtaken`]).
//!
//! Kept with the profile until the notice is dismissed, not only announced. The
//! push that learns of it can run before the page listens, at startup, or while
//! the main window's page does not exist, and the queue no longer says anything
//! of a change that was dropped.

use sqlx::SqliteConnection;

use crate::error::AppResult;

/// `profile_setting` key: the identifiers, in the order they were noted.
const KEY: &str = "remote.overtaken_playlists";

/// A playlist that lost a change made here to one made elsewhere.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OvertakenPlaylist {
    pub profile_id: i64,
    pub id: String,
    pub name: String,
}

/// Note `playlist_id`, in the transaction that drops the change.
pub async fn note(conn: &mut SqliteConnection, playlist_id: &str) -> AppResult<()> {
    let mut ids = noted(conn).await?;
    if !ids.iter().any(|id| id == playlist_id) {
        ids.push(playlist_id.to_owned());
        write(conn, &ids).await?;
    }
    Ok(())
}

/// The user has read the notice about `playlist_id`.
pub async fn dismiss(conn: &mut SqliteConnection, playlist_id: &str) -> AppResult<()> {
    let mut ids = noted(conn).await?;
    ids.retain(|id| id != playlist_id);
    write(conn, &ids).await
}

/// Forget them all, with the account they belong to.
pub async fn clear(conn: &mut SqliteConnection) -> AppResult<()> {
    write(conn, &[]).await
}

/// What there is to tell. A playlist this device no longer has is nobody's
/// news.
pub async fn list(
    conn: &mut SqliteConnection,
    profile_id: i64,
) -> AppResult<Vec<OvertakenPlaylist>> {
    let mut told = Vec::new();
    for id in noted(conn).await? {
        let name: Option<String> =
            sqlx::query_scalar("SELECT name FROM remote_playlist WHERE remote_id = ?")
                .bind(&id)
                .fetch_optional(&mut *conn)
                .await?;
        told.extend(name.map(|name| OvertakenPlaylist {
            profile_id,
            id,
            name,
        }));
    }
    Ok(told)
}

async fn noted(conn: &mut SqliteConnection) -> AppResult<Vec<String>> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = ?")
            .bind(KEY)
            .fetch_optional(&mut *conn)
            .await?;
    // One that cannot be read says nothing, and the next note replaces it.
    Ok(value
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default())
}

async fn write(conn: &mut SqliteConnection, ids: &[String]) -> AppResult<()> {
    if ids.is_empty() {
        sqlx::query("DELETE FROM profile_setting WHERE key = ?")
            .bind(KEY)
            .execute(&mut *conn)
            .await?;
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO profile_setting (key, value, value_type, updated_at)
         VALUES (?, ?, 'json', ?)
         ON CONFLICT(key) DO UPDATE SET
            value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(KEY)
    .bind(serde_json::json!(ids).to_string())
    .bind(chrono::Utc::now().timestamp_millis())
    .execute(&mut *conn)
    .await?;
    Ok(())
}
