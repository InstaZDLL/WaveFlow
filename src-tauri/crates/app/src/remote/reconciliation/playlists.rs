//! Converting a playlist of server tracks into one of their linked local
//! copies.

use std::collections::HashSet;

use sqlx::{Row, SqliteConnection, SqlitePool};
use waveflow_core::repository::{
    playlist::PlaylistDraft,
    sqlite::playlist::{append_tracks_conn, insert_custom_conn},
};

use crate::error::{AppError, AppResult, ShownKind};
use crate::playlist_order::{in_shown_order, Entry};
use crate::remote::{
    binding::binding_identity,
    write::{create_playlist_in_tx, QueuedPlaylist},
};

use super::{
    now_ms, read_linked_files, server_holds, LinkedFile, LocalBytes, PlaylistConversionItem,
    PlaylistConversionPreview, PlaylistConversionResult, QueuedConversion, SERVER_HOLDS,
    STATUS_CONFIRMED, STATUS_STALE,
};

/// The local file changed since the link, by a rating or a tag for example.
const STATUS_LOCAL_CHANGED: &str = "local_changed";
/// The local file could not be read, or is not there.
const STATUS_FILE_UNREADABLE: &str = "file_unreadable";
/// The local file is not there, on the way to a local playlist, whose page
/// would not show the track.
const STATUS_FILE_MISSING: &str = "file_missing";
/// Linked to a track that is not in the copy of the server's catalogue.
const STATUS_SERVER_GONE: &str = "server_gone";
const STATUS_UNLINKED: &str = "unlinked_or_ambiguous";
const STATUS_DUPLICATE: &str = "duplicate";

/// Whether the server's track of link `l` is known to be there, over
/// `remote_track rt`: in the copied catalogue, or heard of since the copy,
/// whose date is bound twice ([`catalogue_copied_at`]). See
/// [`create_server_twin`].
const SERVER_HAS_IT: &str = "(rt.in_catalogue = 1 OR ? IS NULL
                       OR coalesce(rt.cached_at, l.verified_at) >= ?)";

/// When every library of the catalogue had been copied, `None` while one was
/// never copied whole, which vouches for no absence.
async fn catalogue_copied_at(conn: &mut SqliteConnection) -> AppResult<Option<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT CASE WHEN count(*) = count(mirrored_at) THEN min(mirrored_at) END
           FROM remote_library",
    )
    .fetch_one(&mut *conn)
    .await?)
}

/// Whether a track with this status is copied. The two that say something is
/// off with the local file are: a playlist names a song, and the server's
/// track is still the one the link was proved on.
fn copied(status: &str) -> bool {
    matches!(
        status,
        STATUS_CONFIRMED | STATUS_LOCAL_CHANGED | STATUS_FILE_UNREADABLE
    )
}

/// The status of a pair the server still holds its half of.
fn local_status(bytes: Option<LocalBytes>) -> &'static str {
    match bytes {
        Some(LocalBytes::Same) => STATUS_CONFIRMED,
        Some(LocalBytes::Changed) => STATUS_LOCAL_CHANGED,
        Some(LocalBytes::Unreadable) | None => STATUS_FILE_UNREADABLE,
    }
}

/// What a preview says, as one digest: the name, and every track of it in
/// order with the pair it stands for and its status.
fn fingerprint(
    direction: &str,
    source_id: &str,
    source_name: &str,
    items: &[PlaylistConversionItem],
) -> AppResult<String> {
    let tracks: Vec<_> = items
        .iter()
        .map(|item| (item.local_track_id, &item.remote_track_id, &item.status))
        .collect();
    let said = serde_json::to_vec(&(direction, source_id, source_name, tracks))
        .map_err(|err| AppError::Other(format!("could not digest a preview: {err}")))?;
    Ok(blake3::hash(&said).to_hex().to_string())
}

/// Preview an explicit playlist conversion without mutating either source.
/// A track is copied when it is linked and the server still holds the bytes
/// the link was proved on; one whose local file changed since is copied too,
/// and named. A track with no link, or whose link no longer holds on the
/// server's side, stays visible in its place and blocks the conversion.
///
/// `order` is the one a local playlist's page shows its tracks in, `None` for
/// the stored one ([`crate::playlist_order`]). A server playlist is read in
/// its own order whatever it says.
pub async fn preview_playlist_conversion(
    pool: &SqlitePool,
    direction: &str,
    source_id: &str,
    order: Option<&[i64]>,
) -> AppResult<PlaylistConversionPreview> {
    let mut conn = pool.acquire().await?;
    preview_playlist_conversion_on(&mut conn, direction, source_id, order).await
}

/// A local playlist's track with its link, before the link is judged.
#[derive(sqlx::FromRow)]
struct LocalEntry {
    position: i64,
    local_track_id: i64,
    title: String,
    file_path: String,
    is_available: bool,
    remote_track_id: Option<String>,
    verified_full_hash: Option<String>,
    remote_full_hash: Option<String>,
    remote_visible: bool,
}

impl LocalEntry {
    fn server_holds(&self) -> bool {
        self.remote_visible
            && server_holds(
                self.verified_full_hash.as_deref(),
                self.remote_full_hash.as_deref(),
            )
    }
}

impl Entry for LocalEntry {
    fn track_id(&self) -> i64 {
        self.local_track_id
    }
    fn available(&self) -> bool {
        self.is_available
    }
}

async fn preview_playlist_conversion_on(
    conn: &mut SqliteConnection,
    direction: &str,
    source_id: &str,
    order: Option<&[i64]>,
) -> AppResult<PlaylistConversionPreview> {
    let (source_name, items): (String, Vec<PlaylistConversionItem>) = match direction {
        "local_to_server" => {
            let playlist_id = source_id
                .parse::<i64>()
                .map_err(|_| AppError::Other("invalid local playlist id".into()))?;
            let row = sqlx::query("SELECT name, is_smart FROM playlist WHERE id = ?")
                .bind(playlist_id)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or_else(|| AppError::Other("local playlist not found".into()))?;
            if row.try_get::<i64, _>("is_smart")? != 0 {
                return Err(AppError::Other(
                    "smart playlists must be materialized locally before conversion".into(),
                ));
            }
            let copied_at = catalogue_copied_at(&mut *conn).await?;
            let rows: Vec<LocalEntry> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT pt.position, t.id AS local_track_id, t.title, t.file_path,
                        t.is_available, l.remote_track_id,
                        l.verified_full_hash, rt.full_hash AS remote_full_hash,
                        (rt.remote_id IS NOT NULL AND {SERVER_HAS_IT}) AS remote_visible
                   FROM playlist_track pt
                   JOIN track t ON t.id = pt.track_id
                   LEFT JOIN remote_track_link l ON l.local_track_id = t.id
                   LEFT JOIN remote_track rt ON rt.remote_id = l.remote_track_id
                  WHERE pt.playlist_id = ?
                  ORDER BY pt.position, t.id",
            )))
            .bind(copied_at)
            .bind(copied_at)
            .bind(playlist_id)
            .fetch_all(&mut *conn)
            .await?;
            let rows = in_shown_order(rows, order)?;
            let files = rows
                .iter()
                .filter(|row| row.is_available && row.server_holds())
                .filter_map(|row| {
                    Some(LinkedFile {
                        local_track_id: row.local_track_id,
                        file_path: row.file_path.clone(),
                        proof: row.verified_full_hash.clone()?,
                    })
                })
                .collect();
            let read = read_linked_files(files).await?;
            let items = rows
                .into_iter()
                .map(|row| {
                    let status = if row.remote_track_id.is_none() {
                        STATUS_UNLINKED
                    } else if !row.remote_visible {
                        STATUS_SERVER_GONE
                    } else if !row.server_holds() {
                        STATUS_STALE
                    } else {
                        local_status(read.get(&row.local_track_id).copied())
                    };
                    PlaylistConversionItem {
                        position: row.position,
                        title: row.title,
                        local_track_id: Some(row.local_track_id),
                        remote_track_id: row.remote_track_id,
                        status: status.to_string(),
                    }
                })
                .collect::<Vec<_>>();
            (row.try_get("name")?, items)
        }
        "server_to_local" => {
            let row = sqlx::query("SELECT name FROM remote_playlist WHERE remote_id = ?")
                .bind(source_id)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or_else(|| AppError::Other("server playlist not found".into()))?;
            let copied_at = catalogue_copied_at(&mut *conn).await?;
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT rpt.position, rpt.track_remote_id, rt.title,
                        l.local_track_id, l.verified_full_hash,
                        rt.full_hash AS remote_full_hash, t.file_path,
                        (rt.remote_id IS NOT NULL AND {SERVER_HAS_IT}) AS remote_visible,
                        t.id IS NOT NULL AND t.is_available = 1 AS local_visible
                   FROM remote_playlist_track rpt
                   LEFT JOIN remote_track rt ON rt.remote_id = rpt.track_remote_id
                   LEFT JOIN remote_track_link l ON l.remote_track_id = rpt.track_remote_id
                   LEFT JOIN track t ON t.id = l.local_track_id
                  WHERE rpt.playlist_remote_id = ?
                  ORDER BY rpt.position",
            )))
            .bind(copied_at)
            .bind(copied_at)
            .bind(source_id)
            .fetch_all(&mut *conn)
            .await?;
            let holds = |row: &sqlx::sqlite::SqliteRow| -> AppResult<bool> {
                Ok(server_holds(
                    row.try_get("verified_full_hash")?,
                    row.try_get("remote_full_hash")?,
                ))
            };
            let mut files = Vec::new();
            for row in &rows {
                if row.try_get::<i64, _>("local_visible")? != 0 && holds(row)? {
                    files.push(LinkedFile {
                        local_track_id: row.try_get("local_track_id")?,
                        file_path: row.try_get("file_path")?,
                        proof: row.try_get("verified_full_hash")?,
                    });
                }
            }
            let read = read_linked_files(files).await?;
            let mut seen_local = HashSet::new();
            let items = rows
                .into_iter()
                .map(|row| {
                    let local_track_id: Option<i64> = row.try_get("local_track_id")?;
                    let remote_visible = row.try_get::<i64, _>("remote_visible")? != 0;
                    let local_visible = row.try_get::<i64, _>("local_visible")? != 0;
                    let status = match local_track_id {
                        _ if !remote_visible => STATUS_SERVER_GONE,
                        None => STATUS_UNLINKED,
                        Some(_) if !holds(&row)? => STATUS_STALE,
                        Some(_) if !local_visible => STATUS_FILE_MISSING,
                        Some(id) if !seen_local.insert(id) => STATUS_DUPLICATE,
                        Some(id) => local_status(read.get(&id).copied()),
                    };
                    let remote_track_id: String = row.try_get("track_remote_id")?;
                    let title = row
                        .try_get::<Option<String>, _>("title")?
                        .unwrap_or_else(|| remote_track_id.clone());
                    Ok(PlaylistConversionItem {
                        position: row.try_get("position")?,
                        title,
                        local_track_id,
                        remote_track_id: Some(remote_track_id),
                        status: status.to_string(),
                    })
                })
                .collect::<AppResult<Vec<_>>>()?;
            (row.try_get("name")?, items)
        }
        _ => {
            return Err(AppError::Other(
                "invalid playlist conversion direction".into(),
            ))
        }
    };

    let total_tracks = items.len();
    let convertible_tracks = items.iter().filter(|item| copied(&item.status)).count();
    let blocked_tracks = total_tracks.saturating_sub(convertible_tracks);
    Ok(PlaylistConversionPreview {
        direction: direction.to_string(),
        source_id: source_id.to_string(),
        total_tracks,
        convertible_tracks,
        blocked_tracks,
        can_convert: blocked_tracks == 0,
        fingerprint: fingerprint(direction, source_id, &source_name, &items)?,
        source_name,
        items,
    })
}

fn preview_changed() -> AppError {
    AppError::shown(
        ShownKind::PlaylistPreviewChanged,
        "what the preview showed has changed: nothing was copied",
    )
}

/// Execute a playlist conversion the user confirmed on its preview, whose
/// [`PlaylistConversionPreview::fingerprint`] is `previewed`. The preview is
/// rebuilt inside the transaction, before the write and after it, and one that
/// no longer says the same refuses the copy: a track added, a link that moved,
/// a file changed since and so never named to the user. `order` is the
/// previewed one: a sort changed since does not change what was confirmed.
pub async fn convert_playlist(
    pool: &SqlitePool,
    direction: &str,
    source_id: &str,
    order: Option<&[i64]>,
    previewed: &str,
) -> AppResult<PlaylistConversionResult> {
    convert_playlist_with_post_validation(pool, direction, source_id, order, previewed, || {}).await
}

pub(super) async fn convert_playlist_with_post_validation<F>(
    pool: &SqlitePool,
    direction: &str,
    source_id: &str,
    order: Option<&[i64]>,
    previewed: &str,
    post_validation: F,
) -> AppResult<PlaylistConversionResult>
where
    F: FnOnce(),
{
    let mut tx = pool.begin().await?;
    let preview = preview_playlist_conversion_on(&mut tx, direction, source_id, order).await?;
    if preview.fingerprint != previewed {
        return Err(preview_changed());
    }
    if !preview.can_convert {
        return Err(AppError::Other(format!(
            "playlist conversion blocked by {} tracks",
            preview.blocked_tracks
        )));
    }
    post_validation();

    let mut queued = None;
    let destination_id = match direction {
        "local_to_server" => {
            let track_ids = preview
                .items
                .iter()
                .filter_map(|item| item.remote_track_id.clone())
                .collect::<Vec<_>>();
            let playlist = create_playlist_in_tx(&mut tx, &preview.source_name, &track_ids).await?;
            queued = Some(QueuedConversion {
                binding: binding_identity(&mut tx).await?,
                operations: playlist.operations,
            });
            playlist.local_id
        }
        "server_to_local" => {
            let now = now_ms();
            let draft = PlaylistDraft {
                name: preview.source_name.clone(),
                description: Some("Materialized from WaveFlow Server".into()),
                color_id: "violet".into(),
                color_mode: "auto".into(),
                icon_id: "music".into(),
                now_ms: now,
            };
            let playlist_id = insert_custom_conn(&mut tx, &draft).await?;
            let track_ids = preview
                .items
                .iter()
                .filter_map(|item| item.local_track_id)
                .collect::<Vec<_>>();
            append_tracks_conn(&mut tx, playlist_id, &track_ids, now).await?;
            playlist_id.to_string()
        }
        _ => unreachable!("direction validated by preview"),
    };
    let final_preview =
        preview_playlist_conversion_on(&mut tx, direction, source_id, order).await?;
    if final_preview.fingerprint != previewed {
        return Err(preview_changed());
    }
    tx.commit().await?;
    Ok(PlaylistConversionResult {
        direction: direction.to_string(),
        destination_id,
        converted_tracks: preview.total_tracks,
        queued,
    })
}

/// What [`create_server_twin`] queued, and what it had to leave out.
pub struct ServerTwin {
    pub queued: QueuedPlaylist,
    /// Tracks of the local playlist the server's one names.
    pub added: usize,
    /// Tracks of the local playlist with no link to a track the server has:
    /// not sent, not matched yet, or a second copy of a linked file.
    pub missing: usize,
}

/// A local playlist's track, and the server's one its twin would name.
#[derive(sqlx::FromRow)]
struct TwinEntry {
    track_id: i64,
    is_available: bool,
    remote_track_id: Option<String>,
}

impl Entry for TwinEntry {
    fn track_id(&self) -> i64 {
        self.track_id
    }
    fn available(&self) -> bool {
        self.is_available
    }
}

/// Create on the server the playlist the user has just made and filled here
/// ("Also create on <server>"), with every track whose link holds, in
/// `order`, the one its page shows them in, or the stored one for `None`
/// ([`crate::playlist_order`]).
///
/// The tracks are read from the local playlist, never taken from the caller:
/// the playlist is what the user looks at, whatever put them in it. All in
/// one transaction, under the write lock, so the account, the links and the
/// queued creation describe the same moment.
///
/// Unlike [`convert_playlist`], a track that cannot be named does not block
/// the others: it is counted in [`ServerTwin::missing`], which the user is
/// told. A track counts as the server's on its link alone:
///
/// - no file is read. The conversion hashes every file again, which for a
///   thousand FLAC tracks is tens of gigabytes and minutes, held under the
///   write lock. A playlist names a song, its bytes are not what
///   travels, and a file retagged since it was linked is still that song. So
///   a link counts while the server holds the bytes it was proved on
///   ([`SERVER_HOLDS`]), whatever its status, and is left out once it does
///   not;
/// - a file that is not there at the moment does not count against it: the
///   server's copy is the one its playlist plays.
///
/// A confirmed link can also outlive its server track, since nothing removes
/// the link of a track deleted over there, and naming one such track makes the
/// server refuse the whole playlist. So a track out of the copied catalogue is
/// left out, but only when every library was copied since this profile last
/// heard of it: one just sent from here is in no copy yet, and is there all the
/// same. Heard of means its row in `remote_track`, which stays when a playlist
/// or a favourite names the track; the link's own date speaks only where there
/// is no row, since a reconciliation renews it from the row, not the server.
///
/// `binding` is the account ([`binding_identity`]) the user ticked the box
/// for: with another one signed in, nothing is created
/// (`RemoteAccountChanged`).
pub async fn create_server_twin(
    pool: &SqlitePool,
    playlist_id: i64,
    binding: &str,
    order: Option<&[i64]>,
) -> AppResult<ServerTwin> {
    let mut tx = crate::db::lock_waiters::begin_write(pool).await?;
    if binding_identity(&mut tx).await?.as_deref() != Some(binding) {
        return Err(AppError::shown(
            ShownKind::RemoteAccountChanged,
            "another server account signed in: the playlist was not created there",
        ));
    }
    let name: String = sqlx::query_scalar("SELECT name FROM playlist WHERE id = ?")
        .bind(playlist_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::Other("local playlist not found".into()))?;
    let copied_at = catalogue_copied_at(&mut tx).await?;
    let tracks: Vec<TwinEntry> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT pt.track_id, t.is_available,
                CASE WHEN {SERVER_HOLDS} AND {SERVER_HAS_IT}
                     THEN l.remote_track_id END AS remote_track_id
           FROM playlist_track pt
           JOIN track t ON t.id = pt.track_id
           LEFT JOIN remote_track_link l ON l.local_track_id = pt.track_id
           LEFT JOIN remote_track rt ON rt.remote_id = l.remote_track_id
          WHERE pt.playlist_id = ?
          ORDER BY pt.position, pt.track_id",
    )))
    .bind(copied_at)
    .bind(copied_at)
    .bind(playlist_id)
    .fetch_all(&mut *tx)
    .await?;
    let total = tracks.len();
    let track_ids: Vec<String> = in_shown_order(tracks, order)?
        .into_iter()
        .filter_map(|entry| entry.remote_track_id)
        .collect();
    let queued = create_playlist_in_tx(&mut tx, &name, &track_ids).await?;
    tx.commit().await?;
    Ok(ServerTwin {
        queued,
        added: track_ids.len(),
        missing: total - track_ids.len(),
    })
}
