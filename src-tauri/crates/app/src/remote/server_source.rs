//! Where a library track linked to the server as `server_first` plays from.
//!
//! A reconciled pair carries a playback preference. The remote queue has
//! always read it ([`super::reconciliation::preferred_local_playback`]); the
//! library did not, so a `server_first` track played from its file whenever
//! it was started from the library, the queue, the tray or a gapless hand-off.
//! Every one of those loads now asks [`play_path`] what to open.
//!
//! The answer for a server track is a locator, `wfnet://waveflow-server/
//! <profile>/<remote id>`, not a URL: the load stays an ordinary
//! `LoadAndPlay` / `SetNextTrack` of the **library row** — its id, its queue
//! source, its gain, its length — so the history, the queue, the gapless or
//! crossfade transition and an output rebuild's re-dispatch all go on as for
//! the file. The core's network opener hands the locator here ([`open`]),
//! and the stream ticket minted for it is kept beside it in memory, never in
//! the locator, which is logged.
//!
//! The server is reachable when a ticket can be minted for the track: the
//! ticket is the first request playing from it makes anyway. A mint that
//! fails plays the file, and the next minute plays files without asking
//! again, so a server that is down costs one wait, not one per track.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use sqlx::SqlitePool;
use symphonia::core::io::MediaSource;
use waveflow_core::network_locator;

/// The locator source a server stream is opened under.
pub const LOCATOR_SOURCE: &str = "waveflow-server";

/// How long a minted ticket is offered again. The server keeps one for an
/// hour by default (`stream_ticket_ttl`), and a seek late in the track
/// redeems the same one, so it is reused well inside that.
const TICKET_REUSE: Duration = Duration::from_secs(30 * 60);

/// How long after a mint failed the server is taken as unreachable.
const UNREACHABLE_FOR: Duration = Duration::from_secs(60);

/// How long a mint is waited for before the file plays instead. A step can
/// be waiting on it under the engine's publish lock.
const MINT_TIMEOUT: Duration = Duration::from_secs(4);

/// How many tickets are kept: the track playing, the next one, and the few a
/// user skips through.
const MAX_ROUTES: usize = 32;

struct Route {
    url: String,
    minted: Instant,
}

#[derive(Default)]
struct Registry {
    /// By locator.
    routes: HashMap<String, Route>,
    /// By profile: when its server last failed a mint.
    unreachable: HashMap<i64, Instant>,
}

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// The locator `remote_id` of `profile_id`'s server plays under. `None` for an
/// identifier a locator cannot hold (a `..` segment, a backslash).
pub fn locator(profile_id: i64, remote_id: &str) -> Option<String> {
    network_locator::build(LOCATOR_SOURCE, &format!("{profile_id}/{remote_id}"))
}

/// What a load of a library track should open, before any network.
#[derive(Debug, PartialEq)]
enum Plan {
    /// The file: no `server_first` link, offline, or the server just failed.
    File,
    /// The server, under a ticket already in hand.
    Server(String),
    /// The server, once a ticket is minted for `remote_id`.
    Mint { remote_id: String, locator: String },
}

async fn plan(pool: &SqlitePool, profile_id: i64, track_id: i64, file_path: &str) -> Plan {
    // A track on a share has its own transport, and a DSD file its own
    // decoder, which a stream from the server never reaches.
    if network_locator::is_locator(file_path) || is_dsd(file_path) || crate::offline::is_offline() {
        return Plan::File;
    }
    let remote_id = match super::reconciliation::server_first_remote_track(pool, track_id).await {
        Ok(Some(remote_id)) => remote_id,
        Ok(None) => return Plan::File,
        Err(err) => {
            tracing::warn!(%err, track_id, "server-first lookup failed; playing the file");
            return Plan::File;
        }
    };
    let Some(locator) = locator(profile_id, &remote_id) else {
        return Plan::File;
    };
    let now = Instant::now();
    let registry = registry();
    if let Some(route) = registry.routes.get(&locator) {
        if now.duration_since(route.minted) < TICKET_REUSE {
            return Plan::Server(locator);
        }
    }
    if registry
        .unreachable
        .get(&profile_id)
        .is_some_and(|at| now.duration_since(*at) < UNREACHABLE_FOR)
    {
        return Plan::File;
    }
    Plan::Mint { remote_id, locator }
}

fn is_dsd(file_path: &str) -> bool {
    std::path::Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dsf") || ext.eq_ignore_ascii_case("dff"))
}

/// What a load of the library track `track_id` (stored at `file_path`) opens:
/// the locator of its server copy when the pair is `server_first`, offline
/// mode is off and `mint` returns a stream URL for the server track; the file
/// otherwise.
///
/// `mint` is asked only when no ticket for the track is in hand, and not for
/// a minute after one failed; it is given [`MINT_TIMEOUT`].
pub async fn play_path<M, F>(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
    mint: M,
) -> PathBuf
where
    M: FnOnce(String) -> F,
    F: Future<Output = Option<String>>,
{
    let (remote_id, locator) = match plan(pool, profile_id, track_id, file_path).await {
        Plan::File => return PathBuf::from(file_path),
        Plan::Server(locator) => return PathBuf::from(locator),
        Plan::Mint { remote_id, locator } => (remote_id, locator),
    };
    let url = tokio::time::timeout(MINT_TIMEOUT, mint(remote_id))
        .await
        .ok()
        .flatten();
    // Offline mode switched on while the ticket was on its way: the stream
    // would be refused at its open, the file is right here.
    if crate::offline::is_offline() {
        return PathBuf::from(file_path);
    }
    let mut registry = registry();
    match url {
        Some(url) => {
            registry.unreachable.remove(&profile_id);
            keep(&mut registry, locator.clone(), url);
            PathBuf::from(locator)
        }
        None => {
            tracing::warn!(
                track_id,
                "server-first track: no stream ticket; playing the file"
            );
            registry.unreachable.insert(profile_id, Instant::now());
            PathBuf::from(file_path)
        }
    }
}

/// [`play_path`] without the network: `None` when the answer needs a ticket
/// that is not in hand yet. For the next track, which is offered under the
/// engine's publish lock and opened by the decoder with a second of audio
/// queued; [`prepare`] mints it ahead.
pub async fn ready_path(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
) -> Option<PathBuf> {
    match plan(pool, profile_id, track_id, file_path).await {
        Plan::File => Some(PathBuf::from(file_path)),
        Plan::Server(locator) => Some(PathBuf::from(locator)),
        Plan::Mint { .. } => None,
    }
}

/// Mint the ticket [`ready_path`] would need for this track, if any. `true`
/// when a mint was asked — whatever it answered, the next [`ready_path`] has
/// its answer without the network.
pub async fn prepare<M, F>(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
    mint: M,
) -> bool
where
    M: FnOnce(String) -> F,
    F: Future<Output = Option<String>>,
{
    if !matches!(
        plan(pool, profile_id, track_id, file_path).await,
        Plan::Mint { .. }
    ) {
        return false;
    }
    play_path(pool, profile_id, track_id, file_path, mint).await;
    true
}

fn keep(registry: &mut Registry, locator: String, url: String) {
    let now = Instant::now();
    // Expired tickets go first; past the cap, the oldest of the rest.
    registry
        .routes
        .retain(|_, route| now.duration_since(route.minted) < TICKET_REUSE);
    while registry.routes.len() >= MAX_ROUTES {
        let Some(oldest) = registry
            .routes
            .iter()
            .min_by_key(|(_, route)| route.minted)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        registry.routes.remove(&oldest);
    }
    registry.routes.insert(locator, Route { url, minted: now });
}

/// Open the stream a locator of [`LOCATOR_SOURCE`] names, for the decoder: a
/// range-capable read of the server's copy, under the ticket [`play_path`]
/// minted for it.
pub fn open(locator: &str) -> Result<Box<dyn MediaSource>, String> {
    if crate::offline::is_offline() {
        return Err("offline mode is enabled".into());
    }
    let url = registry()
        .routes
        .get(locator)
        .map(|route| route.url.clone())
        .ok_or_else(|| "no stream ticket for this server track".to_string())?;
    crate::audio::http_source::HttpMediaSource::open_seekable(&url)
        .map(|source| Box::new(source) as Box<dyn MediaSource>)
}

#[cfg(test)]
mod tests;
