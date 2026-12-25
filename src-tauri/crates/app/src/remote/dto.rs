//! Wire shapes for the journal endpoints.
//!
//! Mirrors what the server actually sends, checked against its OpenAPI
//! document and its live responses rather than against prose. Every
//! struct ignores unknown fields by default, which is the forward
//! compatibility the protocol asks for: a server that grows a field must
//! not break a client that has not heard of it.

use serde::Deserialize;

/// `GET /api/v2/sync/snapshot`.
#[derive(Debug, Clone, Deserialize)]
pub struct SyncSnapshot {
    pub cursor: i64,
    #[serde(default)]
    pub playlists: Vec<PlaylistItem>,
    #[serde(default)]
    pub favorites: Vec<StarredEntry>,
    #[serde(default)]
    pub ratings: Vec<RatingItem>,
    #[serde(default)]
    pub queue: Option<QueueItem>,
    #[serde(default)]
    pub history: Vec<HistoryItem>,
    #[serde(default)]
    pub shares: Vec<ShareItem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistItem {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub public: bool,
    #[serde(default)]
    pub songs: Vec<SongItem>,
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub updated_at: Option<i64>,
}

/// A track as the server describes it.
///
/// Only `id` is required here even though the server marks more fields
/// mandatory: a third-party server fills in far less, and refusing the
/// whole page over a missing `suffix` would trade a sparse catalogue for
/// no catalogue. `title` falls back at the storage layer.
#[derive(Debug, Clone, Deserialize)]
pub struct SongItem {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub artist_id: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub album_id: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub track: Option<i64>,
    #[serde(default)]
    pub disc: Option<i64>,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub genre: Option<String>,
    #[serde(default)]
    pub suffix: Option<String>,
    #[serde(default)]
    pub bitrate: Option<i64>,
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(default)]
    pub artwork_hash: Option<String>,
    #[serde(default)]
    pub library_id: Option<String>,
    /// BLAKE3 of the whole file, non-keyed, hex — the server's content
    /// fingerprint, pinned as part of its contract.
    ///
    /// Captured but unread: matching a local file to a server track is
    /// out of scope. It is stored because it arrives free with every
    /// snapshot, and the alternative is re-downloading the catalogue on
    /// the day matching is designed. It is **not** comparable to the
    /// local `track.file_hash`, which is a length-prefixed head+tail
    /// digest — see the migration for why.
    #[serde(default)]
    pub full_hash: Option<String>,
    /// The track's music video, as the server describes it (its RFC-029
    /// decision 8). See [`ClipField`] for why an absent key and a `null` are
    /// two different answers.
    #[serde(default, deserialize_with = "clip_field")]
    pub clip: ClipField,
}

/// What a track says about its music video.
///
/// Three answers, not two, because the field is newer than the protocol: a
/// server that has not heard of clips, or a sparse source, leaves the key out,
/// and that must not erase what an earlier sighting said. Only an explicit
/// `null` means "no clip".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ClipField {
    /// The key was absent, or held something this build cannot read:
    /// nothing is known.
    #[default]
    Unsaid,
    /// `"clip": null`: the track has no clip, or no longer has one.
    None,
    /// The track has a clip.
    Some(ClipSummary),
}

/// `{"format": "mp4", "byte_size": 182734112}`.
///
/// Both members are optional here although the server always sends them: the
/// object's presence is the fact that matters, and a member this build cannot
/// read must not fail the page the track arrived in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipSummary {
    /// `mp4`, `m4v`, `mov`, `webm` or `mkv`, as the server names it.
    pub format: Option<String>,
    pub byte_size: Option<i64>,
}

/// Reads `clip` leniently: an object is a clip whatever its members hold, a
/// `null` is none, and anything else is left [`ClipField::Unsaid`] rather than
/// failing the whole song — the same leniency every optional field here has.
fn clip_field<'de, D>(deserializer: D) -> Result<ClipField, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => ClipField::None,
        serde_json::Value::Object(members) => ClipField::Some(ClipSummary {
            format: members
                .get("format")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            byte_size: members.get("byte_size").and_then(serde_json::Value::as_i64),
        }),
        _ => ClipField::Unsaid,
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct StarredEntry {
    pub entity_type: String,
    pub entity_id: String,
    pub starred_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RatingItem {
    pub entity_type: String,
    pub entity_id: String,
    pub rating: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QueueItem {
    #[serde(default)]
    pub songs: Vec<SongItem>,
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub position_ms: i64,
    #[serde(default)]
    pub changed_by: Option<String>,
    #[serde(default)]
    pub updated_at: i64,
}

/// One play.
///
/// There is no scrobble identifier anywhere in the protocol: the journal
/// event's `entity_id` is the **track** id, so two plays of the same
/// track share it. `(track_id, played_at)` is the only pair that tells
/// them apart, which is why the projection keys on it.
///
/// ## What that costs, precisely
///
/// The server stores plays in an auto-incrementing table with no
/// uniqueness constraint: two byte-identical scrobbles both persist
/// (confirmed server-side). Those two rows are distinguishable in
/// `/sync/changes` — they carry different cursors and event ids — but
/// **not** in a snapshot, which describes each play only by track and
/// timestamp.
///
/// So the loss is real but bounded: walking the journal is *more
/// faithful* to the history than bootstrapping from a snapshot, and the
/// collision only bites when two plays share a millisecond, which in
/// practice means a duplicate submission rather than two listens. We
/// take the natural key because it is the only one both feeds carry;
/// keying on the event id would make a snapshot unable to populate the
/// table at all.
#[derive(Debug, Clone, Deserialize)]
pub struct HistoryItem {
    pub track_id: String,
    #[serde(default)]
    pub submission: bool,
    pub played_at: i64,
}

/// A share, without its secret. The journal never carries the bearer
/// token or the public URL; `url` is only ever populated from our own
/// creation response.
#[derive(Debug, Clone, Deserialize)]
pub struct ShareItem {
    pub id: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub track_ids: Vec<String>,
    #[serde(default)]
    pub visit_count: i64,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub created_at: Option<i64>,
}

/// `GET /api/v2/sync/changes`.
#[derive(Debug, Clone, Deserialize)]
pub struct SyncPage {
    #[serde(default)]
    pub changes: Vec<SyncChange>,
    #[serde(default)]
    pub has_more: bool,
    pub next_cursor: i64,
}

/// One journal event.
///
/// `payload` stays a raw `Value` deliberately. Its shape depends on
/// `entity_type` **and** on which endpoint produced it — creating a
/// playlist emits `{id, name, track_ids}` while updating one emits five
/// fields — so an absent key means "unchanged", not "null". Decoding
/// into a typed struct with `Option` fields would erase that distinction
/// and silently blank a comment on every rename.
#[derive(Debug, Clone, Deserialize)]
pub struct SyncChange {
    pub cursor: i64,
    pub entity_type: String,
    pub entity_id: String,
    pub action: String,
    /// The operation that made the change: for one of ours, the identifier
    /// its entry carries in the queue.
    #[serde(default)]
    pub operation_id: Option<String>,
    #[serde(default)]
    pub payload: serde_json::Value,
    // Part of the wire shape, kept so the DTO mirrors the server's change
    // record; the apply path doesn't branch on the originating device.
    #[serde(default)]
    #[allow(dead_code)]
    pub origin_device_id: Option<String>,
    #[serde(default)]
    pub changed_at: i64,
}

#[cfg(test)]
mod tests;
