//! Whether the load the decoder is on has been replaced or stopped by a
//! command sent since, for a read that cannot be told any other way.
//!
//! A command that replaces what plays lets go of the readers the decoder may
//! be blocked on (`lets_go_of_readers`), by reaching the ones that are
//! waiting when it is sent. One sent in the moment between the decoder
//! taking a load and its reader starting to wait found nothing to let go of,
//! and the open then held the decoder for as long as its server did. So the
//! sends are counted here as well, for a read that has been held up to ask.
//!
//! The question is asked of the load, not of a moment: a load remembers how
//! many stops had been sent when it was sent itself, so a stop the decoder
//! served before the load is never taken for one that follows it, and the
//! decoder needs no baseline of its own, which it could only read too late.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// What was sent, read and written in one go: a load and the stops it
/// started from are one fact, and two sends that are not ordered by the
/// engine's own lock (an output rebuild putting its load back, beside a
/// user's load) must not leave half of each.
struct Sent {
    /// How many `Stop`, `Unload` and `Shutdown` were sent.
    stops: u64,
    /// The intent of the newest load sent, and `stops` when it was.
    load: u64,
    stops_at_load: u64,
}

pub(crate) struct Replaced {
    sent: Mutex<Sent>,
    /// The intent of the load the decoder accepted last; `0` before any.
    accepted: AtomicU64,
}

impl Replaced {
    pub(crate) const fn new() -> Self {
        Self {
            sent: Mutex::new(Sent {
                stops: 0,
                load: 0,
                stops_at_load: 0,
            }),
            accepted: AtomicU64::new(0),
        }
    }

    fn sent(&self) -> MutexGuard<'_, Sent> {
        self.sent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A `Stop`, an `Unload` or a `Shutdown` is about to be sent.
    pub(crate) fn stop_sent(&self) {
        self.sent().stops += 1;
    }

    /// A load of `intent` is about to be sent. One older than the newest
    /// sent changes nothing: the decoder drops it, it replaces nothing, and
    /// the newest never goes back. The same intent again (an output rebuild
    /// putting its load back after its `Unload`) starts from the stops sent
    /// so far.
    pub(crate) fn load_sent(&self, intent: u64) {
        let mut sent = self.sent();
        if intent >= sent.load {
            sent.load = intent;
            sent.stops_at_load = sent.stops;
        }
    }

    /// The decoder accepted the load of `intent`: the one it opens and plays.
    pub(crate) fn accepted(&self, intent: u64) {
        self.accepted.store(intent, Ordering::Release);
    }

    /// Whether a newer load, or a stop, was sent after the load the decoder
    /// is on. `false` for a load that was sent without being counted here:
    /// nothing is known of what followed it.
    #[cfg_attr(not(feature = "sync_v2"), allow(dead_code))]
    pub(crate) fn since_accepted(&self) -> bool {
        let accepted = self.accepted.load(Ordering::Acquire);
        let sent = self.sent();
        if accepted == 0 || sent.load < accepted {
            return false;
        }
        sent.load > accepted || sent.stops != sent.stops_at_load
    }
}

/// The one engine's sends.
pub(crate) fn replaced() -> &'static Replaced {
    static REPLACED: Replaced = Replaced::new();
    &REPLACED
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stop sent after the load, while the decoder opens it.
    #[test]
    fn a_stop_sent_after_the_load_replaces_it() {
        let sent = Replaced::new();
        sent.load_sent(3);
        sent.accepted(3);
        assert!(!sent.since_accepted());

        sent.stop_sent();
        assert!(sent.since_accepted());
    }

    /// A stop the decoder served before the load does not let go of it.
    #[test]
    fn a_stop_sent_before_the_load_leaves_it_alone() {
        let sent = Replaced::new();
        sent.stop_sent();
        sent.load_sent(3);
        sent.accepted(3);

        assert!(!sent.since_accepted());
    }

    #[test]
    fn a_newer_load_replaces_the_one_being_opened() {
        let sent = Replaced::new();
        sent.load_sent(3);
        sent.accepted(3);
        sent.load_sent(4);

        assert!(sent.since_accepted());
    }

    /// An older load sent late is dropped by the decoder: it replaces nothing.
    #[test]
    fn an_older_load_replaces_nothing() {
        let sent = Replaced::new();
        sent.load_sent(3);
        sent.accepted(3);
        sent.load_sent(2);

        assert!(!sent.since_accepted());
    }

    /// An output rebuild: its `Unload`, then the same load put back.
    #[test]
    fn a_load_put_back_after_its_unload_is_not_replaced() {
        let sent = Replaced::new();
        sent.load_sent(3);
        sent.accepted(3);
        sent.stop_sent();
        assert!(sent.since_accepted());

        sent.load_sent(3);
        assert!(!sent.since_accepted());
    }

    /// A load that was not counted when sent: nothing is said of it.
    #[test]
    fn a_load_not_counted_is_never_called_replaced() {
        let sent = Replaced::new();
        sent.load_sent(3);
        sent.stop_sent();
        sent.accepted(5);

        assert!(!sent.since_accepted());
    }
}
