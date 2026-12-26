//! The outbound queue: local changes on their way to the server.
//!
//! Not generic operations but **replayable business calls**. Each row is
//! one REST request the drain re-issues verbatim under its
//! `operation_id`, which the server reads from `X-WaveFlow-Operation-Id`
//! to recognize a replay instead of applying it twice.
//!
//! ## An entry is immutable once queued
//!
//! The server fingerprints the action, the target and the normalized
//! payload behind the operation identifier. Presenting the same
//! identifier with a different fingerprint is *rejected as a conflict*,
//! not accepted as a replay. So correcting a gesture before the queue
//! drains — renaming a playlist that is already queued — means enqueuing
//! a **second** mutation with a new identifier, or merging the two
//! before enqueueing and minting a fresh one. Editing `payload` in place
//! while keeping `operation_id` is the one thing this module must never
//! do.
//!
//! The single exception is [`resolve_placeholder`], and it is safe for a
//! reason worth stating: it only rewrites entries that reference a
//! playlist which does not exist on the server yet, and FIFO order
//! guarantees those have never been sent.
//!
//! ## Ordering, and why a transient failure stops the pass
//!
//! Strict FIFO. An update must never overtake the creation it depends
//! on, so the first transient failure ends the pass and everything
//! behind it waits. A *permanent* failure is different: it can never
//! succeed, so the row is marked and the drain moves on rather than
//! deadlocking the queue behind it.
//!
//! ## Creating something that has no server identifier yet
//!
//! A playlist created offline cannot know its server identifier. It gets
//! a local placeholder — `local:<uuid>` — which the projection uses as a
//! real key, so the playlist is visible and editable immediately. When
//! the creation finally lands, [`resolve_placeholder`] rewrites the
//! projection and any still-queued mutation that named it.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection};
use uuid::Uuid;
use waveflow_core::repository::sqlite::playlist_folder;

use super::{
    drain::{CreatedPlaylist, FIELD_COMMENT},
    dto::SyncChange,
};
use crate::error::AppResult;

/// The kinds that change a playlist the server already has, short of deleting
/// it, as a SQL list.
macro_rules! playlist_edit_kinds {
    () => {
        "('update_playlist', 'remove_playlist_entry', 'move_playlist_entry')"
    };
}

/// The changes still to send behind an entry (first parameter) that name
/// positions in a playlist (second parameter), as a SQL condition.
macro_rules! positions_behind {
    () => {
        "id > ? AND failed_at IS NULL
            AND json_extract(payload, '$.playlist_id') = ?
            AND (kind IN ('remove_playlist_entry', 'move_playlist_entry')
                 OR (kind = 'update_playlist'
                     AND json_array_length(payload, '$.remove_indexes') > 0))"
    };
}

/// Prefix marking an identifier this device invented while offline.
/// Server identifiers are UUIDs, so the two can never collide.
pub const PLACEHOLDER_PREFIX: &str = "local:";

/// Whether an identifier is still waiting for the server to name it.
pub fn is_placeholder(id: &str) -> bool {
    id.starts_with(PLACEHOLDER_PREFIX)
}

/// [`is_placeholder`] as a SQL `GLOB` pattern. `GLOB`, not `LIKE`: `LIKE`
/// folds ASCII case, so it would also match `LOCAL:…`, which the prefix
/// test above does not — and the two must agree on what is a placeholder.
pub const PLACEHOLDER_GLOB: &str = "local:*";

/// Whether an identifier the **server** sent falls in the namespace this
/// device mints placeholders in.
///
/// Server identifiers are UUIDs, so this never happens with a server that
/// keeps to the protocol — but nothing enforces it, and one such ID would
/// be taken for a playlist the server never received: spared by every
/// snapshot, its edits refused as "never created", its deletion dropped.
/// It is refused where it would enter the projection instead.
pub fn is_reserved_for_placeholders(server_id: &str) -> bool {
    is_placeholder(server_id)
}

/// Mint an identifier for something the server has not seen yet.
pub fn new_placeholder() -> String {
    format!("{PLACEHOLDER_PREFIX}{}", Uuid::new_v4())
}

/// One replayable change.
///
/// `kind` is the serde tag *and* a column, so the diagnostics surface
/// can group a queue without parsing every payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Mutation {
    SetFavorite {
        entity_type: String,
        entity_id: String,
        starred: bool,
    },
    /// `rating` is 1..=5; clearing is [`Mutation::ClearRating`] rather
    /// than a zero, so an accidental default can never read as "clear".
    SetRating {
        entity_type: String,
        entity_id: String,
        rating: u8,
    },
    ClearRating {
        entity_type: String,
        entity_id: String,
    },
    CreatePlaylist {
        /// The `local:` identifier the projection already shows.
        local_id: String,
        name: String,
        track_ids: Vec<String>,
    },
    /// A field left `None` is unchanged.
    ///
    /// Emptying one is a separate verb — see [`clear_comment`] — because
    /// the server coalesces an absent field and an explicit null
    /// identically. Naming the field is the only way to say "empty it",
    /// and it cannot fire by accident on a caller that simply omits it.
    ///
    /// [`clear_comment`]: Mutation::UpdatePlaylist::clear_comment
    UpdatePlaylist {
        playlist_id: String,
        name: Option<String>,
        comment: Option<String>,
        public: Option<bool>,
        /// Appended after the removals below, matching the order the
        /// server applies them in.
        add: Vec<String>,
        remove_indexes: Vec<usize>,
        /// Blank the comment out. `comment` is the only clearable field
        /// on a playlist.
        ///
        /// `default` on purpose: rows queued by a build that predates
        /// this field still deserialize, and they mean "clear nothing".
        #[serde(default)]
        clear_comment: bool,
    },
    /// Take one entry out of a playlist.
    ///
    /// `track_id` is the track listed at `position` when the user pointed at
    /// it. The server refuses the change when another one is there by then,
    /// which an update's `remove_indexes` cannot ask for: rows queued by a
    /// build that sent those still go as they are.
    RemovePlaylistEntry {
        playlist_id: String,
        position: usize,
        track_id: String,
    },
    /// Move one entry of a playlist, guarded as a removal is. Only the entry
    /// that moves is: `to` is a place, whatever is there.
    MovePlaylistEntry {
        playlist_id: String,
        from: usize,
        to: usize,
        track_id: String,
    },
    DeletePlaylist {
        playlist_id: String,
    },
    Scrobble {
        track_id: String,
        submission: bool,
        played_at: i64,
    },
    SaveQueue {
        track_ids: Vec<String>,
        current: Option<String>,
        position_ms: i64,
        client: Option<String>,
    },
    /// A share created offline has neither an identifier nor a link
    /// until the server answers, so it carries a placeholder like a
    /// playlist does. Replay is safe without any special handling: the
    /// share token is derived deterministically from the identifier, so
    /// re-sending a creation yields the same URL rather than a second
    /// share.
    CreateShare {
        local_id: String,
        track_ids: Vec<String>,
        description: Option<String>,
        expires_at: Option<i64>,
    },
    /// Same shape as [`Mutation::UpdatePlaylist`], with two clearable
    /// fields instead of one.
    ///
    /// Clearing the expiry is the one that matters: without it, an
    /// expiry set by mistake would be permanent, and the owner's only
    /// recourse would be deleting the share and publishing a different
    /// URL.
    UpdateShare {
        share_id: String,
        description: Option<String>,
        expires_at: Option<i64>,
        #[serde(default)]
        clear_description: bool,
        #[serde(default)]
        clear_expires_at: bool,
    },
    DeleteShare {
        share_id: String,
    },
    /// Corrections for one server track.
    ///
    /// ## `None` is a removal, and must never become an omission
    ///
    /// Every other update in this enum is incremental: a field left
    /// `None` is unchanged, and emptying one needs its own `clear_*`
    /// verb because the server coalesces an absent field with an
    /// explicit null.
    ///
    /// `PATCH /tracks/{id}` distinguishes the two
    /// (waveflow-server #177): a field **absent** from the body leaves
    /// that correction alone, an explicit **`null`** removes it, and a
    /// value sets it. `None` here is sent as that explicit `null` —
    /// `drain.rs` spells every field out — so in this variant `None`
    /// means "remove the correction", which is what an emptied input in
    /// the tag editor means.
    ///
    /// **Never skip `None` fields when serialising, and never turn this
    /// into a diff that omits the unchanged ones.** The server reads an
    /// omitted field as "leave it alone": an editor that emptied a box
    /// and sent nothing for it would keep the old correction, silently.
    /// That is also why there are no `clear_*` flags here — the
    /// explicit `null` already says it.
    ///
    /// ## Why only six fields
    ///
    /// The server also stores `sort_title`, `comment` and
    /// `musicbrainz_recording_id`. They are absent here because the tag
    /// editor has no input for them, and left out of the body they are
    /// left alone — so a correction another client made to one of them
    /// survives an edit made here.
    ///
    /// A server from before #177 treated the body as the complete set
    /// and *erased* an omitted field, which is how those three used to
    /// be dropped. The explicit nulls behave the same on both. The raw
    /// corrections, beside what the file says, are at
    /// `GET /tracks/{id}/overrides` for an editor that has to show
    /// which is which.
    UpdateTrackMetadata {
        track_id: String,
        title: Option<String>,
        /// Ordered, and a list rather than the `"; "`-joined string the
        /// local invariant uses everywhere else. That form exists
        /// because a tagger writes names however it likes and the
        /// mapper has to guess where one name ends; the server refuses
        /// to reintroduce that guess on a list somebody typed on
        /// purpose, so the joined form stops at the network boundary.
        artists: Option<Vec<String>>,
        genres: Option<Vec<String>>,
        year: Option<i64>,
        track_number: Option<i64>,
        disc_number: Option<i64>,
    },
}

impl Mutation {
    /// Stable discriminant for the `kind` column.
    pub fn kind(&self) -> &'static str {
        match self {
            Mutation::SetFavorite { .. } => "set_favorite",
            Mutation::SetRating { .. } => "set_rating",
            Mutation::ClearRating { .. } => "clear_rating",
            Mutation::CreatePlaylist { .. } => "create_playlist",
            Mutation::UpdatePlaylist { .. } => "update_playlist",
            Mutation::RemovePlaylistEntry { .. } => "remove_playlist_entry",
            Mutation::MovePlaylistEntry { .. } => "move_playlist_entry",
            Mutation::DeletePlaylist { .. } => "delete_playlist",
            Mutation::Scrobble { .. } => "scrobble",
            Mutation::SaveQueue { .. } => "save_queue",
            Mutation::CreateShare { .. } => "create_share",
            Mutation::UpdateShare { .. } => "update_share",
            Mutation::DeleteShare { .. } => "delete_share",
            Mutation::UpdateTrackMetadata { .. } => "update_track_metadata",
        }
    }

    /// The body a playlist's creation or edit travels in, `None` for anything
    /// else. Built here rather than where it is sent so that what cuts a long
    /// list into requests measures the very body that will leave.
    pub fn playlist_body(&self) -> Option<serde_json::Value> {
        match self {
            Mutation::CreatePlaylist {
                name, track_ids, ..
            } => Some(serde_json::json!({ "name": name, "track_ids": track_ids })),
            Mutation::UpdatePlaylist {
                name,
                comment,
                public,
                add,
                remove_indexes,
                clear_comment,
                ..
            } => {
                let mut body = serde_json::Map::new();
                // Only the keys that carry an intent. Sending `null` would
                // mean the same thing to this server — it coalesces — but
                // omitting them keeps the request honest about what changed.
                if let Some(name) = name {
                    body.insert("name".into(), serde_json::json!(name));
                }
                if let Some(comment) = comment {
                    body.insert("comment".into(), serde_json::json!(comment));
                }
                if let Some(public) = public {
                    body.insert("public".into(), serde_json::json!(public));
                }
                if !add.is_empty() {
                    body.insert("add".into(), serde_json::json!(add));
                }
                if !remove_indexes.is_empty() {
                    body.insert("remove_indexes".into(), serde_json::json!(remove_indexes));
                }
                if *clear_comment {
                    body.insert("clear".into(), serde_json::json!([FIELD_COMMENT]));
                }
                Some(serde_json::Value::Object(body))
            }
            Mutation::RemovePlaylistEntry {
                position, track_id, ..
            } => Some(serde_json::json!({ "position": position, "track_id": track_id })),
            Mutation::MovePlaylistEntry {
                from, to, track_id, ..
            } => Some(serde_json::json!({ "from": from, "to": to, "track_id": track_id })),
            _ => None,
        }
    }

    /// The placeholder this mutation depends on, if any. Used to find
    /// the entries a completed creation has to rewrite.
    pub fn placeholder_dependency(&self) -> Option<&str> {
        let id = match self {
            Mutation::CreatePlaylist { local_id, .. } => local_id,
            Mutation::UpdatePlaylist { playlist_id, .. }
            | Mutation::RemovePlaylistEntry { playlist_id, .. }
            | Mutation::MovePlaylistEntry { playlist_id, .. }
            | Mutation::DeletePlaylist { playlist_id } => playlist_id,
            Mutation::CreateShare { local_id, .. } => local_id,
            Mutation::UpdateShare { share_id, .. } => share_id,
            Mutation::DeleteShare { share_id } => share_id,
            _ => return None,
        };
        is_placeholder(id).then_some(id.as_str())
    }

    /// The playlist whose tracks this change edits, unless the server never
    /// created it.
    pub fn edited_playlist(&self) -> Option<&str> {
        match self {
            Mutation::UpdatePlaylist {
                playlist_id,
                add,
                remove_indexes,
                ..
            } if !(add.is_empty() && remove_indexes.is_empty() || is_placeholder(playlist_id)) => {
                Some(playlist_id)
            }
            Mutation::RemovePlaylistEntry { playlist_id, .. }
            | Mutation::MovePlaylistEntry { playlist_id, .. }
                if !is_placeholder(playlist_id) =>
            {
                Some(playlist_id)
            }
            _ => None,
        }
    }

    /// What this change does to the tracks of a playlist, if anything.
    pub fn track_edit(&self) -> Option<TrackEdit> {
        match self.clone() {
            Mutation::UpdatePlaylist {
                add,
                remove_indexes,
                ..
            } if !(add.is_empty() && remove_indexes.is_empty()) => Some(TrackEdit::Update {
                add,
                remove_indexes,
            }),
            Mutation::RemovePlaylistEntry {
                position, track_id, ..
            } => Some(TrackEdit::Remove { position, track_id }),
            Mutation::MovePlaylistEntry {
                from, to, track_id, ..
            } => Some(TrackEdit::Move { from, to, track_id }),
            _ => None,
        }
    }

    /// Name `remote_id` where this edit still names `placeholder`, now that
    /// the server has created what it stood for. Answers whether it did.
    ///
    /// The creation itself is left alone: it is the entry being resolved,
    /// which its caller removes.
    fn follow_creation(&mut self, placeholder: &str, remote_id: &str) -> bool {
        let id = match self {
            Mutation::UpdatePlaylist { playlist_id, .. }
            | Mutation::RemovePlaylistEntry { playlist_id, .. }
            | Mutation::MovePlaylistEntry { playlist_id, .. }
            | Mutation::DeletePlaylist { playlist_id } => playlist_id,
            Mutation::UpdateShare { share_id, .. } | Mutation::DeleteShare { share_id } => share_id,
            _ => return false,
        };
        if id != placeholder {
            return false;
        }
        *id = remote_id.to_string();
        true
    }
}

/// A queued entry as stored.
#[derive(Debug, Clone)]
pub struct QueuedMutation {
    pub id: i64,
    pub operation_id: String,
    pub mutation: Mutation,
    // Surfaced for diagnostics and asserted by the tests; the drain itself
    // doesn't branch on the try count.
    #[allow(dead_code)]
    pub attempt_count: i64,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Queue a change, returning the operation identifier it will be sent
/// under.
///
/// Call this inside the same transaction as the optimistic local write.
/// A projection updated without a queued mutation silently drops the
/// user's change; a mutation queued without the projection update makes
/// the UI lie until the round-trip completes.
pub async fn enqueue(conn: &mut SqliteConnection, mutation: &Mutation) -> AppResult<String> {
    let operation_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO remote_mutation (operation_id, kind, payload, created_at)
         VALUES (?, ?, ?, ?)",
    )
    .bind(&operation_id)
    .bind(mutation.kind())
    .bind(serde_json::to_string(mutation).map_err(|err| {
        crate::error::AppError::Other(format!("could not serialize a mutation: {err}"))
    })?)
    .bind(now_ms())
    .execute(&mut *conn)
    .await?;
    Ok(operation_id)
}

/// One read of the queue for a drain pass.
pub struct PendingBatch {
    pub entries: Vec<QueuedMutation>,
    /// The read stopped at a row this build cannot read, which it marked
    /// failed: entries may wait behind it, and the next read gets past it.
    pub interrupted: bool,
}

/// Pending entries, oldest first. Permanently-failed rows are left out —
/// they are for the diagnostics surface, not for the drain.
#[cfg(test)]
pub async fn pending(conn: &mut SqliteConnection, limit: i64) -> AppResult<Vec<QueuedMutation>> {
    Ok(pending_batch(conn, 0, limit).await?.entries)
}

/// [`pending`], saying whether the read stopped short at an unreadable
/// row, so a drain that empties the queue knows to read once more. Only what
/// was queued behind the entry `after`, zero for everything.
pub async fn pending_batch(
    conn: &mut SqliteConnection,
    after: i64,
    limit: i64,
) -> AppResult<PendingBatch> {
    let rows = sqlx::query(
        "SELECT id, operation_id, payload, attempt_count
           FROM remote_mutation
          WHERE failed_at IS NULL AND id > ?
          ORDER BY id
          LIMIT ?",
    )
    .bind(after)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;

    let mut queued = Vec::with_capacity(rows.len());
    let mut interrupted = false;
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let payload: String = row.try_get("payload")?;
        match serde_json::from_str::<Mutation>(&payload) {
            Ok(mutation) => queued.push(QueuedMutation {
                id,
                operation_id: row.try_get("operation_id")?,
                mutation,
                attempt_count: row.try_get("attempt_count")?,
            }),
            Err(error) => {
                // A payload this build cannot parse can never be sent by
                // it — most likely a row written by a newer build. It must
                // not be skipped: the drain relies on FIFO order, so
                // letting a later entry overtake it could send an edit
                // before the creation it depends on. Mark it permanently
                // failed (surfacing it in diagnostics and excluding it from
                // the next pass) and stop here, so nothing behind it slips
                // past within this batch. The next pass resumes past it.
                tracing::warn!(
                    %error,
                    mutation_id = id,
                    "a queued mutation cannot be read by this build; marking it failed and stopping the pass"
                );
                mark_failed(conn, id, &format!("unreadable payload: {error}")).await?;
                interrupted = true;
                break;
            }
        }
    }
    Ok(PendingBatch {
        entries: queued,
        interrupted,
    })
}

async fn remove(conn: &mut SqliteConnection, id: i64) -> AppResult<()> {
    sqlx::query("DELETE FROM remote_mutation WHERE id = ?")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The last operations the server accepted, for whoever is still waiting to
/// hear what became of one: an entry also leaves the queue when its refusal is
/// dismissed, so its absence alone says nothing. In memory only, like the
/// wait: nothing asks about an operation after a restart.
static ACCEPTED: std::sync::Mutex<VecDeque<String>> = std::sync::Mutex::new(VecDeque::new());

/// Far more than one playlist makes, sent within the ten seconds a command
/// waits for its own.
const ACCEPTED_KEPT: usize = 4096;

/// Drop an entry the server has accepted. The row is read before the note of
/// it, so a transaction rolled back after this says the entry is still owed.
pub async fn accept(conn: &mut SqliteConnection, id: i64, operation_id: &str) -> AppResult<()> {
    remove(conn, id).await?;
    let mut accepted = ACCEPTED.lock().unwrap_or_else(|held| held.into_inner());
    if accepted.len() == ACCEPTED_KEPT {
        accepted.pop_front();
    }
    accepted.push_back(operation_id.to_owned());
    Ok(())
}

fn was_accepted(operation_id: &str) -> bool {
    let accepted = ACCEPTED.lock().unwrap_or_else(|held| held.into_inner());
    accepted.iter().any(|known| known == operation_id)
}

/// What became of an entry a pass read a while ago.
#[derive(Debug)]
pub enum Standing {
    /// Still to send, as the queue has it now: a creation answered since
    /// renames what waits behind it.
    Owed(QueuedMutation),
    /// Settled without this pass: the journal told of it, or it was given up
    /// with the change it built on.
    Settled,
    /// Emptied with the rest of the queue.
    Purged,
}

/// [`Standing`] of the entry read as `entry`. The ids are `AUTOINCREMENT`,
/// so an entry a purge took never comes back under the same id.
pub async fn standing(conn: &mut SqliteConnection, entry: &QueuedMutation) -> AppResult<Standing> {
    let row: Option<(String, i64, Option<i64>)> = sqlx::query_as(
        "SELECT payload, attempt_count, failed_at FROM remote_mutation WHERE id = ?",
    )
    .bind(entry.id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match row {
        Some((_, _, Some(_))) => Standing::Settled,
        Some((payload, attempt_count, None)) => Standing::Owed(QueuedMutation {
            id: entry.id,
            operation_id: entry.operation_id.clone(),
            mutation: serde_json::from_str(&payload).map_err(|err| {
                crate::error::AppError::Other(format!("could not read a queued change: {err}"))
            })?,
            attempt_count,
        }),
        None if was_accepted(&entry.operation_id) => Standing::Settled,
        None => Standing::Purged,
    })
}

/// Whether the entry stamped `operation_id` is still queued. The stamp is a
/// fresh UUID per entry, so a purged entry's never comes back.
pub async fn is_operation_queued(
    conn: &mut SqliteConnection,
    operation_id: &str,
) -> AppResult<bool> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM remote_mutation WHERE operation_id = ?")
            .bind(operation_id)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(found.is_some())
}

/// Where a group of entries queued together stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupState {
    /// None is queued any more: the server took them all.
    Sent,
    /// At least one is still owed to the server, and none was refused.
    Waiting,
    /// The server refused the first, which the others build on.
    Refused,
    /// The server took the first and refused one of the others.
    PartlyRefused,
}

/// [`GroupState`] of the entries stamped `operations`.
///
/// An entry leaves the queue once the server accepts it ([`accept`]) and stays
/// marked when it is refused, until that is dismissed: one that is gone with
/// no word of its acceptance was not taken. All of it provided the queue is
/// still the one they were put in: a sign-in to another account empties it,
/// which the caller checks first.
pub async fn group_state(
    conn: &mut SqliteConnection,
    operations: &[String],
) -> AppResult<GroupState> {
    let mut state = GroupState::Sent;
    for (index, operation) in operations.iter().enumerate() {
        let failed_at: Option<Option<i64>> =
            sqlx::query_scalar("SELECT failed_at FROM remote_mutation WHERE operation_id = ?")
                .bind(operation)
                .fetch_optional(&mut *conn)
                .await?;
        match failed_at {
            Some(None) => state = GroupState::Waiting,
            None if was_accepted(operation) => {}
            _ if index == 0 => return Ok(GroupState::Refused),
            _ => return Ok(GroupState::PartlyRefused),
        }
    }
    Ok(state)
}

/// A change to what a playlist holds, as the server applies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackEdit {
    /// The positions removed first, then the tracks appended.
    Update {
        add: Vec<String>,
        remove_indexes: Vec<usize>,
    },
    /// Nothing, unless `track_id` is at `position`.
    Remove { position: usize, track_id: String },
    /// Nothing, unless `track_id` is at `from` and the list reaches `to`.
    Move {
        from: usize,
        to: usize,
        track_id: String,
    },
}

impl TrackEdit {
    /// Whether the server takes this edit of a playlist that holds `tracks`.
    /// It checks no track of an update, only that it is there.
    pub fn fits(&self, tracks: &[String]) -> bool {
        match self {
            Self::Update { .. } => true,
            Self::Remove { position, track_id } => tracks.get(*position) == Some(track_id),
            Self::Move { from, to, track_id } => {
                tracks.get(*from) == Some(track_id) && *to < tracks.len()
            }
        }
    }
}

/// The changes to what `playlist_id` holds that are still owed to the server,
/// in the order they go out.
pub async fn owed_track_edits(
    conn: &mut SqliteConnection,
    playlist_id: &str,
) -> AppResult<Vec<TrackEdit>> {
    let payloads: Vec<String> = sqlx::query_scalar(concat!(
        "SELECT payload FROM remote_mutation
              WHERE failed_at IS NULL AND kind IN ",
        playlist_edit_kinds!(),
        " AND json_extract(payload, '$.playlist_id') = ?
              ORDER BY id"
    ))
    .bind(playlist_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(payloads
        .iter()
        .filter_map(|payload| serde_json::from_str::<Mutation>(payload).ok()?.track_edit())
        .collect())
}

/// Whether what `playlist_id` lists may count a change twice, so that its
/// positions name nothing on the server.
///
/// A snapshot names no operation: a change queued before it was taken, whose
/// answer was lost, may be in it already. An edit is then put back on top of a
/// list that holds it. A creation leaves the playlist twice on screen, under
/// its placeholder and as the server's, and each copy takes edits the other
/// does not show. Nothing says which of the server's playlists it became, and
/// a name does not either, since another device can change it: until the
/// creation is answered, it may be any of them.
///
/// It lasts until that change is out of the queue, which writes the list again
/// from what the server holds.
pub async fn list_in_doubt(conn: &mut SqliteConnection, playlist_id: &str) -> AppResult<bool> {
    let queued: Vec<String> = sqlx::query_scalar(concat!(
        "SELECT queued.payload FROM remote_mutation AS queued
               JOIN remote_binding AS binding ON binding.id = 1
              WHERE queued.failed_at IS NULL
                AND (queued.kind = 'create_playlist' OR queued.kind IN ",
        playlist_edit_kinds!(),
        ") AND queued.created_at <= binding.bootstrapped_at"
    ))
    .fetch_all(&mut *conn)
    .await?;
    for payload in queued {
        match serde_json::from_str(&payload) {
            Ok(Mutation::CreatePlaylist { local_id, .. }) => {
                if !playlist_id.starts_with(PLACEHOLDER_PREFIX) {
                    return Ok(true);
                }
                let any_of_the_server: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM remote_playlist WHERE remote_id NOT GLOB ?)",
                )
                .bind(PLACEHOLDER_GLOB)
                .fetch_one(&mut *conn)
                .await?;
                if any_of_the_server && local_id == playlist_id {
                    return Ok(true);
                }
            }
            Ok(mutation) if mutation.edited_playlist() == Some(playlist_id) => return Ok(true),
            _ => {}
        }
    }
    Ok(false)
}

/// What the server said no to about a playlist, for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistRefusal {
    /// To create it: it exists on this device only, and nothing queued will
    /// change that.
    Creation,
    /// To one of its changes: it is there, without that change.
    Change,
}

/// Every playlist the server refused something about.
///
/// A placeholder counts once no creation is queued for it, whether the
/// refusal is still in the queue or was dismissed: dismissing it does not
/// send the playlist.
pub async fn refused_playlists(
    conn: &mut SqliteConnection,
) -> AppResult<std::collections::HashMap<String, PlaylistRefusal>> {
    let mut refused: std::collections::HashMap<String, PlaylistRefusal> =
        sqlx::query_scalar::<_, String>(concat!(
            "SELECT json_extract(payload, '$.playlist_id') FROM remote_mutation
              WHERE failed_at IS NOT NULL AND kind IN ",
            playlist_edit_kinds!()
        ))
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|id| (id, PlaylistRefusal::Change))
        .collect();
    let stranded: Vec<String> = sqlx::query_scalar(
        "SELECT remote_id FROM remote_playlist
          WHERE remote_id GLOB ?
            AND remote_id NOT IN (
                SELECT json_extract(payload, '$.local_id') FROM remote_mutation
                 WHERE failed_at IS NULL AND kind = 'create_playlist')",
    )
    .bind(PLACEHOLDER_GLOB)
    .fetch_all(&mut *conn)
    .await?;
    refused.extend(
        stranded
            .into_iter()
            .map(|id| (id, PlaylistRefusal::Creation)),
    );
    Ok(refused)
}

/// Record an attempt that failed but may still succeed later.
pub async fn record_attempt(conn: &mut SqliteConnection, id: i64, error: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE remote_mutation
            SET attempt_count = attempt_count + 1, last_attempt_at = ?, last_error = ?
          WHERE id = ?",
    )
    .bind(now_ms())
    .bind(error)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Mark an entry that can never succeed.
///
/// The server answers `422` both for a malformed payload and for an
/// operation identifier reused with a different fingerprint. Neither
/// changes on retry, so the row stops being attempted and is surfaced
/// instead of spinning forever.
pub async fn mark_failed(conn: &mut SqliteConnection, id: i64, error: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE remote_mutation
            SET failed_at = ?, attempt_count = attempt_count + 1,
                last_attempt_at = ?, last_error = ?
          WHERE id = ?",
    )
    .bind(now_ms())
    .bind(now_ms())
    .bind(error)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Give up on the changes queued behind the refused entry `id` that name
/// positions in `playlist_id`, and say how many went.
///
/// They were made on a list the refused change was part of, so what they point
/// at is another track on the server, or none. One that names its track would
/// take no other, but its own refusal would read as a change made on another
/// device ([`drop_overtaken`]), and there was none. Appends name no position
/// and still go.
pub async fn give_up_positions(
    conn: &mut SqliteConnection,
    id: i64,
    playlist_id: &str,
) -> AppResult<u64> {
    let result = sqlx::query(concat!(
        "UPDATE remote_mutation SET failed_at = ?, last_error = ? WHERE ",
        positions_behind!()
    ))
    .bind(now_ms())
    .bind("made on a list the server refused a change of")
    .bind(id)
    .bind(playlist_id)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected())
}

/// Drop the change `id` of `playlist_id`, whose track is no longer where it
/// says, and say which operations went.
///
/// Dropped rather than marked: the server refused nothing about the playlist,
/// another device was there first, and the same gesture on the list as it is
/// now goes through. Those behind it stay, since each names its own track and
/// the server judges it alone: it may have been made on the list the journal
/// had already corrected. Only the positions an earlier version queued name no
/// track: they go, or they would take another.
///
/// The pass has to pass over what it had read of them, which is no longer in
/// the queue without having been purged from it. Nobody else waits to hear of a
/// change by position ([`group_state`]).
pub async fn drop_overtaken(
    conn: &mut SqliteConnection,
    id: i64,
    playlist_id: &str,
) -> AppResult<Vec<String>> {
    Ok(sqlx::query_scalar(concat!(
        "DELETE FROM remote_mutation
          WHERE id = ? OR (kind = 'update_playlist' AND ",
        positions_behind!(),
        ") RETURNING operation_id"
    ))
    .bind(id)
    .bind(id)
    .bind(playlist_id)
    .fetch_all(&mut *conn)
    .await?)
}

/// Settle the queued playlist change `change` is the server's account of, and
/// answer the playlist it created, if that is what it did.
///
/// An event names the operation that made it, so one of ours is proof the
/// server took it, whether or not its answer ever got here. Left in the queue
/// it would be asked again for nothing and, until then, be counted twice: in
/// the list the event carries, and among the edits put back on top of it.
///
/// One marked as refused is settled too. The server can take a creation, lose
/// the answer, and say no when asked again because another device deleted the
/// playlist meanwhile: its journal has the last word.
///
/// Playlists only: what a share or a track correction leaves in the queue for
/// is in the answer alone, and the rest is not listed by position.
pub async fn settle_told(
    conn: &mut SqliteConnection,
    change: &SyncChange,
) -> AppResult<Option<CreatedPlaylist>> {
    let Some(operation_id) = change.operation_id.as_deref() else {
        return Ok(None);
    };
    if change.entity_type != "playlist" || is_reserved_for_placeholders(&change.entity_id) {
        return Ok(None);
    }
    let queued: Option<(i64, String)> = sqlx::query_as(concat!(
        "SELECT id, payload FROM remote_mutation
              WHERE operation_id = ?
                AND (kind IN ('create_playlist', 'delete_playlist') OR kind IN ",
        playlist_edit_kinds!(),
        ")"
    ))
    .bind(operation_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((id, payload)) = queued else {
        return Ok(None);
    };
    let created = match serde_json::from_str(&payload) {
        Ok(Mutation::CreatePlaylist { local_id, .. }) => {
            resolve_placeholder(conn, &local_id, &change.entity_id).await?;
            Some(CreatedPlaylist {
                placeholder: local_id,
                id: change.entity_id.clone(),
            })
        }
        Ok(_) => None,
        // The next pass marks it, with a line in the log.
        Err(_) => return Ok(None),
    };
    accept(conn, id, operation_id).await?;
    Ok(created)
}

/// Drop every entry that has been given up on, and say how many went.
///
/// The count of refused changes is reported in Settings and, until this
/// existed, could not be acted on: the rows are never retried, so the warning
/// stood for the life of the binding with no way to acknowledge it short of
/// forgetting the server — which also discards the mirror and every change
/// still waiting to be sent.
///
/// Only `failed_at IS NOT NULL` rows go. A pending entry is still owed to the
/// server and is never in scope here.
pub async fn discard_failed(conn: &mut SqliteConnection) -> AppResult<u64> {
    let result = sqlx::query("DELETE FROM remote_mutation WHERE failed_at IS NOT NULL")
        .execute(&mut *conn)
        .await?;
    Ok(result.rows_affected())
}

/// Give a created playlist its real identifier, everywhere it is named.
///
/// Four places, and missing any one of them breaks something specific:
/// the projection row itself, its ordered tracks, the folder it is filed
/// in, and any mutation still queued behind the creation. That last rewrite is the only time a
/// queued payload is edited, and it is sound because FIFO order
/// guarantees those entries have never been presented to the server —
/// so no fingerprint exists for them to conflict with.
///
/// The row is **copied, re-pointed and dropped** rather than renamed in
/// place. A primary key cannot be updated out from under the rows that
/// reference it — renaming the playlist first orphans its tracks, and
/// re-pointing the tracks first has them name a parent that does not
/// exist yet. Either order violates the foreign key; going through a
/// second row never does.
pub async fn resolve_placeholder(
    conn: &mut SqliteConnection,
    placeholder: &str,
    remote_id: &str,
) -> AppResult<()> {
    // Idempotent: a `/changes` echo of our own creation can project the
    // real playlist under `remote_id` before the drain resolves the
    // placeholder. If it did, copying the placeholder over it collides on
    // the primary key and re-pointing its tracks collides on
    // `(playlist_remote_id, position)`. In that case the projection is
    // authoritative — just drop the placeholder side. What is queued behind
    // the creation is not on its list yet: the caller lists the playlist
    // again from what the server says, once the entries below bear its name.
    let already_projected: i64 =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM remote_playlist WHERE remote_id = ?)")
            .bind(remote_id)
            .fetch_one(&mut *conn)
            .await?;

    if already_projected != 0 {
        sqlx::query("DELETE FROM remote_playlist_track WHERE playlist_remote_id = ?")
            .bind(placeholder)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM remote_playlist WHERE remote_id = ?")
            .bind(placeholder)
            .execute(&mut *conn)
            .await?;
    } else {
        sqlx::query(
            "INSERT INTO remote_playlist
                (remote_id, name, comment, is_public, created_at, updated_at)
             SELECT ?, name, comment, is_public, created_at, updated_at
               FROM remote_playlist WHERE remote_id = ?",
        )
        .bind(remote_id)
        .bind(placeholder)
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "UPDATE remote_playlist_track SET playlist_remote_id = ? WHERE playlist_remote_id = ?",
        )
        .bind(remote_id)
        .bind(placeholder)
        .execute(&mut *conn)
        .await?;
        sqlx::query("DELETE FROM remote_playlist WHERE remote_id = ?")
            .bind(placeholder)
            .execute(&mut *conn)
            .await?;
    }

    playlist_folder::carry_remote(&mut *conn, placeholder, remote_id).await?;
    rewrite_queued_references(conn, placeholder, remote_id).await
}

/// The share equivalent, plus the one thing only the creator ever learns.
///
/// The journal never carries a share's URL, and it cannot be derived
/// locally — the token is keyed on a server-side instance secret. So the
/// creation response is the only moment this device can capture the
/// link, and a share created on another device stays link-less here for
/// good. Storing it now is not an optimisation; it is the only chance.
pub async fn resolve_share_placeholder(
    conn: &mut SqliteConnection,
    placeholder: &str,
    remote_id: &str,
    url: Option<&str>,
) -> AppResult<()> {
    // Idempotent, like `resolve_placeholder`: a `/changes` echo may have
    // projected the real share already. If it did, still capture the URL —
    // the journal never carries it, so the creation response is the only
    // chance — then drop the placeholder side.
    let already_projected: i64 =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM remote_share WHERE remote_id = ?)")
            .bind(remote_id)
            .fetch_one(&mut *conn)
            .await?;

    if already_projected != 0 {
        sqlx::query("UPDATE remote_share SET url = COALESCE(?, url) WHERE remote_id = ?")
            .bind(url)
            .bind(remote_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM remote_share_track WHERE share_remote_id = ?")
            .bind(placeholder)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM remote_share WHERE remote_id = ?")
            .bind(placeholder)
            .execute(&mut *conn)
            .await?;
    } else {
        // Copied, re-pointed, dropped — for the same foreign-key reason as
        // the playlist above.
        sqlx::query(
            "INSERT INTO remote_share
                (remote_id, description, expires_at, visit_count, url, created_at, updated_at)
             SELECT ?, description, expires_at, visit_count, COALESCE(?, url), created_at, updated_at
               FROM remote_share WHERE remote_id = ?",
        )
        .bind(remote_id)
        .bind(url)
        .bind(placeholder)
        .execute(&mut *conn)
        .await?;
        sqlx::query("UPDATE remote_share_track SET share_remote_id = ? WHERE share_remote_id = ?")
            .bind(remote_id)
            .bind(placeholder)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM remote_share WHERE remote_id = ?")
            .bind(placeholder)
            .execute(&mut *conn)
            .await?;
    }

    rewrite_queued_references(conn, placeholder, remote_id).await
}

/// Drop every queued entry that names a placeholder the server will
/// never be told about.
///
/// Used when the user deletes something they created offline before it
/// was ever sent. Sending the creation and then a delete would be two
/// pointless round-trips describing something that briefly existed for
/// nobody; dropping both is the same outcome with none of the noise.
///
/// Safe for the same reason [`resolve_placeholder`] is: FIFO guarantees
/// that entries behind an unlanded creation have never been presented,
/// so the server holds no fingerprint for them. What it refused about the
/// placeholder goes too: once the playlist is deleted, a count of refused
/// changes would be about nothing the user can still see.
pub async fn discard_for_placeholder(
    conn: &mut SqliteConnection,
    placeholder: &str,
) -> AppResult<()> {
    let rows = sqlx::query("SELECT id, payload FROM remote_mutation")
        .fetch_all(&mut *conn)
        .await?;
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let payload: String = row.try_get("payload")?;
        let Ok(mutation) = serde_json::from_str::<Mutation>(&payload) else {
            continue;
        };
        if mutation.placeholder_dependency() == Some(placeholder) {
            remove(&mut *conn, id).await?;
        }
    }
    Ok(())
}

/// Point every entry at the identifier the server chose, the refused ones
/// included: what is said of the playlist is read off them.
async fn rewrite_queued_references(
    conn: &mut SqliteConnection,
    placeholder: &str,
    remote_id: &str,
) -> AppResult<()> {
    let rows = sqlx::query("SELECT id, payload FROM remote_mutation ORDER BY id")
        .fetch_all(&mut *conn)
        .await?;
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let payload: String = row.try_get("payload")?;
        let Ok(mut mutation) = serde_json::from_str::<Mutation>(&payload) else {
            continue;
        };
        if !mutation.follow_creation(placeholder, remote_id) {
            continue;
        }
        sqlx::query("UPDATE remote_mutation SET payload = ? WHERE id = ?")
            .bind(serde_json::to_string(&mutation).map_err(|err| {
                crate::error::AppError::Other(format!("could not serialize a mutation: {err}"))
            })?)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
