//! The playlists the user still has to be told another device changed first:
//! a removal or a move made here was dropped ([`super::mutation::drop_overtaken`]).
//!
//! Kept with the profile until the notice is dismissed, not only announced. The
//! push that learns of it can run before the page listens, at startup, or while
//! the main window's page does not exist, and the queue no longer says anything
//! of a change that was dropped.

use sqlx::SqliteConnection;

use crate::error::AppResult;

/// `profile_setting` key: a [`Noted`] each, in the order the playlists were
/// first noted.
const KEY: &str = "remote.overtaken_playlists";

/// One notice a playlist, whatever it lost: `notice` is the last change that
/// was dropped, so that closing the notice the user has read leaves one that
/// replaced it meanwhile.
#[derive(serde::Serialize, serde::Deserialize)]
struct Noted {
    playlist: String,
    notice: String,
}

/// A playlist that lost a change made here to one made elsewhere.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OvertakenPlaylist {
    pub profile_id: i64,
    /// What [`dismiss`] is asked with.
    pub notice_id: String,
    pub id: String,
    pub name: String,
}

/// Note that `playlist_id` lost the change `operation_id`, in the transaction
/// that drops it.
pub async fn note(
    conn: &mut SqliteConnection,
    playlist_id: &str,
    operation_id: &str,
) -> AppResult<()> {
    let mut all = noted(conn).await?;
    match all.iter_mut().find(|noted| noted.playlist == playlist_id) {
        Some(noted) => noted.notice = operation_id.to_owned(),
        None => all.push(Noted {
            playlist: playlist_id.to_owned(),
            notice: operation_id.to_owned(),
        }),
    }
    write(conn, &all).await
}

/// The user has read the notice `notice_id`. One that replaced it since is
/// still to tell.
pub async fn dismiss(conn: &mut SqliteConnection, notice_id: &str) -> AppResult<()> {
    let mut all = noted(conn).await?;
    all.retain(|noted| noted.notice != notice_id);
    write(conn, &all).await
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
    // One read transaction, never written in: a sign-in to another account
    // between the notices and the names could tell of its playlist, which the
    // two list under one identifier when it is public.
    let mut read = sqlx::Connection::begin(&mut *conn).await?;
    let mut told = Vec::new();
    for Noted { playlist, notice } in noted(&mut read).await? {
        let name: Option<String> =
            sqlx::query_scalar("SELECT name FROM remote_playlist WHERE remote_id = ?")
                .bind(&playlist)
                .fetch_optional(&mut *read)
                .await?;
        told.extend(name.map(|name| OvertakenPlaylist {
            profile_id,
            notice_id: notice,
            id: playlist,
            name,
        }));
    }
    Ok(told)
}

async fn noted(conn: &mut SqliteConnection) -> AppResult<Vec<Noted>> {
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

async fn write(conn: &mut SqliteConnection, all: &[Noted]) -> AppResult<()> {
    if all.is_empty() {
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
    .bind(serde_json::json!(all).to_string())
    .bind(chrono::Utc::now().timestamp_millis())
    .execute(&mut *conn)
    .await?;
    Ok(())
}
