//! What a follower's audio callback runs: see [`Follower`].

use std::sync::Arc;

use super::drift::DriftControl;
use super::sinc::{dot, SincTable};
use super::tap::{RecentSizes, Tap, MAX_DELAY_MS, RECENT_PERIODS};
use crate::playback::channels::{ChannelLayout, ChannelMixer};

/// Length of the fade into and out of silence, the main output's own.
const FADE_MS: u32 = 5;

/// What a follower keeps in hand beyond the two outputs' periods, against a
/// callback that comes late. Doubled each time it proves too little, up to
/// [`SLACK_MAX_MS`], and kept for as long as the output stays open.
const SLACK_MS: f64 = 5.0;
const SLACK_MAX_MS: f64 = 80.0;

/// A distance off by more than this, for [`JUMP_PERIODS`] periods in a row,
/// is not a drift: something stopped or jumped. The follower fades out,
/// takes its place again and fades in, rather than spend half a minute
/// bending the pitch. One period off by that much is a callback that came
/// late, and the next one finds the distance as it was.
const JUMP_S: f64 = 0.030;
const JUMP_PERIODS: u32 = 4;

/// A follower that holds this much more than it needs, for
/// [`CLOSER_AFTER_S`], takes a closer place: one fade out and in, one skip.
///
/// What it needs is worked out again at every period, from the recent
/// periods of both sides. A stream that was not called for a while fills its
/// buffer again when it is, and a place taken then is that much further
/// behind than the periods that follow call for. Whatever made the margin
/// too wide (the main output stopping for 50 ms or for a second, this
/// output not being called, a history that was overwritten meanwhile), it
/// shows as spare margin once that one period has left the recent ones, and
/// is given back here rather than by a rule for each cause.
///
/// It only ever moves closer, by more than [`SPARE_S`] each time, and what
/// moves a follower further away is never this rule: a jump, or a history
/// that ran out. So it cannot swing by itself: a stream that keeps stopping
/// costs two places a stop, the one its stop forces and the one that gives
/// the margin back, and none in between. The sizes of an irregular driver
/// move what is needed by a period or two, far under this, so it stays out
/// of ordinary playback.
const SPARE_S: f64 = 0.030;
const CLOSER_AFTER_S: f64 = 1.0;

/// Callbacks, on each side, before a follower takes its first place in a
/// history. A shared-mode stream starts by filling its whole buffer, 150 ms
/// of it on a virtual cable; placed at once, the follower would start that
/// far behind and skip closer a second and a half later, just as it has
/// begun to be listened to. One more than the sizes are judged over, so
/// that the first fill has left them: 0.65 s of silence with periods of
/// 10 ms, instead of a skip.
const SETTLING: u32 = RECENT_PERIODS as u32 + 1;

/// A main output whose last period is this much older than its recent ones
/// has stopped for a moment: no margin would have covered it, so running out
/// of history then says nothing of the margin. Under it, a late period is
/// the kind of lateness the slack is for. Only known once it has lasted
/// that long, which is after the history ran out: hence the judgement is
/// made when the next place is taken.
const MAIN_GAP_S: f64 = SLACK_MAX_MS * 1e-3;

/// A main output that has written nothing for this long is not playing.
const STALLED_NS: u64 = 200_000_000;

/// Output frames worked out at a time, which bounds the buffers whatever the
/// callback asks for.
const BLOCK: usize = 128;

/// Everything a follower needs to read one tap, made outside the callback
/// and handed to it whole: a new main output is a new tap, at another rate or
/// with other channels.
pub struct FollowerSource {
    tap: Arc<Tap>,
    mixer: ChannelMixer,
    table: SincTable,
    channels: usize,
    /// The output channels something of the tap reaches. The others are
    /// silence, and not worked out: a stereo output followed on a 7.1
    /// device costs two channels, not eight.
    fed: Vec<bool>,
    /// Tap frames per output frame, before any correction.
    step: f64,
    /// One stretch of tap frames per output channel, the filter's reach
    /// included, back to back.
    history: Vec<f32>,
    /// Frames each stretch has room for, and how many it holds.
    room: usize,
    held: usize,
    raw: Vec<f32>,
    mixed: Vec<f32>,
    coefficients: Vec<f32>,
}

impl FollowerSource {
    /// Reading `tap` for an output open at `output_rate` with this layout.
    pub fn new(tap: Arc<Tap>, output_rate: u32, output: &ChannelLayout) -> Self {
        let output_rate = output_rate.max(1);
        let channels = output.channels().max(1);
        let table = SincTable::new(tap.sample_rate(), output_rate);
        let step = f64::from(tap.sample_rate()) / f64::from(output_rate);
        // What a block moves by at the largest correction, and a frame for
        // the rounding at each end.
        let block = (BLOCK as f64 * step * 1.01).ceil() as usize + 2;
        let room = table.taps() + block;
        let mixer = ChannelMixer::new(tap.layout(), output);
        Self {
            fed: (0..channels)
                .map(|channel| mixer.reaches(channel))
                .collect(),
            mixer,
            channels,
            step,
            history: vec![0.0; room * channels],
            room,
            held: 0,
            raw: vec![0.0; room * tap.channels()],
            // The mixer appends to it: all it will ever hold, so it never
            // grows where the audio runs.
            mixed: Vec::with_capacity(room * channels),
            coefficients: vec![0.0; table.taps()],
            table,
            tap,
        }
    }

    /// Append `frames` tap frames from `start` to the history.
    fn fetch(&mut self, start: u64, frames: usize) -> bool {
        let raw = &mut self.raw[..frames * self.tap.channels()];
        if self.tap.read(start, raw).is_err() {
            return false;
        }
        self.mixed.clear();
        self.mixer.convert(raw, &mut self.mixed);
        // Indexed loops: see `sinc::dot`.
        let mut channel = 0;
        while channel < self.channels {
            if self.fed[channel] {
                let stretch = &mut self.history[channel * self.room + self.held..][..frames];
                let mut frame = 0;
                while frame < frames {
                    stretch[frame] = self.mixed[frame * self.channels + channel];
                    frame += 1;
                }
            }
            channel += 1;
        }
        self.held += frames;
        true
    }

    /// Forget the oldest `frames` of the history.
    fn drop_front(&mut self, frames: usize) {
        for (stretch, fed) in self.history.chunks_exact_mut(self.room).zip(&self.fed) {
            if *fed {
                stretch.copy_within(frames..self.held, 0);
            }
        }
        self.held -= frames;
    }
}

/// What a period of a follower did, for its owner to publish.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Heard {
    /// It played the main output's audio, silence included.
    pub following: bool,
    /// The correction in force, in millionths.
    pub correction_ppm: f64,
    /// How far from its place it was, in seconds.
    pub error_s: f64,
    /// The distance it holds behind the main output, in seconds.
    pub distance_s: f64,
    /// Times it took its place again since it was made, the first included.
    pub placements: u32,
}

/// What the owner asks of a period.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FollowCue {
    /// The gain to reach by the end of the period.
    pub gain: f32,
    /// How far behind its closest place to play, up to [`MAX_DELAY_MS`].
    pub delay_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// Silent, waiting for enough history to start from.
    Waiting,
    /// At `at` tap frames past the front of the history.
    Following { at: f64 },
}

/// One follower, owned by its output's callback.
///
/// It plays the tap at a distance: the two outputs' periods, since each hands
/// over or takes a whole one at once, plus some slack, plus the delay asked
/// for. The distance is measured against where the main output is *now*, worked
/// out from its last stamp and not from the bare count, which only moves once
/// a period: the count alone would show the two periods sliding over each
/// other as a slow sawtooth a period high, and the correction would chase it.
///
/// Whatever the history does not hold in time is silence, reached and left
/// through a 5 ms fade: the fade out starts while there is still audio to
/// play it on.
pub struct Follower {
    sample_rate: u32,
    channels: usize,
    phase: Phase,
    /// The number of the tap frame after the last one in the history.
    next: u64,
    /// The tap frame it had got to when it last fell silent. It takes no
    /// place before that one: what was played is not played again, and a
    /// place further back (a longer delay, a wider margin) is waited for in
    /// silence instead.
    played_until: u64,
    drift: DriftControl,
    correction: f64,
    /// The distance being held, in seconds: [`Self::margin`] and the delay
    /// asked for.
    distance: f64,
    /// What the place held allows for both sides' periods, the fade and the
    /// slack, in seconds.
    margin: f64,
    /// How long the margin has been more than it needs, in seconds.
    spare_for: f64,
    /// The place was lost because the history ran out, and what that says
    /// of the margin is still to be judged.
    ran_short: bool,
    /// The main output stopped for a moment ([`MAIN_GAP_S`]) since the last
    /// place was taken.
    main_stopped: bool,
    delay_ms: u32,
    slack_ms: f64,
    /// The size of the recent periods asked of this output, in frames.
    period: u32,
    sizes: RecentSizes,
    /// Periods asked of it so far.
    calls: u32,
    fade: u32,
    fade_frames: u32,
    /// Fade out, then take a new place.
    leaving: bool,
    /// Periods in a row that found the distance off by a jump.
    off_place: u32,
    gain: Option<f32>,
    placements: u32,
}

impl Follower {
    /// For an output open at `sample_rate` with `channels` channels.
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        let sample_rate = sample_rate.max(1);
        Self {
            sample_rate,
            channels: channels.max(1),
            phase: Phase::Waiting,
            next: 0,
            played_until: 0,
            drift: DriftControl::default(),
            correction: 0.0,
            distance: 0.0,
            margin: 0.0,
            spare_for: 0.0,
            ran_short: false,
            main_stopped: false,
            delay_ms: 0,
            slack_ms: SLACK_MS,
            period: 0,
            sizes: RecentSizes::default(),
            calls: 0,
            fade: 0,
            fade_frames: (sample_rate * FADE_MS / 1000).max(1),
            leaving: false,
            off_place: 0,
            gain: None,
            placements: 0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Ask it to fade out of the source it is on. `true` once it is silent
    /// and holds no place in it: the source can then be replaced.
    pub fn leave(&mut self) -> bool {
        if self.phase == Phase::Waiting {
            return true;
        }
        self.leaving = true;
        false
    }

    /// The source it is handed from now on is another one: another output,
    /// another clock.
    pub fn source_changed(&mut self) {
        self.phase = Phase::Waiting;
        self.played_until = 0;
        self.spare_for = 0.0;
        self.ran_short = false;
        self.main_stopped = false;
        self.fade = 0;
        self.leaving = false;
        self.off_place = 0;
        self.drift = DriftControl::default();
        self.correction = 0.0;
    }

    /// Fill one period from `source`, writing each value through `put`.
    /// Without a source it is silence.
    ///
    /// Audio-thread code: no allocation, no lock, no wait.
    pub fn render<T>(
        &mut self,
        source: Option<&mut FollowerSource>,
        out: &mut [T],
        now_ns: u64,
        cue: FollowCue,
        mut put: impl FnMut(&mut T, f32),
    ) -> Heard {
        let frames = out.len() / self.channels;
        // A buffer that is not whole frames: the odd samples are silence.
        out[frames * self.channels..]
            .iter_mut()
            .for_each(|slot| put(slot, 0.0));
        let out = &mut out[..frames * self.channels];
        self.period = self.sizes.note(frames);
        self.calls = self.calls.saturating_add(1);
        let start_gain = self.gain.unwrap_or(cue.gain);
        self.gain = Some(cue.gain);
        let slope = (cue.gain - start_gain) / frames.max(1) as f32;

        let Some(source) = source else {
            self.phase = Phase::Waiting;
            self.fade = 0;
            out.iter_mut().for_each(|slot| put(slot, 0.0));
            return self.heard(false);
        };
        let playable = self.settle(source, frames, now_ns, cue.delay_ms.min(MAX_DELAY_MS));
        let mut done = 0;
        while done < playable {
            let block = BLOCK.min(playable - done);
            let slots = &mut out[done * self.channels..(done + block) * self.channels];
            let gain = start_gain + slope * done as f32;
            if !self.play(source, slots, gain, slope, &mut put) {
                break;
            }
            done += block;
            if self.leaving && self.fade == 0 {
                self.fall_silent(source);
                break;
            }
        }
        if done < frames {
            // Silent from here, and holding no place: the history ran out
            // before a fade could end, which a main output that stopped
            // while it published its stamp does not announce. A place kept
            // in a history that never grows again could not be left, and
            // the next main output's would never be taken.
            if self.phase != Phase::Waiting {
                self.ran_short |= !self.leaving;
                self.fall_silent(source);
            }
            self.fade = 0;
            out[done * self.channels..]
                .iter_mut()
                .for_each(|slot| put(slot, 0.0));
        }
        self.heard(playable > 0)
    }

    /// Decide what this period plays: how many of its `frames`, after taking
    /// a place if there is none, and with the correction brought up to date.
    fn settle(
        &mut self,
        source: &mut FollowerSource,
        frames: usize,
        now_ns: u64,
        delay_ms: u32,
    ) -> usize {
        let rate = f64::from(source.tap.sample_rate());
        let half = source.table.half() as f64;
        let Some(stamp) = source.tap.stamp() else {
            // Nothing written yet, or a stamp caught mid-write: what is
            // playing plays on at the correction it had.
            return self.available(source, frames);
        };
        let age = now_ns.saturating_sub(stamp.at_ns);
        let stalled = age > STALLED_NS;
        // Where the main output is now. It cannot be more than a period past
        // its last stamp, or that would not be its last.
        let write_size = f64::from(source.tap.write_size());
        let ahead = (age as f64 * 1e-9 * rate).min(write_size * 1.5);
        let head = stamp.frames as f64 + ahead;
        self.main_stopped |= age as f64 * 1e-9 > write_size / rate + MAIN_GAP_S;

        if self.phase == Phase::Waiting {
            self.leaving = false;
            self.off_place = 0;
            if stalled || self.calls < SETTLING || source.tap.periods() < SETTLING {
                return 0;
            }
            // The history ran out while the main output was merely late:
            // the slack was too little, and is doubled.
            let widen = self.ran_short && !self.main_stopped;
            let slack_ms = if widen {
                (self.slack_ms * 2.0).min(SLACK_MAX_MS)
            } else {
                self.slack_ms
            };
            let margin = self.margin_needed(source, slack_ms);
            let distance = margin + f64::from(delay_ms) * 1e-3;
            let place = head - distance * rate;
            if place < half {
                return 0;
            }
            let base = place.floor();
            if (base as u64) < self.played_until {
                return 0;
            }
            let start = base as u64 + 1 - source.table.half() as u64;
            source.held = 0;
            if !source.fetch(start, source.table.taps()) {
                return 0;
            }
            self.next = start + source.table.taps() as u64;
            self.phase = Phase::Following {
                at: half - 1.0 + (place - base),
            };
            self.delay_ms = delay_ms;
            self.margin = margin;
            self.distance = distance;
            self.slack_ms = slack_ms;
            self.ran_short = false;
            self.main_stopped = false;
            self.spare_for = 0.0;
            self.drift.restart();
            self.placements = self.placements.wrapping_add(1);
        }
        let Phase::Following { at } = self.phase else {
            return 0;
        };

        if !stalled && !self.leaving {
            let place = (self.next - source.held as u64) as f64 + at;
            let error = (head - place) / rate - self.distance;
            self.off_place = if error.abs() > JUMP_S {
                self.off_place + 1
            } else {
                0
            };
            if self.off_place >= JUMP_PERIODS || delay_ms != self.delay_ms {
                self.leaving = true;
            } else {
                let period = frames as f64 / f64::from(self.sample_rate);
                // A late callback is not a drift to answer in full.
                self.correction = self.drift.update(error.clamp(-JUMP_S, JUMP_S), period);
                // More margin than is needed, for long enough: closer.
                let spare = self.margin - self.margin_needed(source, self.slack_ms);
                self.spare_for = if spare > SPARE_S {
                    self.spare_for + period
                } else {
                    0.0
                };
                if self.spare_for > CLOSER_AFTER_S {
                    self.leaving = true;
                }
            }
        }
        let playable = self.available(source, frames);
        // The history runs out during this period or the fade after it: fade
        // out now, on what there is.
        let reserve = self.fade_frames as usize;
        if !self.leaving && self.available(source, frames + reserve) < frames + reserve {
            self.leaving = true;
            self.ran_short = true;
        }
        playable
    }

    /// The margin the two streams call for now: a period of each, as their
    /// recent ones go, the filter's reach, the fade and `slack_ms`.
    fn margin_needed(&self, source: &FollowerSource, slack_ms: f64) -> f64 {
        let rate = f64::from(source.tap.sample_rate());
        (f64::from(source.tap.write_size()) + source.table.half() as f64) / rate
            + f64::from(self.period) / f64::from(self.sample_rate)
            + f64::from(FADE_MS) * 1e-3
            + slack_ms * 1e-3
    }

    /// How many of `frames` output frames the tap already holds everything
    /// for.
    fn available(&self, source: &FollowerSource, frames: usize) -> usize {
        let Phase::Following { at } = self.phase else {
            return 0;
        };
        let step = source.step * (1.0 + self.correction);
        let place = (self.next - source.held as u64) as f64 + at;
        let last = source.tap.written() as f64 - source.table.half() as f64 - 1.0;
        if last < place {
            return 0;
        }
        (((last - place) / step) as usize).min(frames)
    }

    /// Play one block. `false` when the history was not there after all,
    /// with nothing written.
    fn play<T>(
        &mut self,
        source: &mut FollowerSource,
        out: &mut [T],
        mut gain: f32,
        slope: f32,
        put: &mut impl FnMut(&mut T, f32),
    ) -> bool {
        let Phase::Following { mut at } = self.phase else {
            return false;
        };
        let frames = out.len() / self.channels;
        let step = source.step * (1.0 + self.correction);
        let half = source.table.half();
        // Keep what the first point reaches back to, and bring in what the
        // last one reaches forward to.
        let past = (at as usize + 1 - half).min(source.held);
        source.drop_front(past);
        at -= past as f64;
        let needed = (at + (frames - 1) as f64 * step) as usize + half + 1;
        if needed > source.held {
            let missing = needed - source.held;
            if needed > source.room || !source.fetch(self.next, missing) {
                self.fall_silent(source);
                return false;
            }
            self.next += missing as u64;
        }
        for frame in out.chunks_exact_mut(self.channels) {
            if self.leaving {
                self.fade = self.fade.saturating_sub(1);
            } else if self.fade < self.fade_frames {
                self.fade += 1;
            }
            gain += slope;
            let level = gain * (self.fade as f32 / self.fade_frames as f32);
            let base = at as usize;
            source.table.at(at - base as f64, &mut source.coefficients);
            let first = base + 1 - half;
            for (channel, slot) in frame.iter_mut().enumerate() {
                if !source.fed[channel] {
                    put(slot, 0.0);
                    continue;
                }
                let from = channel * source.room + first;
                let reach = &source.history[from..from + source.table.taps()];
                put(slot, dot(reach, &source.coefficients) * level);
            }
            at += step;
        }
        self.phase = Phase::Following { at };
        true
    }

    /// Give up the place, remembering how far it got.
    fn fall_silent(&mut self, source: &FollowerSource) {
        if let Phase::Following { at } = self.phase {
            self.played_until = self.next - source.held as u64 + at as u64;
        }
        self.phase = Phase::Waiting;
    }

    fn heard(&self, following: bool) -> Heard {
        Heard {
            following,
            correction_ppm: self.correction * 1e6,
            error_s: self.drift.error(),
            distance_s: self.distance,
            placements: self.placements,
        }
    }
}
