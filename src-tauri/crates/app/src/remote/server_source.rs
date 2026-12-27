//! Where a library track linked to the server as `server_first` plays from.
//!
//! A reconciled pair carries a playback preference. The remote queue has
//! always read it ([`super::reconciliation::preferred_local_playback`]); the
//! library did not, so a `server_first` track played from its file whenever
//! it was started from the library, the queue, the tray or a gapless hand-off.
//! Every one of those loads now asks here what to open.
//!
//! The answer for a server track is a locator, `wfnet://waveflow-server/
//! <profile>/<account count>/<remote id>`, not a URL: the load stays an ordinary
//! `LoadAndPlay` / `SetNextTrack` of the **library row** — its id, its queue
//! source, its gain, its length — so the history, the queue, the gapless or
//! crossfade transition and an output rebuild's re-dispatch all go on as for
//! the file. The core's network opener hands the locator here ([`open`]),
//! and the stream ticket minted for it is kept beside it in memory, never in
//! the locator, which is logged.
//!
//! The server is reachable when a ticket can be minted for the track, and
//! when the stream then opens and reads: a mint, an open or a read that fails
//! plays the file, and the next minute plays the profile's files without
//! asking again, so a server that is down costs one wait, not one per track.
//! A stream that fails once it has played carries on in the file at the byte
//! it had reached, when the file holds the same bytes ([`Fallback`]).
//!
//! A load opens the stream on the decoder thread, which is then between two
//! tracks. A gapless or crossfade transition opens the next track while the
//! one before it still plays from about a second of queued audio, so the next
//! track is never offered until its whole copy is on disk ([`resolve_next`],
//! [`fetch`]), as a share's track is not offered until it is in the cache:
//! the transition opens a file, never the network.
//!
//! Resolving asks no network ([`resolve`]); a ticket not in hand is a
//! [`Pending`] the caller mints when it holds no lock ([`Pending::mint`]).

use std::collections::HashMap;
use std::fs::File;
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use sqlx::SqlitePool;
use symphonia::core::io::MediaSource;
use waveflow_core::network_locator;

use crate::audio::http_source::HttpMediaSource;
use crate::audio::stream_cache::{self, CacheTarget};
use crate::netlib::reader::ReadGuard;
use crate::remote::stream::TranscodePreference;
use crate::tasks::TaskHandle;

/// The locator source a server stream is opened under.
pub const LOCATOR_SOURCE: &str = "waveflow-server";

/// How long a minted ticket is offered again. The server keeps one for an
/// hour by default (`stream_ticket_ttl`), and a seek late in the track
/// redeems the same one, so it is reused well inside that.
const TICKET_REUSE: Duration = Duration::from_secs(30 * 60);

/// How long after a mint, an open or a read failed the server is taken as
/// unreachable.
const UNREACHABLE_FOR: Duration = Duration::from_secs(60);

/// How long a mint is waited for before the file plays instead.
pub(crate) const MINT_TIMEOUT: Duration = Duration::from_secs(4);

/// How many tickets are kept: the track playing, the next one, and the few a
/// user skips through. Only this cap evicts one, never its age: the track
/// playing is opened again from its own by an output rebuild.
const MAX_ROUTES: usize = 32;

/// How many paths handed to the decoder keep their library file
/// ([`Registry::stand_ins`]). Each load or offer of a server-first track
/// adds at most two, so the one an output rebuild opens again is always
/// among the latest.
const MAX_STAND_INS: usize = 4096;

/// Bytes taken from the stream per read while a copy is fetched.
const FETCH_CHUNK: usize = 256 * 1024;

/// The library file a server track stands for.
#[derive(Debug, Clone)]
pub(crate) struct LibraryFile {
    pub(crate) path: PathBuf,
    /// When the link last proved the file holds the server's original bytes,
    /// in milliseconds since the epoch: its `verified_at`, for a link made on
    /// the whole file's hash. `None` for a link that proves no bytes (by
    /// MusicBrainz identifier). A stream is carried on in the file at the
    /// byte it reached only when the file was not written since
    /// ([`Fallback`]).
    pub(crate) proved_at: Option<i64>,
}

struct Route {
    url: String,
    minted: Instant,
    profile_id: i64,
    /// The library file, opened instead when the stream does not open or
    /// stops reading.
    file: LibraryFile,
    /// The transcode the profile asked for when the ticket was minted: a
    /// ticket and a copy are used again only while it is the same.
    preference: TranscodePreference,
    /// Where the stream's bytes are kept, in the profile's stream cache:
    /// filled as it plays, and fetched whole before the track is offered
    /// for a transition. `None` when they cannot be kept.
    cache: Option<CacheTarget>,
}

#[derive(Default)]
struct Registry {
    /// By locator.
    routes: HashMap<String, Route>,
    /// By profile: when its server last failed a mint, an open or a read.
    unreachable: HashMap<i64, Instant>,
    /// The library file of each path handed to the decoder (a locator, a
    /// copy), with the order it was last handed in. Apart from the tickets:
    /// an output rebuild opens its load again after the ticket was evicted
    /// ([`MAX_ROUTES`]) or the copy was removed (the cache cleared), and the
    /// file must still be there to open ([`open_failed`]).
    stand_ins: HashMap<PathBuf, StandIn>,
    handed: u64,
    /// By profile: how many times its server account left
    /// ([`account_left`]). A mint is kept only under the count it was
    /// resolved under.
    accounts_left: HashMap<i64, u64>,
    /// By locator: the whole copy [`open`] last handed for it, the one a
    /// probe that fails is to remove ([`open_failed`]), whatever the route
    /// holds by then.
    opened_copies: HashMap<String, PathBuf>,
}

/// Every account that left, whichever profile's: a stream compares it with
/// the count it opened under before it looks at its own profile's.
static ACCOUNT_CHANGES: AtomicU64 = AtomicU64::new(0);

impl Registry {
    fn epoch(&self, profile_id: i64) -> u64 {
        self.accounts_left.get(&profile_id).copied().unwrap_or(0)
    }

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

/// `profile_id`'s server failed something asked of it under the account of
/// `epoch`: its tracks play their files for the next minute. Not when the
/// account has left since (its successor's server did not fail). A request
/// offline mode refused asked nothing of the server: the callers, which know
/// on which thread the switch was read, do not mark it.
fn mark_unreachable(profile_id: i64, epoch: u64) {
    let mut registry = registry();
    if registry.epoch(profile_id) == epoch {
        registry.unreachable.insert(profile_id, Instant::now());
    }
}

/// How many times `profile_id`'s account left ([`account_left`]).
fn account_epoch(profile_id: i64) -> u64 {
    registry().epoch(profile_id)
}

/// The account a stream is opened under, read in one go under the
/// registry's lock, before the open: an account that leaves while the
/// request is on its way is then seen at the stream's first read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Account {
    /// [`Registry::accounts_left`] of the profile.
    epoch: u64,
    /// [`ACCOUNT_CHANGES`] at the same moment, compared first on each read.
    changes: u64,
}

impl Registry {
    fn account(&self, profile_id: i64) -> Account {
        Account {
            epoch: self.epoch(profile_id),
            changes: ACCOUNT_CHANGES.load(Ordering::Acquire),
        }
    }
}

/// The ticket `url` was refused, or its stream failed: not used again, so
/// the next load asks for a new one instead of taking this one for the rest
/// of its half hour (a ticket the server expired sooner answers `404` until
/// then). A route minted since for the same track holds another ticket and
/// stays.
fn drop_ticket(locator: &str, url: &str) {
    let mut registry = registry();
    if registry
        .routes
        .get(locator)
        .is_some_and(|route| route.url == url)
    {
        registry.routes.remove(locator);
    }
}

/// What a path handed to the decoder stands for.
struct StandIn {
    /// The library file.
    file: PathBuf,
    /// The order it was last handed in, for the eviction.
    order: u64,
    /// The profile whose server it reads, and its account count
    /// ([`Registry::accounts_left`]) when it was handed: a copy prepared
    /// for a transition under an account that left since is not played
    /// ([`handed_under_an_account_that_left`]).
    profile_id: i64,
    epoch: u64,
}

/// Note that `handed`, given to the decoder for `profile_id`'s server,
/// stands for the library file `file`.
fn stand_in(registry: &mut Registry, handed: PathBuf, file: &Path, profile_id: i64) {
    registry.handed += 1;
    let order = registry.handed;
    if !registry.stand_ins.contains_key(&handed) && registry.stand_ins.len() >= MAX_STAND_INS {
        if let Some(oldest) = registry
            .stand_ins
            .iter()
            .min_by_key(|(_, stand_in)| stand_in.order)
            .map(|(key, _)| key.clone())
        {
            registry.stand_ins.remove(&oldest);
        }
    }
    let epoch = registry.epoch(profile_id);
    registry.stand_ins.insert(
        handed,
        StandIn {
            file: file.to_path_buf(),
            order,
            profile_id,
            epoch,
        },
    );
}

/// How many accounts left, whichever profile's: what the decoder watches to
/// know when to ask [`handed_under_an_account_that_left`] about the next
/// track it holds ready.
pub fn account_changes() -> u64 {
    ACCOUNT_CHANGES.load(Ordering::Acquire)
}

/// Whether `path`, a copy or a locator handed to the decoder, was handed
/// under an account that has left since: its bytes are that account's, and
/// the library file plays in its place ([`library_file_of`]).
pub fn handed_under_an_account_that_left(path: &Path) -> bool {
    let registry = registry();
    registry
        .stand_ins
        .get(path)
        .is_some_and(|stand_in| registry.epoch(stand_in.profile_id) != stand_in.epoch)
}

/// A load or an offer of `path` did not open: a copy removed since (the cache
/// cleared, evicted), a copy that does not decode, a locator whose ticket is
/// gone by an output rebuild. Removes the copy it may have read, which the
/// server still holds, so the next play does not take it again, and names the
/// library file to open instead, once. `None` for any other path.
pub fn open_failed(path: &Path) -> Option<PathBuf> {
    let (file, copy) = {
        let mut registry = registry();
        let file = registry.stand_ins.get(path)?.file.clone();
        // The copy that was opened and did not decode: for a locator, the
        // one [`open`] handed, not whichever the route holds now (another
        // transcode's, minted meanwhile); none when the stream was opened.
        let copy = if network_locator::is_locator_path(path) {
            path.to_str()
                .and_then(|locator| registry.opened_copies.remove(locator))
        } else {
            Some(path.to_path_buf())
        };
        (file, copy)
    };
    if let Some(copy) = copy.filter(|copy| copy.is_file()) {
        if let Err(err) = std::fs::remove_file(&copy) {
            tracing::debug!(%err, "server-first track: unplayable copy not removed");
        }
    }
    Some(file)
}

/// The library file a path handed to the decoder stands for (a locator, or
/// the copy a transition was offered), read without changing anything: for
/// a stream that broke mid-track where it could not be carried on at the
/// same byte ([`Fallback`]) or a copy that stopped decoding, which the
/// decoder opens anew at the time it reached, and for a copy held ready
/// under an account that left. `None` for any other path.
pub fn library_file_of(path: &Path) -> Option<PathBuf> {
    registry()
        .stand_ins
        .get(path)
        .map(|stand_in| stand_in.file.clone())
}

/// The whole copy kept for a cache target, read outside the registry's lock.
fn whole_copy(cache: Option<&CacheTarget>) -> Option<PathBuf> {
    let cache = cache?;
    stream_cache::lookup(&cache.dir, &cache.name)
}

/// The locator `remote_id` of `profile_id`'s server plays under, for the
/// account of `epoch` ([`Registry::accounts_left`]). `None` for an
/// identifier a locator cannot hold (a `..` segment, a backslash).
///
/// The account is part of the name: a locator handed to the decoder under
/// an account that left since finds no route again, whatever the next
/// account mints for the same identifier, and opens the file it stood for
/// ([`open_failed`]).
pub fn locator(profile_id: i64, epoch: u64, remote_id: &str) -> Option<String> {
    network_locator::build(LOCATOR_SOURCE, &format!("{profile_id}/{epoch}/{remote_id}"))
}

/// What a load of a library track opens, as far as it is known without the
/// network.
#[derive(Debug)]
pub enum Resolution {
    /// The file, or the server under a ticket in hand.
    Ready(PathBuf),
    /// The server, once a ticket is minted (and, for a next track, once its
    /// copy is fetched).
    Pending(Pending),
}

/// A `server_first` track whose ticket, or whose copy, is not in hand.
#[derive(Debug)]
pub struct Pending {
    profile_id: i64,
    /// [`Registry::accounts_left`] when it was resolved: a ticket minted
    /// after the account left is not kept.
    epoch: u64,
    track_id: i64,
    file: LibraryFile,
    preference: TranscodePreference,
    remote_id: String,
    locator: String,
}

/// What a mint hands back: the stream URL, and where its bytes are kept.
pub struct Minted {
    pub url: String,
    pub cache: Option<CacheTarget>,
}

/// The server track a library track would play from, by its link alone:
/// `None` for a track on a share, a DSD file (whose decoder a stream never
/// reaches), offline mode, or no confirmed `server_first` link. With its
/// locator and when the link last proved the file's bytes.
async fn server_track(
    pool: &SqlitePool,
    profile_id: i64,
    epoch: u64,
    track_id: i64,
    file_path: &str,
) -> Option<(String, String, Option<i64>)> {
    if network_locator::is_locator(file_path) || is_dsd(file_path) || crate::offline::is_offline() {
        return None;
    }
    let link = match super::reconciliation::server_first_remote_track(pool, track_id).await {
        Ok(link) => link?,
        Err(err) => {
            tracing::warn!(%err, track_id, "server-first lookup failed; playing the file");
            return None;
        }
    };
    let locator = locator(profile_id, epoch, &link.remote_track_id)?;
    Some((link.remote_track_id, locator, link.bytes_proved_at))
}

fn is_dsd(file_path: &str) -> bool {
    std::path::Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dsf") || ext.eq_ignore_ascii_case("dff"))
}

/// What a load of the library track `track_id`, stored at `file_path`, opens,
/// without the network: the locator of its server copy when the pair is
/// `server_first`, offline mode is off and a ticket (or a whole copy) is in
/// hand; a [`Pending`] when the ticket is still to mint; the file otherwise,
/// and for a minute after the server failed.
pub async fn resolve(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
) -> Resolution {
    resolve_for(pool, profile_id, track_id, file_path, false).await
}

/// [`resolve`] for a track offered to follow the one playing, which the
/// decoder opens with about a second of audio queued: the path of its whole
/// copy once it is on disk, so the transition opens a file and never the
/// network; a [`Pending`] to [`fetch`] until then.
pub async fn resolve_next(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
) -> Resolution {
    resolve_for(pool, profile_id, track_id, file_path, true).await
}

async fn resolve_for(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
    transition: bool,
) -> Resolution {
    // Read before the link: an account that leaves after it (the link read
    // under the one before) is seen at the mint, which keeps nothing then.
    let epoch = account_epoch(profile_id);
    let Some((remote_id, locator, proved_at)) =
        server_track(pool, profile_id, epoch, track_id, file_path).await
    else {
        return Resolution::Ready(PathBuf::from(file_path));
    };
    let file = LibraryFile {
        path: PathBuf::from(file_path),
        proved_at,
    };
    let preference = crate::remote::stream::preference(pool).await;
    let now = Instant::now();
    let (fresh, cache, seen) = {
        let registry = registry();
        // Unreachable, or the account left since the link was read.
        if registry.is_unreachable(profile_id, now) || registry.epoch(profile_id) != epoch {
            return Resolution::Ready(file.path);
        }
        match registry.routes.get(&locator) {
            // A ticket and a copy of another transcode than the one asked
            // for now are not used again: the load mints its own.
            Some(route) if route.preference == preference => (
                now.duration_since(route.minted) < TICKET_REUSE,
                route.cache.clone(),
                Some(route.url.clone()),
            ),
            _ => (false, None, None),
        }
    };
    let copy = whole_copy(cache.as_ref());
    if transition {
        // The copy itself, not the locator: the decoder opens a file, and a
        // copy removed before it does (the cache cleared, evicted) opens the
        // library file instead ([`open_failed`]), never the server with a
        // second of audio queued.
        if let Some(copy) = copy {
            let mut registry = registry();
            // The account left between the choice of its copy and here:
            // the copy is not handed as the next account's, the file is.
            if registry.epoch(profile_id) != epoch {
                return Resolution::Ready(file.path);
            }
            stand_in(&mut registry, copy.clone(), &file.path, profile_id);
            return Resolution::Ready(copy);
        }
    } else if copy.is_some() || fresh {
        let mut registry = registry();
        // The route judged above, not one minted in its place since (under
        // another transcode, by another ask): that one is judged again by
        // the mint.
        if let Some(route) = registry
            .routes
            .get_mut(&locator)
            .filter(|route| seen.as_ref() == Some(&route.url))
        {
            route.file = file.clone();
            stand_in(
                &mut registry,
                PathBuf::from(&locator),
                &file.path,
                profile_id,
            );
            return Resolution::Ready(PathBuf::from(locator));
        }
    }
    Resolution::Pending(Pending {
        profile_id,
        epoch,
        track_id,
        file,
        preference,
        remote_id,
        locator,
    })
}

impl Pending {
    /// The transcode the load was resolved under: the ticket is to ask for
    /// it, since the route is kept under it.
    pub fn preference(&self) -> TranscodePreference {
        self.preference
    }

    /// The locator once a ticket is in hand: the one already minted when it
    /// is still fresh, else asked of `mint`, [`MINT_TIMEOUT`] at most. The
    /// file when the mint does not answer, or when offline mode was switched
    /// on meanwhile.
    pub async fn mint<M, F>(self, mint: M) -> PathBuf
    where
        M: FnOnce(String) -> F,
        F: Future<Output = Option<Minted>>,
    {
        let Pending {
            profile_id,
            epoch,
            track_id,
            file,
            preference,
            remote_id,
            locator,
        } = self;
        {
            let mut registry = registry();
            if let Some(route) = registry.routes.get_mut(&locator) {
                if route.minted.elapsed() < TICKET_REUSE && route.preference == preference {
                    route.file = file.clone();
                    stand_in(
                        &mut registry,
                        PathBuf::from(&locator),
                        &file.path,
                        profile_id,
                    );
                    return PathBuf::from(locator);
                }
            }
        }
        let asked = Instant::now();
        let minted = tokio::time::timeout(MINT_TIMEOUT, mint(remote_id))
            .await
            .ok()
            .flatten();
        // Offline mode switched on while the ticket was on its way: the
        // stream would be refused at its open, the file is right here.
        if crate::offline::is_offline() {
            return file.path;
        }
        let mut registry = registry();
        // The account left while the ticket was on its way: it is the
        // server forgotten's, or another account's.
        if registry
            .accounts_left
            .get(&profile_id)
            .copied()
            .unwrap_or(0)
            != epoch
        {
            return file.path;
        }
        match minted {
            Some(minted) => {
                registry.unreachable.remove(&profile_id);
                stand_in(
                    &mut registry,
                    PathBuf::from(&locator),
                    &file.path,
                    profile_id,
                );
                keep(
                    &mut registry,
                    locator.clone(),
                    minted,
                    profile_id,
                    file,
                    preference,
                );
                PathBuf::from(locator)
            }
            None => {
                // Another ask for the same track got its ticket meanwhile (a
                // step and the next track's fetch): the server answered, and
                // the locator it handed out must keep its route.
                if let Some(route) = registry.routes.get_mut(&locator) {
                    if route.minted >= asked {
                        route.file = file.clone();
                        stand_in(
                            &mut registry,
                            PathBuf::from(&locator),
                            &file.path,
                            profile_id,
                        );
                        return PathBuf::from(locator);
                    }
                }
                tracing::warn!(
                    track_id,
                    "server-first track: no stream ticket; playing the file"
                );
                registry.unreachable.insert(profile_id, Instant::now());
                registry.routes.remove(&locator);
                file.path
            }
        }
    }
}

fn keep(
    registry: &mut Registry,
    locator: String,
    minted: Minted,
    profile_id: i64,
    file: LibraryFile,
    preference: TranscodePreference,
) {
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
            url: minted.url,
            minted: Instant::now(),
            profile_id,
            file,
            preference,
            cache: minted.cache,
        },
    );
}

/// The download running, so that a track no longer next stops its own: its
/// locator, the copy it fills, and its stop.
type RunningFetch = (String, String, Arc<AtomicBool>);

fn current_fetch() -> &'static Mutex<Option<RunningFetch>> {
    static CURRENT: OnceLock<Mutex<Option<RunningFetch>>> = OnceLock::new();
    CURRENT.get_or_init(|| Mutex::new(None))
}

/// Which ask for a fetch is the latest ([`begin_fetch`]): an older one,
/// still minting its ticket when a newer one began or the profile changed,
/// starts nothing, so it can neither stop the newer download nor fetch the
/// profile left's track.
static FETCH_GENERATION: AtomicU64 = AtomicU64::new(0);

/// The profile active, as the last switch said ([`profile_changed`]): a
/// fetch starts only for its tracks, whatever generation it holds, so an ask
/// begun under the profile left can neither fetch its track nor stop the new
/// profile's. [`NOT_TOLD`] until a switch says, [`NO_PROFILE`] when none is
/// active.
static ACTIVE_PROFILE: AtomicI64 = AtomicI64::new(NOT_TOLD);
const NOT_TOLD: i64 = i64::MIN;
const NO_PROFILE: i64 = i64::MIN + 1;

/// Begin an ask for a fetch, before the mint that precedes it: what
/// [`fetch`] is then handed.
pub fn begin_fetch() -> u64 {
    FETCH_GENERATION.fetch_add(1, Ordering::AcqRel) + 1
}

/// Another profile is active, or none: stop the fetch running, if one does,
/// and any ask still minting, which are the profile left's ticket and cache,
/// and start no fetch but for `profile_id`'s tracks from now on.
pub fn profile_changed(profile_id: Option<i64>) {
    #[cfg(test)]
    let _serial = tests::fetch_state_guard();
    let mut current = current_fetch()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    ACTIVE_PROFILE.store(profile_id.unwrap_or(NO_PROFILE), Ordering::Release);
    FETCH_GENERATION.fetch_add(1, Ordering::AcqRel);
    if let Some((_, _, cancel)) = current.take() {
        cancel.store(true, Ordering::Release);
    }
}

/// `profile_id`'s server was forgotten or left for another address, or another
/// account signed in: its tickets go, with any fetch and any mint on its way, so a locator already
/// handed to the decoder (an output rebuild's) opens the library file it
/// stands for ([`open_failed`]) and nothing asks the server left again.
pub fn account_left(profile_id: i64) {
    let mut current = current_fetch()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    {
        let mut registry = registry();
        *registry.accounts_left.entry(profile_id).or_insert(0) += 1;
        ACCOUNT_CHANGES.fetch_add(1, Ordering::AcqRel);
        registry
            .routes
            .retain(|_, route| route.profile_id != profile_id);
        // The server that failed was the account left's: the next one is
        // asked at once.
        registry.unreachable.remove(&profile_id);
    }
    let its_own = current.as_ref().is_some_and(|(running, _, _)| {
        network_locator::parse(running)
            .and_then(|parsed| parsed.path.split('/').next())
            .is_some_and(|profile| profile == profile_id.to_string())
    });
    if its_own {
        if let Some((_, _, cancel)) = current.take() {
            cancel.store(true, Ordering::Release);
        }
    }
}

/// The ask of `generation`, still the latest, has no server track to fetch:
/// the queue emptied, a local track or a whole copy is next, the ticket was
/// refused. The download running is no longer wanted and stops. An ask
/// overtaken meanwhile stops nothing: a newer one decides.
pub fn no_fetch_wanted(generation: u64) {
    let current = current_fetch()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if FETCH_GENERATION.load(Ordering::Acquire) != generation {
        return;
    }
    if let Some((_, _, cancel)) = current.as_ref() {
        cancel.store(true, Ordering::Release);
    }
}

/// Whether a fetch of `profile_id`'s track, asked as `generation`, may start.
fn may_start(profile_id: i64, generation: u64) -> bool {
    let active = ACTIVE_PROFILE.load(Ordering::Acquire);
    (active == NOT_TOLD || active == profile_id)
        && FETCH_GENERATION.load(Ordering::Acquire) == generation
}

/// Fetch the whole stream a minted locator names into the profile's stream
/// cache, for the transition to it to open a file. Blocking: run it off the
/// async workers. One at a time: a fetch for another track stops this one,
/// and a second ask for the same track leaves the first to finish. An ask
/// that is no longer the latest ([`begin_fetch`]), or for a profile no longer
/// active ([`profile_changed`]), starts nothing. Once it starts, the fetch is
/// a task of the status bar, `task` handing its handle (dropped at its end,
/// whatever it was), and a stop asked there ends it.
///
/// `true` once the copy is whole, or already was. A stream that cannot be
/// kept (no declared length, no cache) leaves the route without a cache, so
/// the track is not fetched again for nothing; a stream that fails marks
/// the server unreachable, which has the file offered instead.
pub fn fetch(
    locator: &str,
    generation: u64,
    task: impl FnOnce(crate::tasks::Cancellation) -> Option<TaskHandle>,
) -> bool {
    // The cache named again for this transfer: a clear of the cache since
    // the ticket was minted (the user's, in the settings) leaves the next
    // copy free to publish. Read under the registry's lock, so an account
    // that leaves afterwards still finds the clear counted.
    let held = {
        let registry = registry();
        registry.routes.get(locator).map(|route| {
            (
                route.url.clone(),
                route.cache.as_ref().map(CacheTarget::renewed),
                route.profile_id,
                registry.epoch(route.profile_id),
            )
        })
    };
    let Some((url, cache, profile_id, epoch)) = held else {
        return false;
    };
    let Some(cache) = cache else {
        return false;
    };
    if whole_copy(Some(&cache)).is_some() {
        return true;
    }
    if crate::offline::is_offline() {
        return false;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut current = current_fetch()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Its route still there, the same ticket: an account that left
        // since took it away ([`account_left`]).
        let still = registry()
            .routes
            .get(locator)
            .is_some_and(|route| route.url == url);
        if !still || !may_start(profile_id, generation) {
            return false;
        }
        // The same copy on its way is left to finish; any other, another
        // track's or the same track's under another transcode, stops.
        if let Some((running, copy, previous)) = current.as_ref() {
            if running == locator && *copy == cache.name && !previous.load(Ordering::Acquire) {
                return false;
            }
            previous.store(true, Ordering::Release);
        }
        *current = Some((locator.to_string(), cache.name.clone(), Arc::clone(&cancel)));
    }
    // This fetch's own stop: one begun since holds another.
    let stop = Arc::clone(&cancel);
    let task = task(crate::tasks::cancel_fn(move || {
        stop.store(true, Ordering::Release);
    }));
    // `Ok(Some(keepable))` once the body is read to its end (or found too
    // long), with whether a copy of it can be kept at all; `Ok(None)` when
    // stopped.
    let read = (|| -> Result<Option<bool>, String> {
        // Stopped between its start and here (the task's own stop, a newer
        // ask): the request is not made at all.
        if cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut source = HttpMediaSource::open_seekable_caching(&url, cache.clone())?;
        // A body that declares no length is never published, however much of
        // it is read; a copy larger than the whole cache would be evicted as
        // soon as published, after filling the disk: neither is fetched, as
        // one that cannot be kept. A declared length is enough without
        // ranges: the body is read from its start.
        let Some(declared) = source
            .declared_len()
            .filter(|len| *len <= stream_cache::MAX_BYTES)
        else {
            return Ok(Some(false));
        };
        let mut buf = vec![0u8; FETCH_CHUNK];
        let mut done = 0u64;
        loop {
            // Offline mode switched on stops it too, as any request.
            if cancel.load(Ordering::Acquire) || crate::offline::is_offline() {
                return Ok(None);
            }
            match source.read(&mut buf) {
                Ok(0) => return Ok(Some(true)),
                Ok(n) => {
                    done += n as u64;
                    if let Some(task) = task.as_ref() {
                        task.progress(done, declared);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(format!("read: {err}")),
            }
        }
    })();
    {
        let mut current = current_fetch()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if current
            .as_ref()
            .is_some_and(|(_, _, running)| Arc::ptr_eq(running, &cancel))
        {
            *current = None;
        }
    }
    match read {
        // The writer publishes at the last byte it covers.
        Ok(Some(_)) if whole_copy(Some(&cache)).is_some() => true,
        // A body that declared no length leaves nothing to publish, and
        // never will, nor does one longer than the cache: not fetched
        // again. One whose copy could not be written (a full disk) is tried
        // again at the next ask.
        Ok(Some(keepable)) => {
            tracing::debug!(
                keepable,
                "server-first track: stream not kept; not offered for a transition"
            );
            // Only the route this fetch read: one minted since for the same
            // track holds another ticket, whose stream may well be kept.
            if !keepable {
                if let Some(route) = registry()
                    .routes
                    .get_mut(locator)
                    .filter(|route| route.url == url)
                {
                    route.cache = None;
                }
            }
            false
        }
        Ok(None) => false,
        // A fetch stopped for another fails its read as often as it sees
        // the stop: only one still wanted says the server failed.
        Err(_) if cancel.load(Ordering::Acquire) => false,
        // Refused by offline mode: the server was not asked.
        Err(_) if crate::offline::is_offline() => false,
        Err(err) => {
            tracing::warn!(%err, "server-first track: copy not fetched; playing the file");
            mark_unreachable(profile_id, epoch);
            drop_ticket(locator, &url);
            false
        }
    }
}

/// Open the stream a locator of [`LOCATOR_SOURCE`] names, for the decoder.
///
/// A whole copy opens without the network: the next track of a transition
/// always has one, and an output rebuild finds the one the stream filled.
/// Otherwise a range-capable read of the server's copy under the ticket
/// minted for it, filling the copy as it plays, and carrying on in the file
/// if it stops reading ([`Fallback`]). A stream that does not open — the
/// server went away since its ticket, at a load or at an output rebuild's
/// re-open — opens the library file instead, at the place the decoder asks
/// for, and the profile plays its files for the next minute. A locator whose
/// ticket is gone fails here, and the decoder opens the file it stands for
/// ([`open_failed`]).
pub fn open(locator: &str) -> Result<Box<dyn MediaSource>, String> {
    let (url, file, cache, profile_id, account, unreachable) = {
        let mut registry = registry();
        // Whatever this open fails at, no copy of an earlier open is taken
        // for the one that failed ([`open_failed`]).
        registry.opened_copies.remove(locator);
        let route = registry
            .routes
            .get(locator)
            .ok_or_else(|| "no stream ticket for this server track".to_string())?;
        (
            route.url.clone(),
            route.file.clone(),
            route.cache.as_ref().map(CacheTarget::renewed),
            route.profile_id,
            registry.account(route.profile_id),
            registry.is_unreachable(route.profile_id, Instant::now()),
        )
    };
    let epoch = account.epoch;
    let named = locator.to_string();
    // A load of the profile left, published after the switch: not its
    // server's, under the new profile; the decoder opens the file instead.
    let active = ACTIVE_PROFILE.load(Ordering::Acquire);
    if active != NOT_TOLD && active != profile_id {
        return Err("server-first track of another profile".to_string());
    }
    if let Some(copy) = whole_copy(cache.as_ref()) {
        if let Ok(opened) = File::open(&copy) {
            let mut registry = registry();
            if registry.opened_copies.len() >= MAX_STAND_INS {
                registry.opened_copies.clear();
            }
            registry.opened_copies.insert(locator.to_string(), copy);
            drop(registry);
            // Through the same check of the account as the stream: a copy
            // read under an account that leaves carries on in the file.
            let original = matches!(crate::remote::playback::asked_transcode(&url), Some(None));
            let declared = opened.metadata().ok().map(|meta| meta.len());
            return Ok(Box::new(
                Fallback::new(
                    opened,
                    original.then_some(file),
                    declared,
                    profile_id,
                    account,
                )
                .of_a_copy(),
            ));
        }
    }
    // A server that failed within the minute is not asked again (an output
    // rebuild re-opening a stream that broke): its file plays.
    if unreachable {
        return File::open(&file.path)
            .map(|file| Box::new(file) as Box<dyn MediaSource>)
            .map_err(|io| format!("open: {io}"));
    }
    // Asked here, on the decoder's thread, which is the one the switch is
    // read on.
    let offline = crate::offline::is_offline();
    // Opened, then read, on a thread of its own the player's commands can
    // let go of: an HTTP request that hangs does not hold a Stop or the
    // next load.
    let stream = releasable::Releasable::open(move |let_go| {
        let opened = if offline {
            Err("offline mode is enabled".to_string())
        } else {
            match cache {
                Some(cache) => HttpMediaSource::open_seekable_caching(&url, cache),
                None => HttpMediaSource::open_seekable(&url),
            }
        };
        match opened {
            // The account left while the request was on its way: its
            // stream is not handed to the decoder at all.
            Ok(_) if account_epoch(profile_id) != epoch => File::open(&file.path)
                .map(|file| Box::new(file) as Box<dyn MediaSource>)
                .map_err(|io| format!("open: {io}")),
            Ok(stream) => {
                // Only the original bytes are the file's: a transcode's
                // failure is never carried on in the file, whatever its
                // length.
                let original = matches!(crate::remote::playback::asked_transcode(&url), Some(None));
                let declared = stream.declared_len();
                Ok(Box::new(
                    Fallback::new(
                        stream,
                        original.then_some(file),
                        declared,
                        profile_id,
                        account,
                    )
                    .under_ticket(named, url)
                    .let_go_by(let_go),
                ) as Box<dyn MediaSource>)
            }
            Err(err) => {
                // Offline mode asked nothing of the server, and says nothing
                // of it: the stream comes back with the network. A ticket
                // the server refused is not asked for again. An open let
                // go of for a newer command says nothing either: the
                // request it gave up on did not fail, it was left.
                if !offline && !let_go.is_released() {
                    mark_unreachable(profile_id, epoch);
                    drop_ticket(&named, &url);
                }
                tracing::warn!(%err, "server-first track: stream did not open; playing the file");
                File::open(&file.path)
                    .map(|file| Box::new(file) as Box<dyn MediaSource>)
                    .map_err(|io| format!("open: {io}"))
            }
        }
    })?;
    Ok(Box::new(stream))
}

/// A server stream that carries on in the library file when it stops
/// reading, at the byte it had reached.
///
/// A confirmed link is an exact content match, so the server's original
/// bytes are the file's: the decoder reads on from the same offset and never
/// sees the switch. Only for a stream of the original bytes, by its URL;
/// for a file the link proved to hold them (by its whole hash) and not
/// written since, by its date; and for a file as long as the stream: a
/// transcode (another codec, other bytes) stays the track's failed read,
/// whatever its length, and so does a stream whose file was replaced since
/// the link was checked. The decoder can then still open the file anew, by
/// the time it reached. A seek the stream cannot make lands in the file the
/// same way. Either way the server is taken as unreachable for a minute.
pub(crate) struct Fallback<S> {
    stream: Option<S>,
    /// The file to carry on in; `None` for a stream that is not the
    /// original bytes.
    file_path: Option<LibraryFile>,
    file: Option<File>,
    pos: u64,
    /// The stream's length for a seek: `None` when it takes no ranges.
    len: Option<u64>,
    /// The length its response declared, ranges or not: what the file's
    /// length is checked against.
    declared: Option<u64>,
    seekable: bool,
    profile_id: i64,
    /// The account the stream was asked under, read before its open: one
    /// that leaves since, the open included, has the stream stop reading
    /// the server.
    account: Account,
    /// The locator and the ticket a server stream reads under: a read that
    /// fails drops that ticket ([`drop_ticket`]).
    ticket: Option<(String, String)>,
    /// Whether the stream reads the server, rather than a whole copy on
    /// disk: only then does offline mode stop it, and a failure say
    /// anything of the server.
    server: bool,
    /// The guard of the reader the decoder waits on
    /// ([`releasable::Releasable`]): once released, the decoder has left
    /// the stream for a newer command, and what a read still under way
    /// fails with is no failure of the server's.
    let_go: Option<Arc<ReadGuard>>,
}

/// Why a stream hands over to its file.
enum Handover {
    /// A read or a seek of it failed.
    Failed(io::Error),
    /// Its account left: nothing failed, and nothing is said of the server.
    AccountLeft,
    /// Offline mode was switched on: the server is asked nothing more.
    Offline,
}

impl<S: MediaSource> Fallback<S> {
    pub(crate) fn new(
        stream: S,
        file_path: Option<LibraryFile>,
        declared: Option<u64>,
        profile_id: i64,
        account: Account,
    ) -> Self {
        Self {
            account,
            ticket: None,
            server: true,
            let_go: None,
            len: stream.byte_len(),
            declared,
            seekable: stream.is_seekable(),
            stream: Some(stream),
            file_path,
            file: None,
            pos: 0,
            profile_id,
        }
    }

    /// A server stream read under the ticket `url`, kept for `locator`.
    fn under_ticket(mut self, locator: String, url: String) -> Self {
        self.ticket = Some((locator, url));
        self
    }

    /// Read through a reader the player's commands let go of by `guard`.
    fn let_go_by(mut self, guard: Arc<ReadGuard>) -> Self {
        self.let_go = Some(guard);
        self
    }

    /// A whole copy on disk rather than the server's stream.
    fn of_a_copy(mut self) -> Self {
        self.server = false;
        self
    }

    /// Whether the stream's reads now come from the file.
    #[cfg(test)]
    pub(crate) fn in_file(&self) -> bool {
        self.file.is_some()
    }

    /// The stream is read no more, for `why`: open the file at byte `at`,
    /// when it holds the same bytes; an error otherwise. A read of the
    /// server that failed takes the server as unreachable either way, and
    /// drops its ticket; not an account that left, nor offline mode, whether
    /// it refused the request that failed or stopped the stream, nor a read
    /// the decoder had let go of before it failed.
    fn take_over(&mut self, at: u64, why: Handover) -> io::Result<&mut File> {
        let err = match why {
            Handover::Failed(err) => {
                // Not a read the decoder let go of (a Stop, the next load):
                // the request then gave up on its own, behind a stream
                // nobody reads any more.
                let let_go = self
                    .let_go
                    .as_ref()
                    .is_some_and(|guard| guard.is_released());
                if self.server && !let_go && !crate::offline::is_offline() {
                    mark_unreachable(self.profile_id, self.account.epoch);
                    if let Some((locator, url)) = &self.ticket {
                        drop_ticket(locator, url);
                    }
                }
                err
            }
            Handover::AccountLeft => io::Error::other("the server's account left"),
            Handover::Offline => io::Error::other("offline mode is enabled"),
        };
        let Some(LibraryFile {
            path,
            proved_at: Some(proved_at),
        }) = self.file_path.as_ref()
        else {
            return Err(err);
        };
        let Ok(mut file) = File::open(path) else {
            return Err(err);
        };
        // Read from the file opened, so that one put in its place between
        // the check and the open is not the one checked.
        let same = file.metadata().is_ok_and(|meta| {
            meta.is_file()
                && Some(meta.len()) == self.declared
                && modified_ms(&meta).is_some_and(|modified| modified <= *proved_at)
        });
        if !same {
            return Err(err);
        }
        file.seek(SeekFrom::Start(at))?;
        tracing::warn!(error = %err, at, "server-first track: stream failed; carrying on in the file");
        self.stream = None;
        Ok(self.file.insert(file))
    }
}

/// When a file was last written, in milliseconds since the epoch.
fn modified_ms(meta: &std::fs::Metadata) -> Option<i64> {
    let since = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    i64::try_from(since.as_millis()).ok()
}

impl<S: MediaSource> Fallback<S> {
    /// The account the stream was opened under left since (the server
    /// forgotten, another account signed in): the server is read no more,
    /// and the stream carries on in the file as after a failure.
    fn account_left(&self) -> bool {
        self.stream.is_some()
            && ACCOUNT_CHANGES.load(Ordering::Acquire) != self.account.changes
            && account_epoch(self.profile_id) != self.account.epoch
    }
}

impl<S: MediaSource> Fallback<S> {
    /// Why the stream is to be read no more before its next read or seek,
    /// if it is: its account left, or it reads the server and offline mode
    /// was switched on. When its file cannot take over at the same byte, the
    /// error has the decoder open the file anew by time.
    fn stopped(&self) -> Option<Handover> {
        if self.account_left() {
            Some(Handover::AccountLeft)
        } else if self.stream.is_some() && self.server && crate::offline::is_offline() {
            Some(Handover::Offline)
        } else {
            None
        }
    }
}

impl<S: MediaSource> Read for Fallback<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(why) = self.stopped() {
            let at = self.pos;
            let read = self.take_over(at, why)?.read(buf)?;
            self.pos += read as u64;
            return Ok(read);
        }
        let read = match (self.file.as_mut(), self.stream.as_mut()) {
            (Some(file), _) => file.read(buf)?,
            (None, Some(stream)) => match stream.read(buf) {
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => return Err(err),
                Err(err) => {
                    let at = self.pos;
                    self.take_over(at, Handover::Failed(err))?.read(buf)?
                }
            },
            (None, None) => return Err(io::Error::other("server stream closed")),
        };
        self.pos += read as u64;
        Ok(read)
    }
}

impl<S: MediaSource> Seek for Fallback<S> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if let Some(why) = self.stopped() {
            let at = self.pos;
            self.take_over(at, why)?;
        }
        if let Some(file) = self.file.as_mut() {
            self.pos = file.seek(to)?;
            return Ok(self.pos);
        }
        let Some(stream) = self.stream.as_mut() else {
            return Err(io::Error::other("server stream closed"));
        };
        match stream.seek(to) {
            Ok(at) => {
                self.pos = at;
                Ok(at)
            }
            // A stream that never could seek did not fail: the server is
            // there, it only does not answer ranges.
            Err(err) if err.kind() == io::ErrorKind::Unsupported => Err(err),
            Err(err) => {
                let target = match to {
                    SeekFrom::Start(at) => Some(at),
                    SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
                    SeekFrom::End(delta) => self.len.and_then(|len| len.checked_add_signed(delta)),
                };
                let Some(target) = target else {
                    return Err(err);
                };
                self.take_over(target, Handover::Failed(err))?;
                self.pos = target;
                Ok(target)
            }
        }
    }
}

impl<S: MediaSource> MediaSource for Fallback<S> {
    fn is_seekable(&self) -> bool {
        self.seekable || self.file.is_some()
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

mod releasable;

#[cfg(test)]
pub(crate) mod tests;
