//! Tauri command handlers for the audio player.
//!
//! These are thin wrappers: they validate the arguments, send an
//! [`AudioCmd`] on the engine's command channel, and optionally read
//! lock-free state from [`SharedPlayback`] for the "get state" style
//! queries. They never touch the decoder thread directly.
//!
//! Queue-dependent commands (`player_play_tracks`, `player_next`,
//! `player_previous`) fill the persistent `queue_item` table via the
//! [`crate::queue`] module and then self-send a `LoadAndPlay` to the
//! decoder thread.

use crate::{analysis::ANALYSIS_VERSION, audio::replay_gain::TrackGain};

mod announce;
mod eq;
mod external;
mod output;
mod payload;
mod play;
mod radio;
mod settings;
mod shuffle;
mod snapshot;
mod sound;
mod transport;

pub(crate) use announce::*;
pub use eq::*;
pub use external::*;
pub use output::*;
pub use payload::*;
pub use play::*;
pub use radio::*;
pub(crate) use settings::*;
pub use shuffle::*;
pub use snapshot::*;
pub use sound::*;
pub use transport::*;

/// Look up what is known about a track's loudness, from both sources
/// at once: the ReplayGain the file carries in its own tags (read by
/// the scanner into `track`) and what our analysis pass measured
/// (`track_analysis`). The tag wins where both exist — see
/// [`TrackGain::prefer_tag`].
///
/// An empty result means "leave the signal untouched", which is the
/// safe default and what a failed lookup returns too.
///
/// Called at every `LoadAndPlay` / `SetNextTrack` dispatch site so the
/// decoder thread never has to reach into SQLite from the audio path.
pub(crate) async fn fetch_replay_gain(pool: &sqlx::SqlitePool, track_id: i64) -> TrackGain {
    #[allow(clippy::type_complexity)]
    let row = sqlx::query_as::<
        _,
        (
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<i64>,
        ),
    >(
        // The album pair has no analysis counterpart to join against:
        // our pass measures one track at a time, so album gain is
        // whatever a tagger wrote into the file, or nothing.
        "SELECT t.rg_track_gain_db, t.rg_track_peak,
                t.rg_album_gain_db, t.rg_album_peak,
                a.replay_gain_db, a.peak, a.analysis_version
           FROM track t
           LEFT JOIN track_analysis a ON a.track_id = t.id
          WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let Some((
        tag_gain,
        tag_peak,
        tag_album_gain,
        tag_album_peak,
        analysis_gain,
        analysis_peak,
        analysis_version,
    )) = row
    else {
        return TrackGain::default();
    };
    TrackGain::prefer_tag(
        TrackGain {
            gain_db: tag_gain,
            peak: tag_peak,
            peak_unverified: false,
            album_gain_db: tag_album_gain,
            album_peak: tag_album_peak,
        },
        TrackGain {
            gain_db: analysis_gain,
            peak: analysis_peak,
            // Anything that is not the generation we know, we cannot
            // vouch for. NULL is the case this was built for — a row
            // predating the column, whose peak came from the mono
            // downmix used before #545 and reads lower than the real
            // one. But the test is deliberately not `is_none()`: a row
            // left by a *different* version is equally unaccounted for,
            // whether older (a bump we made) or newer (a profile
            // restored from a build ahead of this one). Clipping
            // prevention then reads the peak as a lower bound rather
            // than a measurement.
            //
            // `LEFT JOIN` also yields NULL when there is no analysis row
            // at all — harmless, because `peak` is then NULL too and the
            // flag never gets read.
            peak_unverified: analysis_version != Some(ANALYSIS_VERSION),
            // Never set on this side: see the comment on the query.
            album_gain_db: None,
            album_peak: None,
        },
    )
}

/// What a `LoadAndPlay` of a library track opens: the server copy of a track
/// the user set to play `server_first`, when the server hands out a stream
/// ticket for it ([`crate::remote::server_source`]); its file otherwise. The
/// load keeps the library row's id whichever it is, so the history and the
/// queue stay on that row.
///
/// May wait on the server for a ticket, a few seconds at most: for a caller
/// that holds no lock. One that resolves under the publish lock goes through
/// [`plan_path`] and [`path_after_claim`].
pub(crate) async fn play_path(
    state: &crate::state::AppState,
    pool: &sqlx::SqlitePool,
    profile_id: i64,
    track: &crate::queue::QueueTrack,
) -> std::path::PathBuf {
    #[cfg(not(feature = "sync_v2"))]
    let _ = state;
    match plan_path(pool, profile_id, track).await {
        PlannedPath::Ready(path) => path,
        #[cfg(feature = "sync_v2")]
        PlannedPath::Pending(pending) => mint(state, profile_id, pending).await,
    }
}

/// What [`plan_path`] found without the network.
pub(crate) enum PlannedPath {
    /// What to open.
    Ready(std::path::PathBuf),
    /// The server copy, once its ticket is minted.
    #[cfg(feature = "sync_v2")]
    Pending(crate::remote::server_source::Pending),
}

impl PlannedPath {
    /// The path, when no ticket is still to mint.
    pub(crate) fn ready(self) -> Option<std::path::PathBuf> {
        match self {
            PlannedPath::Ready(path) => Some(path),
            #[cfg(feature = "sync_v2")]
            PlannedPath::Pending(_) => None,
        }
    }
}

/// [`play_path`] without the network, for a step that resolves its track
/// under the publish lock.
pub(crate) async fn plan_path(
    pool: &sqlx::SqlitePool,
    profile_id: i64,
    track: &crate::queue::QueueTrack,
) -> PlannedPath {
    #[cfg(feature = "sync_v2")]
    {
        use crate::remote::server_source::{resolve, Resolution};
        match resolve(pool, profile_id, track.id, &track.file_path).await {
            Resolution::Ready(path) => PlannedPath::Ready(path),
            Resolution::Pending(pending) => PlannedPath::Pending(pending),
        }
    }
    #[cfg(not(feature = "sync_v2"))]
    {
        let _ = (pool, profile_id);
        PlannedPath::Ready(track.as_path())
    }
}

/// The path a step that has claimed its dispatch under `publish` loads.
///
/// A ticket still to mint is minted with the lock given back, as
/// `play_tracks_with_intent` gives it back for its slow reads (#632): a
/// mint is a round trip to the server, which no other surface should wait
/// on. The lock is then taken again and the dispatch claimed again; `None`
/// when a newer load has claimed it meanwhile, and the step publishes
/// nothing more.
pub(crate) async fn path_after_claim<'a>(
    state: &crate::state::AppState,
    engine: &'a crate::audio::AudioEngine,
    publish: tokio::sync::MutexGuard<'a, ()>,
    intent: crate::audio::engine::LoadIntent,
    profile_id: i64,
    planned: PlannedPath,
) -> Option<(std::path::PathBuf, tokio::sync::MutexGuard<'a, ()>)> {
    #[cfg(not(feature = "sync_v2"))]
    let _ = (state, engine, intent, profile_id);
    match planned {
        PlannedPath::Ready(path) => Some((path, publish)),
        #[cfg(feature = "sync_v2")]
        PlannedPath::Pending(pending) => {
            drop(publish);
            let path = mint(state, profile_id, pending).await;
            let publish = engine.lock_publish().await;
            if !engine.claim_dispatch(intent) {
                tracing::debug!("step superseded while its stream ticket was minted");
                return None;
            }
            Some((path, publish))
        }
    }
}

/// Mint `pending`'s ticket on `profile_id`'s server.
#[cfg(feature = "sync_v2")]
pub(crate) async fn mint(
    state: &crate::state::AppState,
    profile_id: i64,
    pending: crate::remote::server_source::Pending,
) -> std::path::PathBuf {
    pending
        .mint(|remote_id| async move {
            crate::remote::stream::ticket_url(state, profile_id, &remote_id)
                .await
                .ok()
        })
        .await
}

#[cfg(test)]
mod album_ordering_tests;

#[cfg(test)]
mod setting_write_tests;
