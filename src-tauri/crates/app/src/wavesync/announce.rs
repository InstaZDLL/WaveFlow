//! Saying what a session's entry is, where the player says what plays: the
//! player bar and the other windows (`player:radio-metadata`, then
//! `player:artwork-changed` when its cover comes), and the system's media
//! card.
//!
//! The decoder announces an entry it loads. One it went on to by itself (a
//! change without a gap or faded, lot 5) is announced here, and so is a cover
//! that came after its entry started.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use tauri::{AppHandle, Manager};
use waveflow_core::wavesync::Entry;

use crate::audio::events::{emit_artwork_changed, emit_radio_metadata, RadioMetadataPayload};

use super::guest::GuestSide;
use super::host::HostSide;
use super::{Session, WaveSync};

/// The artists of `entry` as the player shows them.
pub(super) fn artists(entry: &Entry) -> Option<String> {
    (!entry.artists.is_empty()).then(|| entry.artists.join(", "))
}

/// The cover a guest shows for `entry`: its own library's for its own
/// track, else the one it got.
pub(super) fn guest_cover(side: &GuestSide, entry: &Entry) -> Option<PathBuf> {
    match side.own.get(&entry.id) {
        Some(own) => own.cover.as_ref().map(|c| c.path.clone()),
        None => side.covers.path(entry).map(Path::to_path_buf),
    }
}

/// The cover the host shows for a guest's `entry` it plays, or for one of
/// its own among them (a session handed over to it, lot 7).
pub(super) fn host_cover(side: &HostSide, entry: &Entry) -> Option<PathBuf> {
    match side.guests.own_files.get(&entry.id) {
        Some(own) => own.cover.clone(),
        None => side.covers.path(entry).map(Path::to_path_buf),
    }
}

/// The session's track the media card was last given, and the number its
/// metadata was sent under: what a cover that comes later is shown against.
static CARD: Mutex<Option<(i64, u64)>> = Mutex::new(None);

/// Tell the system's media card that `entry` plays, as `track_id`.
pub(super) fn media_card(app: &AppHandle, entry: &Entry, cover: Option<&Path>, track_id: i64) {
    if let Some(controls) = app.try_state::<crate::media_controls::MediaControlsHandle>() {
        let mut card = CARD.lock().unwrap_or_else(PoisonError::into_inner);
        let sent = controls.update_metadata(
            entry.title.clone(),
            artists(entry),
            entry.album.clone(),
            cover.map(|p| p.display().to_string()),
            i64::try_from(entry.duration_ms).unwrap_or(i64::MAX),
        );
        *card = Some((track_id, sent));
    }
}

/// `entry`'s cover, come after the card was given it as `track_id`: shown
/// only while the card still shows that very announcement.
fn card_cover(app: &AppHandle, entry: &Entry, cover: &Path, track_id: i64) {
    let Some(after) = *CARD.lock().unwrap_or_else(PoisonError::into_inner) else {
        return;
    };
    if after.0 != track_id {
        return;
    }
    if let Some(controls) = app.try_state::<crate::media_controls::MediaControlsHandle>() {
        controls.update_cover(
            after.1,
            entry.title.clone(),
            artists(entry),
            entry.album.clone(),
            Some(cover.display().to_string()),
            i64::try_from(entry.duration_ms).unwrap_or(i64::MAX),
        );
    }
}

/// `entry` plays as `track_id`, from `path`, since the decoder went on to it
/// by itself.
pub(super) fn went_on(
    app: &AppHandle,
    track_id: i64,
    entry: &Entry,
    path: Option<String>,
    cover: Option<PathBuf>,
) {
    let artwork = cover.as_ref().map(|p| p.display().to_string());
    emit_radio_metadata(
        app,
        RadioMetadataPayload {
            track_id,
            title: Some(entry.title.clone()),
            artist: artists(entry),
            artwork_url: artwork.clone(),
            station_url: None,
            station_name: Some(entry.title.clone()),
            station_artist: artists(entry),
            station_artwork: artwork,
            is_remote: false,
            duration_ms: i64::try_from(entry.duration_ms).ok(),
            artwork_hash: None,
            remote_track_id: None,
            is_file: true,
            file_path: path,
            is_podcast: false,
            podcast_episode_id: None,
            podcast_channel_id: None,
            podcast_server_episode_id: None,
        },
    );
    media_card(app, entry, cover.as_deref(), track_id);
}

/// The cover of `came` came: shown at once if the entry the session last
/// loaded here has it. Entries of one owner share a cover (an album's
/// tracks), so that entry may not be the one it was asked for.
///
/// The entry loaded, not only the track the decoder plays: a cover may come
/// before the decoder has opened the track it was sent, and the player's
/// announcement then carries it (an early cover is kept for the track it
/// names), the media card once it shows that track.
pub(super) fn cover_came(app: &AppHandle, generation: u64, came: &Entry) {
    let same = |entry: &Entry| entry.owner == came.owner && entry.cover == came.cover;
    let ws = app.state::<WaveSync>();
    let found = {
        let inner = ws.lock();
        if inner.generation != generation {
            return;
        }
        match inner.session.as_ref() {
            Some(Session::Guest(side)) => side.follow.loaded.and_then(|l| {
                let entry = side
                    .replica
                    .as_ref()?
                    .state()
                    .queue()
                    .iter()
                    .find(|e| e.id == l.entry)
                    .filter(|e| same(e))?
                    .clone();
                Some((guest_cover(side, &entry)?, entry, l.track_id))
            }),
            Some(Session::Host(side)) => side.guests.playing.and_then(|p| {
                let entry = side
                    .host
                    .state()
                    .queue()
                    .iter()
                    .find(|e| e.id == p.entry)
                    .filter(|e| same(e))?
                    .clone();
                Some((host_cover(side, &entry)?, entry, p.track_id))
            }),
            None => None,
        }
    };
    let Some((cover, entry, track_id)) = found else {
        return;
    };
    emit_artwork_changed(app, track_id, Some(cover.display().to_string()));
    card_cover(app, &entry, &cover, track_id);
}

/// `entry` was sent to the decoder as `track_id` with the cover `sent`, and
/// its media card given: a cover that came in between, after the cover was
/// read and before the card named this track, found the card on the last
/// track and was not shown on it. Shown now.
pub(super) fn after_load(
    app: &AppHandle,
    generation: u64,
    entry: &Entry,
    sent: Option<&Path>,
    track_id: i64,
) {
    if sent.is_some() {
        return;
    }
    let now = {
        let ws = app.state::<WaveSync>();
        let inner = ws.lock();
        if inner.generation != generation {
            return;
        }
        match inner.session.as_ref() {
            Some(Session::Guest(side)) => guest_cover(side, entry),
            Some(Session::Host(side)) => host_cover(side, entry),
            None => None,
        }
    };
    if let Some(cover) = came_since(sent, now) {
        emit_artwork_changed(app, track_id, Some(cover.display().to_string()));
        card_cover(app, entry, &cover, track_id);
    }
}

/// The cover to show after a load sent with `sent`, now that the cache holds
/// `now`: only one that came meanwhile.
pub(super) fn came_since(sent: Option<&Path>, now: Option<PathBuf>) -> Option<PathBuf> {
    now.filter(|_| sent.is_none())
}
