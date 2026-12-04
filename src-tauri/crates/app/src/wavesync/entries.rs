//! A guest's own tracks, as entries of the shared queue (lot 4): built from
//! the library rows, refused when they cannot be read by range, added with
//! the ordinary gestures (_Add to queue_, _Play next_) and served to the host
//! from this machine's files.

use std::path::PathBuf;

use serde::Serialize;
use sqlx::Row;
use tauri::{AppHandle, Emitter};
use waveflow_core::lan;
use waveflow_core::network_locator;
use waveflow_core::wavesync::{
    Action, Entry, EntryId, Gain, ParticipantId, Position, MAX_FILE_BYTES, MAX_UPCOMING,
};

use super::{Session, WaveSync};
use crate::error::{AppError, AppResult, ShownKind};
use crate::state::AppState;

/// Containers and codecs that a stream read by range cannot play yet
/// (RFC-010 decision 10).
const DSD: &[&str] = &["dsd", "dsf", "dff"];

/// What adding tracks did.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddOutcome {
    pub added: usize,
    /// Tracks that cannot be shared: on a network share, DSD, over the size
    /// cap, or whose file is gone.
    pub skipped: usize,
}

/// One of this machine's tracks in the shared queue: what the host asks for
/// when it reads it.
#[derive(Debug, Clone)]
pub(super) struct OwnTrack {
    pub track_id: i64,
    pub path: PathBuf,
    pub size: u64,
    /// Its modification time when it was put in the queue: a read of a file
    /// changed since is refused, whatever its size.
    pub modified: Option<std::time::SystemTime>,
    /// Its cover, which the host and the other guests ask for (lot 6).
    pub cover: Option<super::covers::OwnCover>,
}

/// The entries for `track_ids`, in order, with the track each names, and how
/// many tracks could not be shared.
async fn build(state: &AppState, track_ids: &[i64]) -> AppResult<(Vec<(Entry, OwnTrack)>, usize)> {
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    let artwork_dir = state.paths.profile_artwork_dir(profile_id);
    let mut entries = Vec::new();
    let mut skipped = 0;
    for &id in track_ids {
        // The cap is on what goes in, not on what was looked at: unshareable
        // tracks first must not hide shareable ones after them.
        if entries.len() == MAX_UPCOMING {
            skipped += 1;
            continue;
        }
        let row = sqlx::query(
            r#"
            SELECT t.title, t.file_path, t.duration_ms, t.sample_rate, t.channels,
                   t.codec, t.container,
                   t.rg_track_gain_db, t.rg_track_peak, t.rg_album_gain_db, t.rg_album_peak,
                   al.title AS album_title,
                   aw.hash AS artwork_hash, aw.format AS artwork_format,
                   (SELECT GROUP_CONCAT(name, char(31)) FROM (
                      SELECT ar2.name FROM track_artist ta2
                      JOIN artist ar2 ON ar2.id = ta2.artist_id
                      WHERE ta2.track_id = t.id
                      ORDER BY ta2.position
                   )) AS artists
            FROM track t
            LEFT JOIN album al ON al.id = t.album_id
            LEFT JOIN artwork aw ON aw.id = COALESCE(al.artwork_id, t.artwork_id)
            WHERE t.id = ? AND t.is_available = 1
            "#,
        )
        .bind(id)
        .fetch_optional(&*pool)
        .await?;
        let Some(row) = row else {
            skipped += 1;
            continue;
        };
        let path: String = row.get("file_path");
        // A track on a network share is not shared at first (decision 10);
        // nor is a file that is no longer there.
        if network_locator::is_locator(&path) {
            skipped += 1;
            continue;
        }
        // A regular file: a directory that took the indexed path's place has
        // a size too, and nothing a player can read.
        let metadata = match tokio::fs::metadata(&path).await {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => {
                skipped += 1;
                continue;
            }
        };
        let size = metadata.len();
        let extension = std::path::Path::new(&path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let codec = [
            row.get::<Option<String>, _>("codec"),
            row.get::<Option<String>, _>("container"),
            Some(extension.clone()),
        ]
        .into_iter()
        .flatten()
        .map(|c| {
            c.to_ascii_lowercase()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(16)
                .collect::<String>()
        })
        .find(|c| !c.is_empty())
        .unwrap_or_else(|| "audio".to_string());
        if size == 0
            || size > MAX_FILE_BYTES
            || DSD.contains(&codec.as_str())
            || DSD.contains(&extension.as_str())
        {
            skipped += 1;
            continue;
        }
        let artists: Option<String> = row.get("artists");
        let gain = Gain {
            track_gain_db: row
                .get::<Option<f64>, _>("rg_track_gain_db")
                .map(|v| v as f32),
            track_peak: row.get::<Option<f64>, _>("rg_track_peak").map(|v| v as f32),
            album_gain_db: row
                .get::<Option<f64>, _>("rg_album_gain_db")
                .map(|v| v as f32),
            album_peak: row.get::<Option<f64>, _>("rg_album_peak").map(|v| v as f32),
        };
        let duration_ms: i64 = row.get("duration_ms");
        let own = OwnTrack {
            track_id: id,
            path: PathBuf::from(&path),
            size,
            modified: metadata.modified().ok(),
            cover: super::covers::OwnCover::of(
                &artwork_dir,
                row.get("artwork_hash"),
                row.get("artwork_format"),
            ),
        };
        entries.push((
            Entry {
                id: EntryId::from_bytes(lan::random()),
                // Set by the host from the connection.
                owner: ParticipantId(0),
                title: row.get("title"),
                artists: artists
                    .map(|a| a.split('\u{1f}').map(str::to_string).collect())
                    .unwrap_or_default(),
                album: row.get("album_title"),
                duration_ms: duration_ms.max(0) as u64,
                codec,
                sample_rate: row
                    .get::<Option<i64>, _>("sample_rate")
                    .filter(|r| *r > 0)
                    .map_or(44_100, |r| r as u32),
                channels: row
                    .get::<Option<i64>, _>("channels")
                    .filter(|c| (1..=8).contains(c))
                    .map_or(2, |c| c as u16),
                size,
                full_hash: None,
                cover: own.cover.as_ref().map(|c| c.key.clone()),
                gain: Some(gain),
            },
            own,
        ));
    }
    Ok((entries, skipped))
}

impl WaveSync {
    /// On a guest: put `track_ids`, from this library, in the shared queue,
    /// at its end or right after what plays. `None` when this machine is no
    /// guest in a session, and the tracks go to its own queue.
    pub async fn guest_add(
        &self,
        app: &AppHandle,
        state: &AppState,
        track_ids: &[i64],
        position: Position,
    ) -> Option<AppResult<AddOutcome>> {
        let generation = {
            let inner = self.lock();
            match &inner.session {
                Some(Session::Guest(side)) if side.replica.is_some() => inner.generation,
                _ => return None,
            }
        };
        // The gesture's caller may have nowhere to show why it failed (a
        // context menu closes): the notice says it.
        Some(
            self.add_as_guest(app, state, generation, track_ids, position)
                .await
                .inspect_err(|err| super::control::notify(app, err)),
        )
    }

    async fn add_as_guest(
        &self,
        app: &AppHandle,
        state: &AppState,
        generation: u64,
        track_ids: &[i64],
        position: Position,
    ) -> AppResult<AddOutcome> {
        let (built, skipped) = build(state, track_ids).await?;
        if built.is_empty() {
            return Err(AppError::shown(
                ShownKind::WavesyncNotShareable,
                "None of these tracks can be shared.",
            ));
        }
        let added = built.len();
        let entries: Vec<Entry> = built.iter().map(|(entry, _)| entry.clone()).collect();
        let ids: Vec<EntryId> = entries.iter().map(|e| e.id).collect();
        // Known as this machine's before the request: the host reads them as
        // soon as it has them, before its answer arrives.
        self.with_guest(generation, |side| {
            for (entry, own) in &built {
                if side.own.insert(entry.id, own.clone()).is_none() {
                    side.own_order.push_back(entry.id);
                }
            }
            side.pending_own.extend(ids.iter().copied());
        })
        .ok_or_else(no_session)?;
        let answered = self
            .request(generation, Action::Add { entries, position })
            .await;
        self.with_guest(generation, |side| {
            match &answered {
                // Applied, or no answer in time (the host may still apply
                // it): pending until the host's queue shows them.
                Ok(_) => {}
                Err(_) => ids.iter().for_each(|id| {
                    side.pending_own.remove(id);
                    side.own.remove(id);
                }),
            }
        });
        if !answered? {
            return Err(AppError::shown(
                ShownKind::WavesyncNoAnswer,
                "The host did not answer.",
            ));
        }
        let outcome = AddOutcome { added, skipped };
        let _ = app.emit(ADDED_EVENT, outcome);
        tracing::info!(added, skipped, "wavesync: tracks added to the shared queue");
        Ok(outcome)
    }

    /// Take a guest's track out of the shared queue: on a guest, one of its
    /// own; on the host, any guest's.
    pub async fn remove(&self, app: &AppHandle, entry: &str) -> AppResult<()> {
        let entry: EntryId = entry.parse().map_err(|_| entry_gone())?;
        let (generation, hosting) = {
            let inner = self.lock();
            match inner.session {
                Some(Session::Host(_)) => (inner.generation, true),
                Some(Session::Guest(_)) => (inner.generation, false),
                None => return Err(no_session()),
            }
        };
        if hosting {
            let playing = self
                .with_host(generation, |side| {
                    let me = side.host.host_id();
                    side.remove_guest_track(me, entry)
                })
                .ok_or_else(no_session)?
                .map_err(super::refusal_error)?;
            if playing {
                // What plays left the queue: everyone moves on.
                crate::player_actions::next(app, "wavesync").await;
            }
            self.emit(app);
            return Ok(());
        }
        let answered = self.request(generation, Action::Remove { entry }).await;
        // Taken out, as the host says: it reads the file no more, even if
        // the op that says so never comes. Refused or unanswered, the entry
        // may still be in the queue, playing, and stays served; the op
        // revokes it if the host takes it out later.
        if revokes(&answered) {
            self.with_guest(generation, |side| side.revoke_own([entry]));
        }
        let answered = answered?;
        self.emit(app);
        if !answered {
            return Err(AppError::shown(
                ShownKind::WavesyncNoAnswer,
                "The host did not answer.",
            ));
        }
        Ok(())
    }
}

/// Whether the host's answer to a removal took the entry out.
fn revokes(answered: &AppResult<bool>) -> bool {
    matches!(answered, Ok(true))
}

/// Sent with an [`AddOutcome`] when a guest's tracks reached the shared
/// queue, for the notice.
pub const ADDED_EVENT: &str = "wavesync:added";

fn entry_gone() -> AppError {
    AppError::shown(
        ShownKind::WavesyncEntryGone,
        "That track is no longer in the queue.",
    )
}

fn no_session() -> AppError {
    AppError::shown(
        ShownKind::WavesyncNoSession,
        "No WaveSync session is running.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a removal the host applied stops the serving at once: refused
    /// or unanswered, the entry may still be in the queue, even playing.
    #[test]
    fn only_an_applied_removal_revokes_at_once() {
        assert!(revokes(&Ok(true)));
        assert!(!revokes(&Ok(false)));
        assert!(!revokes(&Err(entry_gone())));
    }
}
