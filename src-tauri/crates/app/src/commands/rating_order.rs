//! The order in which ratings of one track land.
//!
//! A rating write is long: the tag is written into the file, the file is
//! rehashed and read back, then the row and the sync outbox are written in
//! one transaction. Two ratings of the same track sent one after the other
//! (two quick clicks on the stars, a star then the context menu) used to run
//! that sequence side by side, and finish in either order: the file, the
//! row and the outbox could each keep the one before last.
//!
//! Each rating carries the moment it was asked for ([`requested_at_now`],
//! or the time the view stamped on it), and takes a [`RatingTurn`] for its
//! track the moment it knows which profile it writes to. The turns of one
//! track run one at a time, and a rating asked for before one that has
//! already been applied is refused rather than run: what stays is always the
//! rating asked for last.
//!
//! The order is the stamp's, not the order the turns are taken in: two
//! commands are two tasks, and the one called first can resume second, take
//! its turn second and still be the older rating.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::error::AppResult;

/// One track of one profile: track ids are per-profile database rows.
type Key = (i64, i64);

/// How long a track keeps the stamp of its last applied rating, counted
/// from when it was applied on this process's monotonic clock, once no turn
/// of it is held. An older rating can still be on its way — through the IPC
/// and the profile lookup — and must find the stamp to be refused: that is
/// milliseconds, a profile switch at most, and a switch hands it the other
/// profile's key.
///
/// Kept short because a stamp is wall-clock time. If the system clock moves
/// back, a rating stamped in another window after the move can read as older
/// than one applied before it, and is refused until this runs out; a refused
/// rating does not push it back. Within one window the stamps cannot go
/// back: `performance.now()` is monotonic.
const LINGER: Duration = Duration::from_secs(10);

/// The turns of one track. Holding the lock is having the turn; it guards
/// the stamp of the last rating that was applied.
#[derive(Default)]
struct Slot {
    applied: tokio::sync::Mutex<Option<f64>>,
    /// When that rating was applied, for [`LINGER`].
    applied_at: Mutex<Option<Instant>>,
}

impl Slot {
    fn applied_at(&self) -> Option<Instant> {
        *self
            .applied_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Default)]
struct Registry {
    slots: HashMap<Key, Arc<Slot>>,
}

/// No turn holds the slot, and it has no stamp worth keeping: none was ever
/// applied, or the last was applied [`LINGER`] ago. Asked under the
/// registry's lock, where no turn can take or let go of the slot.
fn is_stale(slot: &Arc<Slot>, now: Instant) -> bool {
    Arc::strong_count(slot) == 1
        && match slot.applied_at() {
            Some(at) => now.saturating_duration_since(at) >= LINGER,
            None => true,
        }
}

impl Registry {
    fn forget_stale(&mut self, now: Instant) {
        self.slots.retain(|_, slot| !is_stale(slot, now));
    }
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    // Nothing panics while holding it; a poisoned map is still a whole map.
    REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Now, as a rating's stamp: milliseconds since the Unix epoch, the clock
/// the views stamp with (`performance.timeOrigin + performance.now()`).
pub(crate) fn requested_at_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64() * 1000.0)
}

/// A rating's place in the order of its track's ratings.
pub(crate) struct RatingTurn {
    key: Key,
    requested_at: f64,
    /// Always held until [`Drop`] lets go of it, under the registry's lock.
    slot: Option<Arc<Slot>>,
}

impl RatingTurn {
    /// Take a turn for `track_id` in `profile_id`, for a rating asked for at
    /// `requested_at` (see [`requested_at_now`]).
    ///
    /// Called right after the profile pool is resolved, with nothing awaited
    /// in between: a rating never waits for its turn before knowing its
    /// profile, so one that waited across a profile switch writes to the
    /// profile it was asked in, through the pool it leased, or not at all.
    pub(crate) fn claim(profile_id: i64, track_id: i64, requested_at: f64) -> Self {
        let key = (profile_id, track_id);
        let mut registry = registry();
        registry.forget_stale(Instant::now());
        let slot = Arc::clone(registry.slots.entry(key).or_default());
        Self {
            key,
            requested_at,
            slot: Some(slot),
        }
    }

    /// Run `write` when this turn comes, unless a rating of the same track
    /// asked for later has already been applied: then this one is out of
    /// date and `None` comes back without anything written. Two ratings with
    /// the same stamp are both applied, in the order their turns come.
    ///
    /// A write that fails does not count as applied, so an older rating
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
        if applied.is_some_and(|stamp| stamp > self.requested_at) {
            return Ok(None);
        }
        let out = write().await?;
        *applied = Some(self.requested_at);
        *slot
            .applied_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
        Ok(Some(out))
    }
}

impl Drop for RatingTurn {
    fn drop(&mut self) {
        let mut registry = registry();
        // Let go of this turn's reference under the lock, not after `drop`
        // returns: two last turns dropped at once on two threads would each
        // count the other's, and neither would forget the track.
        drop(self.slot.take());
        // A track with no stamp to keep goes now; one with a stamp stays for
        // [`LINGER`], for a rating still on its way.
        if registry
            .slots
            .get(&self.key)
            .is_some_and(|slot| is_stale(slot, Instant::now()))
        {
            registry.slots.remove(&self.key);
        }
    }
}

/// Whether a track is still known: `Some(true)` with no turn held,
/// `Some(false)` while one is.
#[cfg(test)]
pub(crate) fn is_idle(profile_id: i64, track_id: i64) -> Option<bool> {
    registry()
        .slots
        .get(&(profile_id, track_id))
        .map(|slot| Arc::strong_count(slot) == 1)
}

/// When the track's last rating was applied, on the monotonic clock.
#[cfg(test)]
pub(crate) fn applied_at(profile_id: i64, track_id: i64) -> Option<Instant> {
    registry()
        .slots
        .get(&(profile_id, track_id))
        .and_then(|slot| slot.applied_at())
}

/// Forget this track if [`RatingTurn::claim`] would at `now`. One track
/// only: the registry is shared with the tests running beside this one.
#[cfg(test)]
pub(crate) fn forget_idle_at(profile_id: i64, track_id: i64, now: Instant) {
    let mut registry = registry();
    let key = (profile_id, track_id);
    if registry
        .slots
        .get(&key)
        .is_some_and(|slot| is_stale(slot, now))
    {
        registry.slots.remove(&key);
    }
}

#[cfg(test)]
pub(crate) const LINGER_FOR_TESTS: Duration = LINGER;

#[cfg(test)]
#[path = "rating_order_tests.rs"]
mod tests;
