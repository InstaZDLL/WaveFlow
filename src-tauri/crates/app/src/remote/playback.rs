//! Driving the engine from a remote play queue (RFC-005).
//!
//! The queue itself — its entries and cursor — lives in
//! [`crate::remote_playback`], which is plain in-memory data compiled into
//! every build. This module is the `sync_v2`-gated half: it fills that
//! queue from the projection, selects a confirmed local reconciliation link
//! when requested, and otherwise mints a stream ticket for the current entry.
//!
//! Advancing is safe to do here because it runs entirely in the async
//! layer — both the manual next/previous seams and the auto-advance on
//! end query the SQLite pool already, so minting a ticket (one HTTP
//! round-trip) at advance time adds no work to the real-time callback.
//!
//! ## Whose turn it is
//!
//! That round-trip is also the window a newer pick lands in, and the lock that
//! orders every other producer cannot be held across it: it would park every
//! surface for the length of a network call. So a move takes the publish lock
//! twice. Once to claim its turn and move the cursor, then, only if the request
//! failed, to undo what it did, unless something newer has taken over: then
//! that is what the person can hear. A start and a jump leave things as they
//! found them. A step has nothing to go back to and stops the player.
//!
//! Both are under the lock because a local producer claims and sends its load
//! as one move. Deciding outside it could read "nothing newer", let that move
//! happen, and then send a `Stop` that lands after its load.

use crate::audio::replay_gain::TrackGain;
use std::future::Future;
use std::sync::Arc;

use sqlx::Row;
use tauri::{AppHandle, Manager};

use crate::{
    audio::{
        engine::{AudioCmd, LoadIntent, Turns},
        AudioEngine,
    },
    error::AppResult,
    external_playback::{ExternalEntry, ExternalPlayback},
    podcast::playback::{EpisodeEntry, PodcastPlayback},
    queue::{Direction, RepeatMode},
    remote_playback::{DetachedQueue, RemoteEntry, RemotePlayback, RemoteQueue},
    state::AppState,
};

/// Install `entries` as the remote queue and start playing at `start_index`.
/// The shared tail of every "start a remote session" path.
///
/// `intent` comes from the caller, not from here (#622): both callers read
/// the entries out of SQLite first — `play_track_ids` one query per track —
/// and an intent claimed at the end of that would outrank a local track the
/// user picked while it ran, then discard their pick.
pub async fn play_entries(
    app: &AppHandle,
    entries: Vec<RemoteEntry>,
    start_index: usize,
    intent: LoadIntent,
) -> AppResult<()> {
    play_entries_from(app, entries, start_index, 0, intent).await
}

async fn play_entries_from(
    app: &AppHandle,
    entries: Vec<RemoteEntry>,
    start_index: usize,
    position_ms: u64,
    intent: LoadIntent,
) -> AppResult<()> {
    crate::wavesync::refuse_own_playback(app)?;
    if entries.is_empty() {
        return Err(crate::error::AppError::Other("no tracks to play".into()));
    }
    let index = start_index.min(entries.len() - 1);
    let state = app.state::<AppState>();
    let engine = app.state::<Arc<AudioEngine>>();

    // Installing a session is not a neutral act: while one is active it
    // takes over next / previous and end-of-track for every surface. The
    // module's contract is that a session the user has moved on from can
    // never drive the next advance — `emit_track_changed` clears it the
    // instant a library track becomes current. A preparation that finishes
    // after that clear would put the abandoned session back on top of it,
    // and a superseded intent says that is exactly what this one is (#622).
    // Nothing has been mutated yet, so giving up here is total.
    //
    // The publish lock covers the install and not what follows, unlike every
    // local producer (#632): that is an HTTP round-trip to mint a ticket, and
    // holding the lock across it would park every other surface for the
    // length of a network call. This path arbitrates by rolling back
    // instead — see `settle_start`.
    let (revision, before) = {
        let _publish = engine.lock_publish().await;
        if !engine.claim_dispatch(intent) {
            tracing::debug!("remote session superseded before it started; not installing it");
            return Ok(());
        }
        let before = SessionsBefore {
            remote: state.remote_playback.queue(),
            files: state.external_playback.queue(),
            episodes: state.podcast_playback.queue(),
        };
        // One detached queue at a time: the remote one now drives next /
        // previous, not files played without importing them, nor episodes.
        state.external_playback.clear();
        state.podcast_playback.clear();
        let revision = state.remote_playback.set(RemoteQueue { entries, index });
        (revision, before)
    };
    let played = play_current(app, intent, position_ms).await;
    let _publish = engine.lock_publish().await;
    settle_start(
        &state.remote_playback,
        &state.external_playback,
        &state.podcast_playback,
        revision,
        engine.load_intent_superseded(intent),
        before,
        played,
    )
}

/// The queues a start replaced, for when it turns out it could not play.
struct SessionsBefore {
    remote: Option<RemoteQueue>,
    files: Option<DetachedQueue<ExternalEntry>>,
    episodes: Option<DetachedQueue<EpisodeEntry>>,
}

/// What a start leaves behind once its first load is settled.
///
/// The claim in [`play_entries`] cannot cover `play_current` itself: minting a
/// ticket is an HTTP round-trip, and a local pick landing during it leaves the
/// session installed over a track it never played. Undo it — but only the
/// session as we installed it: the revision no longer matches once someone else
/// has installed another, or the user has navigated inside this one, and either
/// of those is the queue they can now hear.
///
/// A failed start, with nothing newer, puts back the queues it replaced. What
/// they were driving is still playing, and left installed, a queue nothing plays
/// from would take over Next.
fn settle_start(
    remote: &RemotePlayback,
    files: &ExternalPlayback,
    episodes: &PodcastPlayback,
    revision: u64,
    overtaken: bool,
    before: SessionsBefore,
    played: AppResult<()>,
) -> AppResult<()> {
    if overtaken {
        if remote.clear_if(revision) {
            tracing::debug!("remote session superseded while starting; rolled it back");
        }
    } else if played.is_err() && remote.restore_if(revision, before.remote) {
        tracing::debug!("remote session could not start; put back what it replaced");
        if let Some(queue) = before.files {
            files.set(queue);
        }
        if let Some(queue) = before.episodes {
            episodes.set(queue);
            // The position of the episode still playing is saved again: the
            // watcher went to sleep when the start cleared its session.
            crate::podcast::playback::notify_session_started();
        }
    }
    played
}

/// Start playing a projected remote playlist from `start_index`, filling
/// the remote queue from the projection so subsequent tracks auto-advance.
pub async fn start(app: &AppHandle, playlist_id: &str, start_index: usize) -> AppResult<()> {
    let state = app.state::<AppState>();
    // Before the projection read below (#622). Its Tauri command is a
    // one-line wrapper with no await of its own, so this is the click.
    let intent = app.state::<Arc<AudioEngine>>().next_load_intent();
    let entries = {
        let pool = state.require_profile_pool().await?;
        let mut conn = pool.acquire().await?;
        crate::remote::read::playlist_tracks(&mut conn, playlist_id)
            .await?
            .into_iter()
            .map(|t| RemoteEntry {
                id: t.id,
                title: t.title,
                artist: t.artist,
                artist_id: t.artist_id,
                artwork_hash: t.artwork_hash,
                duration_ms: t.duration_ms,
            })
            .collect::<Vec<_>>()
    };
    play_entries(app, entries, start_index, intent).await
}

/// Start a remote session from an explicit list of track ids, reading each
/// one's display metadata from the `remote_track` cache. Backs "play this
/// album": its tracks were cached when the album was fetched, so titles and
/// covers are already on hand; an uncached id still plays by ticket, just
/// without a label until a later fetch.
pub async fn play_track_ids(
    app: &AppHandle,
    track_ids: &[String],
    start_index: usize,
) -> AppResult<()> {
    let state = app.state::<AppState>();
    // Before the loop below, which is one query per track id — a whole
    // album's worth of round-trips for a local pick to land in (#622).
    let intent = app.state::<Arc<AudioEngine>>().next_load_intent();
    let entries = {
        let pool = state.require_profile_pool().await?;
        let mut conn = pool.acquire().await?;
        let mut entries = Vec::with_capacity(track_ids.len());
        for id in track_ids {
            let row = sqlx::query(
                "SELECT title, artist, artist_id, artwork_hash, duration_ms
                   FROM remote_track WHERE remote_id = ?",
            )
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
            let (title, artist, artist_id, artwork_hash, duration_ms) = match row {
                Some(r) => (
                    // The cache stores an empty title for a bare id; treat
                    // that as "unknown" rather than a blank label.
                    r.try_get::<String, _>("title")
                        .ok()
                        .filter(|s| !s.is_empty()),
                    r.try_get("artist").ok().flatten(),
                    r.try_get("artist_id").ok().flatten(),
                    r.try_get("artwork_hash").ok().flatten(),
                    r.try_get("duration_ms").ok(),
                ),
                None => (None, None, None, None, None),
            };
            entries.push(RemoteEntry {
                id: id.clone(),
                title,
                artist,
                artist_id,
                artwork_hash,
                duration_ms,
            });
        }
        entries
    };
    play_entries(app, entries, start_index, intent).await
}

pub(crate) async fn resume_shared(app: &AppHandle) -> AppResult<()> {
    let state = app.state::<AppState>();
    let intent = app.state::<Arc<AudioEngine>>().next_load_intent();
    let (_, profile) = state.require_profile_snapshot().await?;
    let client = super::client::RemoteClient::try_build_for(&state, profile)
        .await?
        .ok_or_else(|| crate::error::AppError::Other("Sign in to a WaveFlow server.".into()))?;
    let saved: Option<super::dto::QueueItem> = client
        .send_json(client.get("/api/v2/queue"))
        .await
        .map_err(|error| crate::error::AppError::Other(error.to_string()))?;
    let saved = saved
        .filter(|queue| !queue.songs.is_empty())
        .ok_or_else(|| crate::error::AppError::Other("There is no saved server queue.".into()))?;
    let current = saved.current.as_ref().and_then(|id| {
        saved
            .current_index
            .filter(|&index| saved.songs.get(index).is_some_and(|song| song.id == *id))
            .or_else(|| saved.songs.iter().position(|song| song.id == *id))
    });
    let index = current.unwrap_or(0);
    let duration = saved.songs[index]
        .duration_ms
        .filter(|duration| *duration > 0);
    let position =
        if current.is_some() && duration.is_none_or(|duration| saved.position_ms < duration) {
            saved.position_ms.max(0) as u64
        } else {
            0
        };
    let entries = saved
        .songs
        .into_iter()
        .map(|song| RemoteEntry {
            id: song.id,
            title: song.title,
            artist: song.artist,
            artist_id: song.artist_id,
            artwork_hash: song.artwork_hash,
            duration_ms: song.duration_ms,
        })
        .collect();
    // The HTTP read may have spanned a profile switch.
    if state.require_profile_snapshot().await?.1 != profile {
        return Err(crate::error::AppError::Other(
            "The active profile changed.".into(),
        ));
    }
    play_entries_from(app, entries, index, position, intent).await
}

pub(crate) async fn publish_shared(app: &AppHandle) -> AppResult<()> {
    use std::sync::atomic::Ordering::Acquire;

    let state = app.state::<AppState>();
    let engine = app.state::<Arc<AudioEngine>>();
    let (_, profile) = state.require_profile_snapshot().await?;
    let snapshot = {
        let _publish = engine.lock_publish().await;
        let shared = engine.shared();
        let loaded = shared.last_load().filter(|load| {
            load.track_id < 0
                && load.track_id == shared.current_track_id.load(Acquire)
                && !engine.load_intent_superseded(load.intent)
        });
        let (entries, index) = state
            .remote_playback
            .snapshot()
            .filter(|_| loaded.is_some())
            .ok_or_else(|| {
                crate::error::AppError::Other("Start playing a server track first.".into())
            })?;
        serde_json::json!({
            "track_ids": entries.iter().map(|entry| &entry.id).collect::<Vec<_>>(),
            "current": entries[index].id,
            "current_index": index,
            "position_ms": engine.position_ms(),
            "client": "WaveFlow Desktop",
        })
    };
    let client = super::client::RemoteClient::try_build_for(&state, profile)
        .await?
        .ok_or_else(|| crate::error::AppError::Other("Sign in to a WaveFlow server.".into()))?;
    client
        .send_ok(
            client
                .mutate(
                    reqwest::Method::PUT,
                    "/api/v2/queue",
                    &uuid::Uuid::new_v4().to_string(),
                )
                .json(&snapshot),
        )
        .await
        .map_err(|error| crate::error::AppError::Other(error.to_string()))
}

/// Move the cursor to an absolute position and play it. Backs the queue
/// panel's click-to-jump on a remote session. A jump that cannot play changes
/// nothing: what was playing goes on, and the cursor goes back to it.
pub async fn jump_to(app: &AppHandle, index: usize) -> AppResult<()> {
    crate::wavesync::refuse_own_playback(app)?;
    let state = app.state::<AppState>();
    let engine = app.state::<Arc<AudioEngine>>();
    let intent = engine.next_load_intent();
    jump_and_play(
        &**engine,
        &state.remote_playback,
        index,
        intent,
        play_current(app, intent, 0),
    )
    .await
}

async fn jump_and_play<E: Turns>(
    engine: &E,
    session: &RemotePlayback,
    index: usize,
    intent: LoadIntent,
    play: impl Future<Output = AppResult<()>>,
) -> AppResult<()> {
    let from = {
        let _publish = engine.lock_publish().await;
        // Looked at before the claim: a claim with no load behind it would
        // have the decoder drop an older load still on its way.
        let Some(from) = session.cursor() else {
            return Ok(());
        };
        // Claimed even though a click is as new as it gets: a step still
        // waiting on its ticket has to see that it was overtaken.
        if !engine.claim_dispatch(intent) || session.seek_to(index).is_none() {
            return Ok(());
        }
        from
    };
    let Err(err) = play.await else {
        return Ok(());
    };
    let _publish = engine.lock_publish().await;
    if engine.load_intent_superseded(intent) || !session.is_active() {
        tracing::debug!(%err, "remote jump overtaken before it failed");
        return Ok(());
    }
    session.seek_to(from);
    Err(err)
}

/// Step the remote cursor and play what it lands on. Returns `Ok(true)`
/// when a load was sent, `Ok(false)` when nothing new plays: the queue ran
/// off the end with repeat off (the session is already cleared, so the engine
/// is stopped), or something newer took over and this step is nobody's
/// business any more.
///
/// A failure to mint the ticket for the stepped-to entry must not strand
/// the session on a track it never played: unless something newer has taken
/// over, the engine is stopped and the session cleared before the error
/// propagates, so the next action starts clean rather than acting on a
/// phantom cursor.
///
/// `intent` comes from the caller, not from here (#622): a Next claims it
/// when the key is pressed and the auto-advance when the track ended, both
/// of which are earlier than this call and are what has to be ordered.
pub async fn advance(app: &AppHandle, direction: Direction, intent: LoadIntent) -> AppResult<bool> {
    let state = app.state::<AppState>();
    let repeat = {
        let pool = state.require_profile_pool().await?;
        crate::queue::read_repeat_mode(&pool).await
    };
    let engine = app.state::<Arc<AudioEngine>>();
    step_and_play(
        &**engine,
        &state.remote_playback,
        direction,
        repeat,
        intent,
        play_current(app, intent, 0),
    )
    .await
}

async fn step_and_play<E: Turns>(
    engine: &E,
    session: &RemotePlayback,
    direction: Direction,
    repeat: RepeatMode,
    intent: LoadIntent,
    play: impl Future<Output = AppResult<()>>,
) -> AppResult<bool> {
    {
        let _publish = engine.lock_publish().await;
        // A step overtaken by a newer pick moves nothing (#632), and neither
        // of these is a queue that ran out: `step` cannot tell, and running
        // out is what stops the player. In this order: a claim with no load
        // behind it would have the decoder drop an older load still on its way.
        if !session.is_active() || !engine.claim_dispatch(intent) {
            return Ok(false);
        }
        if session.step(direction, repeat).is_none() {
            engine.stop();
            return Ok(false);
        }
    }
    match play.await {
        Ok(()) => Ok(true),
        Err(err) if give_up(engine, session, intent).await => Err(err),
        Err(err) => {
            tracing::debug!(%err, "remote step overtaken before it failed");
            Ok(false)
        }
    }
}

/// A step whose load could not be prepared stops the player and drops the
/// session, unless something newer has taken over meanwhile. `true` when it was
/// still this step's to give up.
///
/// The session being gone counts as well as the intent: a profile switch and
/// the hand-off of a crossfade drop it without claiming anything first.
async fn give_up<E: Turns>(engine: &E, session: &RemotePlayback, intent: LoadIntent) -> bool {
    let _publish = engine.lock_publish().await;
    if engine.load_intent_superseded(intent) || !session.is_active() {
        return false;
    }
    engine.stop();
    session.clear();
    true
}

/// Prefer a confirmed local reconciliation link for the entry under the
/// cursor, otherwise mint a server ticket. Local playback keeps the negative
/// remote sentinel and metadata path, so queue controls and auto-advance stay
/// remote. When online, a best-effort ticket accompanies the local command as
/// a decoder-level fallback if the file disappears or fails to decode.
async fn play_current(app: &AppHandle, intent: LoadIntent, start_ms: u64) -> AppResult<()> {
    let state = app.state::<AppState>();
    let Some(entry) = state.remote_playback.current() else {
        return Ok(());
    };

    // Reuse the negative sentinel id space radio uses: no library row, and
    // a fresh id per load so overlays can tell back-to-back tracks apart.
    let track_id = crate::commands::player::next_radio_track_id();

    let engine = app.state::<Arc<AudioEngine>>();
    // Pool and profile id together, once: everything below — the reconciled
    // local file, the transcode preference, the cache directory — belongs to
    // the same profile, and resolving them separately across awaits is what
    // lets a switch mix two of them.
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    if let Some(local) =
        crate::remote::reconciliation::preferred_local_playback(&pool, &entry.id).await?
    {
        let replay_gain = crate::commands::player::fetch_replay_gain(&pool, local.track_id).await;
        let fallback_url = if crate::offline::is_offline() {
            None
        } else {
            match crate::remote::stream::ticket_url(&state, profile_id, &entry.id).await {
                Ok(url) => Some(url),
                Err(_) => {
                    tracing::warn!("remote local playback has no server fallback ticket");
                    None
                }
            }
        };
        engine.send(AudioCmd::LoadRemoteFileAndPlay {
            origin: crate::audio::engine::DetachedOrigin::Remote,
            intent,
            path: local.path,
            start_ms,
            track_id,
            duration_ms: local.duration_ms,
            title: entry.title.clone(),
            artist: entry.artist.clone(),
            artwork_url: None,
            fallback_url,
            // The user's own library file. Ours to play, never ours to delete.
            discard_on_failure: false,
            replay_gain,
        })?;
        return Ok(());
    }

    // Name the cache entry before deciding anything: the key is what the
    // request would ask for, and the same triple answers both "is it already
    // here" and "where do the bytes go if it is not".
    // The same profile that the pool above belongs to. Re-resolving it here
    // would read whichever profile is active *after* the awaits that came in
    // between, and a switch landing there would file this track's bytes under
    // another profile's cache.
    let cache_dir = state.paths.profile_remote_stream_dir(profile_id);
    let preference = crate::remote::stream::preference(&pool).await;
    let (format_key, extension) = cached_format(&pool, &entry.id, preference).await;
    let cache_name = crate::audio::stream_cache::file_name(
        &entry.id,
        format_key,
        preference.bitrate,
        &extension,
    );

    // An offline copy outranks the cache: it holds the original bytes, it was
    // kept on purpose, and no eviction can take it away mid-album.
    {
        let mut conn = pool.acquire().await?;
        if let Some(path) = crate::remote::download::lookup(&mut conn, &entry.id).await {
            drop(conn);
            engine.send(AudioCmd::LoadRemoteFileAndPlay {
                origin: crate::audio::engine::DetachedOrigin::Remote,
                intent,
                path,
                start_ms,
                track_id,
                duration_ms: entry.duration_ms.unwrap_or(0).max(0) as u64,
                title: entry.title.clone(),
                artist: entry.artist.clone(),
                artwork_url: None,
                // No ticket: a download is meant to play without the network,
                // and minting one would defeat the reason it was kept.
                fallback_url: None,
                // Kept deliberately. Unlike a cache entry, it is not ours to
                // throw away because a codec tripped — the owner decides.
                discard_on_failure: false,
                replay_gain: TrackGain::default(),
            })?;
            return Ok(());
        }
    }

    if let Some(path) = crate::audio::stream_cache::lookup(&cache_dir, &cache_name) {
        // A ticket is still minted, and it is cheap: a small JSON round-trip,
        // not the audio body the cache just saved. It buys the decoder its
        // existing repair path, so a cache entry that will not decode falls
        // back to the server once instead of failing this track forever.
        // Offline it simply fails, and the cached file plays alone — which is
        // the whole point of having it.
        let fallback_url = if crate::offline::is_offline() {
            None
        } else {
            crate::remote::stream::ticket_url(&state, profile_id, &entry.id)
                .await
                .ok()
        };
        engine.send(AudioCmd::LoadRemoteFileAndPlay {
            origin: crate::audio::engine::DetachedOrigin::Remote,
            intent,
            path,
            start_ms,
            track_id,
            // Zero when the projection has no duration yet: the decoder
            // reads the real one out of the file it is about to open, which
            // a cached entry is.
            duration_ms: entry.duration_ms.unwrap_or(0).max(0) as u64,
            title: entry.title.clone(),
            artist: entry.artist.clone(),
            artwork_url: None,
            fallback_url,
            // Our own copy, and the server still has the bytes. If it will not
            // open, drop it so the next play refetches instead of paying the
            // fallback forever.
            discard_on_failure: true,
            // Nothing local knows this recording's loudness, and the server
            // does not send one — same as the streaming branch below.
            replay_gain: TrackGain::default(),
        })?;
        return Ok(());
    }

    let url = crate::remote::stream::ticket_url(&state, profile_id, &entry.id).await?;
    engine.send(AudioCmd::LoadUrlAndPlay {
        intent,
        start_ms,
        // Fill the cache from the blocks this playback was going to read
        // anyway. Nothing extra is fetched and nothing is delayed.
        cache: Some(crate::audio::stream_cache::CacheTarget {
            dir: cache_dir,
            name: cache_name,
        }),
        // A remote-queue track is finite. The running session says so too,
        // but saying it here keeps the answer with the caller that knows.
        duration_ms: entry.duration_ms.map(|ms| ms.max(0) as u64),
        seekable_file: true,
        url,
        ext_hint: None,
        track_id,
        title: entry.title.clone(),
        artist: entry.artist.clone(),
        // Cover art is Bearer-only (fetched as a data URL for the view);
        // the PlayerBar overlay path expects a plain URL, so leave it off
        // here and let the bar fall back to its placeholder.
        artwork_url: None,
        // No reconciled local file, so nothing local knows this
        // track's loudness; the server doesn't send one either.
        replay_gain: TrackGain::default(),
    })?;
    Ok(())
}

/// The key half of the format, and the extension the cached bytes carry.
///
/// A transcode always produces the codec that was asked for. The original
/// bytes are whatever the server holds, which only its `suffix` column knows —
/// and the decoder probes a file by extension, so guessing here would mean
/// caching a FLAC under a name that says MP3.
///
/// The key half stays `"raw"` in that case: what identifies the request is
/// that no transcode was asked for, not which container happened to answer.
async fn cached_format(
    pool: &sqlx::SqlitePool,
    track_id: &str,
    preference: crate::remote::stream::TranscodePreference,
) -> (&'static str, String) {
    use crate::remote::stream::TranscodeFormat;
    match preference.format {
        TranscodeFormat::Mp3 => ("mp3", "mp3".to_string()),
        TranscodeFormat::Opus => ("opus", "opus".to_string()),
        TranscodeFormat::Off => {
            let suffix = sqlx::query_scalar::<_, Option<String>>(
                "SELECT suffix FROM remote_track WHERE remote_id = ?",
            )
            .bind(track_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .flatten()
            .unwrap_or_default();
            ("raw", suffix)
        }
    }
}

#[cfg(test)]
mod tests;
