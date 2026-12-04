//! Saying what a session's entry is, where the player says what plays: the
//! player bar and the other windows (`player:radio-metadata`, then
//! `player:artwork-changed` when its cover comes), and the system's media
//! card.
//!
//! The decoder announces an entry it loads. One it went on to by itself (a
//! change without a gap or faded, lot 5) is announced here, and so is a cover
//! that came after its entry started.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use tauri::{AppHandle, Manager};
use waveflow_core::wavesync::Entry;

use crate::audio::events::{emit_artwork_changed, emit_radio_metadata, RadioMetadataPayload};
use crate::audio::AudioEngine;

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

/// The cover the host shows for a guest's `entry` it plays.
pub(super) fn host_cover(side: &HostSide, entry: &Entry) -> Option<PathBuf> {
    side.covers.path(entry).map(Path::to_path_buf)
}

/// Tell the system's media card what plays.
pub(super) fn media_card(app: &AppHandle, entry: &Entry, cover: Option<&Path>) {
    if let Some(controls) = app.try_state::<crate::media_controls::MediaControlsHandle>() {
        controls.update_metadata(
            entry.title.clone(),
            artists(entry),
            entry.album.clone(),
            cover.map(|p| p.display().to_string()),
            i64::try_from(entry.duration_ms).unwrap_or(i64::MAX),
        );
    }
}

/// `entry`'s cover, come after the card was given the entry: shown only
/// while the card still shows it.
fn card_cover(app: &AppHandle, entry: &Entry, cover: &Path) {
    if let Some(controls) = app.try_state::<crate::media_controls::MediaControlsHandle>() {
        controls.update_cover(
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
    media_card(app, entry, cover.as_deref());
}

/// The cover of `came` came: shown at once if the entry playing here has
/// it. Entries of one owner share a cover (an album's tracks), so the one
/// playing may not be the one it was asked for.
pub(super) fn cover_came(app: &AppHandle, generation: u64, came: &Entry) {
    let Some(engine) = app.try_state::<Arc<AudioEngine>>() else {
        return;
    };
    let playing = engine.shared().current_track_id.load(Ordering::Acquire);
    let same = |entry: &Entry| entry.owner == came.owner && entry.cover == came.cover;
    let ws = app.state::<WaveSync>();
    let found = {
        let inner = ws.lock();
        if inner.generation != generation {
            return;
        }
        match inner.session.as_ref() {
            Some(Session::Guest(side)) => side
                .follow
                .loaded
                .filter(|l| l.track_id == playing)
                .and_then(|l| {
                    let replica = side.replica.as_ref()?;
                    replica
                        .state()
                        .queue()
                        .iter()
                        .find(|e| e.id == l.entry)
                        .cloned()
                })
                .filter(|entry| same(entry))
                .and_then(|entry| Some((guest_cover(side, &entry)?, entry))),
            Some(Session::Host(side)) => side
                .guests
                .playing
                .filter(|p| p.track_id == playing)
                .and_then(|p| {
                    side.host
                        .state()
                        .queue()
                        .iter()
                        .find(|e| e.id == p.entry)
                        .cloned()
                })
                .filter(|entry| same(entry))
                .and_then(|entry| Some((host_cover(side, &entry)?, entry))),
            None => None,
        }
    };
    let Some((cover, entry)) = found else {
        return;
    };
    emit_artwork_changed(app, playing, Some(cover.display().to_string()));
    card_cover(app, &entry, &cover);
}
