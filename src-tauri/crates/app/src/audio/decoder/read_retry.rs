//! Waiting for a source that stopped answering for a moment, and keeping
//! the silence it leaves clean.
//!
//! A read of a track's file can fail for a second: a mounted share whose
//! link drops, a USB disk reset. The stream says when such a failure is
//! worth another try ([`ActiveStream::can_resume_after`]); the play loop then
//! waits [`REOPEN_DELAYS`] between tries, serving its commands all along, and
//! opens the file again on a thread of its own ([`ActiveStream::reopen_job`],
//! [`ReadRetry::poll`]), so a share that hangs in the open does not hold the
//! commands either; the stream carries on from the frame decoding had
//! reached. The tries run under the load that started the
//! track: nothing is sent and no intent is claimed, so a Stop, a seek or a
//! newer load arriving meanwhile wins as it always does. After the last try
//! the track fails the way it did before. A read that fails again at the
//! very place the last one failed goes on with that series' tries, so a
//! spot of the file that never reads ends the track rather than looping on
//! it.
//!
//! The ring keeps playing what it holds, about a second, so a source back
//! within the first wait is not heard at all. Past that the ring runs dry:
//! [`Declick`] ends what it holds on a short ramp and starts the track again
//! on one, instead of on a step from or to full amplitude, which clicks. The
//! output writes silence when the ring is empty and does not count it, so the
//! position clock stays where the audio stopped.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use waveflow_core::playback::stream::{ActiveStream, DecodeError, Reopened};

/// The waits before each try at opening the file again: three tries, over
/// three and a half seconds.
pub(super) const REOPEN_DELAYS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_millis(1000),
    Duration::from_millis(2000),
];

/// How often the play loop looks again while it waits: its commands, the
/// ring, the time.
pub(super) const RETRY_POLL: Duration = Duration::from_millis(5);

/// How long a try at opening the file again has before it counts as
/// failed. It runs on a thread of its own, since a share that hangs holds
/// an open as long as it hangs; past this the try is left to finish on its
/// own, its result unused, and the next one is made.
pub(super) const TRY_DEADLINE: Duration = Duration::from_secs(10);

/// Where a wait for the file stands after [`ReadRetry::poll`].
#[derive(Debug, PartialEq, Eq)]
pub(super) enum RetryStep {
    /// Still waiting: for the next try, or for the one under way.
    Waiting,
    /// The file is open again, and the stream carries on from where it was.
    Back,
    /// The last try failed: the track fails with [`ReadRetry::error`].
    GaveUp,
}

/// A try under way on its thread.
#[derive(Debug)]
struct Running {
    result: Receiver<Result<Reopened, String>>,
    deadline: Instant,
    /// Where the stream stood when the try was made
    /// ([`ActiveStream::read_mark`]).
    from: i64,
}

/// How many tries at opening a file again may be alive at once, in the whole
/// process: one left behind by [`TRY_DEADLINE`] lives on until the share lets
/// it go, and the tracks after it must not pile more on. A try is alive until
/// nothing of it runs: its thread, and the transfer into RAM it started for a
/// file on a share, which a read stuck on the share keeps going (and its
/// buffer with it) after the try has given up.
const MAX_TRIES_ALIVE: usize = 3;

/// Tries alive now, counted down when each one's thread ends.
static TRIES_ALIVE: AtomicUsize = AtomicUsize::new(0);

/// A read that failed, and the try at opening the file again that comes
/// next.
#[derive(Debug)]
pub(super) struct ReadRetry {
    /// The read's error, which the track fails with after the last try.
    pub(super) error: String,
    /// The track fading in failed, not the one playing.
    pub(super) incoming: bool,
    /// Tries made so far.
    tries: usize,
    due: Instant,
    /// How far the track had been read when the read failed
    /// ([`ActiveStream::read_mark`]).
    mark: i64,
    /// The try under way, if any.
    running: Option<Running>,
    /// Where the track stood at the end of what had been decoded when the
    /// read failed, read once by the play loop: where the clock goes back
    /// to once the file is back.
    pub(super) heard_until_ms: Option<u64>,
}

impl ReadRetry {
    /// `err` from `stream`, read at `now`: the next wait when it is worth
    /// another try, `Err` with the error otherwise, for the track to fail.
    ///
    /// `spent` is the last series on the same side that opened the file
    /// again ([`Self::succeeded`]). A read that fails again at the very
    /// place that one failed (a bad sector the reopen does not reach, a
    /// transfer that breaks at the same byte, reached again after a seek
    /// back) goes on with its tries rather than three new ones, so a spot
    /// that never reads ends the track instead of looping on it. A failure
    /// anywhere else, further on or before, is a new one and starts afresh.
    pub(super) fn start(
        stream: &ActiveStream,
        err: DecodeError,
        incoming: bool,
        spent: &mut Option<ReadRetry>,
        now: Instant,
    ) -> Result<Self, String> {
        if !stream.can_resume_after(&err) {
            return Err(err.into());
        }
        let mark = stream.read_mark();
        let tries = spent
            .take_if(|spent| spent.incoming == incoming)
            .filter(|spent| spent.mark == mark)
            .map_or(0, |spent| spent.tries);
        let error: String = err.into();
        let Some(&wait) = REOPEN_DELAYS.get(tries) else {
            tracing::info!(
                track_id = stream.track_id,
                path = %describe(stream.source_path.as_deref()),
                error = %error,
                attempts = tries,
                "read failed again at the same place, giving up"
            );
            return Err(error);
        };
        let retry = Self {
            error,
            incoming,
            tries,
            due: now + wait,
            mark,
            running: None,
            heard_until_ms: None,
        };
        tracing::info!(
            track_id = stream.track_id,
            path = %describe(stream.source_path.as_deref()),
            error = %retry.error,
            attempt = tries + 1,
            wait_ms = wait.as_millis() as u64,
            "read failed, opening the file again"
        );
        Ok(retry)
    }

    /// Whether the next try is due at `now`.
    pub(super) fn is_due(&self, now: Instant) -> bool {
        now >= self.due
    }

    /// Whether a try is under way on its thread.
    pub(super) fn is_trying(&self) -> bool {
        self.running.is_some()
    }

    /// Move the wait on at `now`, without ever blocking: start the try that
    /// is due on a thread of its own, or take the result of the one under
    /// way and put the reopened file in `source`.
    ///
    /// A try made before the stream moved (a seek asked for meanwhile) is
    /// dropped, whatever it answers or does not, and made again at once
    /// from the new place: it is not counted. A try with no answer by
    /// [`TRY_DEADLINE`] counts as failed, and so does one that cannot start
    /// because [`MAX_TRIES_ALIVE`] are still hanging.
    pub(super) fn poll(&mut self, source: &mut ActiveStream, now: Instant) -> RetryStep {
        if let Some(running) = &self.running {
            if source.read_mark() != running.from {
                self.running = None;
                self.due = now;
                return RetryStep::Waiting;
            }
            let failure = match running.result.try_recv() {
                Ok(Ok(reopened)) => {
                    self.running = None;
                    if source.apply_reopened(reopened) {
                        return RetryStep::Back;
                    }
                    self.due = now;
                    return RetryStep::Waiting;
                }
                Ok(Err(err)) => err,
                Err(TryRecvError::Empty) if now < running.deadline => {
                    return RetryStep::Waiting;
                }
                Err(TryRecvError::Empty) => format!("no answer in {} s", TRY_DEADLINE.as_secs()),
                Err(TryRecvError::Disconnected) => "the try stopped".to_string(),
            };
            self.running = None;
            return self.step_after_failure(source, &failure, now);
        }
        if !self.is_due(now) {
            return RetryStep::Waiting;
        }
        // The series follows the place the file is opened again at: after a
        // seek, that place, not where the read failed, with tries of its
        // own, since the ones spent where the read failed say nothing of it.
        // Before anything below can count a failure, which is then the new
        // place's first.
        let mark = source.read_mark();
        if mark != self.mark {
            self.tries = 0;
        }
        self.mark = mark;
        let job = match source.reopen_job() {
            Ok(job) => job,
            Err(err) => return self.step_after_failure(source, &err, now),
        };
        if TRIES_ALIVE.fetch_add(1, Ordering::AcqRel) >= MAX_TRIES_ALIVE {
            TRIES_ALIVE.fetch_sub(1, Ordering::AcqRel);
            return self.step_after_failure(source, "earlier tries still hang", now);
        }
        // Counts the try down once its thread and the transfer it may have
        // started have both ended, however they end, a panic included.
        struct Alive;
        impl Drop for Alive {
            fn drop(&mut self) {
                TRIES_ALIVE.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let (send, result) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("wf-reopen".into())
            .spawn(move || {
                let alive: Arc<dyn Send + Sync> = Arc::new(Alive);
                // The wait may have ended meanwhile: nobody to tell.
                let _ = send.send(job.run(Some(alive)));
            });
        if let Err(err) = spawned {
            TRIES_ALIVE.fetch_sub(1, Ordering::AcqRel);
            return self.step_after_failure(source, &format!("no thread: {err}"), now);
        }
        self.running = Some(Running {
            result,
            deadline: now + TRY_DEADLINE,
            from: mark,
        });
        RetryStep::Waiting
    }

    fn step_after_failure(&mut self, source: &ActiveStream, err: &str, now: Instant) -> RetryStep {
        if self.failed(source, err, now) {
            RetryStep::Waiting
        } else {
            RetryStep::GaveUp
        }
    }

    /// Stand in for a try that hangs, made at `now`: the sender is never used.
    #[cfg(test)]
    pub(super) fn hang_for_test(
        &mut self,
        source: &ActiveStream,
        now: Instant,
    ) -> mpsc::Sender<Result<Reopened, String>> {
        let (send, result) = mpsc::channel();
        self.running = Some(Running {
            result,
            deadline: now + TRY_DEADLINE,
            from: source.read_mark(),
        });
        send
    }

    /// The try made at `now` failed with `err`: `true` with the next wait
    /// set, `false` after the last try.
    pub(super) fn failed(&mut self, stream: &ActiveStream, err: &str, now: Instant) -> bool {
        self.tries += 1;
        let next = REOPEN_DELAYS.get(self.tries).copied();
        tracing::info!(
            track_id = stream.track_id,
            path = %describe(stream.source_path.as_deref()),
            attempt = self.tries,
            error = %err,
            wait_ms = next.map_or(0, |d| d.as_millis() as u64),
            "the file did not open again"
        );
        match next {
            Some(wait) => {
                self.due = now + wait;
                true
            }
            None => false,
        }
    }

    /// The try made now opened the file: the series, with this try
    /// counted, to hand to the next [`Self::start`] on the same side.
    pub(super) fn succeeded(mut self, stream: &ActiveStream) -> Self {
        self.tries += 1;
        tracing::info!(
            track_id = stream.track_id,
            path = %describe(stream.source_path.as_deref()),
            attempt = self.tries,
            "the file opened again, carrying on"
        );
        self
    }
}

/// A path for the log. A track opened again is always a file, but should an
/// address ever get here, it goes through `redact_url`: its query may hold a
/// token.
fn describe(path: Option<&Path>) -> String {
    let Some(path) = path else {
        return String::new();
    };
    let shown = path.to_string_lossy();
    if shown.contains("://") {
        crate::audio::http_source::redact_url(&shown)
    } else {
        shown.into_owned()
    }
}

/// How long the ramps last: short enough to sound like a cut, long enough
/// not to click.
const RAMP: Duration = Duration::from_millis(5);

/// How little is left in the ring when the ramp out is written after it: a
/// few of the output's periods, so the ramp is there before the ring is dry.
const FADE_OUT_BELOW: Duration = Duration::from_millis(50);

/// The ends of the silence a wait for the file leaves in the ring.
///
/// What was pushed last is kept, one frame of it. When the ring is about to
/// run dry, [`Self::fade_out`] gives a ramp from that frame down to zero, to
/// push after it; once the file is back, [`Self::fade_in`] raises the first
/// frames of what follows from zero.
pub(super) struct Declick {
    channels: usize,
    last_frame: Vec<f32>,
    /// Where the track stood when the ramp out was written: the end of what
    /// had been decoded. The ramp is not the track's, and the clock goes
    /// back there once the file is back.
    faded_at_ms: Option<u64>,
    /// Frames of the ramp in still to apply.
    fade_in_left: usize,
    fade_in_len: usize,
}

impl Declick {
    pub(super) fn new(channels: usize) -> Self {
        Self {
            channels,
            last_frame: vec![0.0; channels],
            faded_at_ms: None,
            fade_in_left: 0,
            fade_in_len: 0,
        }
    }

    /// `samples` went into the ring.
    pub(super) fn pushed(&mut self, samples: &[f32]) {
        if self.channels > 0 && samples.len() >= self.channels {
            self.last_frame
                .copy_from_slice(&samples[samples.len() - self.channels..]);
        }
    }

    /// Whether the ring, holding `queued` samples of `rate` Hz audio, is low
    /// enough for the ramp out, and it has not been written yet.
    pub(super) fn wants_fade_out(&self, queued: u64, rate: u32) -> bool {
        self.faded_at_ms.is_none()
            && queued <= self.frames(FADE_OUT_BELOW, rate) * self.channels as u64
    }

    /// The ramp out, from the last frame pushed down to zero, at `rate` Hz;
    /// `decoded_ms` is where the track stands at its first frame.
    pub(super) fn fade_out(&mut self, rate: u32, decoded_ms: u64) -> Vec<f32> {
        self.faded_at_ms = Some(decoded_ms);
        let len = self.frames(RAMP, rate).max(1) as usize;
        let mut ramp = Vec::with_capacity(len * self.channels);
        for i in 1..=len {
            let gain = 1.0 - i as f32 / len as f32;
            ramp.extend(self.last_frame.iter().map(|s| s * gain));
        }
        self.last_frame.fill(0.0);
        ramp
    }

    /// The file is back. When the ramp out was written, the ramp in is armed
    /// and the position the clock has to go back to is returned: the ramp
    /// played, and was counted, but was not the track.
    pub(super) fn resume(&mut self, rate: u32) -> Option<u64> {
        let at = self.faded_at_ms.take()?;
        self.fade_in_len = self.frames(RAMP, rate).max(1) as usize;
        self.fade_in_left = self.fade_in_len;
        Some(at)
    }

    /// A seek or a load emptied the ring: nothing to ramp, nothing to put
    /// back on the clock.
    pub(super) fn forget(&mut self) {
        self.faded_at_ms = None;
        self.fade_in_left = 0;
        self.last_frame.fill(0.0);
    }

    /// Raise the start of `samples`, the first audio after the file came
    /// back, from zero.
    pub(super) fn fade_in(&mut self, samples: &mut [f32]) {
        if self.fade_in_left == 0 || self.channels == 0 {
            return;
        }
        for frame in samples.chunks_mut(self.channels) {
            if self.fade_in_left == 0 {
                break;
            }
            let done = self.fade_in_len - self.fade_in_left;
            let gain = done as f32 / self.fade_in_len as f32;
            for s in frame {
                *s *= gain;
            }
            self.fade_in_left -= 1;
        }
    }

    fn frames(&self, span: Duration, rate: u32) -> u64 {
        u64::from(rate) * span.as_millis() as u64 / 1000
    }
}
