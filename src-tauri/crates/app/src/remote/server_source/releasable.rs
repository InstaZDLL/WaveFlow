//! A server stream read on a thread of its own, which the player's commands
//! can let go of.
//!
//! A blocking HTTP read cannot be interrupted: a server that stops sending
//! the body holds it up to the client's 30 s limit, and the decoder thread
//! with it, so a Stop or the next load waited as long. A share's reader is
//! let go of by those commands
//! ([`crate::netlib::media::release_starved_readers`]); this one is too. The
//! stream lives on a worker thread that does each read or seek; the decoder
//! waits for the answer and, released, fails at once with the share's
//! released error, which nothing reports. The worker finishes its read on
//! its own and ends with the stream.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use symphonia::core::io::MediaSource;

use crate::netlib::reader::{ReadGuard, STALLED_AFTER};

/// How often a waiting read looks at its guard.
const POLL: Duration = Duration::from_millis(5);

enum Op {
    Read(usize),
    Seek(SeekFrom),
}

enum Answer {
    /// The stream's length, once open.
    Opened(Result<Option<u64>, String>),
    Read(io::Result<Vec<u8>>),
    Seek(io::Result<u64>),
}

pub(crate) struct Releasable {
    ops: Sender<Op>,
    /// Behind a lock for `Sync` only: the decoder alone reads.
    answers: Mutex<Receiver<(Answer, bool)>>,
    guard: Arc<ReadGuard>,
    len: Option<u64>,
    /// As the stream last said: a stream that took over in its file can seek.
    seekable: AtomicBool,
}

impl Releasable {
    /// The stream `open` opens, opened and then read on a worker thread, its
    /// guard registered with the player's commands from the open on: an
    /// open that hangs (up to 10 s to connect, 30 s for the answer) is let go
    /// of too.
    ///
    /// `open` is handed the stream's guard: once it is released, what the
    /// worker still meets (the read it was in, failing when the request
    /// gives up) is the end of a stream nobody waits for, and says nothing
    /// of the server.
    pub(crate) fn open(
        open: impl FnOnce(Arc<ReadGuard>) -> Result<Box<dyn MediaSource>, String> + Send + 'static,
    ) -> Result<Self, String> {
        let (ops, ops_rx) = mpsc::channel::<Op>();
        let (answers_tx, answers) = mpsc::channel();
        let guard = Arc::new(ReadGuard::default());
        crate::netlib::media::register_reader(Arc::downgrade(&guard));
        std::thread::Builder::new()
            .name("server-stream".into())
            .spawn({
                let guard = Arc::clone(&guard);
                move || {
                    let source = match open(guard) {
                        Ok(source) => source,
                        Err(err) => {
                            let _ = answers_tx.send((Answer::Opened(Err(err)), false));
                            return;
                        }
                    };
                    let opened = Answer::Opened(Ok(source.byte_len()));
                    if answers_tx.send((opened, source.is_seekable())).is_ok() {
                        serve(source, ops_rx, answers_tx);
                    }
                }
            })
            .map_err(|err| format!("server stream thread: {err}"))?;
        let mut stream = Self {
            ops,
            answers: Mutex::new(answers),
            guard,
            len: None,
            seekable: AtomicBool::new(false),
        };
        match stream.ask(None).map_err(|err| err.to_string())? {
            Answer::Opened(len) => stream.len = len?,
            _ => return Err("server stream out of step".to_string()),
        }
        Ok(stream)
    }

    /// Hand `op` to the worker (none: the open's answer) and wait for its
    /// answer, unless a command lets go of the stream meanwhile: at once
    /// once released, or once a read asked about counts as stalled, as a
    /// share's read does.
    ///
    /// A command sent before this wait was on record found nothing to let
    /// go of, nor to ask about (a Stop in the moment between the decoder
    /// taking the load and this open): so a read held up that long also
    /// asks the engine's sends whether the load it reads for was stopped or
    /// replaced since it was sent. Only a read held up: one that answers in
    /// time is left to end by the decoder's own look at its commands, which
    /// credits the listen, as it always did. And a release on record comes
    /// before the worker's answer: an error it brings back would otherwise
    /// have the decoder open the library file in the stream's place while
    /// the command that let go of it waits.
    fn ask(&self, op: Option<Op>) -> io::Result<Answer> {
        if self.guard.is_released() {
            return Err(released());
        }
        let _reading = self.guard.reading();
        if let Some(op) = op {
            self.ops
                .send(op)
                .map_err(|_| io::Error::other("server stream closed"))?;
        }
        self.answer(Instant::now())
    }

    /// The worker's answer to what [`Self::ask`] handed it at `since`, or
    /// the released error once the stream is let go of.
    fn answer(&self, since: Instant) -> io::Result<Answer> {
        let answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            match answers.recv_timeout(POLL) {
                Ok(_) if self.guard.is_released() => return Err(released()),
                Ok((answer, seekable)) => {
                    self.seekable.store(seekable, Ordering::Release);
                    return Ok(answer);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("server stream closed"));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.guard.is_released() {
                        return Err(released());
                    }
                    if since.elapsed() >= STALLED_AFTER
                        && (self.guard.is_requested()
                            || crate::audio::engine::replaced().since_accepted())
                    {
                        self.guard.release();
                        return Err(released());
                    }
                }
            }
        }
    }
}

/// The share's released error, which the decoder does not report.
fn released() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        waveflow_core::playback::read_ahead::READ_RELEASED,
    )
}

/// The worker: one op at a time, until the reader is dropped. A reader let go
/// of drops its channels, and the worker ends after the read it was in.
fn serve(mut source: Box<dyn MediaSource>, ops: Receiver<Op>, answers: Sender<(Answer, bool)>) {
    while let Ok(op) = ops.recv() {
        let answer = match op {
            Op::Read(want) => {
                let mut buf = vec![0u8; want];
                Answer::Read(source.read(&mut buf).map(|n| {
                    buf.truncate(n);
                    buf
                }))
            }
            Op::Seek(to) => Answer::Seek(source.seek(to)),
        };
        if answers.send((answer, source.is_seekable())).is_err() {
            return;
        }
    }
}

impl Read for Releasable {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self.ask(Some(Op::Read(buf.len())))? {
            Answer::Read(read) => {
                let bytes = read?;
                buf[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            _ => Err(io::Error::other("server stream out of step")),
        }
    }
}

impl Seek for Releasable {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self.ask(Some(Op::Seek(to)))? {
            Answer::Seek(at) => at,
            _ => Err(io::Error::other("server stream out of step")),
        }
    }
}

impl MediaSource for Releasable {
    fn is_seekable(&self) -> bool {
        self.seekable.load(Ordering::Acquire)
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that stops sending mid-body: a read says it has begun, then
    /// waits until `go` says.
    struct Hangs {
        go: Mutex<Receiver<()>>,
        reading: Mutex<Sender<()>>,
    }

    impl Hangs {
        fn new(go: Receiver<()>) -> (Self, Receiver<()>) {
            let (reading, began) = mpsc::channel();
            let hangs = Self {
                go: Mutex::new(go),
                reading: Mutex::new(reading),
            };
            (hangs, began)
        }
    }

    impl Read for Hangs {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let _ = self.reading.lock().unwrap().send(());
            let _ = self.go.lock().unwrap().recv();
            buf[0] = 7;
            Ok(1)
        }
    }

    impl Seek for Hangs {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            match to {
                SeekFrom::Start(at) => Ok(at),
                _ => Ok(0),
            }
        }
    }

    impl MediaSource for Hangs {
        fn is_seekable(&self) -> bool {
            true
        }

        fn byte_len(&self) -> Option<u64> {
            Some(10)
        }
    }

    /// How long a test waits for what must come at once.
    const SOON: Duration = Duration::from_secs(10);

    /// A read the server holds up is let go of by a command, at once, and
    /// fails with the error nothing reports.
    #[test]
    fn a_hung_read_is_let_go_of() {
        let (go, wait) = mpsc::channel();
        let (hangs, began) = Hangs::new(wait);
        let mut stream =
            Releasable::open(move |_| Ok(Box::new(hangs) as Box<dyn MediaSource>)).unwrap();
        assert_eq!(stream.byte_len(), Some(10));
        assert_eq!(stream.seek(SeekFrom::Start(4)).unwrap(), 4);
        let guard = Arc::clone(&stream.guard);
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4];
            let _ = done.send(stream.read(&mut buf));
        });
        // The worker is in the read, and the decoder waits for it.
        began.recv_timeout(SOON).expect("the read began");
        guard.release();

        let err = result
            .recv_timeout(SOON)
            .expect("a read let go of returns")
            .unwrap_err();
        assert!(err
            .to_string()
            .contains(waveflow_core::playback::read_ahead::READ_RELEASED));
        drop(go);
    }

    /// A release on record comes before the worker's answer, whatever it
    /// brings back. The answer is already there when it is looked for, so
    /// only the look at the answer can say so: no wait runs out first.
    #[test]
    fn a_release_comes_before_the_answer() {
        let (ops, _worker) = mpsc::channel();
        let (worker, answers) = mpsc::channel();
        let stream = Releasable {
            ops,
            answers: Mutex::new(answers),
            guard: Arc::new(ReadGuard::default()),
            len: None,
            seekable: AtomicBool::new(true),
        };
        worker.send((Answer::Read(Ok(vec![7])), true)).unwrap();
        assert!(matches!(
            stream.answer(Instant::now()),
            Ok(Answer::Read(Ok(_)))
        ));

        worker.send((Answer::Read(Ok(vec![7])), true)).unwrap();
        stream.guard.release();
        let err = stream.answer(Instant::now()).err().expect("released");
        assert!(err
            .to_string()
            .contains(waveflow_core::playback::read_ahead::READ_RELEASED));
    }

    /// The bytes come through the worker unchanged when nothing lets go.
    #[test]
    fn a_read_answers_with_the_streams_bytes() {
        let (go, wait) = mpsc::channel();
        go.send(()).unwrap();
        let (hangs, _began) = Hangs::new(wait);
        let mut stream =
            Releasable::open(move |_| Ok(Box::new(hangs) as Box<dyn MediaSource>)).unwrap();
        let mut buf = [0u8; 4];
        assert_eq!(stream.read(&mut buf).unwrap(), 1);
        assert_eq!(buf[0], 7);
    }

    /// An open that fails says why, as the stream's own open would.
    #[test]
    fn an_open_that_fails_says_why() {
        let opened = Releasable::open(|_| Err("refused".to_string()));
        assert_eq!(opened.err().as_deref(), Some("refused"));
    }
}
