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
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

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

/// The block the transfer behind playback asks for.
const BLOCK: u32 = 512 * 1024;

/// A file past this is read by range only, never kept whole in memory: the
/// same line a track on a share gets.
const MAX_READ_AHEAD_BYTES: u64 = 512 * 1024 * 1024;

type Answer = Result<Vec<u8>, ReadFailure>;

/// The reads of one joined session.
pub(super) struct ReadPort {
    tx: Tx,
    next: AtomicU32,
    waiting: Mutex<HashMap<u32, mpsc::SyncSender<Answer>>>,
    closed: AtomicBool,
}

impl ReadPort {
    pub(super) fn new(tx: Tx) -> Arc<Self> {
        Arc::new(Self {
            tx,
            next: AtomicU32::new(1),
            waiting: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
        })
    }

    fn waiting(&self) -> std::sync::MutexGuard<'_, HashMap<u32, mpsc::SyncSender<Answer>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `len` bytes of `entry` from `offset`, or why not. Blocks.
    pub(super) fn read(&self, entry: EntryId, offset: u64, len: u32) -> io::Result<Vec<u8>> {
        self.ask(|req| {
            Frame::Read(ReadRequest {
                req,
                entry,
                offset,
                len: len.clamp(1, MAX_READ_LEN),
            })
        })
    }

    /// The cover of `entry`, as its owner sends it (not checked yet), or why
    /// not. Blocks.
    pub(super) fn cover(&self, entry: EntryId) -> io::Result<Vec<u8>> {
        self.ask(|req| Frame::Cover { req, entry })
    }

    /// Send the request `frame` makes with a fresh number, and wait for its
    /// answer.
    fn ask(&self, frame: impl FnOnce(u32) -> Frame) -> io::Result<Vec<u8>> {
        let req = self.next.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = mpsc::sync_channel(1);
        {
            // Checked and registered under the lock `shut` empties, so a
            // read cannot slip in after the session closed.
            let mut waiting = self.waiting();
            if self.closed.load(Ordering::Acquire) {
                return Err(ended());
            }
            waiting.insert(req, send);
        }
        if self.tx.send(Message::binary(frame(req).encode())).is_err() {
            self.waiting().remove(&req);
            return Err(ended());
        }
        let answer = receive.recv_timeout(READ_TIMEOUT);
        self.waiting().remove(&req);
        match answer {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(failure)) => Err(io::Error::other(failure)),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the host did not send the bytes",
            )),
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
        if let Some(waiting) = self.waiting().remove(&req) {
            let _ = waiting.try_send(answer);
        }
    }

    /// The session is over: every read waiting fails now, and every later one
    /// at once.
    fn shut(&self) {
        let mut waiting = self.waiting();
        self.closed.store(true, Ordering::Release);
        waiting.clear();
    }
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

/// The bytes of `path` from `offset`, exactly `span` of them, from a file
/// announced at `size` bytes: what one participant serves another.
pub(super) fn read_file_span(
    path: &std::path::Path,
    size: u64,
    offset: u64,
    span: u64,
) -> Result<Vec<u8>, ReadFailure> {
    let mut file = std::fs::File::open(path).map_err(|_| ReadFailure::Unavailable)?;
    // The file announced is the file served: one rewritten since to another
    // size is not.
    match file.metadata() {
        Ok(m) if m.len() == size => {}
        Ok(_) => return Err(ReadFailure::Changed),
        Err(_) => return Err(ReadFailure::Unavailable),
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|_| ReadFailure::Unavailable)?;
    // Exactly the span: a file cut short since it was looked at is not sent
    // as if its end had come.
    let mut bytes = vec![0u8; span as usize];
    file.read_exact(&mut bytes).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ReadFailure::Changed,
        _ => ReadFailure::Unavailable,
    })?;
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
    let reader = Ranged {
        port: Arc::clone(&port),
        entry,
        pos: 0,
        len,
        block: Vec::new(),
        block_at: 0,
    };
    if len > MAX_READ_AHEAD_BYTES {
        return Ok(Box::new(reader));
    }
    let direct = Ranged {
        port,
        entry,
        pos: 0,
        len,
        block: Vec::new(),
        block_at: 0,
    };
    ReadAhead::spawn(reader, Some(Box::new(direct)), len)
        .map(|source| Box::new(source) as Box<dyn MediaSource>)
        .map_err(|e| e.to_string())
}

/// The bytes of one entry, read from the host a block at a time.
struct Ranged {
    port: Arc<ReadPort>,
    entry: EntryId,
    pos: u64,
    len: u64,
    /// The last block read, which the small reads of a probe land in.
    block: Vec<u8>,
    block_at: u64,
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
            let bytes = self.port.read(self.entry, self.pos, want)?;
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
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let port = ReadPort::new(tx);
        install(Arc::clone(&port));
        close(&port);
        let started = std::time::Instant::now();
        assert!(port.read(entry().id, 0, 10).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(open(&format!("{}-10.flac", "ab".repeat(16))).is_err());
    }

    #[test]
    fn an_answer_reaches_the_read_that_asked() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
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
}
