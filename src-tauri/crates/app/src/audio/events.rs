//! Shared audio-engine event payloads.
//!
//! Some events are emitted from more than one place in the engine —
//! `player:radio-metadata`, for instance, fires once up front from the
//! [`super::decoder`] loop (static station name) and again from
//! [`super::live`] every time the song the stream names changes. The wire
//! shape MUST stay byte-identical to the frontend's
//! `RadioMetadataPayload` listener, so it lives here once rather than
//! being copy-pasted into each emitter (which risks silent drift if one
//! copy gains a field or a serde rename the other doesn't).

use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

/// Tauri event name for live-stream "now playing" updates.
pub const EVENT_RADIO_METADATA: &str = "player:radio-metadata";

/// The cover of the track without a library row that plays came after it
/// started (a WaveSync entry's, asked of its owner): the same track, a new
/// `artwork_url`, and nothing else changes (the position is not reset).
pub const EVENT_ARTWORK_CHANGED: &str = "player:artwork-changed";

#[derive(Serialize, Clone)]
pub struct ArtworkChangedPayload {
    pub track_id: i64,
    pub artwork_url: Option<String>,
}

/// Wire shape of [`EVENT_RADIO_METADATA`]. `track_id` is the negative
/// sentinel `player_play_url` mints for URL streams. snake_case (no
/// `rename_all`) to match the frontend type verbatim.
///
/// Two layers travel together:
///
/// - **Now playing** (`title` / `artist` / `artwork_url`) — the live
///   song from ICY metadata. Equals the station on the first emit,
///   then tracks each `StreamTitle` change, or each logical stream of a
///   chained Ogg station.
/// - **Station identity** (`station_*`) — the *stable* stream so a
///   favorite can be built (and the PlayerBar / mini-player can keep
///   the station name + cover) even after the now-playing line has been
///   overwritten with a song title. `station_url` is the raw stream URL
///   (the favorite id is `url:<station_url>`).
#[derive(Serialize, Clone)]
pub struct RadioMetadataPayload {
    pub track_id: i64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub artwork_url: Option<String>,
    pub station_url: Option<String>,
    pub station_name: Option<String>,
    pub station_artist: Option<String>,
    pub station_artwork: Option<String>,
    /// `true` when this source is a track from the remote play queue
    /// (RFC-005), not a live radio station. A remote track may be read from a
    /// server URL or a confirmed local reconciliation link; both retain a
    /// negative id so the frontend keeps the remote queue semantics.
    pub is_remote: bool,
    /// Track length in ms for a remote-queue entry, when known — lets the
    /// PlayerBar draw a bounded progress bar with a total time. `None` for
    /// live radio, whose timeline is open-ended.
    pub duration_ms: Option<i64>,
    /// Artwork hash for a remote-queue track. The frontend fetches it
    /// (Bearer-only endpoint) as a data URL for the cover; `None` for radio,
    /// which paints its own station favicon / Deezer lookup instead.
    pub artwork_hash: Option<String>,
    /// The track's identifier on the server, for the surfaces that must name
    /// it there — the Canvas lookup above all. The `track_id` above cannot:
    /// it is a negative sentinel minted per playback, meaningful only to this
    /// process. `None` for live radio, which has no server track.
    pub remote_track_id: Option<String>,
    /// `true` for a file the user opened without importing it
    /// ([`crate::external_playback`]): a finite, seekable track with no
    /// library row and no server behind it. Its queue advances like a
    /// remote one; its cover is a file of ours on disk.
    pub is_file: bool,
    /// Where that file is, for the surfaces that act on it (add it to the
    /// library, show it in its folder). `None` for every other source.
    pub file_path: Option<String>,
    /// `true` for a podcast episode ([`crate::podcast::playback`]): finite and
    /// seekable, one entry of a queue that advances, with no library row. Its
    /// `artwork_url` is a file in the artwork cache, and no field here holds its
    /// address.
    pub is_podcast: bool,
    pub podcast_episode_id: Option<i64>,
    pub podcast_channel_id: Option<i64>,
    /// The episode's id on a bound server, when it is one of that server's: a row
    /// of its page rather than of the two above.
    pub podcast_server_episode_id: Option<String>,
}

/// Last emitted radio metadata, kept process-wide so a webview that
/// mounts mid-stream (the mini-player opened after a station started)
/// can hydrate via `get_current_radio_metadata` — `player_get_state`
/// can't carry it because radio has no library row. Process-wide (not
/// per-profile / per-`AppState`) because there is exactly one audio
/// engine, mirroring [`crate::offline`]. Cleared when a non-radio track
/// plays or playback stops.
static LAST_RADIO_METADATA: Mutex<Option<RadioMetadataPayload>> = Mutex::new(None);

/// A cover that came before its track was announced: given to that track's
/// metadata when it is. Read and written under [`LAST_RADIO_METADATA`]'s
/// lock, which both emits hold, so the two reach the webview in order.
static EARLY_ARTWORK: Mutex<Option<(i64, String)>> = Mutex::new(None);

/// Snapshot the last radio metadata (for the hydration command). Poison
/// is recovered rather than panicking — a dropped snapshot is cosmetic.
pub fn last_radio_metadata() -> Option<RadioMetadataPayload> {
    LAST_RADIO_METADATA
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Clear the stored radio metadata — called when a library track starts
/// or playback stops so a later mini-player hydration doesn't resurrect
/// a stale station.
pub fn clear_radio_metadata() {
    *LAST_RADIO_METADATA
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

/// Emit `player:radio-metadata` AND stash it for late-mounting webviews.
/// Errors are swallowed — a dropped metadata frame is cosmetic (the
/// PlayerBar keeps the prior title) and never worth interrupting
/// playback for.
pub fn emit_radio_metadata(app: &AppHandle, mut payload: RadioMetadataPayload) {
    let mut last = LAST_RADIO_METADATA
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut pending = EARLY_ARTWORK.lock().unwrap_or_else(|e| e.into_inner());
    let its_own = pending
        .as_ref()
        .is_some_and(|(track_id, _)| *track_id == payload.track_id);
    let early = if its_own { pending.take() } else { None };
    if let Some((_, artwork)) = early.filter(|_| payload.artwork_url.is_none()) {
        payload.artwork_url = Some(artwork.clone());
        payload.station_artwork = Some(artwork);
    }
    *last = Some(payload.clone());
    let _ = app.emit(EVENT_RADIO_METADATA, payload);
}

/// Emit [`EVENT_ARTWORK_CHANGED`] for `track_id`, and keep the cover in the
/// stored metadata when it is that track's, for a webview mounting later.
pub fn emit_artwork_changed(app: &AppHandle, track_id: i64, artwork_url: Option<String>) {
    let mut last = LAST_RADIO_METADATA
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match last.as_mut().filter(|m| m.track_id == track_id) {
        Some(stored) => {
            stored.artwork_url = artwork_url.clone();
            stored.station_artwork = artwork_url.clone();
        }
        // Its track not announced yet: the announcement carries it.
        None => {
            *EARLY_ARTWORK.lock().unwrap_or_else(|e| e.into_inner()) =
                artwork_url.clone().map(|url| (track_id, url));
        }
    }
    let _ = app.emit(
        EVENT_ARTWORK_CHANGED,
        ArtworkChangedPayload {
            track_id,
            artwork_url,
        },
    );
}
