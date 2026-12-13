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

#[derive(Default)]
pub(crate) struct Replaced {
    /// How many `Stop`, `Unload` and `Shutdown` were sent.
    stops: AtomicU64,
    /// The intent of the newest load sent, and [`Self::stops`] when it was.
    load: AtomicU64,
    stops_at_load: AtomicU64,
    /// The intent of the load the decoder accepted last; `0` before any.
    accepted: AtomicU64,
}

impl Replaced {
    pub(crate) const fn new() -> Self {
        Self {
            stops: AtomicU64::new(0),
            load: AtomicU64::new(0),
            stops_at_load: AtomicU64::new(0),
            accepted: AtomicU64::new(0),
        }
    }

    /// A `Stop`, an `Unload` or a `Shutdown` is about to be sent.
    pub(crate) fn stop_sent(&self) {
        self.stops.fetch_add(1, Ordering::AcqRel);
    }

    /// A load of `intent` is about to be sent. One older than the newest
    /// sent changes nothing: the decoder drops it, and it replaces nothing.
    /// The same intent again (an output rebuild putting its load back after
    /// its `Unload`) starts from the stops sent so far.
    pub(crate) fn load_sent(&self, intent: u64) {
        if intent >= self.load.load(Ordering::Acquire) {
            self.load.store(intent, Ordering::Release);
            self.stops_at_load
                .store(self.stops.load(Ordering::Acquire), Ordering::Release);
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
        let sent = self.load.load(Ordering::Acquire);
        if accepted == 0 || sent < accepted {
            return false;
        }
        sent > accepted
            || self.stops.load(Ordering::Acquire) != self.stops_at_load.load(Ordering::Acquire)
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
