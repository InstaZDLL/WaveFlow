//! Covers in a session (RFC-010 lot 6).
//!
//! An entry's owner sends a rendition of its cover (a small JPEG made by
//! `waveflow_core::wavesync::cover::render` from its own artwork file) when
//! asked by a `cover` frame, on the connection the bytes of its tracks cross;
//! the host relays a guest's as it relays its reads. A listener keeps what it
//! got in a folder of its own for the length of the session, under the cache
//! root, never in a music folder and never in the library: each cover is
//! checked and encoded again by `cover::accept` before it is written, and the
//! asset protocol lets the webview read that one file. The folder is emptied
//! when a session starts and removed when it ends.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use tokio_tungstenite::tungstenite::Message;
use waveflow_core::wavesync::cover::{self, MAX_SOURCE_BYTES};
use waveflow_core::wavesync::frame::{Frame, ReadFailure};
use waveflow_core::wavesync::{Entry, EntryId, ParticipantId, SessionState};

use super::stream::ReadPort;
use super::{Session, Tx, WaveSync};

/// The folder under the cache root the sessions' covers go in.
const FOLDER: &str = "wavesync_covers";

/// Covers a listener asks for at once.
const FETCHING_AT_ONCE: usize = 3;

/// How far past the entry playing covers are asked for, and how far before.
const AHEAD: usize = 40;
const BEHIND: usize = 3;

/// Covers a listener keeps for one session; past it, no more are asked.
const MAX_HELD: usize = 400;

/// When a cover is asked for again: soon after the owner could not answer
/// (busy, a read timed out), much later after it said it has none.
const RETRY_FAILED: Duration = Duration::from_secs(3);
const RETRY_NONE: Duration = Duration::from_secs(300);

/// Renditions an owner keeps made.
const RENDITIONS_KEPT: usize = 24;

/// Covers one peer may have being served here at once. They are counted
/// apart from its ranged reads: a cover never takes the room the reads
/// behind playback need, and past this one is refused and asked again later.
const COVERS_PER_PEER: usize = FETCHING_AT_ONCE;

/// One cover being served to a peer, counted against [`COVERS_PER_PEER`]
/// until dropped.
pub(super) struct CoverSlot(Arc<AtomicUsize>);

impl CoverSlot {
    pub(super) fn take(peer: &Arc<AtomicUsize>) -> Option<Self> {
        if peer.fetch_add(1, Ordering::AcqRel) >= COVERS_PER_PEER {
            peer.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(Arc::clone(peer)))
    }
}

impl Drop for CoverSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// This library's cover of one of its tracks: the key it is shared under,
/// and its artwork file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwnCover {
    pub key: String,
    pub path: PathBuf,
}

impl OwnCover {
    /// The cover a track's artwork row names, under the profile's
    /// `artwork_dir`.
    pub(super) fn of(
        artwork_dir: &Path,
        hash: Option<String>,
        format: Option<String>,
    ) -> Option<Self> {
        let (hash, format) = (hash?, format?);
        if hash.is_empty()
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || format.is_empty()
            || !format.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return None;
        }
        let key: String = hash.to_ascii_lowercase().chars().take(32).collect();
        Some(Self {
            key,
            path: artwork_dir.join(format!("{hash}.{format}")),
        })
    }
}

static RENDITIONS: Mutex<VecDeque<(PathBuf, Arc<Vec<u8>>)>> = Mutex::new(VecDeque::new());

/// One rendition made at a time: the others wait their turn (each guest
/// asks for a few covers at once, never more).
static RENDERING: Mutex<()> = Mutex::new(());

/// The rendition of an own cover, made once and kept a while. Blocking.
fn rendition(path: &Path) -> Result<Arc<Vec<u8>>, ReadFailure> {
    let kept = |renditions: &VecDeque<(PathBuf, Arc<Vec<u8>>)>| {
        renditions
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, bytes)| Arc::clone(bytes))
    };
    if let Some(bytes) = kept(&RENDITIONS.lock().unwrap_or_else(PoisonError::into_inner)) {
        return Ok(bytes);
    }
    let _turn = RENDERING.lock().unwrap_or_else(PoisonError::into_inner);
    // Made by another request while this one waited.
    if let Some(bytes) = kept(&RENDITIONS.lock().unwrap_or_else(PoisonError::into_inner)) {
        return Ok(bytes);
    }
    let made = (|| {
        let metadata = std::fs::metadata(path).map_err(|_| ReadFailure::NoCover)?;
        if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
            return Err(ReadFailure::NoCover);
        }
        let source = std::fs::read(path).map_err(|_| ReadFailure::NoCover)?;
        cover::render(&source).map_err(|_| ReadFailure::NoCover)
    })();
    let bytes = Arc::new(made?);
    let mut renditions = RENDITIONS.lock().unwrap_or_else(PoisonError::into_inner);
    renditions.retain(|(p, _)| p != path);
    renditions.push_front((path.to_path_buf(), Arc::clone(&bytes)));
    renditions.truncate(RENDITIONS_KEPT);
    Ok(bytes)
}

/// Where the cover a `cover` frame asks for comes from.
pub(super) enum Source {
    /// This library's artwork file.
    Own(PathBuf),
    /// A guest's track, asked of its owner (the host relaying).
    Relay(Arc<ReadPort>, EntryId),
}

/// Answer the `cover` frame `req` on `tx`, off the session's lock: the
/// rendition, the relayed cover, or why not. `slot` is one of the peer's
/// covers in flight ([`CoverSlot`]), held until the answer is sent; with none
/// free the answer is that the owner cannot answer now.
pub(super) fn serve(tx: Tx, req: u32, source: Option<Source>, slot: Option<CoverSlot>) {
    let send = move |answer: Result<Vec<u8>, ReadFailure>| {
        let frame = match answer {
            Ok(bytes) => Frame::Data { req, bytes },
            Err(failure) => Frame::Fail { req, failure },
        };
        let _ = tx.send(Message::binary(frame.encode()));
    };
    let Some(source) = source else {
        send(Err(ReadFailure::NoCover));
        return;
    };
    let Some(slot) = slot else {
        send(Err(ReadFailure::Unavailable));
        return;
    };
    tauri::async_runtime::spawn_blocking(move || {
        let _slot = slot;
        send(match source {
            Source::Own(path) => rendition(&path).map(|bytes| bytes.to_vec()),
            // Relayed as they came: each listener checks what it takes.
            Source::Relay(port, entry) => match port.cover(entry) {
                Ok(bytes) if bytes.len() <= cover::MAX_COVER_BYTES as usize => Ok(bytes),
                Ok(_) => Err(ReadFailure::NoCover),
                Err(err) => Err(failure_of(&err)),
            },
        });
    });
}

/// The failure a port's read error carries, for the relay.
fn failure_of(err: &std::io::Error) -> ReadFailure {
    match err.get_ref().and_then(|e| e.downcast_ref::<ReadFailure>()) {
        Some(ReadFailure::NoCover) => ReadFailure::NoCover,
        Some(ReadFailure::Gone) => ReadFailure::Gone,
        _ => ReadFailure::Unavailable,
    }
}

/// What a listener holds of one owner's cover.
#[derive(Debug, Clone)]
enum Held {
    Ready(PathBuf),
    Fetching,
    /// Asked for and not had: none, or the owner could not answer; asked
    /// again from then.
    Missing {
        retry_at: Instant,
    },
}

/// A listener's covers for one session.
pub(super) struct CoverStore {
    dir: PathBuf,
    held: HashMap<(ParticipantId, String), Held>,
    fetching: usize,
}

impl CoverStore {
    /// The covers of the session `generation`, in a folder of its own under
    /// `cache_root`; whatever an earlier session left there goes.
    pub(super) fn new(cache_root: &Path, generation: u64) -> Self {
        let parent = cache_root.join(FOLDER);
        let _ = std::fs::remove_dir_all(&parent);
        Self {
            dir: parent.join(generation.to_string()),
            held: HashMap::new(),
            fetching: 0,
        }
    }

    /// The cover this machine holds for `entry`.
    pub(super) fn path(&self, entry: &Entry) -> Option<&Path> {
        let key = entry.cover.as_ref()?;
        match self.held.get(&(entry.owner, key.clone()))? {
            Held::Ready(path) => Some(path),
            _ => None,
        }
    }

    /// The entries whose covers to ask for now: those around the one
    /// playing that this machine does not own and does not hold, a few at a
    /// time.
    pub(super) fn wanted(&mut self, state: &SessionState, me: ParticipantId) -> Vec<Entry> {
        let queue = state.queue();
        let start = state.cursor().saturating_sub(BEHIND);
        let mut wanted = Vec::new();
        for entry in queue.iter().skip(start).take(BEHIND + AHEAD + 1) {
            if self.fetching >= FETCHING_AT_ONCE {
                break;
            }
            let Some(key) = entry.cover.as_ref().filter(|_| entry.owner != me) else {
                continue;
            };
            let slot = (entry.owner, key.clone());
            let ask = match self.held.get(&slot) {
                None => self.held.len() < MAX_HELD,
                Some(Held::Missing { retry_at }) => Instant::now() >= *retry_at,
                Some(_) => false,
            };
            if ask {
                self.held.insert(slot, Held::Fetching);
                self.fetching += 1;
                wanted.push(entry.clone());
            }
        }
        wanted
    }

    fn finished(&mut self, entry: &Entry, got: Got) {
        self.fetching = self.fetching.saturating_sub(1);
        let Some(key) = entry.cover.clone() else {
            return;
        };
        let held = match got {
            Got::Cover(path) => Held::Ready(path),
            Got::None => Held::Missing {
                retry_at: Instant::now() + RETRY_NONE,
            },
            Got::Failed => Held::Missing {
                retry_at: Instant::now() + RETRY_FAILED,
            },
        };
        self.held.insert((entry.owner, key), held);
    }
}

/// What came of asking for a cover.
enum Got {
    Cover(PathBuf),
    /// The owner has none, or what it sent was not taken.
    None,
    /// The owner could not answer now.
    Failed,
}

impl Got {
    fn path(&self) -> Option<&Path> {
        match self {
            Got::Cover(path) => Some(path),
            _ => None,
        }
    }
}

impl Drop for CoverStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Ask for the covers `wanted` through `port`, each checked, written in
/// `dir` and given to the webview; the interface is told when one came.
pub(super) fn fetch(
    app: &AppHandle,
    generation: u64,
    port: Arc<ReadPort>,
    dir: PathBuf,
    wanted: Vec<Entry>,
) {
    for entry in wanted {
        let app = app.clone();
        let port = Arc::clone(&port);
        let dir = dir.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let taken = match port.cover(entry.id) {
                Ok(bytes) => cover::accept(&bytes).map_err(|err| {
                    tracing::debug!(%err, "wavesync: a cover was not taken");
                    Got::None
                }),
                Err(err) => Err(match failure_of(&err) {
                    ReadFailure::NoCover | ReadFailure::Gone => Got::None,
                    _ => Got::Failed,
                }),
            };
            let ws = app.state::<WaveSync>();
            // Written under the session's lock, once it is known to be the
            // same session: its end (which removes the folder) waits for it,
            // and a task that outlived it writes and allows nothing.
            let came = ws.with_covers(generation, |covers| {
                let mut got = match taken {
                    Ok(jpeg) => write(&dir, &jpeg).map_or(Got::Failed, Got::Cover),
                    Err(got) => got,
                };
                // A picture the webview may not read is not shown: it counts
                // as failed, to be asked again, not as one that came.
                if let Some(path) = got.path() {
                    if let Err(err) = app.asset_protocol_scope().allow_file(path) {
                        tracing::warn!(%err, "wavesync: a cover could not be shown");
                        got = Got::Failed;
                    }
                }
                let came = got.path().is_some();
                covers.finished(&entry, got);
                came
            });
            if came == Some(true) {
                ws.emit(&app);
                super::announce::cover_came(&app, generation, &entry);
            }
        });
    }
}

/// `jpeg` under its own hash in `dir`, through a partial file.
fn write(dir: &Path, jpeg: &[u8]) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let name = blake3::hash(jpeg).to_hex();
    let path = dir.join(format!("{}.jpg", &name[..32]));
    if path.is_file() {
        return Some(path);
    }
    let partial = dir.join(format!("{}.part", &name[..32]));
    std::fs::write(&partial, jpeg).ok()?;
    match std::fs::rename(&partial, &path) {
        Ok(()) => Some(path),
        Err(_) => {
            let _ = std::fs::remove_file(&partial);
            None
        }
    }
}

impl WaveSync {
    /// The covers store of the session `generation`, host or guest.
    pub(super) fn with_covers<R>(
        &self,
        generation: u64,
        f: impl FnOnce(&mut CoverStore) -> R,
    ) -> Option<R> {
        let mut inner = self.lock();
        if inner.generation != generation {
            return None;
        }
        match inner.session.as_mut() {
            Some(Session::Host(side)) => Some(f(&mut side.covers)),
            Some(Session::Guest(side)) => Some(f(&mut side.covers)),
            None => None,
        }
    }
}

/// Ask for the covers the session `generation` lacks around the entry
/// playing: a guest of the host, the host of each guest owner.
pub(super) fn want(app: &AppHandle, generation: u64) {
    let ws = app.state::<WaveSync>();
    let asks: Vec<(Arc<ReadPort>, PathBuf, Vec<Entry>)> = {
        let mut inner = ws.lock();
        if inner.generation != generation {
            return;
        }
        match inner.session.as_mut() {
            Some(Session::Guest(side)) => {
                let (Some(replica), Some(me), Some(port)) =
                    (side.replica.as_ref(), side.me, side.follow.port.clone())
                else {
                    return;
                };
                let wanted = side.covers.wanted(replica.state(), me);
                if wanted.is_empty() {
                    return;
                }
                vec![(port, side.covers.dir.clone(), wanted)]
            }
            Some(Session::Host(side)) => {
                let me = side.host.host_id();
                let wanted = side.covers.wanted(side.host.state(), me);
                let mut by_owner: HashMap<ParticipantId, Vec<Entry>> = HashMap::new();
                for entry in wanted {
                    match side.guest_ports.get(&entry.owner) {
                        Some(_) => by_owner.entry(entry.owner).or_default().push(entry),
                        // Its owner gone: asked again later.
                        None => side.covers.finished(&entry, Got::Failed),
                    }
                }
                by_owner
                    .into_iter()
                    .filter_map(|(owner, entries)| {
                        let port = side.guest_ports.get(&owner)?.clone();
                        Some((port, side.covers.dir.clone(), entries))
                    })
                    .collect()
            }
            None => return,
        }
    };
    for (port, dir, wanted) in asks {
        fetch(app, generation, port, dir, wanted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Covers have their own count: a peer asking for covers takes nothing
    /// from the reads behind its playback.
    #[test]
    fn covers_are_counted_apart_from_the_reads() {
        let covers = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let held: Vec<_> = (0..COVERS_PER_PEER)
            .map(|_| CoverSlot::take(&covers).expect("a cover within the cap"))
            .collect();
        assert!(CoverSlot::take(&covers).is_none(), "past the cap");
        assert_eq!(reads.load(Ordering::Acquire), 0);
        let read = super::super::mirror::InFlight::take(&reads);
        assert!(read.is_some(), "a read found no room");
        drop(held);
        assert_eq!(covers.load(Ordering::Acquire), 0, "slots given back");
    }
}
