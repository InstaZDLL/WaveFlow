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
mod extra_outputs;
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
pub use extra_outputs::*;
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
/// that holds no lock. One that resolves under the publish lock mints ahead
/// ([`mint_ahead`]) and resolves with [`path_now`].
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

/// [`plan_path`] for the track offered to follow the one playing: a server
/// copy only once it is whole on disk, so the decoder's transition opens a
/// file ([`crate::remote::server_source::resolve_next`]).
pub(crate) async fn plan_next_path(
    pool: &sqlx::SqlitePool,
    profile_id: i64,
    track: &crate::queue::QueueTrack,
) -> PlannedPath {
    #[cfg(feature = "sync_v2")]
    {
        use crate::remote::server_source::{resolve_next, Resolution};
        match resolve_next(pool, profile_id, track.id, &track.file_path).await {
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

/// What a step resolving its track under the publish lock loads, without
/// the network: the server copy under a ticket in hand ([`mint_ahead`]
/// minted it before the lock), else the file. A ticket still to mint here
/// means the queue moved between the two peeks, or the step landed on a
/// track autoplay added under the lock (the peek before it found the end
/// of the queue): the file plays this once rather than the lock waiting
/// on the server.
pub(crate) async fn path_now(
    pool: &sqlx::SqlitePool,
    profile_id: i64,
    track: &crate::queue::QueueTrack,
) -> std::path::PathBuf {
    plan_path(pool, profile_id, track)
        .await
        .ready()
        .unwrap_or_else(|| {
            tracing::debug!(
                track_id = track.id,
                "server-first track: no ticket in hand under the lock; playing the file"
            );
            track.as_path()
        })
}

/// Mint, holding no lock, the stream ticket of the track a step is about to
/// land on, so the step resolves it under the publish lock without the
/// network ([`path_now`]). Part of the preparation that precedes the claim
/// (#632): a mint is a round trip to the server, which no other surface
/// should wait on. `peek` is the step's own peek, which it reads again under
/// the lock.
pub(crate) async fn mint_ahead<F>(
    state: &crate::state::AppState,
    pool: &sqlx::SqlitePool,
    profile_id: i64,
    peek: F,
) where
    F: std::future::Future<
        Output = crate::error::AppResult<Option<(i64, crate::queue::QueueTrack)>>,
    >,
{
    #[cfg(feature = "sync_v2")]
    if let Ok(Some((_, track))) = peek.await {
        if let PlannedPath::Pending(pending) = plan_path(pool, profile_id, &track).await {
            mint(state, profile_id, pending).await;
        }
    }
    #[cfg(not(feature = "sync_v2"))]
    let _ = (state, pool, profile_id, peek);
}

/// What the mint keeps of its limit after the check of the transcoder's
/// room, to file the ticket it got.
#[cfg(feature = "sync_v2")]
const TRANSCODE_CHECK_MARGIN: std::time::Duration = std::time::Duration::from_millis(500);

/// Mint `pending`'s ticket on `profile_id`'s server.
#[cfg(feature = "sync_v2")]
pub(crate) async fn mint(
    state: &crate::state::AppState,
    profile_id: i64,
    pending: crate::remote::server_source::Pending,
) -> std::path::PathBuf {
    // The transcode the load was resolved under, kept with the route: read
    // again here, it could have changed in between.
    let wanted = pending.preference();
    // The check of the transcoder's room, then the naming of the copy, each
    // stop short of the mint's own limit, so a ticket in hand is kept when
    // only one of them is slow: for the original bytes, or with no copy.
    let limit = std::time::Instant::now() + crate::remote::server_source::MINT_TIMEOUT;
    let by = TicketBy {
        check: limit - TRANSCODE_CHECK_MARGIN,
        name: limit - CACHE_NAME_MARGIN,
    };
    pending
        .mint(|remote_id| async move {
            // On a task of its own, which the mint's limit does not cut
            // short: asking for a ticket can renew the session's tokens
            // first, and a renewal the server answered must be stored, or
            // the pair it replaced is all the profile has left and the user
            // signs in again. Past the limit the ticket is nobody's; the
            // renewal is still the profile's.
            match crate::netlib::app() {
                Some(app) => tauri::async_runtime::spawn(async move {
                    use tauri::Manager;
                    let state = app.state::<crate::state::AppState>();
                    ask_ticket(&state, profile_id, &remote_id, wanted, by).await
                })
                .await
                .ok()
                .flatten(),
                // No app to run it under (a test): asked here.
                None => ask_ticket(state, profile_id, &remote_id, wanted, by).await,
            }
        })
        .await
}

/// When each step after the ticket stops being waited for.
#[cfg(feature = "sync_v2")]
#[derive(Clone, Copy)]
struct TicketBy {
    check: std::time::Instant,
    name: std::time::Instant,
}

/// What the mint keeps of its limit after the naming of the copy.
#[cfg(feature = "sync_v2")]
const CACHE_NAME_MARGIN: std::time::Duration = std::time::Duration::from_millis(100);

/// A ticket for `remote_id` and where its bytes are kept.
#[cfg(feature = "sync_v2")]
async fn ask_ticket(
    state: &crate::state::AppState,
    profile_id: i64,
    remote_id: &str,
    wanted: crate::remote::stream::TranscodePreference,
    by: TicketBy,
) -> Option<crate::remote::server_source::Minted> {
    // Read before the ticket is asked for: see `CacheTarget::asked_at`.
    let asked = crate::audio::stream_cache::ClearsSeen::of(
        &state.paths.profile_remote_stream_dir(profile_id),
    );
    let url =
        crate::remote::stream::ticket_url_as(state, profile_id, remote_id, wanted, Some(by.check))
            .await
            .ok()?;
    // The copy is optional: a name that is not worked out in time (a
    // database read that waits) leaves the ticket, which plays uncached.
    let left = by.name.saturating_duration_since(std::time::Instant::now());
    let cache = tokio::time::timeout(
        left,
        crate::remote::playback::stream_cache_target(state, profile_id, remote_id, &url),
    )
    .await
    .ok()
    .flatten()
    .map(|cache| cache.asked_at(asked));
    Some(crate::remote::server_source::Minted { url, cache })
}

#[cfg(test)]
mod album_ordering_tests;

#[cfg(test)]
mod setting_write_tests;
