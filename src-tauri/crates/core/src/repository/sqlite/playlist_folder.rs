//! Folders the playlists are filed in, nested, one tree per profile.
//!
//! A playlist of the library names its folder in `playlist.folder_id`; one
//! of the server is filed through `remote_playlist_folder`, since its own
//! row is rewritten by every snapshot. Both are local to the profile:
//! filing a playlist is not an edit of it, so it neither bumps its
//! `updated_at` nor queues anything for a server.
//!
//! Two rules hold here rather than in the interface: a folder never ends up
//! inside itself ([`move_to`]), and deleting one never deletes a playlist
//! ([`delete`] moves its content up to its parent).

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection};

use crate::error::{CoreError, CoreResult};

/// One folder. The tree is rebuilt from `parent_id` by the reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
pub struct PlaylistFolder {
    pub id: i64,
    /// `None` at the top level.
    pub parent_id: Option<i64>,
    pub name: String,
    pub is_collapsed: bool,
}

/// A playlist to file: a row of `playlist`, or a playlist of the server.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum PlaylistRef {
    Local { id: i64 },
    Remote { id: String },
}

/// Every folder, in the order they were created. The interface sorts them
/// by name, in the user's language.
pub async fn list(conn: &mut SqliteConnection) -> CoreResult<Vec<PlaylistFolder>> {
    Ok(
        sqlx::query_as("SELECT id, parent_id, name, is_collapsed FROM playlist_folder ORDER BY id")
            .fetch_all(conn)
            .await?,
    )
}

/// The name as it is kept. Two folders may share one: they are told apart
/// by where they are, like directories, and by nothing when side by side.
fn clean_name(name: &str) -> CoreResult<&str> {
    let name = name.trim();
    if name.is_empty() {
        return Err(CoreError::Other("a folder needs a name".into()));
    }
    Ok(name)
}

fn not_found(id: i64) -> CoreError {
    CoreError::Other(format!("playlist folder {id} not found"))
}

async fn require(conn: &mut SqliteConnection, id: i64) -> CoreResult<()> {
    let found: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM playlist_folder WHERE id = ?)")
            .bind(id)
            .fetch_one(conn)
            .await?;
    if found {
        Ok(())
    } else {
        Err(not_found(id))
    }
}

/// Create a folder, in `parent_id` or at the top level. Returns its id.
pub async fn create(
    conn: &mut SqliteConnection,
    name: &str,
    parent_id: Option<i64>,
    now_ms: i64,
) -> CoreResult<i64> {
    let name = clean_name(name)?;
    if let Some(parent) = parent_id {
        require(&mut *conn, parent).await?;
    }
    let inserted = sqlx::query(
        "INSERT INTO playlist_folder (parent_id, name, created_at, updated_at)
         VALUES (?, ?, ?, ?)",
    )
    .bind(parent_id)
    .bind(name)
    .bind(now_ms)
    .bind(now_ms)
    .execute(conn)
    .await?;
    Ok(inserted.last_insert_rowid())
}

pub async fn rename(
    conn: &mut SqliteConnection,
    id: i64,
    name: &str,
    now_ms: i64,
) -> CoreResult<()> {
    let name = clean_name(name)?;
    let renamed = sqlx::query("UPDATE playlist_folder SET name = ?, updated_at = ? WHERE id = ?")
        .bind(name)
        .bind(now_ms)
        .bind(id)
        .execute(conn)
        .await?;
    if renamed.rows_affected() == 0 {
        return Err(not_found(id));
    }
    Ok(())
}

/// Folded or unfolded, as every list of playlists shows it.
pub async fn set_collapsed(
    conn: &mut SqliteConnection,
    id: i64,
    collapsed: bool,
) -> CoreResult<()> {
    let updated = sqlx::query("UPDATE playlist_folder SET is_collapsed = ? WHERE id = ?")
        .bind(collapsed)
        .bind(id)
        .execute(conn)
        .await?;
    if updated.rows_affected() == 0 {
        return Err(not_found(id));
    }
    Ok(())
}

/// Put folder `id` in `parent_id`, or at the top level. Refused when
/// `parent_id` is the folder itself or lies anywhere under it: the branch
/// would hold itself, and be reachable from nowhere.
///
/// Call it in a write transaction: the walk up the tree and the write it
/// allows must see the same tree.
pub async fn move_to(
    conn: &mut SqliteConnection,
    id: i64,
    parent_id: Option<i64>,
    now_ms: i64,
) -> CoreResult<()> {
    require(&mut *conn, id).await?;
    if let Some(parent) = parent_id {
        require(&mut *conn, parent).await?;
        // `UNION`, not `UNION ALL`: it drops the rows already seen, so the
        // walk ends even on a tree some other tool left with a loop in it.
        let inside_itself: bool = sqlx::query_scalar(
            "WITH RECURSIVE above(id) AS (
                 SELECT ?
                 UNION
                 SELECT f.parent_id FROM playlist_folder f
                   JOIN above ON f.id = above.id
                  WHERE f.parent_id IS NOT NULL
             )
             SELECT EXISTS(SELECT 1 FROM above WHERE id = ?)",
        )
        .bind(parent)
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
        if inside_itself {
            return Err(CoreError::Other(format!(
                "playlist folder {id} cannot be moved into itself or a folder it holds"
            )));
        }
    }
    sqlx::query("UPDATE playlist_folder SET parent_id = ?, updated_at = ? WHERE id = ?")
        .bind(parent_id)
        .bind(now_ms)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Delete a folder and nothing else: its folders and its playlists move up
/// to its parent, or to the top level.
///
/// Call it in a write transaction, or a failure in between leaves the
/// content moved and the folder in place.
pub async fn delete(conn: &mut SqliteConnection, id: i64) -> CoreResult<()> {
    require(&mut *conn, id).await?;
    let parent: Option<i64> =
        sqlx::query_scalar("SELECT parent_id FROM playlist_folder WHERE id = ?")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    for statement in [
        "UPDATE playlist_folder SET parent_id = ? WHERE parent_id = ?",
        "UPDATE playlist SET folder_id = ? WHERE folder_id = ?",
    ] {
        sqlx::query(statement)
            .bind(parent)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    // At the top level a server playlist has no row at all.
    match parent {
        Some(parent) => {
            sqlx::query("UPDATE remote_playlist_folder SET folder_id = ? WHERE folder_id = ?")
                .bind(parent)
                .bind(id)
                .execute(&mut *conn)
                .await?
        }
        None => {
            sqlx::query("DELETE FROM remote_playlist_folder WHERE folder_id = ?")
                .bind(id)
                .execute(&mut *conn)
                .await?
        }
    };
    sqlx::query("DELETE FROM playlist_folder WHERE id = ?")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// File a playlist in `folder_id`, or put it back at the top level.
pub async fn file_playlist(
    conn: &mut SqliteConnection,
    playlist: &PlaylistRef,
    folder_id: Option<i64>,
) -> CoreResult<()> {
    if let Some(folder) = folder_id {
        require(&mut *conn, folder).await?;
    }
    match playlist {
        PlaylistRef::Local { id } => {
            let filed = sqlx::query("UPDATE playlist SET folder_id = ? WHERE id = ?")
                .bind(folder_id)
                .bind(id)
                .execute(conn)
                .await?;
            if filed.rows_affected() == 0 {
                return Err(CoreError::Other(format!("playlist {id} not found")));
            }
        }
        PlaylistRef::Remote { id } => match folder_id {
            Some(folder) => {
                // Only a playlist the projection holds, so a row dragged
                // while a sync dropped it leaves no trace.
                let filed = sqlx::query(
                    "INSERT INTO remote_playlist_folder (remote_id, folder_id)
                     SELECT remote_id, ? FROM remote_playlist WHERE remote_id = ?
                     ON CONFLICT(remote_id) DO UPDATE SET folder_id = excluded.folder_id",
                )
                .bind(folder)
                .bind(id)
                .execute(conn)
                .await?;
                if filed.rows_affected() == 0 {
                    return Err(CoreError::Other("server playlist not found".into()));
                }
            }
            None => {
                sqlx::query("DELETE FROM remote_playlist_folder WHERE remote_id = ?")
                    .bind(id)
                    .execute(conn)
                    .await?;
            }
        },
    }
    Ok(())
}

/// Carry the place of a server playlist created here from the identifier
/// it had while waiting to the one the server gave it. A place already
/// chosen under the new one stays.
pub async fn carry_remote(conn: &mut SqliteConnection, from: &str, to: &str) -> CoreResult<()> {
    sqlx::query("UPDATE OR IGNORE remote_playlist_folder SET remote_id = ? WHERE remote_id = ?")
        .bind(to)
        .bind(from)
        .execute(&mut *conn)
        .await?;
    forget_remote(conn, from).await
}

/// Drop the place of a server playlist that was deleted.
pub async fn forget_remote(conn: &mut SqliteConnection, remote_id: &str) -> CoreResult<()> {
    sqlx::query("DELETE FROM remote_playlist_folder WHERE remote_id = ?")
        .bind(remote_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Drop the places of the playlists `remote_playlist` no longer holds.
/// For once a snapshot has written that table whole, not while it is
/// empty: signing out empties it too, and the places are kept for the same
/// account coming back.
pub async fn prune_remote(conn: &mut SqliteConnection) -> CoreResult<()> {
    sqlx::query(
        "DELETE FROM remote_playlist_folder
          WHERE remote_id NOT IN (SELECT remote_id FROM remote_playlist)",
    )
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
