//! Playing one output's audio on other outputs too.
//!
//! One output, the **main** one, stays what it always was: it plays the
//! decoder's ring and it is the clock. Every other output **follows** it.
//! The pieces, none of which knows a device, a window or a setting:
//!
//! - [`tap::Tap`]: a history of what the main output plays, written by its
//!   audio callback a period at a time and read by any number of followers.
//!   Writing never waits and never fails, whoever reads or does not: a
//!   follower that is late, stuck or gone costs the main output nothing.
//! - [`follower::Follower`]: what a follower's own audio callback runs. It
//!   reads the history a little behind the main output (further when the user
//!   asks for a delay), fits the channels to its output's layout, and
//!   resamples to its rate.
//! - [`drift::DriftControl`]: two devices run on two clocks, which are never
//!   quite the same. The follower watches its distance to the main output and
//!   bends its resampling ratio by a few millionths to hold it.
//! - [`sinc::SincTable`]: the filter of a resampler whose ratio can move at
//!   any sample, which a fixed-ratio one cannot do.
//! - [`handoff::Handoff`]: how a callback is given a tap to write or a tap to
//!   read while it runs, and gives the last one back, with nothing allocated
//!   or freed on its side.
//! - [`config`]: which devices were added, their volume and delay, and which
//!   of them are to play.
//!
//! What follows for free from reading behind the main output rather than
//! beside it: a pause, a seek, a fade, a crossfade, a change of speed or of
//! source are already in the history, so a follower has nothing to be told.
//!
//! Time is passed in by the caller ([`now_ns`] for a real output), so the
//! tests run hours of two drifting clocks in seconds.

use std::sync::OnceLock;
use std::time::Instant;

pub mod config;
pub mod drift;
pub mod follower;
pub mod handoff;
pub mod sinc;
pub mod tap;

pub use config::{Blocked, Change, Choices, OutputChoice, Refused, Wanted, MAX_OUTPUTS};
pub use follower::{FollowCue, Follower, FollowerSource, Heard};
pub use handoff::{Handoff, Receiver};
pub use tap::{Tap, TapWriter, MAX_DELAY_MS};

/// Nanoseconds on the clock the two sides of a [`Tap`] stamp and read it
/// with. Safe in an audio callback once called anywhere before, which
/// [`Tap::new`] does.
pub fn now_ns() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    u64::try_from(EPOCH.get_or_init(Instant::now).elapsed().as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
