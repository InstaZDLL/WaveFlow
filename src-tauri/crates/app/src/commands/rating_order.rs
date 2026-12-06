//! The order in which ratings of one track land.
//!
//! A rating write is long: the tag is written into the file, the file is
//! rehashed and read back, then the row and the sync outbox are written in
//! one transaction. Two ratings of the same track sent one after the other
//! (two quick clicks on the stars, a star then the context menu) used to run
//! that sequence side by side, and finish in either order: the file, the
//! row and the outbox could each keep the one before last.
//!
//! Each rating now takes a [`RatingTurn`] for its track the moment it knows
//! which profile it writes to. The turns of one track run one at a time, and
//! a turn taken before one that has already been applied is refused rather
//! than run: what stays is always the rating asked for last.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};

use crate::error::AppResult;

/// One track of one profile: track ids are per-profile database rows.
type Key = (i64, i64);

/// The turns of one track. Holding the lock is having the turn; it guards
/// the number of the last turn that was applied.
#[derive(Default)]
struct Slot {
    applied: tokio::sync::Mutex<u64>,
}

#[derive(Default)]
struct Registry {
    /// Numbers are handed out under the same lock that creates and removes
    /// slots, so no turn can be numbered before one that is already
    /// registered for its track.
    next: u64,
    slots: HashMap<Key, Arc<Slot>>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    // Nothing panics while holding it; a poisoned map is still a whole map.
    REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A rating's place in the order of its track's ratings.
pub(crate) struct RatingTurn {
    key: Key,
    number: u64,
    /// Always held until [`Drop`] lets go of it, under the registry's lock.
    slot: Option<Arc<Slot>>,
}

impl RatingTurn {
    /// Take the next turn for `track_id` in `profile_id`.
    ///
    /// Called right after the profile pool is resolved, with nothing awaited
    /// in between, so the order of the turns is the order of the calls, and
    /// a rating never waits for its turn before knowing its profile: one
    /// that waited across a profile switch writes to the profile it was
    /// asked in, through the pool it leased, or not at all.
    pub(crate) fn claim(profile_id: i64, track_id: i64) -> Self {
        let key = (profile_id, track_id);
        let mut registry = registry();
        registry.next += 1;
        let number = registry.next;
        let slot = Arc::clone(registry.slots.entry(key).or_default());
        Self {
            key,
            number,
            slot: Some(slot),
        }
    }

    /// Run `write` when this turn comes, unless a later turn of the same
    /// track has already been applied: then the rating is out of date and
    /// `None` comes back without anything written.
    ///
    /// A write that fails does not count as applied, so an earlier turn
    /// still waiting runs after it; the error goes to the caller.
    pub(crate) async fn take<F, Fut, T>(self, write: F) -> AppResult<Option<T>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        let slot = self
            .slot
            .as_deref()
            .expect("a turn holds its slot until dropped");
        let mut applied = slot.applied.lock().await;
        if *applied > self.number {
            return Ok(None);
        }
        let out = write().await?;
        *applied = self.number;
        Ok(Some(out))
    }
}

impl Drop for RatingTurn {
    fn drop(&mut self) {
        let mut registry = registry();
        // Let go of this turn's reference under the lock, not after `drop`
        // returns: two last turns dropped at once on two threads would each
        // count the other's, and neither would remove the slot.
        drop(self.slot.take());
        // Only the registry's reference is left: no turn holds the slot,
        // and none can take it while the registry is locked here.
        if registry
            .slots
            .get(&self.key)
            .is_some_and(|slot| Arc::strong_count(slot) == 1)
        {
            registry.slots.remove(&self.key);
        }
    }
}

/// Whether a turn of this track is still registered.
#[cfg(test)]
pub(crate) fn is_registered(profile_id: i64, track_id: i64) -> bool {
    registry().slots.contains_key(&(profile_id, track_id))
}

#[cfg(test)]
#[path = "rating_order_tests.rs"]
mod tests;
