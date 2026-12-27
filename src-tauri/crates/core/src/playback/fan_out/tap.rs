//! The history of what the main output plays: one writer, its audio
//! callback, and any number of readers.
//!
//! A ring of samples that is always overwritten and never waited on, unlike
//! the decoder's: the writer must not know whether anyone keeps up. A reader
//! asks for the frames it wants by their number, counted from the first one
//! written, and learns whether they are there, not there yet, or already
//! overwritten. Every slot is an atomic, so a reader caught by the writer
//! reads samples of two ages at worst, never undefined memory, and is told.

use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use crate::playback::channels::ChannelLayout;

/// The longest delay a follower can be given.
pub const MAX_DELAY_MS: u32 = 1_000;

/// How much history a tap keeps at least: the longest delay, and room for a
/// follower's own margin and a late callback on top.
const HISTORY_MS: u64 = MAX_DELAY_MS as u64 + 1_000;

/// Periods a stream's size is judged over, on either side: the largest of
/// the last this many. Long enough to hold what an irregular driver does,
/// and short enough that a stream's first callback, which fills its whole
/// buffer (150 ms of it on a virtual cable), is forgotten within a second.
pub const RECENT_PERIODS: usize = 64;

/// The largest of the last [`RECENT_PERIODS`] sizes noted.
#[derive(Debug, Clone)]
pub struct RecentSizes {
    sizes: [u32; RECENT_PERIODS],
    next: usize,
}

impl Default for RecentSizes {
    fn default() -> Self {
        Self {
            sizes: [0; RECENT_PERIODS],
            next: 0,
        }
    }
}

impl RecentSizes {
    /// Note one more size, and return the largest of the recent ones.
    pub fn note(&mut self, frames: usize) -> u32 {
        self.sizes[self.next] = u32::try_from(frames).unwrap_or(u32::MAX);
        self.next = (self.next + 1) % RECENT_PERIODS;
        let mut largest = 0;
        let mut at = 0;
        while at < RECENT_PERIODS {
            if self.sizes[at] > largest {
                largest = self.sizes[at];
            }
            at += 1;
        }
        largest
    }
}

/// Why a read gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Miss {
    /// Some of the frames are still to be written.
    NotYet,
    /// The writer has been over some of them.
    Gone,
}

/// Where the writer stood at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// Frames written by then.
    pub frames: u64,
    /// When, on the caller's clock.
    pub at_ns: u64,
}

/// See the [module](self).
pub struct Tap {
    sample_rate: u32,
    layout: ChannelLayout,
    channels: usize,
    /// Frames held, a power of two.
    capacity: u64,
    slots: Box<[AtomicU32]>,
    /// Frames the writer has started on, raised before their slots change.
    claimed: AtomicU64,
    /// Frames ready to be read.
    written: AtomicU64,
    /// Odd while the two halves of the stamp are being written.
    stamp_seq: AtomicU32,
    stamp_frames: AtomicU64,
    stamp_ns: AtomicU64,
    /// The size of the writer's recent periods, in frames
    /// ([`RecentSizes`]): how far the count jumps at once.
    write_size: AtomicU32,
}

impl Tap {
    /// A history for an output open at `sample_rate` with this layout.
    /// Allocates, so it is made outside the audio callback.
    pub fn new(sample_rate: u32, layout: ChannelLayout) -> Arc<Self> {
        // The clock starts here, and not in a callback.
        super::now_ns();
        let sample_rate = sample_rate.max(1);
        let channels = layout.channels().max(1);
        let capacity = (u64::from(sample_rate) * HISTORY_MS / 1000)
            .max(1)
            .next_power_of_two();
        let slots = (0..capacity as usize * channels)
            .map(|_| AtomicU32::new(0))
            .collect();
        Arc::new(Self {
            sample_rate,
            layout,
            channels,
            capacity,
            slots,
            claimed: AtomicU64::new(0),
            written: AtomicU64::new(0),
            stamp_seq: AtomicU32::new(0),
            stamp_frames: AtomicU64::new(0),
            stamp_ns: AtomicU64::new(0),
            write_size: AtomicU32::new(0),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn layout(&self) -> &ChannelLayout {
        &self.layout
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Frames written since the tap was made.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// The size of the writer's recent periods, in frames.
    pub fn write_size(&self) -> u32 {
        self.write_size.load(Ordering::Relaxed)
    }

    /// Periods written since the tap was made (it wraps after months).
    pub fn periods(&self) -> u32 {
        self.stamp_seq.load(Ordering::Acquire) / 2
    }

    /// The writer's last stamp, or `None` before the first, and when the
    /// writer keeps moving it under the read (the next period tries again).
    pub fn stamp(&self) -> Option<Stamp> {
        for _ in 0..4 {
            let before = self.stamp_seq.load(Ordering::Acquire);
            if before == 0 {
                return None;
            }
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let stamp = Stamp {
                frames: self.stamp_frames.load(Ordering::Relaxed),
                at_ns: self.stamp_ns.load(Ordering::Relaxed),
            };
            fence(Ordering::Acquire);
            if self.stamp_seq.load(Ordering::Relaxed) == before {
                return Some(stamp);
            }
        }
        None
    }

    /// Leave the stamp as a writer that stopped halfway through publishing
    /// it would: no reader gets one from here on.
    #[cfg(test)]
    pub(super) fn tear_stamp(&self) {
        let seq = self.stamp_seq.load(Ordering::Relaxed);
        self.stamp_seq.store(seq | 1, Ordering::Release);
    }

    /// Copy the frames numbered from `start` into `out`, which holds a whole
    /// number of them.
    pub fn read(&self, start: u64, out: &mut [f32]) -> Result<(), Miss> {
        let frames = (out.len() / self.channels) as u64;
        if start + frames > self.written() {
            return Err(Miss::NotYet);
        }
        // Indexed, like the follower's other loops: see `sinc::dot`. The
        // history wraps at a whole frame, so a run of samples is read
        // straight through to the wrap.
        let mut slot = ((start & (self.capacity - 1)) as usize) * self.channels;
        let mut at = 0;
        while at < out.len() {
            if slot == self.slots.len() {
                slot = 0;
            }
            out[at] = f32::from_bits(self.slots[slot].load(Ordering::Relaxed));
            slot += 1;
            at += 1;
        }
        // Whatever the writer had started on when a slot was read is seen
        // here: the two fences pair up.
        fence(Ordering::Acquire);
        if self.claimed.load(Ordering::Relaxed) > start + self.capacity {
            return Err(Miss::Gone);
        }
        Ok(())
    }
}

/// The writing side. One per tap: the output that owns it opens it with its
/// stream and its callback alone calls it.
pub struct TapWriter {
    tap: Arc<Tap>,
    sizes: RecentSizes,
}

impl TapWriter {
    pub fn new(tap: Arc<Tap>) -> Self {
        Self {
            tap,
            sizes: RecentSizes::default(),
        }
    }

    /// Add one period of `frames` frames, handed over from `now_ns` on.
    /// Returns where its samples go, in order; the period becomes readable
    /// when that is dropped.
    ///
    /// Audio-thread code: plain atomic stores, no wait.
    pub fn period(&mut self, frames: usize, now_ns: u64) -> PeriodWrite<'_> {
        let tap = &*self.tap;
        tap.write_size
            .store(self.sizes.note(frames), Ordering::Relaxed);
        let start = tap.written.load(Ordering::Relaxed);
        let end = start + frames as u64;
        tap.claimed.store(end, Ordering::Relaxed);
        fence(Ordering::Release);
        PeriodWrite {
            tap,
            next: start * tap.channels as u64,
            limit: end * tap.channels as u64,
            end,
            now_ns,
        }
    }
}

/// One period on its way into a [`Tap`].
pub struct PeriodWrite<'a> {
    tap: &'a Tap,
    /// The next sample to write and the one past the last, counted from the
    /// tap's first.
    next: u64,
    limit: u64,
    end: u64,
    now_ns: u64,
}

impl PeriodWrite<'_> {
    #[inline]
    pub fn push(&mut self, sample: f32) {
        if self.next < self.limit {
            let len = self.tap.slots.len() as u64;
            // `slots` holds a power of two of frames but not of samples, so
            // the frame number is what wraps.
            self.tap.slots[(self.next % len) as usize].store(sample.to_bits(), Ordering::Relaxed);
            self.next += 1;
        }
    }
}

impl Drop for PeriodWrite<'_> {
    fn drop(&mut self) {
        while self.next < self.limit {
            self.push(0.0);
        }
        let tap = self.tap;
        tap.written.store(self.end, Ordering::Release);
        // Never back to zero, which says there is no stamp yet.
        let seq = tap.stamp_seq.load(Ordering::Relaxed);
        tap.stamp_seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        tap.stamp_frames.store(self.end, Ordering::Relaxed);
        tap.stamp_ns.store(self.now_ns, Ordering::Relaxed);
        let done = seq.wrapping_add(2);
        tap.stamp_seq
            .store(if done == 0 { 2 } else { done }, Ordering::Release);
    }
}
