//! What happens to a pair once it is linked: confirming, rejecting and
//! removing links, and the favourite, rating and playback preference
//! carried across one.

use std::path::PathBuf;

use sqlx::{Row, SqliteConnection, SqlitePool};

use crate::error::{AppError, AppResult, ShownKind};
use crate::remote::client::RemoteClient;

use super::bulk::{default_preference, popm_to_stars, stars_to_popm};
use super::{now_ms, valid_full_hash, PreferredLocalPlayback, SERVER_HAS_ROW, SERVER_HOLDS};

/// Confirm one exact pair from an ambiguous group. The local file is re-read
/// immediately before the transaction so a stale UI cannot confirm old bytes.
pub async fn confirm_exact(
    pool: &SqlitePool,
    local_track_id: i64,
    remote_track_id: &str,
) -> AppResult<()> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT t.file_path, t.file_size, t.file_modified,
                rt.size AS remote_size, rt.full_hash
           FROM track t
           JOIN remote_track rt ON rt.remote_id = ?
          WHERE t.id = ? AND t.is_available = 1 AND {SERVER_HAS_ROW}",
    )))
    .bind(remote_track_id)
    .bind(local_track_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::Other("local or remote track is unavailable".into()))?;

    let file_path: String = row.try_get("file_path")?;
    let local_size: i64 = row.try_get("file_size")?;
    let local_modified: i64 = row.try_get("file_modified")?;
    let remote_size: i64 = row.try_get("remote_size")?;
    let remote_hash: String = row.try_get("full_hash")?;
    if local_size != remote_size || !valid_full_hash(&remote_hash) {
        return Err(AppError::Other(
            "tracks do not share a valid exact-content candidate".into(),
        ));
    }

    // Reads the file, deliberately: this is a verification immediately before an
    // irreversible write, and the cache exists to avoid re-reading during
    // *discovery*. Going through `hashing::verify` rather than hashing directly
    // means the fresh reading also repairs whatever the cache held.
    let local_hash =
        super::super::hashing::verify(pool, local_track_id, &file_path, local_size, local_modified)
            .await?
            .ok_or_else(|| AppError::Other("local file could not be read".into()))?;
    if !local_hash.eq_ignore_ascii_case(&remote_hash) {
        return Err(AppError::Other("track contents no longer match".into()));
    }

    match link_exact(pool, local_track_id, remote_track_id, &remote_hash).await? {
        ExactLink::Written => Ok(()),
        ExactLink::TakenElsewhere => Err(AppError::Other(
            "one of these tracks is already linked elsewhere".into(),
        )),
    }
}

/// What [`link_exact`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub(in crate::remote) enum ExactLink {
    Written,
    /// One of the two tracks is linked to another, and nothing was written:
    /// usually a second local copy of a file already linked.
    TakenElsewhere,
}

/// Write one exact link, in its own transaction.
///
/// Shared with the import path, which reaches this point having *just written*
/// the bytes and so already knowing the digest — the one case where an exact
/// link costs nothing. Keeping the write here rather than copying it is what
/// stops the two callers from drifting on the guard below: a link is refused
/// when either side is already linked elsewhere, because `remote_track_link`
/// is one-to-one in both directions and an `ON CONFLICT` on `local_track_id`
/// alone would silently steal a remote track from another local row. That
/// answer ([`ExactLink::TakenElsewhere`]) is not an error: a caller that
/// counts what it linked has to tell it from a write that failed.
pub(in crate::remote) async fn link_exact(
    pool: &SqlitePool,
    local_track_id: i64,
    remote_track_id: &str,
    full_hash: &str,
) -> AppResult<ExactLink> {
    write_exact_link(None, pool, local_track_id, remote_track_id, full_hash).await
}

/// [`link_exact`], for an identifier the server has just answered to `client`:
/// written only while the profile is still bound to the account that asked.
/// Under another one it names another track, or none.
pub(in crate::remote) async fn link_exact_through(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    local_track_id: i64,
    remote_track_id: &str,
    full_hash: &str,
) -> AppResult<ExactLink> {
    write_exact_link(
        Some(client),
        pool,
        local_track_id,
        remote_track_id,
        full_hash,
    )
    .await
}

async fn write_exact_link(
    asked_by: Option<&RemoteClient<'_>>,
    pool: &SqlitePool,
    local_track_id: i64,
    remote_track_id: &str,
    full_hash: &str,
) -> AppResult<ExactLink> {
    if !valid_full_hash(full_hash) {
        return Err(AppError::Other("link proof is not a full digest".into()));
    }
    let normalized_hash = full_hash.to_ascii_lowercase();
    let now = now_ms();
    let mut tx = crate::db::lock_waiters::begin_write(pool).await?;
    if let Some(client) = asked_by {
        if !client.same_account(&mut tx).await? {
            return Err(AppError::shown(
                crate::error::ShownKind::RemoteAccountChanged,
                "another server account signed in: the track was not linked",
            ));
        }
    }
    // A new link plays from the side the profile chose for new links; an
    // existing one keeps its own (the `ON CONFLICT` below leaves it alone).
    let preference = default_preference(&mut tx).await?;
    let conflict: Option<(i64, String)> = sqlx::query_as(
        "SELECT local_track_id, remote_track_id FROM remote_track_link
          WHERE (local_track_id = ? AND remote_track_id != ?)
             OR (remote_track_id = ? AND local_track_id != ?)",
    )
    .bind(local_track_id)
    .bind(remote_track_id)
    .bind(remote_track_id)
    .bind(local_track_id)
    .fetch_optional(&mut *tx)
    .await?;
    if conflict.is_some() {
        return Ok(ExactLink::TakenElsewhere);
    }

    sqlx::query(
        "INSERT INTO remote_track_link
            (local_track_id, remote_track_id, method, verified_full_hash,
             status, playback_preference, confirmed_at, verified_at)
         VALUES (?, ?, 'exact_full_hash', ?, 'confirmed', ?, ?, ?)
         ON CONFLICT(local_track_id) DO UPDATE SET
             remote_track_id = excluded.remote_track_id,
             method = excluded.method,
             verified_full_hash = excluded.verified_full_hash,
             status = excluded.status,
             verified_at = excluded.verified_at",
    )
    .bind(local_track_id)
    .bind(remote_track_id)
    .bind(&normalized_hash)
    .bind(preference)
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM remote_track_match_rejection
          WHERE local_track_id = ? AND remote_track_id = ?
            AND proof_kind = 'exact_full_hash' AND proof = ?",
    )
    .bind(local_track_id)
    .bind(remote_track_id)
    .bind(&normalized_hash)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ExactLink::Written)
}

/// Hide an exact candidate until its proof changes.
pub async fn reject_exact(
    pool: &SqlitePool,
    local_track_id: i64,
    remote_track_id: &str,
) -> AppResult<()> {
    let row = sqlx::query(
        "SELECT rt.full_hash,
                EXISTS(SELECT 1 FROM track t WHERE t.id = ?) AS local_exists,
                EXISTS(SELECT 1 FROM remote_track_link l
                        WHERE l.local_track_id = ? OR l.remote_track_id = ?) AS linked
           FROM remote_track rt WHERE rt.remote_id = ?",
    )
    .bind(local_track_id)
    .bind(local_track_id)
    .bind(remote_track_id)
    .bind(remote_track_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::Other("remote track is unavailable".into()))?;
    let local_exists = row.try_get::<i64, _>("local_exists")? != 0;
    let linked = row.try_get::<i64, _>("linked")? != 0;
    let proof: String = row.try_get("full_hash")?;
    if !local_exists || !valid_full_hash(&proof) {
        return Err(AppError::Other("candidate is unavailable".into()));
    }
    if linked {
        return Err(AppError::Other("linked tracks cannot be rejected".into()));
    }

    sqlx::query(
        "INSERT OR IGNORE INTO remote_track_match_rejection
            (local_track_id, remote_track_id, proof_kind, proof, rejected_at)
         VALUES (?, ?, 'exact_full_hash', ?, ?)",
    )
    .bind(local_track_id)
    .bind(remote_track_id)
    .bind(proof.to_ascii_lowercase())
    .bind(now_ms())
    .execute(pool)
    .await?;
    Ok(())
}

/// The link of a local track whose favourite or rating is about to be copied,
/// with both sides' values: `(remote id, local favourite, remote favourite,
/// local rating, remote rating)`.
///
/// No file is read. What travels is a heart or some stars, never bytes, and
/// the track the user has just rated is precisely the one whose file changed:
/// the rating was written into it. So the link is judged on its server half
/// ([`SERVER_HOLDS`]), whatever its status says of the local file.
pub(super) async fn copyable_link_on(
    conn: &mut SqliteConnection,
    local_track_id: i64,
) -> AppResult<(String, bool, bool, Option<i64>, Option<i64>)> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT l.remote_track_id,
                EXISTS(SELECT 1 FROM liked_track f WHERE f.track_id = t.id) AS local_favorite,
                EXISTS(SELECT 1 FROM remote_favorite f
                        WHERE f.entity_type = 'track' AND f.entity_id = l.remote_track_id) AS remote_favorite,
                t.rating AS local_rating,
                (SELECT rating FROM remote_rating r
                  WHERE r.entity_type = 'track' AND r.entity_id = l.remote_track_id) AS remote_rating
           FROM remote_track_link l
           JOIN track t ON t.id = l.local_track_id AND t.is_available = 1
           JOIN remote_track rt ON rt.remote_id = l.remote_track_id
          WHERE l.local_track_id = ? AND {SERVER_HOLDS}",
    )))
    .bind(local_track_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| {
        AppError::shown(
            ShownKind::ReconciliationLinkBroken,
            "the link no longer holds: the server's track changed or is gone, or the local \
             file is missing",
        )
    })?;
    Ok((
        row.try_get("remote_track_id")?,
        row.try_get::<i64, _>("local_favorite")? != 0,
        row.try_get::<i64, _>("remote_favorite")? != 0,
        row.try_get("local_rating")?,
        row.try_get("remote_rating")?,
    ))
}

/// Copy a linked track's favourite one way. Returns the local track's new
/// liked state when the copy changed it, so the caller can tell every
/// heart and counter showing it; `None` when nothing local moved.
pub async fn copy_favorite(
    pool: &SqlitePool,
    local_track_id: i64,
    direction: &str,
) -> AppResult<Option<bool>> {
    let mut tx = crate::db::lock_waiters::begin_write(pool).await?;
    let (remote_id, local, remote, _, _) = copyable_link_on(&mut tx, local_track_id).await?;
    let local_changed = match direction {
        "local_to_server" => {
            crate::remote::write::set_favorite_in_tx(&mut tx, "track", &remote_id, local).await?;
            None
        }
        "server_to_local" => {
            if remote {
                sqlx::query(
                    "INSERT OR REPLACE INTO liked_track (track_id, liked_at) VALUES (?, ?)",
                )
                .bind(local_track_id)
                .bind(now_ms())
                .execute(&mut *tx)
                .await?;
            } else {
                sqlx::query("DELETE FROM liked_track WHERE track_id = ?")
                    .bind(local_track_id)
                    .execute(&mut *tx)
                    .await?;
            }
            (local != remote).then_some(remote)
        }
        _ => return Err(AppError::Other("invalid user-data copy direction".into())),
    };
    tx.commit().await?;
    Ok(local_changed)
}

pub async fn copy_rating(pool: &SqlitePool, local_track_id: i64, direction: &str) -> AppResult<()> {
    let mut tx = crate::db::lock_waiters::begin_write(pool).await?;
    let (remote_id, _, _, local, remote) = copyable_link_on(&mut tx, local_track_id).await?;
    match direction {
        "local_to_server" => {
            // The conversion the bulk copy uses, so a rating copied one
            // link at a time reads the same as one copied with all of them.
            crate::remote::write::set_rating_in_tx(
                &mut tx,
                "track",
                &remote_id,
                popm_to_stars(local),
            )
            .await?;
        }
        "server_to_local" => {
            // Reconciliation copies user data, never audio tags. A later local
            // edit may deliberately write the rating through the normal track
            // command, but this directional copy stays database-only.
            sqlx::query("UPDATE track SET rating = ? WHERE id = ?")
                .bind(stars_to_popm(remote))
                .bind(local_track_id)
                .execute(&mut *tx)
                .await?;
        }
        _ => return Err(AppError::Other("invalid user-data copy direction".into())),
    }
    tx.commit().await?;
    Ok(())
}

pub async fn set_playback_preference(
    pool: &SqlitePool,
    local_track_id: i64,
    preference: &str,
) -> AppResult<()> {
    if !matches!(preference, "local_first" | "server_first") {
        return Err(AppError::Other("invalid playback preference".into()));
    }
    let result = sqlx::query(
        "UPDATE remote_track_link SET playback_preference = ?
          WHERE local_track_id = ?",
    )
    .bind(preference)
    .bind(local_track_id)
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::Other("reconciliation link not found".into()));
    }
    Ok(())
}

/// Resolve a remote track to the confirmed, available local file selected by
/// the user's playback preference. A missing file is treated like no local
/// candidate so callers can immediately fall back to the server.
/// The server track a local one was proved to be, for playing it when its
/// file is gone.
///
/// The mirror image of [`preferred_local_playback`], and the direction that
/// did not exist: server-to-local has always resolved, local-to-server never
/// did, so a library track whose file vanished simply failed. Only a
/// `confirmed` link qualifies — a stale one is a guess, and guessing which
/// recording to play instead is worse than saying the file is missing.
pub async fn linked_remote_track(
    pool: &SqlitePool,
    local_track_id: i64,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar::<_, String>(
        "SELECT remote_track_id FROM remote_track_link
          WHERE local_track_id = ? AND status = 'confirmed'
          LIMIT 1",
    )
    .bind(local_track_id)
    .fetch_optional(pool)
    .await?)
}

/// The server track a local one plays from **instead of its file**: the
/// user set the pair to `server_first`.
///
/// [`preferred_local_playback`] read from the other side. Only a `confirmed`
/// link counts, as for [`linked_remote_track`]: a stale one no longer vouches
/// that the two are the same recording, so the file plays. An account that
/// leaves (the server forgotten, another account signed in) leaves every link
/// stale until a reconciliation proves it again under the next binding
/// ([`crate::remote::binding::clear_account_state`]). And only while the
/// profile is bound to a WaveFlow server, whose tickets are the ones asked for.
pub async fn server_first_remote_track(
    pool: &SqlitePool,
    local_track_id: i64,
) -> AppResult<Option<ServerFirstLink>> {
    let row = sqlx::query_as::<_, (String, String, i64)>(
        "SELECT remote_track_id, method, verified_at FROM remote_track_link
          WHERE local_track_id = ?
            AND status = 'confirmed'
            AND playback_preference = 'server_first'
            AND EXISTS (SELECT 1 FROM remote_binding WHERE flavour = 'waveflow')
          LIMIT 1",
    )
    .bind(local_track_id)
    .fetch_optional(pool)
    .await?;
    Ok(
        row.map(|(remote_track_id, method, verified_at)| ServerFirstLink {
            remote_track_id,
            bytes_proved_at: (method == "exact_full_hash").then_some(verified_at),
        }),
    )
}

/// A `server_first` link, as [`server_first_remote_track`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerFirstLink {
    pub remote_track_id: String,
    /// When the link last proved the local file holds the server track's
    /// bytes (`verified_at`, in milliseconds): only a link made on the whole
    /// file's hash does. `None` for one by MusicBrainz identifier.
    pub bytes_proved_at: Option<i64>,
}

/// The local file a server track was proved to be, whichever copy the user
/// plays its sound from.
///
/// For the music video (RFC-029 decision 9): a reconciled track plays its
/// local clip when it has one, which asks no network and, on Linux, goes
/// through the loopback server that reads a fragmented MP4. Unlike
/// [`preferred_local_playback`] it ignores the playback preference: that
/// chooses where the sound comes from, and the clip beside the local file is
/// the same video either way. A `confirmed` link to an available track whose
/// file is still there, as for the sound.
pub async fn linked_local_file(
    pool: &SqlitePool,
    remote_track_id: &str,
) -> AppResult<Option<PathBuf>> {
    let path = sqlx::query_scalar::<_, String>(
        "SELECT t.file_path
           FROM remote_track_link l
           JOIN track t ON t.id = l.local_track_id
          WHERE l.remote_track_id = ?
            AND l.status = 'confirmed'
            AND t.is_available = 1
          LIMIT 1",
    )
    .bind(remote_track_id)
    .fetch_optional(pool)
    .await?;
    let Some(path) = path.map(PathBuf::from) else {
        return Ok(None);
    };
    // Off the runtime, like the clip lookup that follows: the folder can be
    // on a spun-down drive.
    let exists = tokio::task::spawn_blocking({
        let path = path.clone();
        move || path.is_file()
    })
    .await
    .unwrap_or(false);
    Ok(exists.then_some(path))
}

pub async fn preferred_local_playback(
    pool: &SqlitePool,
    remote_track_id: &str,
) -> AppResult<Option<PreferredLocalPlayback>> {
    let row = sqlx::query(
        "SELECT t.id, t.file_path, t.duration_ms
           FROM remote_track_link l
           JOIN track t ON t.id = l.local_track_id
          WHERE l.remote_track_id = ?
            AND l.status = 'confirmed'
            AND l.playback_preference = 'local_first'
            AND t.is_available = 1
          LIMIT 1",
    )
    .bind(remote_track_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let path = PathBuf::from(row.try_get::<String, _>("file_path")?);
    if !path.is_file() {
        return Ok(None);
    }
    let duration_ms = row.try_get::<i64, _>("duration_ms")?.max(0) as u64;
    Ok(Some(PreferredLocalPlayback {
        track_id: row.try_get("id")?,
        path,
        duration_ms,
    }))
}

pub async fn remove_link(pool: &SqlitePool, local_track_id: i64) -> AppResult<()> {
    let mut tx = crate::db::lock_waiters::begin_write(pool).await?;
    // Capture the link's matching evidence before deleting it and record a
    // rejection for the same pair — otherwise the next `discover` would just
    // auto-recreate the exact link the user manually removed. Same proof
    // representation as `reject_exact`, so `reconcile` honours it.
    if let Some(row) = sqlx::query(
        "SELECT remote_track_id, method, verified_full_hash
           FROM remote_track_link WHERE local_track_id = ?",
    )
    .bind(local_track_id)
    .fetch_optional(&mut *tx)
    .await?
    {
        let remote_track_id: String = row.try_get("remote_track_id")?;
        let method: String = row.try_get("method")?;
        let verified_full_hash: Option<String> = row.try_get("verified_full_hash")?;
        // Only an exact-hash link carries a full-hash proof to suppress.
        if method == "exact_full_hash" {
            if let Some(proof) = verified_full_hash.filter(|value| valid_full_hash(value)) {
                sqlx::query(
                    "INSERT OR IGNORE INTO remote_track_match_rejection
                        (local_track_id, remote_track_id, proof_kind, proof, rejected_at)
                     VALUES (?, ?, 'exact_full_hash', ?, ?)",
                )
                .bind(local_track_id)
                .bind(&remote_track_id)
                .bind(proof.to_ascii_lowercase())
                .bind(now_ms())
                .execute(&mut *tx)
                .await?;
            }
        }
    }

    sqlx::query("DELETE FROM remote_track_link WHERE local_track_id = ?")
        .bind(local_track_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
