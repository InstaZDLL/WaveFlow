//! Where a library track linked to the server as `server_first` plays from.
//!
//! A reconciled pair carries a playback preference. The remote queue has
//! always read it ([`super::reconciliation::preferred_local_playback`]); the
//! library did not, so a `server_first` track played from its file whenever
//! it was started from the library, the queue, the tray or a gapless hand-off.
//! Every one of those loads now asks here what to open.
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
//! The server is reachable when a ticket can be minted for the track, and
//! when the stream then opens: a mint or a first open that fails plays the
//! file, and the next minute plays the profile's files without asking again,
//! so a server that is down costs one wait, not one per track.
//!
//! Resolving asks no network ([`resolve`]); a ticket not in hand is a
//! [`Pending`] the caller mints when it holds no lock ([`Pending::mint`]).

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

/// How long after a mint or an open failed the server is taken as
/// unreachable.
const UNREACHABLE_FOR: Duration = Duration::from_secs(60);

/// How long a mint is waited for before the file plays instead.
const MINT_TIMEOUT: Duration = Duration::from_secs(4);

/// How many tickets are kept: the track playing, the next one, and the few a
/// user skips through. Only this cap evicts one, never its age: the track
/// playing is opened again from its own by an output rebuild.
const MAX_ROUTES: usize = 32;

struct Route {
    url: String,
    minted: Instant,
    profile_id: i64,
    /// The library file, opened instead when the stream does not open
    /// before it has played.
    file: PathBuf,
    /// The stream opened since the last load resolved to it. An open after
    /// that is a re-open of a track that was playing (an output rebuild, a
    /// read that failed), which this does not hand to the file.
    opened: bool,
}

#[derive(Default)]
struct Registry {
    /// By locator.
    routes: HashMap<String, Route>,
    /// By profile: when its server last failed a mint or an open.
    unreachable: HashMap<i64, Instant>,
}

impl Registry {
    fn is_unreachable(&self, profile_id: i64, now: Instant) -> bool {
        self.unreachable
            .get(&profile_id)
            .is_some_and(|at| now.duration_since(*at) < UNREACHABLE_FOR)
    }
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

/// What a load of a library track opens, as far as it is known without the
/// network.
#[derive(Debug)]
pub enum Resolution {
    /// The file, or the server under a ticket in hand.
    Ready(PathBuf),
    /// The server, once a ticket is minted.
    Pending(Pending),
}

/// A `server_first` track whose ticket is not in hand.
#[derive(Debug)]
pub struct Pending {
    profile_id: i64,
    track_id: i64,
    file: PathBuf,
    remote_id: String,
    locator: String,
}

/// The server track a library track would play from, by its link alone:
/// `None` for a track on a share, a DSD file (whose decoder a stream never
/// reaches), offline mode, or no confirmed `server_first` link.
async fn server_track(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
) -> Option<(String, String)> {
    if network_locator::is_locator(file_path) || is_dsd(file_path) || crate::offline::is_offline() {
        return None;
    }
    let remote_id = match super::reconciliation::server_first_remote_track(pool, track_id).await {
        Ok(remote_id) => remote_id?,
        Err(err) => {
            tracing::warn!(%err, track_id, "server-first lookup failed; playing the file");
            return None;
        }
    };
    let locator = locator(profile_id, &remote_id)?;
    Some((remote_id, locator))
}

fn is_dsd(file_path: &str) -> bool {
    std::path::Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dsf") || ext.eq_ignore_ascii_case("dff"))
}

/// What a load of the library track `track_id`, stored at `file_path`, opens,
/// without the network: the locator of its server copy when the pair is
/// `server_first`, offline mode is off and a ticket is in hand; a
/// [`Pending`] when the ticket is still to mint; the file otherwise, and
/// for a minute after the server failed.
pub async fn resolve(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
) -> Resolution {
    let file = PathBuf::from(file_path);
    let Some((remote_id, locator)) = server_track(pool, profile_id, track_id, file_path).await
    else {
        return Resolution::Ready(file);
    };
    let now = Instant::now();
    let mut registry = registry();
    if registry.is_unreachable(profile_id, now) {
        return Resolution::Ready(file);
    }
    if let Some(route) = registry.routes.get_mut(&locator) {
        if now.duration_since(route.minted) < TICKET_REUSE {
            // A load of its own: its first open may still hand it to the file.
            route.opened = false;
            route.file = file;
            return Resolution::Ready(PathBuf::from(locator));
        }
    }
    Resolution::Pending(Pending {
        profile_id,
        track_id,
        file,
        remote_id,
        locator,
    })
}

impl Pending {
    /// Ask `mint` for the stream URL, [`MINT_TIMEOUT`] at most: the locator
    /// once it answers, the file when it does not, or when offline mode was
    /// switched on meanwhile.
    pub async fn mint<M, F>(self, mint: M) -> PathBuf
    where
        M: FnOnce(String) -> F,
        F: Future<Output = Option<String>>,
    {
        let Pending {
            profile_id,
            track_id,
            file,
            remote_id,
            locator,
        } = self;
        let url = tokio::time::timeout(MINT_TIMEOUT, mint(remote_id))
            .await
            .ok()
            .flatten();
        // Offline mode switched on while the ticket was on its way: the
        // stream would be refused at its open, the file is right here.
        if crate::offline::is_offline() {
            return file;
        }
        let mut registry = registry();
        match url {
            Some(url) => {
                registry.unreachable.remove(&profile_id);
                keep(&mut registry, locator.clone(), url, profile_id, file);
                PathBuf::from(locator)
            }
            None => {
                tracing::warn!(
                    track_id,
                    "server-first track: no stream ticket; playing the file"
                );
                registry.unreachable.insert(profile_id, Instant::now());
                registry.routes.remove(&locator);
                file
            }
        }
    }
}

/// A fresh ticket for a `server_first` track, even with one in hand: asked
/// shortly before the track is offered for a transition, so a server that
/// went away since its ticket was minted is known before the decoder opens
/// it with a second of audio queued. `None` when the track does not play
/// from the server, or the server is already known to be out of reach.
pub async fn recheck(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
) -> Option<Pending> {
    let (remote_id, locator) = server_track(pool, profile_id, track_id, file_path).await?;
    if registry().is_unreachable(profile_id, Instant::now()) {
        return None;
    }
    Some(Pending {
        profile_id,
        track_id,
        file: PathBuf::from(file_path),
        remote_id,
        locator,
    })
}

fn keep(registry: &mut Registry, locator: String, url: String, profile_id: i64, file: PathBuf) {
    if !registry.routes.contains_key(&locator) {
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
    }
    registry.routes.insert(
        locator,
        Route {
            url,
            minted: Instant::now(),
            profile_id,
            file,
            opened: false,
        },
    );
}

/// Open the stream a locator of [`LOCATOR_SOURCE`] names, for the decoder: a
/// range-capable read of the server's copy, under the ticket minted for it.
///
/// A stream that does not open the first time after a load chose it — the
/// server went away since the ticket — opens the library file instead, and
/// the profile plays its files for the next minute. Once it has opened, an
/// open again (an output rebuild, a read that failed) that fails is the
/// track's failure.
pub fn open(locator: &str) -> Result<Box<dyn MediaSource>, String> {
    let (url, file, first, profile_id) = {
        let registry = registry();
        let route = registry
            .routes
            .get(locator)
            .ok_or_else(|| "no stream ticket for this server track".to_string())?;
        (
            route.url.clone(),
            route.file.clone(),
            !route.opened,
            route.profile_id,
        )
    };
    let opened = if crate::offline::is_offline() {
        Err("offline mode is enabled".to_string())
    } else {
        crate::audio::http_source::HttpMediaSource::open_seekable(&url)
            .map(|source| Box::new(source) as Box<dyn MediaSource>)
    };
    let mut registry = registry();
    match opened {
        Ok(source) => {
            if let Some(route) = registry.routes.get_mut(locator) {
                route.opened = true;
            }
            Ok(source)
        }
        Err(err) => {
            registry.unreachable.insert(profile_id, Instant::now());
            if !first {
                return Err(err);
            }
            drop(registry);
            tracing::warn!(%err, "server-first track: stream did not open; playing the file");
            std::fs::File::open(&file)
                .map(|file| Box::new(file) as Box<dyn MediaSource>)
                .map_err(|io| format!("open: {io}"))
        }
    }
}

#[cfg(test)]
mod tests;
