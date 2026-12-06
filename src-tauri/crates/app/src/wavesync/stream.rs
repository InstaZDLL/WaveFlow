//! A guest playing the host's track: its bytes, read by range over the
//! session's connection.
//!
//! The decoder opens a track by path, and a path that is a locator goes to
//! `netlib::media::open`; a WaveSync entry is one more kind of locator,
//! `wfnet://wavesync/<entry>-<size>.<ext>`, which that opener hands here.
//! Nothing in it names the host's file: the entry id is the session's, the
//! size is the one the host announced, the extension is the probe's hint.
//!
//! The reads are blocking (the decoder's thread and the read-ahead's ask for
//! bytes and wait), so they meet the connection's async tasks through a
//! [`ReadPort`]: a request goes out on the connection's sending channel, its
//! answer comes back from the read loop through a one-shot std channel. A
//! read that gets no answer in [`READ_TIMEOUT`] fails, and so does every read
//! once the session is over ([`close`]), so a decoder is never left waiting
//! on a session that has ended.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use symphonia::core::io::MediaSource;
use tokio_tungstenite::tungstenite::Message;
use waveflow_core::network_locator;
use waveflow_core::playback::read_ahead::ReadAhead;
use waveflow_core::wavesync::frame::{Frame, ReadFailure, ReadRequest, MAX_READ_LEN};
use waveflow_core::wavesync::{Entry, EntryId};

use super::Tx;

/// The locator source a WaveSync entry is read under.
pub const LOCATOR_SOURCE: &str = "wavesync";

/// How long one ranged read waits for the host.
const READ_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a read the owner refused for want of room (its reads in flight
/// all taken) is asked again before it fails, and the first wait between two
/// asks, doubled each time.
const BUSY_RETRY_FOR: Duration = Duration::from_secs(3);
const BUSY_FIRST_WAIT: Duration = Duration::from_millis(25);

/// The block the transfer behind playback asks for.
const BLOCK: u32 = 512 * 1024;

/// A file past this is read by range only, never kept whole in memory: the
/// same line a track on a share gets.
const MAX_READ_AHEAD_BYTES: u64 = 512 * 1024 * 1024;

/// A read waiting this long when a command replaces what plays is let go:
/// on a LAN an answer takes milliseconds. The line a share's read gets.
const STALLED_AFTER: Duration = Duration::from_secs(1);

/// How often a waiting read looks whether it was let go.
const RELEASE_POLL: Duration = Duration::from_millis(100);

type Answer = Result<Vec<u8>, ReadFailure>;

/// The reads of one joined session.
///
/// A guest's port outlives a dropped connection (lot 7): the decoder's
/// source holds it, so while the guest reconnects the port is suspended
/// ([`Self::suspend`]) rather than closed, a read waits for the new
/// connection ([`Self::relink`]) within its own timeout, and one that was
/// in flight on the old connection is asked again on the new one.
pub(super) struct ReadPort {
    /// The connection reads go out on; `None` while suspended.
    link: Mutex<Option<Tx>>,
    /// Woken when the link comes back or the port closes.
    relinked: Condvar,
    /// Bumped at each suspension: a read whose answer the dropped
    /// connection took is asked again rather than failed.
    drops: AtomicU64,
    next: AtomicU32,
    waiting: Mutex<HashMap<u32, (mpsc::SyncSender<Answer>, Instant)>>,
    closed: AtomicBool,
    /// Bumped each time this port's stalled reads are let go: a read asked
    /// again for want of room stops asking, and one still in time is let go
    /// once it stalls too.
    releases: AtomicU64,
}

impl ReadPort {
    pub(super) fn new(tx: Tx) -> Arc<Self> {
        Arc::new(Self {
            link: Mutex::new(Some(tx)),
            relinked: Condvar::new(),
            drops: AtomicU64::new(0),
            next: AtomicU32::new(1),
            waiting: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            releases: AtomicU64::new(0),
        })
    }

    #[allow(clippy::type_complexity)]
    fn waiting(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<u32, (mpsc::SyncSender<Answer>, Instant)>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `len` bytes of `entry` from `offset`, or why not. Blocks.
    ///
    /// An owner with no room for one more read answers that it cannot now:
    /// that is asked again for a while ([`BUSY_RETRY_FOR`]), since the reads
    /// behind playback must not fail because others were in flight.
    pub(super) fn read(&self, entry: EntryId, offset: u64, len: u32) -> io::Result<Vec<u8>> {
        self.read_since(self.releases(), entry, offset, len)
    }

    /// [`Self::read`], let go once it stalls if the port's stalled reads were
    /// let go since its count of releases was `releases`.
    fn read_since(
        &self,
        releases: u64,
        entry: EntryId,
        offset: u64,
        len: u32,
    ) -> io::Result<Vec<u8>> {
        let started = Instant::now();
        // One deadline for every try: a read asked again after a drop has
        // what is left of its time, not a new one.
        let deadline = started + READ_TIMEOUT;
        let mut wait = BUSY_FIRST_WAIT;
        loop {
            let answer = self.ask(releases, deadline, |req| {
                Frame::Read(ReadRequest {
                    req,
                    entry,
                    offset,
                    len: len.clamp(1, MAX_READ_LEN),
                })
            });
            match answer {
                // The connection dropped under it: asked again on the next
                // one, within the read's own time.
                Err(err) if is_dropped(&err) && Instant::now() < deadline => {
                    if self.releases() != releases {
                        return Err(let_go());
                    }
                }
                Err(err) if is_busy(&err) => {
                    // Let go before it was asked again: not asked again, and
                    // said as a read let go, so the source's other reader
                    // is let go in turn once it stalls. Checked before the
                    // budget: a last refusal says it too.
                    if self.releases() != releases {
                        return Err(let_go());
                    }
                    if started.elapsed() + wait >= BUSY_RETRY_FOR {
                        return Err(err);
                    }
                    std::thread::sleep(wait);
                    if self.releases() != releases {
                        return Err(let_go());
                    }
                    wait = (wait * 2).min(Duration::from_millis(400));
                }
                answer => return answer,
            }
        }
    }

    /// How many times this port's stalled reads were let go.
    fn releases(&self) -> u64 {
        self.releases.load(Ordering::Acquire)
    }

    /// The cover of `entry`, as its owner sends it (not checked yet), or why
    /// not. Blocks.
    pub(super) fn cover(&self, entry: EntryId) -> io::Result<Vec<u8>> {
        self.ask(
            self.releases.load(Ordering::Acquire),
            Instant::now() + READ_TIMEOUT,
            |req| Frame::Cover { req, entry },
        )
    }

    /// Send the request `frame` makes with a fresh number, and wait for its
    /// answer. `releases` is the port's count of releases when the read
    /// began, read before anything was asked: a release since, between two
    /// tries of the same read included, lets this one go once it stalls. The
    /// answer, and the connection while the port is suspended, are waited for
    /// until `deadline` at most.
    fn ask(
        &self,
        releases: u64,
        deadline: Instant,
        frame: impl FnOnce(u32) -> Frame,
    ) -> io::Result<Vec<u8>> {
        let (tx, drops) = self.link_within(releases, deadline)?;
        let req = self.next.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = mpsc::sync_channel(1);
        {
            // Checked and registered under the lock `shut` and `suspend`
            // empty, so a read cannot slip in after the session closed, nor
            // wait on a connection already dropped.
            let mut waiting = self.waiting();
            if self.closed.load(Ordering::Acquire) {
                return Err(ended());
            }
            if self.drops.load(Ordering::Acquire) != drops {
                return Err(dropped());
            }
            waiting.insert(req, (send, Instant::now()));
        }
        if tx.send(Message::binary(frame(req).encode())).is_err() {
            self.waiting().remove(&req);
            if self.closed.load(Ordering::Acquire) {
                return Err(ended());
            }
            // The connection was cut before anything suspended the port (its
            // writer stopped first): the port lets go of it here, so the
            // read is asked again on the next one rather than on this one.
            self.drop_link(&tx);
            return Err(dropped());
        }
        // Waited for in slices: a command that replaces what plays while
        // this read is still in time lets it go too, once it has stalled,
        // rather than after the whole timeout.
        let asked_at = Instant::now();
        let answer = loop {
            match receive.recv_timeout(RELEASE_POLL) {
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let waited = asked_at.elapsed();
                    if Instant::now() >= deadline {
                        break Err(mpsc::RecvTimeoutError::Timeout);
                    }
                    if waited >= STALLED_AFTER && self.releases.load(Ordering::Acquire) != releases
                    {
                        break Err(mpsc::RecvTimeoutError::Disconnected);
                    }
                }
                answer => break answer,
            }
        };
        self.waiting().remove(&req);
        match answer {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(failure)) => Err(io::Error::other(failure)),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the host did not send the bytes",
            )),
            // The connection it went out on dropped: to be asked again.
            Err(mpsc::RecvTimeoutError::Disconnected)
                if !self.closed.load(Ordering::Acquire)
                    && self.drops.load(Ordering::Acquire) != drops =>
            {
                Err(dropped())
            }
            // Let go for a newer load, or the session is over.
            Err(mpsc::RecvTimeoutError::Disconnected) if !self.closed.load(Ordering::Acquire) => {
                Err(let_go())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ended()),
        }
    }

    /// A binary frame from the host: the answer to one read.
    pub(super) fn answer(&self, frame: &[u8]) {
        let (req, answer) = match Frame::decode(frame) {
            Ok(Frame::Data { req, bytes }) => (req, Ok(bytes)),
            Ok(Frame::Fail { req, failure }) => (req, Err(failure)),
            _ => return,
        };
        if let Some((waiting, _)) = self.waiting().remove(&req) {
            let _ = waiting.try_send(answer);
        }
    }

    /// Fail every read that has waited [`STALLED_AFTER`]: the port and the
    /// reads still answered in time stay.
    fn release_stalled(&self) {
        self.releases.fetch_add(1, Ordering::AcqRel);
        self.waiting()
            .retain(|_, (_, since)| since.elapsed() < STALLED_AFTER);
    }

    /// The session is over: every read waiting fails now, and every later one
    /// at once.
    fn shut(&self) {
        let mut waiting = self.waiting();
        self.closed.store(true, Ordering::Release);
        waiting.clear();
        drop(waiting);
        let _link = self.link();
        self.relinked.notify_all();
    }

    fn link(&self) -> std::sync::MutexGuard<'_, Option<Tx>> {
        self.link.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The connection to the host dropped: reads wait for the next one, and
    /// those in flight on this one are asked again there.
    pub(super) fn suspend(&self) {
        let mut link = self.link();
        *link = None;
        self.drops.fetch_add(1, Ordering::AcqRel);
        self.waiting().clear();
    }

    /// [`Self::suspend`], if the port still sends on `tx`: a link put in
    /// its place meanwhile is kept.
    fn drop_link(&self, tx: &Tx) {
        let mut link = self.link();
        if link.as_ref().is_some_and(|t| t.same(tx)) {
            *link = None;
            self.drops.fetch_add(1, Ordering::AcqRel);
            self.waiting().clear();
        }
    }

    /// The guest is back on a new connection: reads go out on `tx`.
    pub(super) fn relink(&self, tx: Tx) {
        let mut link = self.link();
        *link = Some(tx);
        self.relinked.notify_all();
    }

    /// The connection to send a read on, with the count of drops it belongs
    /// to (both read under the lock `suspend` takes, so they match), waiting
    /// for one while the port is suspended, until `deadline` at most, and let
    /// go once a command let the port's reads go after it has waited
    /// [`STALLED_AFTER`].
    fn link_within(&self, releases: u64, deadline: Instant) -> io::Result<(Tx, u64)> {
        let since = Instant::now();
        let mut link = self.link();
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Err(ended());
            }
            if let Some(tx) = link.as_ref() {
                return Ok((tx.clone(), self.drops.load(Ordering::Acquire)));
            }
            let waited = since.elapsed();
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the host could not be reached again",
                ));
            };
            if waited >= STALLED_AFTER && self.releases() != releases {
                return Err(let_go());
            }
            link = self
                .relinked
                .wait_timeout(link, RELEASE_POLL.min(left))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Whether a read failed because its owner had no room for it now.
/// What a read let go for a command says.
const LET_GO: &str = "the read was let go for another track";

fn let_go() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, LET_GO)
}

fn is_let_go(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::TimedOut && err.to_string() == LET_GO
}

fn is_busy(err: &io::Error) -> bool {
    err.get_ref()
        .and_then(|e| e.downcast_ref::<ReadFailure>())
        .is_some_and(|f| *f == ReadFailure::Unavailable)
}

/// What a read whose connection dropped under it says, before it is asked
/// again on the next one.
const DROPPED: &str = "the connection to the host dropped";

fn dropped() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionReset, DROPPED)
}

fn is_dropped(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::ConnectionReset && err.to_string() == DROPPED
}

fn ended() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "the WaveSync session is over")
}

/// Where the decoder's reads of an entry go: on a guest, to the host
/// (`default`); on the host, to the guest who owns the entry (`by_entry`).
#[derive(Default)]
struct Routes {
    default: Option<Arc<ReadPort>>,
    by_entry: HashMap<EntryId, Arc<ReadPort>>,
}

fn routes() -> std::sync::MutexGuard<'static, Routes> {
    static ROUTES: OnceLock<Mutex<Routes>> = OnceLock::new();
    ROUTES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Make `port` the one the decoder reads through (a guest's, to its host).
pub(super) fn install(port: Arc<ReadPort>) {
    let previous = routes().default.replace(port);
    if let Some(previous) = previous {
        previous.shut();
    }
}

/// On the host: read `entry` from its owner, through `port`.
pub(super) fn route(entry: EntryId, port: Arc<ReadPort>) {
    routes().by_entry.insert(entry, port);
}

/// On the host: `entry` left the queue; nothing reads it any more.
pub(super) fn unroute(entry: EntryId) {
    routes().by_entry.remove(&entry);
}

/// A command replaces what plays: the decoder may be held in a read the
/// owner does not answer, which would hold the command until the read's own
/// timeout. Every read stalled that long fails now, the session's port stays.
pub fn release_stalled_reads() {
    let ports: Vec<Arc<ReadPort>> = {
        let routes = routes();
        routes
            .default
            .iter()
            .chain(routes.by_entry.values())
            .cloned()
            .collect()
    };
    for port in ports {
        port.release_stalled();
    }
}

/// Stop every read of `port`, and forget every route through it.
pub(super) fn close(port: &Arc<ReadPort>) {
    port.shut();
    let mut routes = routes();
    if routes
        .default
        .as_ref()
        .is_some_and(|p| Arc::ptr_eq(p, port))
    {
        routes.default = None;
    }
    routes.by_entry.retain(|_, p| !Arc::ptr_eq(p, port));
}

/// A file one participant serves another, as it was when it was announced:
/// a read finds that file or nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ServedFile {
    pub path: std::path::PathBuf,
    /// Its size, the entry's.
    pub size: u64,
    /// Its modification time then, where the system keeps one.
    pub modified: Option<std::time::SystemTime>,
}

impl ServedFile {
    pub(super) fn new(path: std::path::PathBuf, metadata: &std::fs::Metadata) -> Self {
        Self {
            path,
            size: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }

    /// Whether `metadata` is still the file announced: the same size and
    /// the same modification time. A tag edit that keeps the size, or a
    /// replacement of the same length, is another file.
    fn unchanged(&self, metadata: &std::fs::Metadata) -> bool {
        metadata.len() == self.size && metadata.modified().ok() == self.modified
    }
}

/// The bytes of `served` from `offset`, exactly `span` of them: what one
/// participant serves another.
pub(super) fn read_file_span(
    served: &ServedFile,
    offset: u64,
    span: u64,
) -> Result<Vec<u8>, ReadFailure> {
    let mut file = std::fs::File::open(&served.path).map_err(|_| ReadFailure::Unavailable)?;
    // The file announced is the file served: one rewritten since is not,
    // whatever its size, since the listeners already hold bytes of the first.
    // Asked before the read and again after it, since an open file can still
    // be rewritten while it is read.
    let same = |file: &std::fs::File| match file.metadata() {
        Ok(m) if served.unchanged(&m) => Ok(()),
        Ok(_) => Err(ReadFailure::Changed),
        Err(_) => Err(ReadFailure::Unavailable),
    };
    same(&file)?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|_| ReadFailure::Unavailable)?;
    // Exactly the span: a file cut short since it was looked at is not sent
    // as if its end had come.
    let mut bytes = vec![0u8; span as usize];
    file.read_exact(&mut bytes).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ReadFailure::Changed,
        _ => ReadFailure::Unavailable,
    })?;
    same(&file)?;
    Ok(bytes)
}

/// The locator the decoder opens `entry` under.
pub(super) fn locator(entry: &Entry) -> Option<String> {
    let hex = entry.id.to_string();
    let hex = hex.strip_prefix(EntryId::PREFIX)?;
    let ext: String = entry
        .codec
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    let ext = if ext.is_empty() { "bin".into() } else { ext };
    network_locator::build(LOCATOR_SOURCE, &format!("{hex}-{}.{ext}", entry.size))
}

/// Open the entry `path` names (the locator's path, after its source), for
/// the decoder.
pub fn open(path: &str) -> Result<Box<dyn MediaSource>, String> {
    let stem = path.split('.').next().unwrap_or_default();
    let (hex, size) = stem
        .split_once('-')
        .ok_or_else(|| "bad WaveSync locator".to_string())?;
    let entry: EntryId = format!("{}{hex}", EntryId::PREFIX)
        .parse()
        .map_err(|_| "bad WaveSync locator".to_string())?;
    let len: u64 = size
        .parse()
        .map_err(|_| "bad WaveSync locator".to_string())?;
    let port = {
        let routes = routes();
        routes
            .by_entry
            .get(&entry)
            .or(routes.default.as_ref())
            .cloned()
    }
    .ok_or_else(|| "no WaveSync session".to_string())?;
    source(port, entry, len)
}

/// The decoder's source for `len` bytes of `entry`, read through `port`: a
/// read ahead with a second reader for what it has not reached, or the
/// reader alone for a file too long to hold.
///
/// The two readers share what was let go: once a read of either is let go
/// for a command, the next of the other (the read ahead falls back to it)
/// is let go as soon as it stalls too, rather than holding the decoder, and
/// the command, for a whole timeout. A read the owner answers ends that.
fn source(port: Arc<ReadPort>, entry: EntryId, len: u64) -> Result<Box<dyn MediaSource>, String> {
    let let_go = Arc::new(AtomicU64::new(NOT_LET_GO));
    let ranged = |port| Ranged {
        port,
        entry,
        pos: 0,
        len,
        block: Vec::new(),
        block_at: 0,
        let_go: Arc::clone(&let_go),
    };
    let reader = ranged(Arc::clone(&port));
    if len > MAX_READ_AHEAD_BYTES {
        return Ok(Box::new(reader));
    }
    ReadAhead::spawn(reader, Some(Box::new(ranged(port))), len)
        .map(|source| Box::new(source) as Box<dyn MediaSource>)
        .map_err(|e| e.to_string())
}

/// No read of the source was let go.
const NOT_LET_GO: u64 = u64::MAX;

/// The bytes of one entry, read from the host a block at a time.
struct Ranged {
    port: Arc<ReadPort>,
    entry: EntryId,
    pos: u64,
    len: u64,
    /// The last block read, which the small reads of a probe land in.
    block: Vec<u8>,
    block_at: u64,
    /// The port's count of releases a read of this source was let go
    /// under, shared by its two readers, or [`NOT_LET_GO`].
    let_go: Arc<AtomicU64>,
}

impl Read for Ranged {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let in_block =
            self.pos >= self.block_at && self.pos < self.block_at + self.block.len() as u64;
        if !in_block {
            let want = u32::try_from((self.len - self.pos).min(u64::from(BLOCK))).unwrap_or(BLOCK);
            // Counted from before the read let go, if one was: a release
            // already came, and this read is let go as soon as it stalls.
            let since = self.let_go.load(Ordering::Acquire);
            let releases = if since == NOT_LET_GO {
                self.port.releases()
            } else {
                since
            };
            let bytes = match self.port.read_since(releases, self.entry, self.pos, want) {
                Ok(bytes) => bytes,
                Err(err) => {
                    if is_let_go(&err) {
                        self.let_go.store(releases, Ordering::Release);
                    }
                    return Err(err);
                }
            };
            // The owner answered: the stall is over.
            if since != NOT_LET_GO {
                let _ = self.let_go.compare_exchange(
                    since,
                    NOT_LET_GO,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
            // Short of the length announced, nothing is not the end.
            if bytes.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the host sent nothing before the end of the file",
                ));
            }
            // More than was asked would run past the length announced.
            if bytes.len() > want as usize {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the host sent more than was asked",
                ));
            }
            self.block = bytes;
            self.block_at = self.pos;
        }
        let start = (self.pos - self.block_at) as usize;
        let n = buf.len().min(self.block.len() - start);
        buf[..n].copy_from_slice(&self.block[start..start + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Ranged {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        let target = target
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        self.pos = target;
        Ok(target)
    }
}

impl MediaSource for Ranged {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waveflow_core::wavesync::ParticipantId;

    fn entry() -> Entry {
        Entry {
            id: EntryId::from_bytes([0xab; 16]),
            owner: ParticipantId(1),
            title: "T".into(),
            artists: vec![],
            album: None,
            duration_ms: 1_000,
            codec: "flac".into(),
            sample_rate: 44_100,
            channels: 2,
            size: 1_234,
            full_hash: None,
            cover: None,
            gain: None,
        }
    }

    #[test]
    fn a_locator_names_the_entry_its_size_and_a_hint_only() {
        let locator = locator(&entry()).unwrap();
        assert_eq!(
            locator,
            format!("wfnet://wavesync/{}-1234.flac", "ab".repeat(16))
        );
        assert!(network_locator::is_locator(&locator));
        let parsed = network_locator::parse(&locator).unwrap();
        assert_eq!(parsed.source, LOCATOR_SOURCE);
    }

    #[test]
    fn a_read_after_the_session_ended_fails_at_once() {
        let (tx, _rx) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        install(Arc::clone(&port));
        close(&port);
        let started = std::time::Instant::now();
        assert!(port.read(entry().id, 0, 10).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(open(&format!("{}-10.flac", "ab".repeat(16))).is_err());
    }

    /// A read the owner does not answer is let go when a command replaces
    /// what plays: at once once it has stalled, and one still in time when it
    /// stalls in turn, not after the whole timeout; the session's port stays
    /// open.
    #[test]
    fn a_stalled_read_is_let_go_and_the_port_stays() {
        let (tx, _rx) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        let reader = Arc::clone(&port);
        let reading = std::thread::spawn(move || {
            let started = Instant::now();
            let read = reader.read(entry().id, 0, 10);
            (read, started.elapsed())
        });
        // Let go early: the read is still in time and keeps waiting, until
        // it stalls in turn.
        std::thread::sleep(Duration::from_millis(200));
        port.release_stalled();
        assert_eq!(port.waiting().len(), 1);
        let (read, waited) = reading.join().unwrap();
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(waited >= STALLED_AFTER, "{waited:?}");
        assert!(waited < STALLED_AFTER * 3, "{waited:?}");
        assert!(!port.closed.load(Ordering::Acquire));
    }

    /// A release that came before this try of a read, between two tries of
    /// it, still lets it go once it stalls.
    #[test]
    fn a_release_between_two_tries_still_lets_the_read_go() {
        let (tx, _rx) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        let began = port.releases.load(Ordering::Acquire);
        port.release_stalled();
        let started = Instant::now();
        let read = port.ask(began, started + READ_TIMEOUT, |req| Frame::Cover {
            req,
            entry: entry().id,
        });
        let waited = started.elapsed();
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(waited >= STALLED_AFTER, "{waited:?}");
        assert!(waited < STALLED_AFTER * 3, "{waited:?}");
    }

    /// A read ahead whose transfer was let go for a command falls back to
    /// its second reader: that read is let go once it stalls too, not after
    /// the whole timeout, so the decoder, and the command, do not wait 15 s
    /// on an owner that does not answer.
    #[test]
    fn a_read_ahead_let_go_does_not_wait_on_its_second_reader() {
        let (tx, _rx) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        let mut source = source(Arc::clone(&port), entry().id, 1_000).unwrap();
        let reading = std::thread::spawn(move || {
            let started = Instant::now();
            let mut buf = [0u8; 10];
            let read = source.read(&mut buf);
            (read, started.elapsed())
        });
        // The transfer's read has stalled: a command lets it go.
        std::thread::sleep(STALLED_AFTER + Duration::from_millis(200));
        port.release_stalled();
        let (read, waited) = reading.join().unwrap();
        assert!(read.is_err());
        assert!(waited < STALLED_AFTER * 4, "{waited:?}");
    }

    #[test]
    fn an_answer_reaches_the_read_that_asked() {
        let (tx, mut rx) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        let host = Arc::clone(&port);
        let answering = std::thread::spawn(move || {
            let Some(Message::Binary(frame)) = rx.blocking_recv() else {
                panic!("no read sent");
            };
            let Ok(Frame::Read(request)) = Frame::decode(&frame) else {
                panic!("not a read");
            };
            assert_eq!((request.offset, request.len), (5, 3));
            host.answer(
                &Frame::Data {
                    req: request.req,
                    bytes: vec![1, 2, 3],
                }
                .encode(),
            );
        });
        assert_eq!(port.read(entry().id, 5, 3).unwrap(), vec![1, 2, 3]);
        answering.join().unwrap();
    }

    /// The connection to the host drops under a read (lot 7): the read
    /// waits for the guest to come back and is asked again on the new
    /// connection, so the track goes on.
    #[test]
    fn a_read_waits_out_a_dropped_connection_and_is_asked_again() {
        let (tx, mut rx) = super::super::outbox::channel();
        let (again, mut rx_again) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        let host = Arc::clone(&port);
        let answering = std::thread::spawn(move || {
            let Some(Message::Binary(_)) = rx.blocking_recv() else {
                panic!("no read sent");
            };
            // Its answer is lost with the connection.
            host.suspend();
            std::thread::sleep(Duration::from_millis(300));
            host.relink(again);
            let Some(Message::Binary(frame)) = rx_again.blocking_recv() else {
                panic!("not asked again");
            };
            let Ok(Frame::Read(request)) = Frame::decode(&frame) else {
                panic!("not a read");
            };
            assert_eq!((request.offset, request.len), (9, 2));
            host.answer(
                &Frame::Data {
                    req: request.req,
                    bytes: vec![4, 5],
                }
                .encode(),
            );
        });
        assert_eq!(port.read(entry().id, 9, 2).unwrap(), vec![4, 5]);
        answering.join().unwrap();
    }

    /// The connection is cut before the port is suspended: the read is not
    /// failed for it, nor sent again on the cut one, but waits for the next
    /// connection and is asked there.
    #[test]
    fn a_read_on_a_connection_cut_before_the_suspension_waits_for_the_next() {
        let (tx, _rx) = super::super::outbox::channel();
        let (again, mut rx_again) = super::super::outbox::channel();
        tx.cut();
        let port = ReadPort::new(tx);
        let host = Arc::clone(&port);
        let answering = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            host.relink(again);
            let Some(Message::Binary(frame)) = rx_again.blocking_recv() else {
                panic!("not asked on the next connection");
            };
            let Ok(Frame::Read(request)) = Frame::decode(&frame) else {
                panic!("not a read");
            };
            host.answer(
                &Frame::Data {
                    req: request.req,
                    bytes: vec![7],
                }
                .encode(),
            );
        });
        assert_eq!(port.read(entry().id, 0, 1).unwrap(), vec![7]);
        answering.join().unwrap();
    }

    /// A port relinked before a read on the cut connection lets go of it
    /// keeps the new link.
    #[test]
    fn letting_go_of_a_cut_connection_keeps_a_newer_link() {
        let (old, _rx_old) = super::super::outbox::channel();
        let (new, _rx_new) = super::super::outbox::channel();
        let port = ReadPort::new(new.clone());
        port.drop_link(&old);
        assert!(port.link().as_ref().is_some_and(|t| t.same(&new)));
        port.drop_link(&new);
        assert!(port.link().is_none());
    }

    /// A session that ends while the guest is away fails the read waiting
    /// for the connection at once.
    #[test]
    fn a_read_waiting_for_the_connection_fails_when_the_session_ends() {
        let (tx, _rx) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        port.suspend();
        let ending = Arc::clone(&port);
        let started = Instant::now();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            close(&ending);
        });
        let err = port.read(entry().id, 0, 1).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotConnected);
        assert!(started.elapsed() < Duration::from_secs(2));
        closer.join().unwrap();
    }

    /// The owner's reads in flight were all taken (covers, the read-ahead, a
    /// seek): the read is asked again rather than failing the track.
    #[test]
    fn a_read_refused_for_want_of_room_is_asked_again() {
        let (tx, mut rx) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        let host = Arc::clone(&port);
        let answering = std::thread::spawn(move || {
            for answer in [None, None, Some(vec![7u8, 8])] {
                let Some(Message::Binary(frame)) = rx.blocking_recv() else {
                    panic!("no read sent");
                };
                let Ok(Frame::Read(request)) = Frame::decode(&frame) else {
                    panic!("not a read");
                };
                let frame = match answer {
                    Some(bytes) => Frame::Data {
                        req: request.req,
                        bytes,
                    },
                    None => Frame::Fail {
                        req: request.req,
                        failure: ReadFailure::Unavailable,
                    },
                };
                host.answer(&frame.encode());
            }
        });
        assert_eq!(port.read(entry().id, 0, 2).unwrap(), vec![7, 8]);
        answering.join().unwrap();
    }

    /// A read refused for want of room while a command let the port's reads
    /// go is not asked again, and fails as a read let go.
    #[test]
    fn a_read_refused_after_a_release_fails_as_let_go() {
        let (tx, mut rx) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        let host = Arc::clone(&port);
        let answering = std::thread::spawn(move || {
            let Some(Message::Binary(frame)) = rx.blocking_recv() else {
                panic!("no read sent");
            };
            let Ok(Frame::Read(request)) = Frame::decode(&frame) else {
                panic!("not a read");
            };
            host.release_stalled();
            host.answer(
                &Frame::Fail {
                    req: request.req,
                    failure: ReadFailure::Unavailable,
                }
                .encode(),
            );
        });
        let asked = port.next.load(Ordering::Relaxed);
        let err = port.read(entry().id, 0, 2).unwrap_err();
        assert!(is_let_go(&err), "{err}");
        // Asked once, not again.
        assert_eq!(port.next.load(Ordering::Relaxed), asked + 1);
        answering.join().unwrap();
    }

    /// A tag edit that keeps the file's size is still another file: the
    /// listeners hold bytes of the first, and new ones under the same entry
    /// would be spliced into them.
    #[test]
    fn a_file_rewritten_to_the_same_size_is_not_served() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.flac");
        std::fs::write(&path, b"abcdefgh").unwrap();
        let first = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(first)
            .unwrap();
        let served = ServedFile::new(path.clone(), &std::fs::metadata(&path).unwrap());
        assert_eq!(read_file_span(&served, 2, 3).unwrap(), b"cde");

        let mut file = std::fs::File::options().write(true).open(&path).unwrap();
        file.write_all(b"ABCDEFGH").unwrap();
        file.set_modified(first + Duration::from_secs(60)).unwrap();
        drop(file);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), served.size);
        assert_eq!(read_file_span(&served, 2, 3), Err(ReadFailure::Changed));
    }

    #[test]
    fn a_read_refused_for_another_reason_fails_at_once() {
        let (tx, mut rx) = super::super::outbox::channel();
        let port = ReadPort::new(tx);
        let host = Arc::clone(&port);
        let answering = std::thread::spawn(move || {
            let Some(Message::Binary(frame)) = rx.blocking_recv() else {
                panic!("no read sent");
            };
            let Ok(Frame::Read(request)) = Frame::decode(&frame) else {
                panic!("not a read");
            };
            host.answer(
                &Frame::Fail {
                    req: request.req,
                    failure: ReadFailure::Changed,
                }
                .encode(),
            );
        });
        assert!(port.read(entry().id, 0, 2).is_err());
        answering.join().unwrap();
    }
}
