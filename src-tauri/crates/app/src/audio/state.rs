//! Shared state between the decoder thread and the real-time cpal callback.
//!
//! Every field the audio callback reads is an atomic, because that
//! callback MUST NOT take any locks. The decoder thread and tauri command
//! handlers write, the audio callback and UI read.
//!
//! [`SharedPlayback::last_load`] is the one exception, and it is one
//! because the callback never looks at it: it is written by the decoder
//! when it accepts a load or hands off to the next track on its own, and
//! read by the output-rebuild paths, both of
//! which are allowed to block. Nothing that runs inside the callback may
//! touch it.

use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicI64, AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering,
};
use std::sync::Mutex;

use waveflow_core::playback::channels::ChannelLayout;
use waveflow_core::playback::stretch::TimeShift;

use super::engine::{AudioCmd, LastLoad, LastLoadSource};

/// The −3 dB the output applies while normalization is on
/// ([`SharedPlayback::normalize_gain`]).
pub const NORMALIZE_GAIN: f32 = 0.707;

/// The sample format the output stream hands over: to the device itself
/// in exclusive mode, to the system mixer in shared mode, which then
/// converts to whatever the device runs at. Stored as `AtomicU8`; see
/// [`OutputSampleFormat::from_u8`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[repr(u8)]
pub enum OutputSampleFormat {
    /// No stream has opened yet.
    #[serde(rename = "unknown")]
    Unknown = 0,
    #[serde(rename = "f32")]
    F32 = 1,
    #[serde(rename = "s32")]
    S32 = 2,
    /// 24 bits, packed in three bytes.
    #[serde(rename = "s24")]
    S24 = 3,
    /// 24 bits in a 32-bit container.
    #[serde(rename = "s24-in-32")]
    S24In32 = 4,
    #[serde(rename = "s16")]
    S16 = 5,
    #[serde(rename = "u16")]
    U16 = 6,
    /// DSD words in 24-bit PCM frames (#495).
    #[serde(rename = "dop")]
    Dop = 7,
}

impl OutputSampleFormat {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::F32,
            2 => Self::S32,
            3 => Self::S24,
            4 => Self::S24In32,
            5 => Self::S16,
            6 => Self::U16,
            7 => Self::Dop,
            _ => Self::Unknown,
        }
    }
}

/// High-level player lifecycle. Stored as `AtomicU8` — see [`PlayerState::from_u8`]
/// for the inverse of `as u8`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PlayerState {
    Idle = 0,
    Loading = 1,
    Playing = 2,
    Paused = 3,
    Ended = 4,
}

impl PlayerState {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Loading,
            2 => Self::Playing,
            3 => Self::Paused,
            4 => Self::Ended,
            _ => Self::Idle,
        }
    }

    /// Short string the frontend uses to discriminate states in events.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Ended => "ended",
        }
    }
}

/// How far the pitch can be transposed, each way, in semitones.
pub const MAX_PITCH_SEMITONES: i32 = 12;

/// What a clock restart does with [`SharedPlayback`]'s position floor.
#[derive(Debug, Clone, Copy)]
enum Floor {
    /// A seek or a load: the position waits at the new start.
    Base,
    /// A hand-off: the position may read back before the new start.
    Open,
    /// A change of speed or pitch: the floor stays where it was.
    Keep,
}

/// Lock-free state block shared between threads.
///
/// Layout invariants:
/// - `samples_played` is advanced by **whichever output is driving the
///   ring** — the cpal callback, or the WASAPI Exclusive render thread
///   when that mode is engaged. Both count only samples actually popped,
///   never the silence written on an underrun. Only the decoder thread
///   resets it (on load/seek), and a reset must bump `seek_generation` to
///   invalidate any in-flight consumer reads.
///
///   This is the single source of truth for playback position:
///   `current_position_ms` and `session_listened_ms` both derive from it,
///   so an output path that forgets to advance it leaves the progress bar
///   and lyrics frozen and credits every play as 0 ms. That is exactly
///   what the exclusive path did until #405 — this comment used to say
///   "only by the cpal callback", which was true when written and stopped
///   being true when the second output landed.
/// - `sample_rate` / `channels` are written once when the output stream
///   opens and never mutated again.
/// - `volume_bits` holds an `f32` in `[0.0, 1.0]` via `to_bits` / `from_bits`.
/// - `base_offset_ms` holds the playback position at the last seek target or
///   track load start, so `current_position_ms()` can add it to the delta
///   derived from `samples_played`.
/// - `clock_lead_in` is how many of the samples still queued in the ring
///   when the clock restarted belong *before* `base_offset_ms`. A load or a
///   seek empties the ring first, so it is 0 there; a track change that
///   does not (a crossfade or gapless hand-off) leaves the ring full of
///   audio the new clock must not count as its own. Every reset of the
///   three goes through [`SharedPlayback::restart_clock`] (a seek or a
///   load), [`SharedPlayback::hand_off_clock`] (a track change that keeps
///   the ring) or [`SharedPlayback::rebase_clock`] (a change of speed or
///   pitch).
pub struct SharedPlayback {
    pub state: AtomicU8,
    /// When the state last became `Paused` (#1158), in nanoseconds since
    /// [`Self::clock_base`] plus one, `0` before the first pause. The
    /// Linux sink watch reads it to tell a pause that came with a device
    /// leaving — the session manager's own, sent over MPRIS at the same
    /// moment — from one the user made long before.
    ///
    /// An atomic and not a lock: [`Self::set_state`] writes it, and cpal's
    /// error callback reaches `set_state` through the device-loss report,
    /// on the audio thread itself under ALSA and WASAPI.
    paused_at: AtomicU64,
    /// The instant `paused_at` counts from, fixed when this block is made.
    clock_base: std::time::Instant,
    pub samples_played: AtomicU64,
    pub sample_rate: AtomicU32,
    pub channels: AtomicU16,
    /// The speaker behind each channel of the open output, as
    /// [`ChannelLayout::pack`] left it. Zero when the backend knows nothing
    /// more than the count. Stored with `channels`, by the same backend.
    pub output_layout: AtomicU64,
    /// [`OutputSampleFormat`] of the open stream, written next to
    /// `sample_rate` by every backend.
    pub sample_format: AtomicU8,
    pub volume_bits: AtomicU32,
    pub seek_generation: AtomicU64,
    /// Monotonic source of [`LoadIntent`](super::engine::LoadIntent)s
    /// (#622), claimed at the start of every playback intent.
    ///
    /// Here rather than on `AudioEngine` because the decoder thread claims
    /// one too — the auto-advance's intent starts when a track ends, and
    /// at that point the decoder holds this struct and no engine handle.
    pub load_intents: AtomicU64,
    /// Highest [`LoadIntent`](super::engine::LoadIntent) the decoder has
    /// been handed, `0` before the first load (#622).
    ///
    /// It lives here rather than in a local because the decoder receives
    /// loads at three separate points (the idle loop, the drain between
    /// packets, and the drain inside the pause loop) and all three already
    /// hold this struct.
    ///
    /// **Two kinds of writer, on purpose** (#632). The decoder raises it
    /// through [`accept_load`](super::decoder) for every load it accepts,
    /// and a *producer* raises it through [`Self::try_claim_load`] —
    /// `AudioEngine::claim_dispatch`, called from the Tauri commands and
    /// from the analytics task — when it commits to publishing one. Both
    /// halves of the rule therefore compare against the same word: the
    /// producer's claim is what keeps a load that will be dropped from
    /// relabelling the player bar or moving the queue cursor first.
    ///
    /// Synchronisation: every write is a release and every read an
    /// acquire, and the producer side goes through a compare-and-set, so
    /// a claim can only ever move it forward.
    pub newest_load_intent: AtomicU64,
    /// The newest load **published**: sent to the decoder, or, for the
    /// start of a queue, its queue replaced (which it does before the slow
    /// reads of its first track, and the send). A claim that gave up before
    /// publishing anything (a cursor write that failed) raises
    /// [`Self::newest_load_intent`] and not this, so it does not hold the
    /// auto-advance of the track still playing. Only moves forward.
    pub published_load_intent: AtomicU64,
    /// The load the decoder has most recently **accepted**, payload
    /// included, so an output rebuild can put back exactly what its
    /// `Unload` took away (#634). `None` until the first load of the
    /// session.
    ///
    /// Written by the decoder in [`accept_load`](super::decoder), which is
    /// the single funnel every load passes through — including the
    /// auto-advance, whose `LoadAndPlay` goes straight down the channel
    /// without passing through [`AudioEngine::send`](super::engine::AudioEngine::send).
    /// Recording it there rather than at send time is what makes it "what
    /// is playing" rather than "what was asked for": a load superseded on
    /// the way in never reaches this field. A gapless or crossfade
    /// hand-off, which moves to the next track with no load at all,
    /// writes it too ([`Self::record_handed_off_load`]).
    ///
    /// The one lock in this struct — see the module note. The audio
    /// callback must never read it.
    last_load: Mutex<Option<LastLoad>>,
    pub base_offset_ms: AtomicU64,
    /// Samples queued in the ring at the last clock restart that play
    /// before `base_offset_ms` is reached — see the layout note.
    pub clock_lead_in: AtomicU64,
    /// Whether those queued samples are the previous track's tail (a
    /// gapless hand-off), which the new track's listening time must not
    /// count, rather than the end of a fade it is already playing in.
    pub lead_in_is_previous_track: AtomicBool,
    /// The lowest position [`SharedPlayback::current_position_ms`] reads.
    /// A seek or a load puts it at its start: what the device still holds
    /// then is the old position's audio, and the position waits there
    /// while it plays out rather than reading back past it. A hand-off
    /// opens it, since that audio is the stretch just before the new
    /// start; a change of speed or pitch leaves it where it was, so one
    /// right after a seek still waits for the old audio to clear.
    position_floor_ms: AtomicU64,
    /// ID of the track currently loaded in the decoder (0 = none).
    /// Written by the decoder thread at `LoadAndPlay` time, read by
    /// the shutdown hook so it can persist the resume point.
    pub current_track_id: AtomicI64,
    /// Whether `current_track_id` ran to its end on its own (#1109): set
    /// with [`PlayerState::Ended`], kept through the `Idle` a `Stop` puts
    /// it on, cleared by any other state. A finished track has no
    /// position worth resuming — see [`Self::resume_point`].
    track_finished: AtomicBool,
    /// How many times the state has moved to [`PlayerState::Loading`]. A
    /// seek held for the next Play (#1129) stands only while this has not
    /// moved: the decoder accepts a load a moment before it publishes
    /// `Loading`, and a seek that lands in between, read as made on an
    /// idle player, belongs to that load and not to a later Play.
    loads_started: AtomicU64,
    /// When `true`, the output fades out over 5 ms and then writes
    /// silence instead of draining the SPSC ring — making pause audibly
    /// instant even when the decoder has ~1 s of pre-buffered samples.
    /// The decoder thread flips this alongside `state` in
    /// `drain_commands`. See `output::period`.
    pub paused_output: AtomicBool,
    /// When `true`, the output fades out over 5 ms, then pops the rest
    /// of the ring and writes silence. Used by the decoder thread to
    /// quickly empty the ring during a track switch without letting the
    /// old track's samples reach the device, beyond the fade. Distinct
    /// from `paused_output`: the latter preserves the ring for an instant
    /// resume; this one intentionally drops it.
    pub drain_silent: AtomicBool,
    /// Bumped by the decoder when it moves to another position with
    /// nothing left in the ring to drain. The output's fade may still be
    /// open then (the last period took the last sample without running
    /// dry), and what comes next is unrelated to what went before, so a
    /// renderer that sees the count change starts again from silence and
    /// fades in. See `output::period`.
    pub fade_restart: AtomicU32,
    /// Samples the output has handed to the device and estimates it has
    /// not played yet (`output::period`): the device's latency's worth
    /// while playing, running down over a pause. Written by whichever
    /// output is open, every period; zero for one that cannot measure
    /// its latency, and for DoP. [`Self::current_position_ms`] takes it
    /// off, so the position is what is heard, not what was handed over.
    pub output_in_flight: AtomicU64,
    /// The open output's smoothed latency in microseconds, bounded at
    /// 500 ms: how long a sample handed to the device now takes to be
    /// heard. The spectrum adds it to its own delay.
    pub output_latency_us: AtomicU32,
    /// When `true`, the cpal callback applies a −3 dB gain reduction
    /// ([`NORMALIZE_GAIN`]) to all samples to prevent clipping on loud tracks.
    /// Toggled from the Settings "Normalize volume" switch.
    pub normalize_enabled: AtomicBool,
    /// When `true`, the decoder thread averages every channel of a frame
    /// so that each output channel receives the same mono signal, before
    /// the balance (`audio::stereo`). Useful for single-speaker setups or
    /// users with hearing impairment.
    pub mono_enabled: AtomicBool,
    /// Crossfade duration in milliseconds (0 = disabled). The decoder
    /// thread reads this each packet to decide when to prefetch the
    /// next track and when to start mixing.
    pub crossfade_ms: AtomicU32,
    /// When `true`, the decoder thread multiplies decoded samples by
    /// each track's ReplayGain factor — read from the file's own tags
    /// when it has them, from `track_analysis` otherwise.
    /// Toggled from the Settings "Apply ReplayGain" switch.
    pub replaygain_enabled: AtomicBool,
    /// Pre-amp added to every track's gain, in dB, as `f32` bits.
    /// −18 LUFS is quieter than most systems are set for, so a
    /// correctly-normalised library otherwise sounds like it lost
    /// volume the moment the switch goes on.
    pub replaygain_preamp_db_bits: AtomicU32,
    /// Gain applied, in dB, to tracks that carry no ReplayGain at all
    /// and haven't been analysed. Keeps a half-tagged library from
    /// jumping every time playback crosses the line.
    pub replaygain_fallback_db_bits: AtomicU32,
    /// Hold each track's gain back to the headroom its peak leaves,
    /// so a boost never pushes samples past full scale and into the
    /// decoder's final clamp. On by default.
    pub replaygain_prevent_clipping: AtomicBool,
    /// Which of a file's two gains to apply, as
    /// [`GainMode::as_bits`](super::replay_gain::GainMode::as_bits).
    /// Stored as a plain integer rather than behind a lock for the
    /// same reason as the knobs above: the decoder thread is the only
    /// reader, and a switch that lands one buffer late is inaudible.
    pub replaygain_mode_bits: AtomicU8,
    /// The shuffle mode in force, as
    /// [`ShuffleMode::as_bits`](crate::queue::ShuffleMode::as_bits)
    /// (#618).
    ///
    /// All three states, not a boolean for "albums": each one says
    /// something different about how the record is being listened to,
    /// and the middle one is the reason this is not a flag. See
    /// [`Self::listening_to`].
    ///
    /// Lives here, next to the gain knobs, because that is the only
    /// thing on the decoder thread that reads it. The queue ordering
    /// itself is decided in [`crate::queue`] and never read back from
    /// here.
    pub shuffle_mode_bits: AtomicU8,
    /// Whether the queue as it stands was built out of whole records.
    ///
    /// The queue's own `source_type` cannot answer this. A Mood Radio
    /// session in album mode is enqueued as `'radio'` and an album-mode
    /// Daily Mix as `'playlist'`, because each value means something to
    /// `play_event` and neither may claim to be `'album'` — so a
    /// session that plays records in disc order looked exactly like a
    /// shuffled playlist to the gain decision (#647).
    ///
    /// Mirrored from the queue the way `shuffle_mode_bits` is, and for
    /// the same reason: the decoder thread is the only reader, and it
    /// cannot go to the database. Written on **every** queue
    /// replacement, true or false — a flag only ever set would hand
    /// album gain to the next ordinary playlist.
    pub album_ordered_queue: AtomicBool,
    /// When `true`, the decoder pre-fetches the next queued track
    /// ~500 ms before the current one ends and swaps to it the
    /// instant primary EOFs — no analytics → LoadAndPlay round trip,
    /// no decoder spin-up gap. Distinct from `crossfade_ms`: gapless
    /// is a sample-accurate baton hand-off (no fade), crossfade is a
    /// timed equal-power mix. When `crossfade_ms > 0` crossfade wins
    /// (the fade implicitly subsumes the gap, no point in both).
    pub gapless_enabled: AtomicBool,
    /// Simultaneous audio outputs: which other devices play what this
    /// output plays, and the link between its callback and theirs. Behind
    /// an `Arc` because the thread that opens and closes those devices holds
    /// it too.
    pub extra_outputs: std::sync::Arc<super::extra_outputs::ExtraOutputs>,
    /// 6-band peaking equaliser. Bands and bypass are atomics on the
    /// shared struct (so the UI can mutate them without bouncing
    /// through a command queue); the per-channel filter state lives
    /// on the decoder thread inside `EqProcessor`.
    pub eq: super::eq::EqShared,
    /// Balance and stereo width, in whole percents. Written through
    /// `AudioCmd::SetBalance` / `SetStereoWidth`; applied on the decoder
    /// thread by `StereoProcessor`, after the EQ.
    pub stereo: super::stereo::StereoShared,
    /// When `true`, the analytics worker skips the auto-advance step
    /// after the current track ends naturally. Used by the sleep
    /// timer's "end of current track" mode: the frontend arms this
    /// flag, the timer fires its fade + pause when the track ends,
    /// and the queue cursor stays put so the user can resume from
    /// the same spot. Auto-clears after consumption (one-shot).
    pub pause_after_current_track: AtomicBool,
    /// A-B repeat: when both `loop_a_ms` and `loop_b_ms` are non-zero
    /// AND `loop_b_ms > loop_a_ms`, the decoder seeks back to `A` once
    /// playback reaches `B`. Both are unsigned ms inside the current
    /// track; the loop is cleared by the user (or implicitly when the
    /// track changes — see the LoadAndPlay handler).
    pub loop_a_ms: AtomicU64,
    pub loop_b_ms: AtomicU64,
    /// When `true`, the decoder thread feeds the post-EQ stream to
    /// the spectrum analyzer and emits `player:spectrum` frames at
    /// ~30 Hz. When `false`, the analyzer short-circuits to a no-op
    /// so the cost of FFT + event encoding is zero. Persisted in
    /// `profile_setting['ui.visualizer']`.
    pub visualizer_enabled: AtomicBool,
    /// When `true` AND a crossfade window is configured, the decoder
    /// suppresses the fade between two tracks belonging to the same
    /// album — concept records / live sets hand off naturally instead
    /// of getting smeared by an equal-power mix. The same-album
    /// decision is computed by the analytics worker on every
    /// PrefetchNext, sent with the next track and stored in
    /// `pending_next_same_album` for the decoder to consult at
    /// mix-decision time. Persisted in
    /// `profile_setting['audio.smart_crossfade']`, default OFF —
    /// it's an opinionated behaviour change so users opt in.
    pub smart_crossfade_enabled: AtomicBool,
    /// One-shot hint that rides in `SetNextTrack` and is stored by the
    /// decoder with the stream it describes: `true` when the upcoming
    /// track shares an album_id with the currently-playing track. Each
    /// next track handed over, a replacement included, writes it again,
    /// so a stale value can't bleed into another transition.
    pub pending_next_same_album: AtomicBool,
    /// When `true` AND a crossfade window is configured, the analytics
    /// worker scales the upcoming fade duration by the tempo gap
    /// between the current and next tracks. Similar BPM → keep the
    /// full window (mixes blend cleanly); large BPM gap → shrink the
    /// window so the transition snaps before the rhythms can clash.
    /// Persisted in `profile_setting['audio.dynamic_crossfade']`,
    /// default OFF — opt-in like smart crossfade.
    pub dynamic_crossfade_enabled: AtomicBool,
    /// One-shot crossfade override in ms, worked out by the analytics
    /// worker when dynamic crossfade is armed and stored by the decoder
    /// from the `SetNextTrack` that carries it.
    /// `0` = no override (decoder falls back to `crossfade_ms`).
    /// Cleared by the decoder the instant the mix actually starts so
    /// it can't bleed into the transition after.
    pub pending_next_crossfade_ms: AtomicU32,
    /// AutoMix: the switch, and the cue and plan the analytics task
    /// leaves for the decoder. See [`super::automix`].
    pub automix: super::automix::AutoMixShared,
    /// A WaveSync guest's way of changing tracks: the host's, taken for the
    /// length of a session in place of this machine's own settings, which
    /// are left as they are (RFC-010 lot 5).
    pub followed: FollowedTransition,
    /// Set by the decoder when it asks for the next track (`PrefetchNext`),
    /// cleared when a track starts: while it is set, a queue change sends
    /// the decoder the queue's next track again
    /// ([`super::next_track::revise`]), so the transition it prepares
    /// follows the queue.
    pub next_wanted: AtomicBool,
    /// Set by the decoder while it mixes two tracks (an AutoMix lead
    /// included), so a revised next track arriving then is dropped: the
    /// fade under way plays to its end.
    pub mixing: AtomicBool,
    /// Playback speed multiplier, stored as `f32` bits. `1.0` is
    /// normal. Clamped to `[0.5, 2.0]` on every write. How the decoder
    /// makes it is [`Self::keep_pitch`]'s to say; either way one output
    /// sample covers `speed` source samples, and the clock scales by it.
    pub playback_speed_bits: AtomicU32,
    /// Whether the speed leaves the pitch alone (the stretcher on the
    /// decoder thread), or the pitch follows it (the resampler's fake
    /// source rate of `actual_rate * speed`, as on tape).
    pub keep_pitch: AtomicBool,
    /// Transposition in semitones, clamped to
    /// `±`[`MAX_PITCH_SEMITONES`] on every write.
    pub pitch_semitones: AtomicI32,
    /// Track time already heard in this listen when the clock last restarted
    /// for a change of speed or pitch: see [`Self::rebase_clock`].
    pub listened_carry_ms: AtomicU64,
    /// The speed the user chose (`audio.playback_speed`). The one above is what
    /// plays, and equals this except while an episode decodes, which holds a
    /// speed of its channel's for that long ([`Self::hold_episode_speed`]), or
    /// a WaveSync session runs ([`Self::session_time_held`]).
    pub user_speed_bits: AtomicU32,
    /// An episode is holding the speed. Written by the decoder alone.
    pub episode_speed_held: AtomicBool,
    /// The speed of the episode holding it, which a WaveSync session can
    /// cover for a while ([`Self::session_time_held`]).
    episode_speed_bits: AtomicU32,
    /// A WaveSync session is holding the speed at 1× and the pitch where it
    /// is, on the host as on the guests: the session's clock runs at the
    /// source's own time (RFC-010). The user's settings are left as they are
    /// and come back when it ends ([`Self::hold_session_time`]).
    pub session_time_held: AtomicBool,
    /// Orders the writers of the three speed fields above against each other: a
    /// settings restore from a webview can land while an episode starts, and
    /// between its look at the flag and its store it would overwrite the
    /// episode's speed for the whole episode. Taken by the decoder and the async
    /// side, never by the audio callback, which reads none of this.
    speed_writers: Mutex<()>,
    /// A `Stop` ended the track being decoded, and the state has yet to say so: see
    /// `decoder::control::stop_playing`. The decoder's alone.
    pub stop_asked: AtomicBool,
    /// Set by `player_set_speed` to tell the decoder thread to rebuild
    /// every stream's resampler at the new speed on the next decode
    /// cycle. Cleared by the decoder once consumed.
    pub speed_dirty: AtomicBool,
    /// FIR tap count for the DSD → PCM converter. Read by the decoder
    /// when it opens a `.dsf` / `.dff` stream (not in the hot path).
    /// Default 256 (the historical fixed value); the user can raise it
    /// to 1024 / 2048 for a sharper anti-alias filter on capable
    /// hardware. Only affects DSD playback — symphonia formats ignore
    /// it. Takes effect on the next track open.
    pub dsd_taps: AtomicU32,
    /// User opt-in for native DSD output via DoP (DSD over PCM), #495.
    /// When `true` AND an exclusive output can be opened AND the DAC
    /// accepts the DoP rate/format, a `.dsf` / `.dff` stream is shipped
    /// as raw 1-bit DoP frames instead of being converted to PCM — the
    /// DAC decodes the DSD natively (bit-perfect). The supported
    /// exclusive outputs are WASAPI Exclusive (Windows), a raw ALSA
    /// `hw:` device (Linux) and CoreAudio hog mode (macOS). Any of those
    /// conditions failing falls back silently to the DSD → PCM path, so
    /// this is safe to leave on. Read by the decoder when it opens a DSD
    /// stream (not in the hot path). Persisted in
    /// `profile_setting['audio.dsd_dop']`, default OFF.
    pub dsd_dop_enabled: AtomicBool,
    /// Why the last exclusive open fell back to shared mode, as
    /// [`ExclusiveRefusal::as_u8`](super::engine::ExclusiveRefusal::as_u8);
    /// `0` when the last open asked for no exclusive or got it. Written by
    /// the output layer, read by the notice and the Settings card.
    pub exclusive_refusal: AtomicU8,
    /// Open the output at each track's own rate rather than taking
    /// whatever the device offers (#600). Read by the decoder at every
    /// load; default off.
    ///
    /// Off is not a lesser setting, it is a different trade. Reopening
    /// the device costs an audible gap, so every rate change becomes a
    /// break in the music — which is why this is a preference and not
    /// the behaviour: for most listeners, our own resampler with nothing
    /// else mixed in is the better deal.
    pub match_source_rate: AtomicBool,
}

/// The host's transition a WaveSync guest plays while `on`.
#[derive(Debug, Default)]
pub struct FollowedTransition {
    pub on: AtomicBool,
    pub gapless: AtomicBool,
    pub crossfade_ms: AtomicU32,
    pub smart: AtomicBool,
    pub automix: AtomicBool,
}

impl SharedPlayback {
    /// The crossfade length the decoder plays: the host's while following
    /// one, else this machine's setting.
    pub fn transition_crossfade_ms(&self) -> u32 {
        if self.followed.on.load(Ordering::Relaxed) {
            self.followed.crossfade_ms.load(Ordering::Relaxed)
        } else {
            self.crossfade_ms.load(Ordering::Relaxed)
        }
    }

    /// Gapless, the host's while following one.
    pub fn transition_gapless(&self) -> bool {
        if self.followed.on.load(Ordering::Relaxed) {
            self.followed.gapless.load(Ordering::Relaxed)
        } else {
            self.gapless_enabled.load(Ordering::Relaxed)
        }
    }

    /// Smart crossfade, the host's while following one.
    pub fn transition_smart(&self) -> bool {
        if self.followed.on.load(Ordering::Relaxed) {
            self.followed.smart.load(Ordering::Relaxed)
        } else {
            self.smart_crossfade_enabled.load(Ordering::Relaxed)
        }
    }

    /// AutoMix, the host's while following one.
    pub fn transition_automix(&self) -> bool {
        if self.followed.on.load(Ordering::Relaxed) {
            self.followed.automix.load(Ordering::Relaxed)
        } else {
            self.automix.is_enabled()
        }
    }

    pub fn new() -> Self {
        Self {
            state: AtomicU8::new(PlayerState::Idle as u8),
            paused_at: AtomicU64::new(0),
            clock_base: std::time::Instant::now(),
            samples_played: AtomicU64::new(0),
            sample_rate: AtomicU32::new(0),
            channels: AtomicU16::new(0),
            output_layout: AtomicU64::new(0),
            sample_format: AtomicU8::new(OutputSampleFormat::Unknown as u8),
            volume_bits: AtomicU32::new(1.0_f32.to_bits()),
            seek_generation: AtomicU64::new(0),
            load_intents: AtomicU64::new(0),
            newest_load_intent: AtomicU64::new(0),
            published_load_intent: AtomicU64::new(0),
            last_load: Mutex::new(None),
            base_offset_ms: AtomicU64::new(0),
            clock_lead_in: AtomicU64::new(0),
            lead_in_is_previous_track: AtomicBool::new(false),
            position_floor_ms: AtomicU64::new(0),
            current_track_id: AtomicI64::new(0),
            track_finished: AtomicBool::new(false),
            loads_started: AtomicU64::new(0),
            paused_output: AtomicBool::new(false),
            drain_silent: AtomicBool::new(false),
            fade_restart: AtomicU32::new(0),
            output_in_flight: AtomicU64::new(0),
            output_latency_us: AtomicU32::new(0),
            normalize_enabled: AtomicBool::new(false),
            mono_enabled: AtomicBool::new(false),
            crossfade_ms: AtomicU32::new(0),
            replaygain_enabled: AtomicBool::new(false),
            replaygain_preamp_db_bits: AtomicU32::new(0.0_f32.to_bits()),
            replaygain_fallback_db_bits: AtomicU32::new(0.0_f32.to_bits()),
            replaygain_prevent_clipping: AtomicBool::new(true),
            replaygain_mode_bits: AtomicU8::new(super::replay_gain::GainMode::default().as_bits()),
            shuffle_mode_bits: AtomicU8::new(crate::queue::ShuffleMode::Off.as_bits()),
            album_ordered_queue: AtomicBool::new(false),
            gapless_enabled: AtomicBool::new(true),
            extra_outputs: super::extra_outputs::ExtraOutputs::new(),
            eq: super::eq::EqShared::new(),
            stereo: super::stereo::StereoShared::new(),
            pause_after_current_track: AtomicBool::new(false),
            loop_a_ms: AtomicU64::new(0),
            loop_b_ms: AtomicU64::new(0),
            visualizer_enabled: AtomicBool::new(false),
            smart_crossfade_enabled: AtomicBool::new(false),
            pending_next_same_album: AtomicBool::new(false),
            dynamic_crossfade_enabled: AtomicBool::new(false),
            pending_next_crossfade_ms: AtomicU32::new(0),
            automix: super::automix::AutoMixShared::new(),
            followed: FollowedTransition::default(),
            next_wanted: AtomicBool::new(false),
            mixing: AtomicBool::new(false),
            playback_speed_bits: AtomicU32::new(1.0_f32.to_bits()),
            keep_pitch: AtomicBool::new(true),
            pitch_semitones: AtomicI32::new(0),
            listened_carry_ms: AtomicU64::new(0),
            user_speed_bits: AtomicU32::new(1.0_f32.to_bits()),
            episode_speed_held: AtomicBool::new(false),
            session_time_held: AtomicBool::new(false),
            episode_speed_bits: AtomicU32::new(1.0_f32.to_bits()),
            speed_writers: Mutex::new(()),
            stop_asked: AtomicBool::new(false),
            speed_dirty: AtomicBool::new(false),
            dsd_taps: AtomicU32::new(256),
            dsd_dop_enabled: AtomicBool::new(false),
            exclusive_refusal: AtomicU8::new(0),
            match_source_rate: AtomicBool::new(false),
        }
    }

    /// Current playback speed multiplier, clamped to `[0.5, 2.0]`.
    pub fn playback_speed(&self) -> f32 {
        f32::from_bits(self.playback_speed_bits.load(Ordering::Relaxed))
    }

    /// How playback departs from the source's own time and pitch.
    ///
    /// An episode plays untransposed: a transposition is for playing along to
    /// music, and a voice has no use for one. Neither does a WaveSync session,
    /// which everyone hears as the source is. Read here rather than written
    /// away, so `audio.pitch_semitones` stays what it was and the next track
    /// finds it.
    pub fn time_shift(&self) -> TimeShift {
        let semitones = if self.episode_speed_held.load(Ordering::Acquire)
            || self.session_time_held.load(Ordering::Acquire)
        {
            0
        } else {
            self.pitch_semitones.load(Ordering::Relaxed)
        };
        TimeShift {
            speed: self.playback_speed(),
            keep_pitch: self.keep_pitch.load(Ordering::Relaxed),
            semitones: semitones as f32,
        }
    }

    /// Transpose by `semitones`, clamped to what is supported. The decoder
    /// compares [`Self::time_shift`] with what its stream was built for, and
    /// rebuilds when the audio differs, whoever wrote it: the profile restore
    /// writes these too, with nothing to tell it.
    pub fn set_pitch_semitones(&self, semitones: i32) {
        self.pitch_semitones.store(
            semitones.clamp(-MAX_PITCH_SEMITONES, MAX_PITCH_SEMITONES),
            Ordering::Release,
        );
    }

    /// Write a new playback speed and flag the decoder to rebuild its
    /// resampler on the next decode cycle. Values outside `[0.5, 2.0]`
    /// are clamped to the supported range — out-of-range speeds make
    /// rubato unstable and aren't useful for music playback.
    ///
    /// Snapshots the current track position **at the old speed** and
    /// rebases `samples_played` / `base_offset_ms` against it before
    /// flipping the speed atomic. Without this, the next read of
    /// `current_position_ms` would re-scale the existing
    /// `samples_played` counter by the new speed and the progress bar
    /// would jump backwards (slowing down) or forwards (speeding up).
    pub fn set_playback_speed(&self, speed: f32) {
        let clamped = speed.clamp(0.5, 2.0);
        let pos = self.written_position_ms();
        self.rebase_clock(pos);
        self.seek_generation.fetch_add(1, Ordering::Release);
        self.playback_speed_bits
            .store(clamped.to_bits(), Ordering::Release);
        self.speed_dirty.store(true, Ordering::Release);
    }

    fn lock_speed_writers(&self) -> std::sync::MutexGuard<'_, ()> {
        // Guards nothing of its own, so a panic leaves nothing inconsistent.
        self.speed_writers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The user moved their speed, with a stream decoding. Heard at once, unless
    /// an episode is holding the speed: then it waits for the episode to end.
    pub fn set_user_speed(&self, speed: f32) {
        let _writing = self.lock_speed_writers();
        let clamped = speed.clamp(0.5, 2.0);
        self.user_speed_bits
            .store(clamped.to_bits(), Ordering::Release);
        if !self.speed_held() {
            self.set_playback_speed(clamped);
        }
    }

    /// Whether something holds the speed in place of the user's: an episode,
    /// or a WaveSync session.
    fn speed_held(&self) -> bool {
        self.episode_speed_held.load(Ordering::Acquire)
            || self.session_time_held.load(Ordering::Acquire)
    }

    /// A WaveSync session starts: everything plays at 1× and untransposed
    /// until it ends, whatever the user chose, which stays as it is. Heard at
    /// once when it changes what plays. `true` when the speed changed.
    pub fn hold_session_time(&self) -> bool {
        let _writing = self.lock_speed_writers();
        if self.session_time_held.swap(true, Ordering::AcqRel) {
            return false;
        }
        let speed_changed = self.playback_speed() != 1.0;
        if speed_changed || self.pitch_semitones.load(Ordering::Relaxed) != 0 {
            // The speed's flag is what makes the decoder rebuild, and it reads
            // the transposition from `time_shift` then.
            self.set_playback_speed(1.0);
        }
        speed_changed
    }

    /// The session is over: the user's speed and transposition again. `true`
    /// when the speed changed.
    pub fn release_session_time(&self) -> bool {
        let _writing = self.lock_speed_writers();
        if !self.session_time_held.swap(false, Ordering::AcqRel) {
            return false;
        }
        // An episode that plays on takes its channel's speed back, and is not
        // transposed: nothing more to rebuild for it than the speed.
        let episode = self.episode_speed_held.load(Ordering::Acquire);
        let speed = self.speed_due();
        let speed_changed = speed != self.playback_speed();
        if speed_changed || (!episode && self.pitch_semitones.load(Ordering::Relaxed) != 0) {
            self.set_playback_speed(speed);
        }
        speed_changed
    }

    /// The speed due now, from the holds as they stand: 1× in a WaveSync
    /// session, the channel's speed during an episode, the user's otherwise.
    fn speed_due(&self) -> f32 {
        if self.session_time_held.load(Ordering::Acquire) {
            1.0
        } else if self.episode_speed_held.load(Ordering::Acquire) {
            f32::from_bits(self.episode_speed_bits.load(Ordering::Acquire))
        } else {
            f32::from_bits(self.user_speed_bits.load(Ordering::Acquire))
        }
    }

    /// A DoP track, which plays at 1× whatever is set, is done: the speed due
    /// now goes back in, decided by the holds as they stand and not by the
    /// speed the track found when it started. A WaveSync session that began
    /// during the track keeps 1×; one that ended gives the user's back.
    pub fn unpin_dop_speed(&self) {
        let _writing = self.lock_speed_writers();
        let speed = self.speed_due();
        if speed != self.playback_speed() {
            self.set_playback_speed(speed);
        }
    }

    /// The user's speed, with no stream decoding: no clock to rebase and no
    /// resampler to rebuild, so both are plain stores. The next stream takes it
    /// when it opens. An episode keeps its own: `player_get_state` restores every
    /// setting, and a window that mounts during one calls it.
    pub fn restore_user_speed(&self, speed: f32) {
        let _writing = self.lock_speed_writers();
        let clamped = speed.clamp(0.5, 2.0);
        self.user_speed_bits
            .store(clamped.to_bits(), Ordering::Release);
        if !self.speed_held() {
            self.playback_speed_bits
                .store(clamped.to_bits(), Ordering::Release);
        }
    }

    /// An episode starts: what plays from here on is its channel's speed, and the
    /// user's stays as it is. A plain store, since this comes before the stream
    /// exists and the clock has just restarted.
    pub fn hold_episode_speed(&self, speed: f32) {
        let _writing = self.lock_speed_writers();
        let speed = speed.clamp(0.5, 2.0);
        self.episode_speed_held.store(true, Ordering::Release);
        self.episode_speed_bits
            .store(speed.to_bits(), Ordering::Release);
        // A WaveSync session keeps everything at 1× until it ends.
        let heard = if self.session_time_held.load(Ordering::Acquire) {
            1.0
        } else {
            speed
        };
        self.playback_speed_bits
            .store(heard.to_bits(), Ordering::Release);
    }

    /// The episode's channel changed its speed. Heard at once while one decodes, and
    /// dropped otherwise: a command that crossed the end of an episode must not reach
    /// whatever plays next. Recorded either way, since the load an output rebuild
    /// sends back has to play at it too.
    pub fn set_episode_speed(&self, speed: f32) {
        let _writing = self.lock_speed_writers();
        if self.episode_speed_held.load(Ordering::Acquire) {
            self.episode_speed_bits
                .store(speed.clamp(0.5, 2.0).to_bits(), Ordering::Release);
            if !self.session_time_held.load(Ordering::Acquire) {
                self.set_playback_speed(speed);
            }
        }
        if let Ok(mut last_load) = self.last_load.lock() {
            if let Some(LastLoad {
                source: LastLoadSource::Episode(episode),
                ..
            }) = last_load.as_mut()
            {
                episode.speed = speed.clamp(0.5, 2.0);
            }
        }
    }

    /// The episode is done decoding: everything else plays at the user's speed.
    /// Called on every way out of an episode, so no path after it has to know one
    /// was there. The position stays where it was: the clock scales by the speed,
    /// and a window asking after a stop would read another place.
    pub fn release_episode_speed(&self) {
        let _writing = self.lock_speed_writers();
        let position_ms = self.written_position_ms();
        // Where the decoder left off, as for a change of speed: what the
        // device holds plays out before it, so the floor stays.
        self.reset_clock(position_ms, 0, false, Floor::Keep);
        self.episode_speed_held.store(false, Ordering::Release);
        let speed = if self.session_time_held.load(Ordering::Acquire) {
            1.0_f32.to_bits()
        } else {
            self.user_speed_bits.load(Ordering::Acquire)
        };
        self.playback_speed_bits.store(speed, Ordering::Release);
    }

    /// True when an A-B loop is currently armed (A < B and both set).
    pub fn ab_loop_armed(&self) -> Option<(u64, u64)> {
        let a = self.loop_a_ms.load(Ordering::Relaxed);
        let b = self.loop_b_ms.load(Ordering::Relaxed);
        if b > a && b > 0 {
            Some((a, b))
        } else {
            None
        }
    }

    pub fn clear_ab_loop(&self) {
        self.loop_a_ms.store(0, Ordering::Relaxed);
        self.loop_b_ms.store(0, Ordering::Relaxed);
    }

    pub fn state(&self) -> PlayerState {
        PlayerState::from_u8(self.state.load(Ordering::Acquire))
    }

    /// Record the load the decoder has just accepted (#634). A command
    /// that is not a load leaves the snapshot alone — including `Unload`,
    /// which is precisely what a rebuild sends before asking for this
    /// back.
    ///
    /// A poisoned lock is ignored rather than propagated: the only cost is
    /// a rebuild resuming an older load, and panicking the decoder thread
    /// over it would cost the user every future track.
    pub fn record_accepted_load(&self, cmd: &AudioCmd) {
        let Some(load) = LastLoad::capture(cmd) else {
            return;
        };
        if let Ok(mut guard) = self.last_load.lock() {
            *guard = Some(load);
        }
    }

    /// Record the track a gapless or crossfade hand-off has just moved the
    /// decoder to, playing from `start_ms` (#1103). See
    /// [`LastLoad::handed_off`] for why it keeps the intent on record.
    ///
    /// No load on record, or a stream with no path, clears the snapshot
    /// rather than keeping the outgoing track: a rebuild that resumes
    /// nothing is a pause, one that resumes the track before is a wrong
    /// song at a wrong place. Neither happens — a hand-off only runs inside
    /// a track the decoder accepted, on a stream `SetNextTrack` opened
    /// from a path — but the fallback is chosen for if it ever does.
    pub fn record_handed_off_load(
        &self,
        next: &waveflow_core::playback::stream::ActiveStream,
        start_ms: u64,
    ) {
        if let Ok(mut guard) = self.last_load.lock() {
            let handed_off = guard
                .as_ref()
                .and_then(|current| LastLoad::handed_off(current.intent, next, start_ms));
            if handed_off.is_none() {
                tracing::warn!(
                    track_id = next.track_id,
                    "hand-off with no load to continue; an output rebuild will resume nothing"
                );
            }
            *guard = handed_off;
        }
    }

    /// The load the decoder is on, for the output rebuilds (#634).
    pub fn last_load(&self) -> Option<LastLoad> {
        self.last_load.lock().ok().and_then(|guard| guard.clone())
    }

    /// Just the intent of [`Self::last_load`], for pairing the playback
    /// position with the load it belongs to without cloning the payload.
    pub fn last_load_intent(&self) -> Option<super::engine::LoadIntent> {
        self.last_load
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|load| load.intent))
    }

    /// Nanoseconds since [`Self::clock_base`], plus one so that `0` can
    /// mean "never".
    fn clock_now(&self) -> u64 {
        u64::try_from(self.clock_base.elapsed().as_nanos())
            .unwrap_or(u64::MAX)
            .saturating_add(1)
    }

    /// Whether playback is paused and became so less than `window` ago.
    ///
    /// [`Self::set_state`] writes the moment of a pause before it publishes
    /// `Paused`. The moment is read on both sides of the state, and a
    /// `Paused` seen between two equal reads is the pause that moment
    /// belongs to. Unequal reads mean a resume and a new pause landed in
    /// between: the reads start over, a few times at most, so the pause now
    /// published is answered for. While the state reads anything but
    /// `Paused` the answer is no.
    pub fn paused_within(&self, window: std::time::Duration) -> bool {
        self.paused_within_reading(window, || self.state())
    }

    /// [`Self::paused_within`] with the state read through `state`, which
    /// is how a test lands a resume and a pause between the reads.
    fn paused_within_reading(
        &self,
        window: std::time::Duration,
        mut state: impl FnMut() -> PlayerState,
    ) -> bool {
        // Each retry needs another resume and pause inside two atomic
        // loads; past a few, the transitions are a storm and no is safe.
        const READS: usize = 4;
        for _ in 0..READS {
            let before = self.paused_at.load(Ordering::Acquire);
            let paused = state() == PlayerState::Paused;
            let after = self.paused_at.load(Ordering::Acquire);
            if before == after {
                return paused
                    && before != 0
                    && u128::from(self.clock_now().saturating_sub(before)) < window.as_nanos();
            }
        }
        false
    }

    pub fn set_state(&self, state: PlayerState) {
        // Before the state, so a reader that sees `Ended` sees the track
        // as finished too.
        match state {
            PlayerState::Ended => self.track_finished.store(true, Ordering::Release),
            // A `Stop` on an ended track lands here, and the track is no
            // less finished for it. Every way out of `Idle` passes through
            // one of the states below.
            PlayerState::Idle => {}
            PlayerState::Loading | PlayerState::Playing | PlayerState::Paused => {
                self.track_finished.store(false, Ordering::Release)
            }
        }
        // Before the state too, so a reader that sees `Paused` after the
        // moment finds the moment of that pause (see `paused_within`).
        // Atomic: this runs on the audio thread when cpal reports a lost
        // device.
        if state == PlayerState::Paused {
            self.paused_at.store(self.clock_now(), Ordering::Release);
        }
        self.state.store(state as u8, Ordering::Release);
        // Counted after the state is published, never before: a reader
        // that sees the new count then sees `Loading` (or what followed
        // it), and one that read the count first and the state before the
        // store sees the count move later.
        if state == PlayerState::Loading {
            self.loads_started.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// See the field: read before [`Self::state`] by whoever holds a seek,
    /// so a `Loading` published in between is either seen in the state or
    /// counted here after it (the writers count it once it is published).
    pub fn loads_started(&self) -> u64 {
        self.loads_started.load(Ordering::Acquire)
    }

    /// The library track that ran to its end on its own and has not been
    /// replaced since, or `None` (#1109).
    ///
    /// Play reads this before the stored resume point: that point is
    /// written every ten seconds, so right after a track ends it names
    /// wherever the last write landed, anywhere in the track's last ten
    /// seconds, and resuming it replayed that stretch and stopped again.
    pub fn finished_track_id(&self) -> Option<i64> {
        let track_id = self.current_track_id.load(Ordering::Acquire);
        (track_id > 0 && self.track_finished.load(Ordering::Acquire)).then_some(track_id)
    }

    /// The resume point to persist: the library track the decoder is on and
    /// where it is in it, or `None` when it is on no library track (radio and
    /// the remote queue use negative ids, nothing loaded is `0`).
    ///
    /// A track that ran to its end is saved at `0` (#1109), said outright
    /// rather than left to `queue::resume_position`. That one starts a
    /// point in the last two seconds of the duration on record over, and
    /// the end the decoder reached is only that close to it when the two
    /// agree: a file whose stored duration runs past its decodable end (an
    /// estimated length) would come back a few seconds before its end,
    /// play them, and stop.
    pub fn resume_point(&self) -> Option<(i64, u64)> {
        let track_id = self.current_track_id.load(Ordering::Acquire);
        if track_id <= 0 {
            return None;
        }
        let position_ms = if self.finished_track_id().is_some() {
            0
        } else {
            self.current_position_ms()
        };
        Some((track_id, position_ms))
    }

    /// A load of `intent` was published: see [`Self::published_load_intent`].
    pub fn mark_load_published(&self, intent: u64) {
        self.published_load_intent
            .fetch_max(intent, Ordering::AcqRel);
    }

    /// Claim the dispatch for `intent`, publishing the claim in the same
    /// operation (#632). Fails when a newer load has already claimed it.
    ///
    /// Lives here, beside the mark the decoder arbitrates against, so both
    /// halves of the rule read the same word: a producer raises it when it
    /// commits to publishing, and [`accept_load`](super::decoder) drops
    /// anything that arrives below it.
    // Rust 1.100 renamed `fetch_update` to `try_update`, which is stable only
    // from 1.95, past the MSRV `clippy.toml` declares (1.80). The old name
    // does the same thing; it stays until the MSRV moves.
    #[allow(deprecated)]
    pub fn try_claim_load(&self, intent: u64) -> bool {
        self.newest_load_intent
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |newest| {
                (intent >= newest).then_some(intent)
            })
            .is_ok()
    }

    /// Move the state from `from` to `to`, or report that someone else got
    /// there first.
    ///
    /// For the writers that are not the decoder. They publish a state
    /// ahead of the decoder to close a window — `resume_last` parks on
    /// `Loading` so a second Play cannot read `Idle` (#609) — and a blind
    /// store there can overwrite a transition the decoder has *already*
    /// published for a different track: the player would claim to be
    /// loading while it is playing, and every surface that treats
    /// `Loading` as "a track is on its way" goes dead.
    pub fn try_set_state(&self, from: PlayerState, to: PlayerState) -> bool {
        let moved = self
            .state
            .compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        // After the state, as in `set_state`.
        if moved && to == PlayerState::Loading {
            self.loads_started.fetch_add(1, Ordering::AcqRel);
        }
        moved
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    /// The speakers of the open output: what its backend published, or what
    /// its channel count stands for.
    pub fn output_layout(&self) -> ChannelLayout {
        ChannelLayout::unpack(
            self.output_layout.load(Ordering::Acquire),
            usize::from(self.channels.load(Ordering::Acquire)),
        )
    }

    pub fn sample_format(&self) -> OutputSampleFormat {
        OutputSampleFormat::from_u8(self.sample_format.load(Ordering::Acquire))
    }

    pub fn set_sample_format(&self, format: OutputSampleFormat) {
        self.sample_format.store(format as u8, Ordering::Release);
    }

    /// The output's normalization factor: [`NORMALIZE_GAIN`] while the
    /// switch is on, unity otherwise. Read once per buffer by the output.
    #[inline]
    pub fn normalize_gain(&self) -> f32 {
        if self.normalize_enabled.load(Ordering::Relaxed) {
            NORMALIZE_GAIN
        } else {
            1.0
        }
    }

    pub fn set_volume(&self, v: f32) {
        let clamped = v.clamp(0.0, 1.0);
        self.volume_bits.store(clamped.to_bits(), Ordering::Relaxed);
    }

    /// Snapshot of the ReplayGain knobs for one decoded buffer.
    ///
    /// Read as independent atomics rather than behind a lock: the
    /// decoder thread is the only reader, and the worst a torn read
    /// can do is apply the old pre-amp to one buffer and the new one
    /// to the next — inaudible, and gone by the following packet.
    pub fn replay_gain_settings(&self) -> super::replay_gain::GainSettings {
        super::replay_gain::GainSettings {
            enabled: self.replaygain_enabled.load(Ordering::Relaxed),
            preamp_db: f64::from(f32::from_bits(
                self.replaygain_preamp_db_bits.load(Ordering::Relaxed),
            )),
            fallback_db: f64::from(f32::from_bits(
                self.replaygain_fallback_db_bits.load(Ordering::Relaxed),
            )),
            prevent_clipping: self.replaygain_prevent_clipping.load(Ordering::Relaxed),
            mode: super::replay_gain::GainMode::from_bits(
                self.replaygain_mode_bits.load(Ordering::Relaxed),
            ),
        }
    }

    /// The ReplayGain scalar the decoder multiplies a stream by, for the
    /// stream's measured `gain` and its `source_type` (the listening
    /// context [`Self::listening_to`] reads). The one formula: the decoder
    /// applies it per buffer, and a music video takes it for its own
    /// element ([`Self::clip_gain`]).
    ///
    /// An episode is never gained: it carries no measured gain, and the
    /// empty one every other stream would pass means the fallback and the
    /// pre-amp — music's settings, applied to a voice nobody measured
    /// (RFC-009, decision 2).
    pub fn replay_gain_linear(
        &self,
        gain: super::replay_gain::TrackGain,
        source_type: &str,
    ) -> f32 {
        if source_type == crate::podcast::playback::SOURCE_TYPE {
            return 1.0;
        }
        super::replay_gain::effective_linear(
            gain,
            self.replay_gain_settings(),
            self.listening_to(source_type),
        )
    }

    /// What the engine puts on a track's samples besides the volume
    /// slider, as one linear factor: its ReplayGain times the output's
    /// normalization. A music video plays in the webview, outside the
    /// engine, and multiplies its own volume by this so that switching
    /// from the track to its clip keeps the level.
    ///
    /// `track_id` is the clip's track. When it is the load the engine is
    /// on, the gain is that load's, exactly as its stream is gained — a
    /// server track or a file opened without importing it included.
    /// Otherwise `library_gain` is what is known about it (`None` for a
    /// server row, which the engine plays with no measured gain), taken
    /// as one track on its own rather than as part of a record.
    ///
    /// The load counts only while the decoder is on that track
    /// (`current_track_id`): a track id belongs to one profile's database,
    /// and the load on record outlives a profile switch, which sets
    /// `current_track_id` back to 0. A clip of the new profile's track
    /// with the same id would otherwise take the old track's gain.
    pub fn clip_gain(
        &self,
        track_id: i64,
        library_gain: Option<super::replay_gain::TrackGain>,
    ) -> f32 {
        let on_it = self.current_track_id.load(Ordering::Acquire) == track_id;
        let replay_gain = match self
            .last_load()
            .filter(|load| on_it && load.track_id == track_id)
        {
            Some(load) => {
                let (gain, source_type) = load.stream_gain();
                self.replay_gain_linear(gain, source_type)
            }
            None => super::replay_gain::effective_linear(
                library_gain.unwrap_or_default(),
                self.replay_gain_settings(),
                super::replay_gain::Listening::ToATrack,
            ),
        };
        replay_gain * self.normalize_gain()
    }

    /// How the track currently decoding is being listened to, for
    /// [`GainMode::Auto`](super::replay_gain::GainMode::Auto).
    ///
    /// Shuffle answers first, and all three of its states matter:
    ///
    /// - **Albums** — whole records play in their own order, whatever
    ///   the queue was built from. That is a record being played
    ///   through.
    /// - **Tracks** — the record has been taken apart, so it is *not*,
    ///   even though its queue entries still say `'album'`. This is
    ///   the case a boolean for "album grouping" got wrong, and it
    ///   only became reachable once a reorder started preserving
    ///   `source_type` (before that the column was flattened to
    ///   `'manual'` and the right answer came out by accident).
    /// - **Off** — the queue plays in the order it was built, so the
    ///   question is what it was built out of: its own `source_type`,
    ///   or [`Self::album_ordered_queue`] for the sessions a generator
    ///   assembled from whole records and could not label `'album'`.
    ///
    /// Shuffle still answers first for those, and that is the point of
    /// the order: `Tracks` takes a record apart whatever built it, and
    /// `Albums` keeps one whole whatever built it.
    ///
    /// **A `'manual'` row is never a record playing through**, whatever
    /// the session around it is. "Play next" and "Add to queue" wedge a
    /// hand-picked track into whatever is running, and it is not part
    /// of the record it landed beside — which is already how it behaves
    /// inside an album queue, where the row says `'manual'` and the
    /// album branch does not take it. The session flag has to answer
    /// the same way, or a generator session would treat the one track
    /// the listener chose by hand as part of a record.
    pub fn listening_to(&self, source_type: &str) -> super::replay_gain::Listening {
        use super::replay_gain::Listening;
        match crate::queue::ShuffleMode::from_bits(self.shuffle_mode_bits.load(Ordering::Relaxed)) {
            crate::queue::ShuffleMode::Albums => Listening::ToAnAlbum,
            crate::queue::ShuffleMode::Tracks => Listening::ToATrack,
            crate::queue::ShuffleMode::Off if source_type == "album" => Listening::ToAnAlbum,
            crate::queue::ShuffleMode::Off if source_type == "manual" => Listening::ToATrack,
            crate::queue::ShuffleMode::Off if self.album_ordered_queue.load(Ordering::Relaxed) => {
                Listening::ToAnAlbum
            }
            crate::queue::ShuffleMode::Off => Listening::ToATrack,
        }
    }

    /// Current position **inside the track** in ms, as heard: derived
    /// from the callback-advanced sample counter plus the base offset
    /// written on load / seek, less what the device still holds of it
    /// ([`Self::output_in_flight`]). Use this to drive the progress bar,
    /// the lyrics and the seek display — the user wants to know "where
    /// am I in the song", not "how long has this session been running".
    /// Arithmetic that restarts the clock where the decoder left off
    /// reads [`Self::written_position_ms`] instead.
    ///
    /// A Bluetooth link holds 150-250 ms of audio; without taking it off,
    /// word-by-word lyrics lit each word that much before it was sung.
    /// After a seek or a load the device still holds the old position's
    /// audio, which the new clock never counted: the position then waits
    /// at its new start until the new audio has crossed the device,
    /// instead of reading back before it. After a crossfade or a gapless
    /// hand-off, the ring kept playing, so what the device holds plays
    /// just before the lead-in and is taken off with it.
    ///
    /// At non-1× playback speeds each cpal output sample represents
    /// `speed` source samples of audio, whether the stretcher or the
    /// resampler's fake source rate made it so. We scale the
    /// callback-derived delta by `speed` so the progress bar advances
    /// in track-time, not wall-clock-time.
    ///
    /// Until the ring has played the `clock_lead_in` samples queued at the
    /// last restart, the delta is negative: that audio is still the part
    /// of the track (or of the previous one) before `base_offset_ms`.
    pub fn current_position_ms(&self) -> u64 {
        self.position_behind_ms(self.output_in_flight.load(Ordering::Relaxed) as i64)
    }

    /// Where the last sample handed to the device sits in the track: the
    /// heard position plus the device's latency. A change of speed or
    /// pitch, the end of an episode's speed and the A-B loop restart the
    /// clock or jump from here, because the decoder carries on from what
    /// it handed over and the device plays out what it holds: restarted
    /// from the heard position, the file would repeat the latency's worth.
    pub fn written_position_ms(&self) -> u64 {
        self.position_behind_ms(0)
    }

    /// The open output's latency, in whole milliseconds.
    pub fn output_latency_ms(&self) -> u32 {
        self.output_latency_us.load(Ordering::Relaxed) / 1000
    }

    /// Forget the last output's latency and what it held, when another
    /// opens: the new one reports its own from its first period, and a
    /// DoP output, which reports none, must not inherit a PCM one's.
    pub fn forget_output_latency(&self) {
        self.output_in_flight.store(0, Ordering::Relaxed);
        self.output_latency_us.store(0, Ordering::Relaxed);
    }

    /// The position `in_flight` samples behind the last one handed over.
    fn position_behind_ms(&self, in_flight: i64) -> u64 {
        let sr = self.sample_rate.load(Ordering::Relaxed).max(1) as i64;
        let ch = self.channels.load(Ordering::Relaxed).max(1) as i64;
        let played = self.samples_played.load(Ordering::Relaxed) as i64;
        let lead_in = self.clock_lead_in.load(Ordering::Relaxed) as i64;
        let wall_delta_ms = ((played - in_flight - lead_in) * 1000) / (sr * ch);
        let speed = self.playback_speed();
        let track_delta_ms = (wall_delta_ms as f32 * speed) as i64;
        let base = self.base_offset_ms.load(Ordering::Relaxed) as i64;
        let floor = self.position_floor_ms.load(Ordering::Relaxed) as i64;
        (base + track_delta_ms).max(floor).max(0) as u64
    }

    /// Where the decoder is in the track: the position heard, plus the
    /// `queued_samples` written to the ring ahead of it and not played yet.
    /// The decoder runs up to a ring (about a second) ahead of the output,
    /// so what is timed on the end of what it decodes (the gapless
    /// prefetch, the crossfade) reads this, not [`Self::current_position_ms`],
    /// which is a ring late (#932).
    ///
    /// Counted from the raw counters, not added to the heard position:
    /// that one stops at 0 while the lead-in plays, so right after a gapless
    /// swap, with the finished track's tail still queued, adding the queue
    /// to it counted that tail as the new track's.
    pub fn decoded_position_ms(&self, queued_samples: u64) -> u64 {
        let sr = self.sample_rate.load(Ordering::Relaxed).max(1) as i64;
        let ch = self.channels.load(Ordering::Relaxed).max(1) as i64;
        let played = self.samples_played.load(Ordering::Relaxed) as i64;
        let lead_in = self.clock_lead_in.load(Ordering::Relaxed) as i64;
        let written = played + queued_samples as i64;
        let wall_delta_ms = ((written - lead_in) * 1000) / (sr * ch);
        let track_delta_ms = (wall_delta_ms as f32 * self.playback_speed()) as i64;
        let base = self.base_offset_ms.load(Ordering::Relaxed) as i64;
        (base + track_delta_ms).max(0) as u64
    }

    /// Restart the position clock at `base_ms` within the same listen: a change
    /// of speed or pitch, as opposed to a seek or a new track. What has been
    /// heard so far stays heard. It was counted at the speed it played at, so
    /// it is carried as time rather than left to the sample counter: restarted
    /// with the rest, a change at 4:50 of a 5:00 track left 10 s of listening,
    /// no completion and no scrobble.
    ///
    /// `base_ms` is where the decoder left off ([`Self::written_position_ms`]);
    /// what the device still holds plays out before it, so the heard
    /// position carries on from where it was instead of jumping to `base_ms`.
    /// That stretch is counted at the new speed, so a change of speed moves
    /// the heard position by the difference over the latency, a few
    /// milliseconds on a wired output.
    pub fn rebase_clock(&self, base_ms: u64) {
        let heard = self.session_listened_ms();
        self.reset_clock(base_ms, 0, false, Floor::Keep);
        self.listened_carry_ms.store(heard, Ordering::Relaxed);
    }

    /// Restart the position clock at `base_ms` for a seek or a load, which
    /// has emptied the ring: `lead_in_samples` is 0 there, and the position
    /// never reads before `base_ms` while the device plays out the old
    /// position's audio.
    ///
    /// Callers bump `seek_generation` themselves where they did before.
    pub fn restart_clock(
        &self,
        base_ms: u64,
        lead_in_samples: u64,
        lead_in_is_previous_track: bool,
    ) {
        self.reset_clock(
            base_ms,
            lead_in_samples,
            lead_in_is_previous_track,
            Floor::Base,
        );
    }

    /// Restart the position clock at `base_ms` for a track change that
    /// keeps the ring running (a crossfade or a gapless hand-off), with
    /// `lead_in_samples` still queued in the ring ahead of that point.
    /// `lead_in_is_previous_track` says whose audio those samples are: the
    /// finished track's tail after a gapless hand-off (not part of this
    /// track's listening time), or the end of a fade the new track already
    /// plays in (part of it).
    ///
    /// The output plays those samples *after* this call, and counting them
    /// as the new track's is what left the clock one fade behind the audio
    /// after every crossfade, and one ring's worth ahead after a gapless
    /// hand-off. What the device holds plays just before them, so the
    /// position reads back by that much too, even with the ring already
    /// empty.
    pub fn hand_off_clock(
        &self,
        base_ms: u64,
        lead_in_samples: u64,
        lead_in_is_previous_track: bool,
    ) {
        self.reset_clock(
            base_ms,
            lead_in_samples,
            lead_in_is_previous_track,
            Floor::Open,
        );
    }

    /// Every restart, the floor written with the rest before the base, so
    /// a reader never pairs one restart's base with another's floor.
    fn reset_clock(
        &self,
        base_ms: u64,
        lead_in_samples: u64,
        lead_in_is_previous_track: bool,
        floor: Floor,
    ) {
        self.samples_played.store(0, Ordering::Relaxed);
        self.listened_carry_ms.store(0, Ordering::Relaxed);
        match floor {
            Floor::Base => self.position_floor_ms.store(base_ms, Ordering::Relaxed),
            Floor::Open => self.position_floor_ms.store(0, Ordering::Relaxed),
            Floor::Keep => {}
        }
        self.clock_lead_in.store(lead_in_samples, Ordering::Relaxed);
        self.lead_in_is_previous_track
            .store(lead_in_is_previous_track, Ordering::Relaxed);
        self.base_offset_ms.store(base_ms, Ordering::Release);
    }

    /// Number of ms actually heard **in the current session** — i.e.
    /// since the last `LoadAndPlay` reset `samples_played` to zero.
    /// Distinct from [`Self::current_position_ms`] which adds the
    /// `base_offset_ms` for resumes / seeks. Analytics uses this one
    /// so that resuming a track at 2:30 and listening for 3 s counts
    /// as a 3 s listen (not a 2:33 listen), which matters for the
    /// "Recently played" 15 s credit threshold.
    ///
    /// Scaled by playback speed for the same reason as
    /// [`Self::current_position_ms`] — at 2× speed a 30 s listen
    /// covers 60 s of track, and the credit threshold should fire
    /// based on track-time covered.
    pub fn session_listened_ms(&self) -> u64 {
        let sr = self.sample_rate.load(Ordering::Relaxed).max(1) as u64;
        let ch = self.channels.load(Ordering::Relaxed).max(1) as u64;
        let played = self.samples_played.load(Ordering::Relaxed);
        let heard = if self.lead_in_is_previous_track.load(Ordering::Relaxed) {
            played.saturating_sub(self.clock_lead_in.load(Ordering::Relaxed))
        } else {
            played
        };
        let wall_ms = (heard * 1000) / (sr * ch);
        let speed = self.playback_speed();
        self.listened_carry_ms.load(Ordering::Relaxed) + (wall_ms as f32 * speed) as u64
    }
}

impl Default for SharedPlayback {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod claim_tests;

#[cfg(test)]
mod clip_gain_tests;
