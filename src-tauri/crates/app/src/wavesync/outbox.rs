//! What a connection has to send, waiting for its socket: a channel that
//! counts its bytes.
//!
//! Sending stays a call, never a wait, so that no task holds the session's
//! lock across one. What a peer is sent is bounded instead: a read or a
//! cover is answered as soon as it is read, and its slot of the read caps
//! is given back then, before the socket has written it, so the caps alone
//! do not bound what waits for a peer that asks and never reads. Past
//! [`MAX_QUEUED`] bytes waiting, or a write that does not go out within
//! [`WRITE_STALL`], the connection is cut: its writer stops,
//! and the task reading it ends the peer's part as a lost connection.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::SinkExt;
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::Message;

/// The most bytes that wait for one peer's socket. Four reads of a megabyte,
/// eight covers and the queue's messages fit several times over.
pub(super) const MAX_QUEUED: usize = 16 * 1024 * 1024;

/// How long one message may take to be written before the peer is taken for
/// one that no longer reads.
pub(super) const WRITE_STALL: Duration = Duration::from_secs(30);

/// A connection's bytes in waiting, and whether it was cut.
#[derive(Default)]
struct Queued {
    bytes: AtomicUsize,
    cut: AtomicBool,
    cut_now: Notify,
}

impl Queued {
    fn cut(&self) {
        if !self.cut.swap(true, Ordering::AcqRel) {
            self.cut_now.notify_waiters();
        }
    }

    async fn until_cut(&self) {
        let cut = self.cut_now.notified();
        if self.cut.load(Ordering::Acquire) {
            return;
        }
        cut.await;
    }
}

/// The sending half of a connection: what goes out is queued here and
/// written by the connection's own task ([`write_loop`]).
#[derive(Clone)]
pub(super) struct Tx {
    inner: mpsc::UnboundedSender<Message>,
    queued: Arc<Queued>,
}

/// Sending failed: the connection is gone or was cut.
#[derive(Debug)]
pub(super) struct Closed;

/// The receiving half, for [`write_loop`].
pub(super) struct Rx {
    inner: mpsc::UnboundedReceiver<Message>,
    queued: Arc<Queued>,
}

#[cfg(test)]
impl Rx {
    /// The next message queued, for a test standing in for the socket.
    pub(super) fn blocking_recv(&mut self) -> Option<Message> {
        let message = self.inner.blocking_recv()?;
        self.queued.bytes.fetch_sub(message.len(), Ordering::AcqRel);
        Some(message)
    }
}

pub(super) fn channel() -> (Tx, Rx) {
    let (inner, rx) = mpsc::unbounded_channel();
    let queued = Arc::new(Queued::default());
    (
        Tx {
            inner,
            queued: Arc::clone(&queued),
        },
        Rx { inner: rx, queued },
    )
}

impl Tx {
    /// Queue `message`; past [`MAX_QUEUED`] bytes waiting, cut the connection
    /// instead.
    pub(super) fn send(&self, message: Message) -> Result<(), Closed> {
        if self.queued.cut.load(Ordering::Acquire) {
            return Err(Closed);
        }
        let len = message.len();
        let before = self.queued.bytes.fetch_add(len, Ordering::AcqRel);
        if before.saturating_add(len) > MAX_QUEUED {
            self.queued.bytes.fetch_sub(len, Ordering::AcqRel);
            tracing::warn!("wavesync: a peer does not read what it is sent; cutting it off");
            self.queued.cut();
            return Err(Closed);
        }
        self.inner.send(message).map_err(|_| {
            self.queued.bytes.fetch_sub(len, Ordering::AcqRel);
            Closed
        })
    }

    /// Cut the connection now: its writer stops and the task reading it
    /// ends. For a connection known dead (one the peer came back on another
    /// way, one that went silent), whose writer would otherwise wait out
    /// [`WRITE_STALL`].
    pub(super) fn cut(&self) {
        self.queued.cut();
    }

    /// Whether `other` sends on the same connection as this one.
    pub(super) fn same(&self, other: &Tx) -> bool {
        Arc::ptr_eq(&self.queued, &other.queued)
    }

    /// What the task reading the connection waits on: unlike a `Tx`, it
    /// does not keep the connection's writer going.
    pub(super) fn cut_watch(&self) -> CutWatch {
        CutWatch(Arc::clone(&self.queued))
    }
}

/// Tells when a connection was cut ([`Tx::cut_watch`]).
pub(super) struct CutWatch(Arc<Queued>);

impl CutWatch {
    /// Wait until the connection is cut, for the task reading it to stop.
    pub(super) async fn until_cut(&self) {
        self.0.until_cut().await;
    }
}

/// Write `rx` to `sink` until every sender is gone, then close it; drop it at
/// once if the connection is cut, or when a write (the close included)
/// stalls past [`WRITE_STALL`].
pub(super) async fn write_loop<S>(mut sink: S, mut rx: Rx)
where
    S: futures::Sink<Message> + Unpin,
{
    let queued = Arc::clone(&rx.queued);
    loop {
        let message = tokio::select! {
            message = rx.inner.recv() => message,
            () = queued.until_cut() => return,
        };
        let Some(message) = message else {
            break;
        };
        let len = message.len();
        let sent = tokio::select! {
            sent = tokio::time::timeout(WRITE_STALL, sink.send(message)) => sent,
            () = queued.until_cut() => return,
        };
        queued.bytes.fetch_sub(len, Ordering::AcqRel);
        match sent {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                queued.cut();
                return;
            }
            Err(_) => {
                tracing::warn!("wavesync: a peer stopped reading; cutting it off");
                queued.cut();
                return;
            }
        }
    }
    // The close frame waits for room like any other: bounded the same way.
    let _ = tokio::time::timeout(WRITE_STALL, sink.close()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn past_the_cap_the_connection_is_cut_and_nothing_more_is_queued() {
        let (tx, rx) = channel();
        let mega = || Message::binary(vec![0u8; 1024 * 1024]);
        for _ in 0..MAX_QUEUED / (1024 * 1024) {
            tx.send(mega()).unwrap();
        }
        assert!(tx.send(mega()).is_err(), "the cap let one more in");
        assert!(
            tx.send(Message::text("ping")).is_err(),
            "a cut connection took a message"
        );
        tokio::time::timeout(Duration::from_secs(1), tx.cut_watch().until_cut())
            .await
            .expect("the reader was not told");
        drop(rx);
    }

    #[tokio::test]
    async fn what_is_written_is_counted_off() {
        let (tx, rx) = channel();
        let (sink, mut written) = futures::channel::mpsc::unbounded::<Message>();
        let writer = tokio::spawn(write_loop(sink, rx));
        for _ in 0..3 * MAX_QUEUED / (1024 * 1024) {
            tx.send(Message::binary(vec![0u8; 1024 * 1024])).unwrap();
            let _ = futures::StreamExt::next(&mut written).await;
        }
        drop(tx);
        writer.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_that_never_reads_is_cut_off() {
        let (tx, rx) = channel();
        // A sink that never takes anything: the peer's socket, full.
        let sink = futures::sink::unfold((), |(), _: Message| async {
            std::future::pending::<()>().await;
            Ok::<(), std::convert::Infallible>(())
        });
        let writer = tokio::spawn(write_loop(Box::pin(sink), rx));
        tx.send(Message::text("one")).unwrap();
        tokio::time::timeout(WRITE_STALL * 2, tx.cut_watch().until_cut())
            .await
            .expect("a stalled peer was kept");
        writer.await.unwrap();
        assert!(tx.send(Message::text("two")).is_err());
    }
}
