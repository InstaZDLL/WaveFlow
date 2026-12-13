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
/// ticket for it ([`crate::remote::server_source::play_path`]); its file
/// otherwise. The load keeps the library row's id whichever it is, so the
/// history and the queue stay on that row.
///
/// May wait on the server for a ticket, a few seconds at most, and only for
/// a `server_first` track whose ticket was not minted ahead (the next track's
/// is: `next_track::prewarm_soon`).
pub(crate) async fn play_path(
    state: &crate::state::AppState,
    pool: &sqlx::SqlitePool,
    profile_id: i64,
    track: &crate::queue::QueueTrack,
) -> std::path::PathBuf {
    #[cfg(feature = "sync_v2")]
    {
        crate::remote::server_source::play_path(
            pool,
            profile_id,
            track.id,
            &track.file_path,
            |remote_id| async move {
                crate::remote::stream::ticket_url(state, profile_id, &remote_id)
                    .await
                    .ok()
            },
        )
        .await
    }
    #[cfg(not(feature = "sync_v2"))]
    {
        let _ = (state, pool, profile_id);
        track.as_path()
    }
}

#[cfg(test)]
mod album_ordering_tests;

#[cfg(test)]
mod setting_write_tests;
