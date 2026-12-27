# Audio architecture

3-thread lock-free pipeline. The contract is "the cpal callback never blocks, allocates or logs"; everything else flows from that.

```bash
┌─ Tauri commands (tokio)        ┌─ Decoder thread (std)               ┌─ cpal callback (real-time)
│  player_play, pause, seek      │  symphonia FormatReader +           │  pop f32 from SPSC ring
│  → crossbeam::Sender ─────────►│  Decoder + rubato Resampler         │  × volume × normalization × fade
│                                │  ReplayGain → EQ → mono → balance / │  → device native format
│                                │  width → clamp, push f32 → rtrb ───►│
│                                │  emit position/state events         │
└────────────────────────────────┴─────────────────────────────────────┴──────────────────────────
```

## Threads

| Thread                                             | Owner                                                             | Responsibilities                                                                                                                                                                                                                                                                |
| -------------------------------------------------- | ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Tokio runtime**                                  | Tauri                                                             | Command dispatch. `player_*` commands send `AudioCmd` enum variants over a `crossbeam::Sender` to the decoder.                                                                                                                                                                  |
| **`waveflow-audio-decoder`**                       | `audio::decoder::spawn_decoder_thread`                            | Owns the `rtrb::Producer<f32>` and the active `ActiveStream` (symphonia + rubato). Polls commands between packets so pause / stop / seek feel responsive.                                                                                                                       |
| **`waveflow-audio-output`**                        | `audio::output::spawn_output_thread`                              | Owns the `cpal::Stream` (which is `!Send` on Windows because WASAPI / COM handles can't cross threads). Parks on a shutdown channel for the engine's lifetime, waking every 30 s to log the underruns cpal recovered from.                                                      |
| **cpal callback**                                  | cpal-managed (WASAPI / ALSA / CoreAudio worker)                   | Pops samples from `rtrb::Consumer`, applies volume / normalization and the [micro-fades](#micro-fades-and-the-output-latency), writes to the device buffer, publishes the device's latency.                                                                                     |
| **`waveflow-{wasapi,alsa,coreaudio}-exclusive`** ¹ | `audio::{wasapi,alsa,coreaudio}_exclusive::spawn_*_output_thread` | The per-OS alternate output backend (opt-in). Owns the device outright — the WASAPI `IAudioClient` + event handle, the raw ALSA `hw:` PCM, or the hogged CoreAudio `AudioUnit`. Drives the same `rtrb::Consumer<f32>` as the cpal thread does in shared mode.                   |
| **`waveflow-extra-outputs`**                       | `audio::extra_outputs::ExtraOutputs::work`                        | Opens and closes the [simultaneous outputs](#simultaneous-outputs) and hands the callbacks their histories. Started the first time the feature is turned on; asleep until woken.                                                                                                |
| **`waveflow-extra-output`** (one per added output) | `audio::extra_outputs::stream`                                    | Owns one added output's `cpal::Stream`, whose callback is a `fan_out::Follower`.                                                                                                                                                                                                |
| **`sink-watch`** (Linux)                           | `audio::sink_watch::spawn`                                        | Subscribes to the sound server (PulseAudio protocol, served by pipewire-pulse) and pauses when the device under our stream goes away, which cpal never reports there ([#1158](../features/playback.md#a-device-that-goes-away-under-a-sound-server)). Never touches the output. |

¹ Mutually exclusive with the cpal output thread **and with each other** — exactly one output thread runs at a time, picked by `output::spawn_output_with_mode` from the persisted `audio.exclusive_output` setting (plus whether the track needs DoP).

## Shared state

[`SharedPlayback`](../../src-tauri/crates/app/src/audio/state.rs) — an `Arc<...>` of atomics plus the rtrb consumer half. Read on the hot path; mutated by the decoder and the command layer. No locks anywhere in the pipeline.

| Atomic                                    | Owner writes                                                                        | Hot-path reads               |
| ----------------------------------------- | ----------------------------------------------------------------------------------- | ---------------------------- |
| `samples_played`                          | cpal callback                                                                       | UI for position display      |
| `base_offset_ms`                          | decoder (on seek / new track / speed change)                                        | UI                           |
| `volume`, `normalize_enabled`             | command layer                                                                       | cpal callback                |
| `paused_output`, `drain_silent`           | command layer / decoder                                                             | cpal callback                |
| `output_in_flight`, `output_latency_us`   | cpal callback / exclusive render loop                                               | UI position, spectrum        |
| `crossfade_ms`, `replaygain_enabled`      | command layer                                                                       | decoder                      |
| `automix` (switch, cue, plan)             | switch: command layer · cue: analytics task · plan: decoder (cleared by the switch) | decoder                      |
| ReplayGain pre-amp / fallback / clipping  | command layer                                                                       | decoder (re-read per buffer) |
| `mono_enabled`, `stereo` (balance, width) | decoder (`AudioCmd::Set*`), command layer (profile restore)                         | decoder (re-read per buffer) |
| `playback_speed_bits`, `speed_dirty`      | command layer / decoder                                                             | decoder + UI position math   |
| `keep_pitch`, `pitch_semitones`           | decoder (on a command), profile restore                                             | decoder                      |
| `current_track_id`, `seek_generation`     | decoder                                                                             | UI                           |

`playback_speed_bits` is read on every position computation (UI 4 Hz + analytics) — see [`current_position_ms`](../../src-tauri/crates/app/src/audio/state.rs) and [playback / Playback speed and pitch](../features/playback.md#playback-speed-and-pitch). `speed_dirty` is a one-shot flag the decoder consumes once per `'pkt` loop iteration to rebuild the resampler and the stretcher, which it also does when the pitch settings differ from what the stream was built for.

## Exclusive output (opt-in)

Each OS has a parallel output backend to the cpal shared-mode default, engaged by the **one** `audio.exclusive_output` profile setting (the output-mode cards in Settings → Audio → Audio output):

| OS      | Backend                                                                                 | How the device is taken                                                                      |
| ------- | --------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| Windows | [`wasapi_exclusive/`](../../src-tauri/crates/app/src/audio/wasapi_exclusive/mod.rs)     | WASAPI event-driven exclusive mode via the [`wasapi` crate](https://crates.io/crates/wasapi) |
| Linux   | [`alsa_exclusive/`](../../src-tauri/crates/app/src/audio/alsa_exclusive/mod.rs)         | a raw `hw:` PCM, after asking the sound server for the card                                  |
| macOS   | [`coreaudio_exclusive.rs`](../../src-tauri/crates/app/src/audio/coreaudio_exclusive.rs) | CoreAudio **hog mode**                                                                       |

The shape is the same everywhere: `output::spawn_output_with_mode` tries the exclusive backend first, and **every** failure (device busy, no format we can write, no driver support, COM apartment conflict) logs a warning and falls back transparently to the cpal shared backend, so the user keeps hearing audio. The one exception is DoP, which is a demand rather than a preference — see [playback / Decoding & output](../features/playback.md#decoding--output).

The setting is stored under `audio.exclusive_output`; the boot read in [`startup/setup.rs`](../../src-tauri/crates/app/src/startup/setup.rs) also accepts the legacy `audio.wasapi_exclusive` row (the name from when only Windows had a backend), with the current key winning when both exist.

**What it is and isn't.** Exclusive output means the system mixer is out of the path — nothing else is mixed in, resampled or DSP'd on top of us. It does **not** mean the source rate is honoured end to end: except on the DoP path, all three backends open at a rate the _device_ offers and the decoder's rubato resampler meets it. Making the rate follow the source needs the device re-opened per track, which is a separate phase — which is why the UI copy no longer says "bit-perfect" here (the audio-pipeline pill still can, but only when it has also checked that source rate == output rate; see [ui / Bit-perfect conditions](../features/ui.md#bit-perfect-conditions)).

### Windows: format negotiation (two axes)

`open_exclusive_session` walks **layout × bit depth** and takes the first pair the driver accepts.

**Layout** — `(sample rate, channel count)`, from `build_layout_candidates`, in order:

| #   | Origin     | Source                                                                                           |
| --- | ---------- | ------------------------------------------------------------------------------------------------ |
| 1   | `endpoint` | `PKEY_AudioEngine_DeviceFormat` — the "Default Format" picked in the Windows Sound control panel |
| 2   | `mix`      | `IAudioClient::GetMixFormat` — the shared-mode mix format                                        |
| 3   | `stereo`   | 2 channels at each of the rates above                                                            |

The endpoint format leads on purpose (#409). The mix format describes the pipe into the Windows audio engine **after** its own processing, so with Audio Enhancements, Spatial Sound or a virtual-surround driver active it reports e.g. 8 channels for a plain stereo jack. Negotiating exclusive mode against that asks the hardware for a layout it has never supported: every format is rejected with `AUDCLNT_E_UNSUPPORTED_FORMAT` (`0x88890008`) and the user silently lands back in shared mode. `PKEY_AudioEngine_DeviceFormat` describes the endpoint itself, which is what exclusive mode wants. The two agree on most machines, so candidate 2 is deduped away.

**Sample format** — `FORMAT_FALLBACK_CHAIN`, tried in order: `F32` → `S24_3LE` → `S24_4LE` → `S16_LE`. Float32 leads because it costs no conversion at the boundary and most audiophile DACs take it natively; Realtek ALC and many integrated codecs reject it outright but accept PCM, so the two 24-bit PCM representations follow (packed 3-byte, then 24 valid bits in a 4-byte container — the same precision, different wire layout), with `S16_LE` as the universal last resort. Note this is a format sequence, not a monotonic walk down bit depth: `S24_4LE` uses a 32-bit container.

**Representation** — each `(layout, format)` pair is probed through `AudioClient::is_supported_exclusive_with_quirks`, not a bare `is_supported`. Two driver quirks hide behind an `AUDCLNT_E_UNSUPPORTED_FORMAT` that looks like a rate/depth problem but isn't:

- **Channel mask.** A multi-channel endpoint typically accepts exactly one specific mask. We ask for the one the ring's order stands for (`0x63F` for 7.1, `0x3F` for 5.1, `0x33` for quad), and the helper re-probes against each recommended `ksmedia.h` mask. Left to itself, `WaveFormat::new(.., None)` sets one bit per channel, 7.1 _wide_ for eight channels and 3.1 for four: measured, a real 7.1 endpoint corrects that to `0x63F`, while a virtual cable that takes anything would have kept it. _This is the one that bit in practice_ (#405): a 7.1-configured endpoint rejected every rate × depth combination purely on the mask. The mask that was accepted becomes the output's [layout](#channel-layouts).
- **Structure shape.** `WaveFormat::new` always builds a `WAVEFORMATEXTENSIBLE`; some drivers refuse it while accepting the same PCM layout as a plain `WAVEFORMATEX`. The helper retries that form for mono/stereo only.

Init then uses the shape the probe accepted, falling back to the requested shape when the two differ (wasapi's docs note some drivers validate the simplified form but want the original at init time).

Each rejection logs the full `(rate, channels, format, layout-origin)` at `debug`, the success logs the same at `info`, and a total failure logs **every** attempt in one `warn` line — release builds log at `info`, so without that summary a user report only ever surfaced the last attempt of eight.

Dependency footprint: the `wasapi` crate + a slim slice of `windows-rs` features (`Win32_Foundation`, `Win32_System_Com`, `Win32_System_Threading`) target-gated to `cfg(target_os = "windows")`. Adds ~5-10 MB to the NSIS / MSI Windows binary; the Linux + macOS bundles are untouched.

### Windows: the render thread runs as a Pro Audio task

An exclusive stream has no system mixer, and no mixer buffer, between us and the device. The device asks for one period, 480 frames (10 ms) on most hardware, and a period not written in time plays as a click. The render thread used to run at normal priority. Any burst of work elsewhere then starved it: opening the immersive view, with its blur and its video, made every track crackle for about three seconds. Shared mode never did, because cpal registers its own render thread with MMCSS under the `Audio` task (time-critical if that fails; since cpal 0.18 only under its `realtime` feature, which the Windows build enables) and the Windows audio engine adds its buffer on top.

`ProAudioThread` registers the thread with MMCSS under the `Pro Audio` task (`AvSetMmThreadCharacteristicsW`) before the stream opens. The scheduler then lifts the thread into the real-time range while it has work, and gives the time back while it waits on the device event. If the service refuses (it can be disabled), the thread falls back to `THREAD_PRIORITY_TIME_CRITICAL`, the priority cpal falls back to for shared mode. Neither is a condition of the stream: a thread left at normal priority still plays, as it always did, and failing the open over it would cost the user exclusive mode. When the thread ends, it tries to revert the registration itself (only the registering thread may); a failed revert is logged and nothing more. The DoP loop runs on the same thread, so it gets the same priority.

### Linux: a raw `hw:` device, asked for rather than grabbed

There is no plug layer under a `hw:` device — that is the whole point — so **every** conversion from the ring's `f32` is ours. `FORMAT_FALLBACK_CHAIN` walks the wire formats the hardware itself has to accept, best first:

`FLOAT_LE` → `S32_LE` → `S24_3LE` → `S24_LE` → `S16_LE`

with the channel count tried at the engine's current value first and stereo as the fallback (a zero count — nothing has opened an output yet — asks the sound server how wide its sink is, and reads as stereo if it cannot say, or the first launch with exclusive already on would ask a card for mono and get it).

**The card's order is the card's.** After `hw_params` the backend reads the PCM's channel map (`snd_pcm_get_chmap`) and publishes it as the output's [layout](#channel-layouts): an HDA card's 5.1 is `FL FR RL RR FC LFE`, not WAVE's order. A device that states no map gets ALSA's own default order.

**`S24_LE` is placed late on purpose.** ALSA puts the 24 valid bits in the **low** three bytes of the 32-bit word; WASAPI's `Pcm24Padded` puts them in the **high** three. Copying the other backend's `<< 8` multiplies every sample by 256 into permanent clipping, and the mirror mistake costs 48 dB. A unit test pins the layout, and the enum variant's doc comment says why it exists.

Two things the DoP path had worked out first are now shared rather than duplicated:

- **The reservation protocol** ([`device_reservation.rs`](../../src-tauri/crates/app/src/audio/device_reservation.rs)) — PipeWire and PulseAudio hold every card from login, so a bare `hw:` open returns `EBUSY` on any desktop. Taking the `org.freedesktop.ReserveDevice1.Audio<N>` bus name is the protocol both servers watch in order to release a device; the open is then retried for up to a second while the server finishes letting go. The reservation is bound to the stream and released with it.
- **Partial writes** — re-offering only the frames the device declined.

**Period and buffer must both be asked for.** `HwParams::any` leaves them at whatever the driver offers, and `snd_pcm_hw_params` then takes its **maximum** for both. Measured on a `snd-dummy` card: a 16 384-frame period — ~370 ms at 44.1 kHz — and a buffer deep enough that starting a track, seeking and changing track each took about ten seconds. That wait was **the buffer draining**, not the period.

The period has its own, quieter effect: one period is drained from the ring in a single pass, and whatever the ring can't supply is written as silence. A period that size was two thirds of the [ring](#ring-buffer-sizing) as it then was on the card measured, which makes an underrun the normal case rather than the exception. `set_period_and_buffer` asks for 1024 frames (~23 ms at 44.1 kHz) and a buffer of 4 periods.

### macOS: hog mode, and nothing else

`open_and_run_pcm` takes hog mode and leaves the device's **physical format exactly as it found it**, reading the rate and channel count the device already runs at and publishing them for the decoder to meet. The DoP path does pin the format — a marker cadence that gets resampled is noise — but re-clocking a device the whole machine shares is a price only that cadence justifies.

**Hog mode is registered against a PID**, so it does not evict a stream from our own process. The engine's spawn-before-release order — which works on Windows (a shared client doesn't block the exclusive open at all) and on Linux (the reservation makes the server hand the card back) — produced an `AudioUnit` here that rendered nothing at all: no sound, position counter frozen. The release-first rule in [playback / Output-stream lifecycle](../features/playback.md#output-stream-lifecycle--recovery) now covers this case too.

### Shared by all three

- **One app at a time.** While exclusive is engaged, system sounds (notifications, Discord, browser audio) are silenced. By design.
- **The mode survives device hot-swaps.** `engine::set_output_device` reuses the same `spawn_output_with_mode` dispatch, so picking a new output keeps the chosen mode.
- **The negotiated layout is authoritative downstream.** Each backend stores what the device actually accepted into `SharedPlayback.{sample_rate,channels,output_layout}` before init is reported to the caller, so the decoder thread — spawned only after that — resamples and mixes to that, not to what any mix format claimed.
- **Never copied.** The [simultaneous outputs](#simultaneous-outputs) read the shared-mode callback only: `fill_pcm_period` passes no history, and the outputs are closed for as long as one of these backends is the main output.
- **The period fill is one function.** [`output::render_period`](../../src-tauri/crates/app/src/audio/output/mod.rs) reads the pause and drain flags, pops the ring, applies volume / normalization and the [micro-fades](#micro-fades-and-the-output-latency), and advances the clock; the cpal callback calls it with its conversion to the device's sample type, and the three exclusive backends through `fill_pcm_period`, into `f32` they then pack. It lives in `output/` rather than in each backend — the four have no business disagreeing about a fade or whether an underrun counts toward the play clock. Its tests run on every platform instead of only where one backend compiles. The DoP loops are the exception and stay apart: nothing in them may touch a word.
- **Failure is fail-soft but not silent.** A backend that can't open logs a `warn`; the engine reports what actually engaged through `PlayerStateSnapshot.exclusive_active`, which is what the Settings card and the pipeline pill read (the toggle can be on while the mode is off).

## Simultaneous outputs

One output is the clock, as it always was; the others follow it ([playback / Simultaneous audio outputs](../features/playback.md#simultaneous-audio-outputs) has the rules the user sees). The audio half is [`waveflow_core::playback::fan_out`](../../src-tauri/crates/core/src/playback/fan_out/mod.rs), which knows no device, no window and no setting, so another player built on the core can use it as it is; time is passed in, which is how its tests run hours of two drifting clocks in seconds.

```text
decoder ─► ring ─► main callback ─► main device            (unchanged)
                        │  copy, when someone reads it
                        ▼
                  Tap: a history, always overwritten, never waited on
                        ▲                    ▲
               follower callback     follower callback      (each on its own device and clock)
```

**The copy is taken in the main output's callback**, not by the decoder: [`render_period`](../../src-tauri/crates/app/src/audio/output/mod.rs) writes each period into a [`Tap`](../../src-tauri/crates/core/src/playback/fan_out/tap.rs) as the ring and the fades made it, under the normalization and without the volume. A second ring fed by the decoder would have had to learn every pause, seek, drain and fade a second time; a copy of what is played already has them. Only the shared-mode (cpal) callback copies. `fill_pcm_period`, which the three exclusive backends call, passes no copy, and the DoP loops never come near it.

**A tap never waits.** It is a ring of atomics that the writer overwrites whether anyone reads or not, at least two seconds long. A reader asks for frames by their number and is told whether they are there, not there yet, or overwritten, which it learns after copying them (the writer raises a count before it touches a slot, and the two sides' fences pair up). So an added output that is late, stuck in its driver or gone costs the main output a write of plain stores and nothing else: 0.014 % of a core for a stereo period at 48 kHz, 0.11 % for 7.1 at 96 kHz.

**Handed over without a lock.** A callback gets its tap (the main one) or its source (a follower) through a [`Handoff`](../../src-tauri/crates/core/src/playback/fan_out/handoff.rs): the worker leaves a box in a slot, the callback swaps it in when it is ready and pushes the one it held onto a list the worker frees. Nothing is allocated or freed where the audio runs, and a main output that is not copied pays one atomic load a period.

**A follower reads behind, not beside.** Each side hands over or takes a whole period at once, so the [`Follower`](../../src-tauri/crates/core/src/playback/fan_out/follower.rs) holds a distance of the main output's longest period, its own, a 5 ms fade, 5 ms of slack and half the resampling filter: about 35 ms with two 10 ms periods, to which the user's delay is added. Slack that proves too little (the history ran out) is doubled, up to 80 ms, for as long as the output stays open. A period is the largest of the last 64 on its side, not the largest ever: a shared-mode stream starts by filling its whole buffer, 150 ms of it on a virtual cable, and that one callback, taken for a period, put the follower that much further behind for good. The first place in a history is taken once both sides are 65 callbacks old, which is 0.65 s with periods of 10 ms and longer with longer ones: silence on the added output when it opens and when another main output does, rather than a start that far behind and a skip a second and a half later.

**One rule gives a margin back, whatever widened it.** A stream that was not called for a while fills its buffer again when it is: the main output after stopping for 50 ms or for a second, the added one after its callback did not come, or after a wait so long that the history was overwritten. A place taken then is that much further behind than the periods that follow call for. So the follower works out again, at every period, the margin its two streams need, and when it has held 30 ms more than that for a second it takes a closer place: one 5 ms fade out and in, one skip. It only ever moves closer, and nothing it does moves the follower away, so it cannot swing: a stream that keeps stopping costs two places a stop (the one the stop forces, the one that gives the margin back) and leaves nothing behind. An irregular driver moves what is needed by a period or two, far under 30 ms, so the rule stays out of ordinary playback (five simulated minutes of drifting, irregular streams: one place).

A follower that is silent because its history ran out holds no place in it, however it got there. The usual way is announced (the end is seen a fade ahead); a main output that stopped while it published its stamp is not, and the period then ends in a cut. Either way the follower is waiting from there, so the next main output's history can be taken: a place kept in a history that never grows again could never be left.

A history that runs out while the main output is merely late (by less than 80 ms past its period) says the slack was too little, and doubles it; one that runs out because the main output stopped says nothing of the slack, which stays. The two can only be told apart once the stop has lasted, so the judgement is made when the next place is taken. A known limit: the follower sees a stop only while it is being called, so two streams that stop together (a machine that sleeps, a starved process) can widen the margin as lateness would, by 80 ms of slack at most, until the output is opened again.

**What is heard between two devices is that distance plus what their drivers hold.** A shared-mode stream keeps its device buffer full, so each output is late by its own buffer, and the added one is heard `distance + its latency − the main output's` after the main one. Measured by recording both devices' loopback on two virtual drivers (a debug build, 48 kHz stereo followed at 44.1 kHz on an eight-channel virtual cable, five minutes): one place from start to end, no hole of the follower's own, the gap steady within ±2.3 ms and not drifting, and 237 ms long with the first fill still counted in the distance. The follower cannot play before the main output does, so a device whose driver is the slower one has to be the main output; the delay is for the other way round. The three terms are in the log once a minute: the main output's latency, and each open output's distance and latency.

**Two devices are two clocks.** Sound cards are each within about 100 ppm of their nominal rate, so two of them part by up to 12 ms a minute. The follower measures its distance once a period and bends its resampling ratio to hold it ([`drift.rs`](../../src-tauri/crates/core/src/playback/fan_out/drift.rs)):

- **The measure is against the main output's stamped periods, not its bare count.** The count only moves once a period, so two 10 ms periods sliding over each other would read as a slow sawtooth 10 ms high, and the correction would chase it. The writer stamps each period with the time it was handed over; the reader works out where the main output is _now_.
- **A critically damped PI loop**, natural frequency 0.1 rad/s, on the error smoothed over 0.5 s. The integral ends up holding the clocks' difference, so the error settles at zero instead of at the offset a proportional term alone would need.
- **The correction is bounded at ±1000 ppm**, 1.7 cents, which nobody hears.
- **A jump is not a drift.** An error past 30 ms for four periods in a row (a callback that did not come, a machine that slept) is answered by a 5 ms fade out, a new place and a fade in, not by half a minute of bent pitch. One period off is a late callback, and is left alone.
- **Nothing is played twice.** A follower that falls silent remembers how far it got, and takes no place before that: a longer delay, or a wider margin, is waited for in silence.

Measured in simulation (`fan_out::tests`, the two ignored ones in release): four hours at ±200 ppm with callbacks up to 2 ms late hold one place from start to end, never more than 0.49 ms off after the first minute, the correction staying within 100 ppm of the clocks' difference; 500 ppm is followed too. Callbacks up to 15 ms late on 10 ms periods cost three placements in the first seconds, then none, and a third of a cent of wobble.

**The resampler is ours** ([`sinc.rs`](../../src-tauri/crates/core/src/playback/fan_out/sinc.rs)): a Kaiser-windowed sinc of 80 taps at a ratio of one (wider when the follower's rate is the lower one), tabulated at 256 phases and interpolated between them, because the ratio has to move at any sample and the position has to be exact, which a fixed-ratio resampler offers neither of. Its residue on a full-scale sine is −100 dB or better between 44.1, 48 and 192 kHz. Channels are fitted to the follower's layout by the same [`ChannelMixer`](#channel-layouts) the decoder uses. Only the channels the mixer feeds are worked out: stereo followed on a 7.1 device costs two channels, not eight. One follower costs about 0.3 % of a core in stereo at 48 kHz, 0.8 % from 192 kHz down to 48, 1.2 % for a 7.1 source at 96 kHz.

**A debug build has to keep up too.** The follower's loops (`sinc::dot`, `SincTable::at`, the tap's read) are plain indexed loops rather than chained iterators, which an unoptimised build runs about five times faster: 4 % of a core for a stereo follower in `tauri dev` or a `--debug` build, where the first version took 21 %, and 67 % on an eight-channel device, with periods that took longer to work out than they lasted. Measured on two real devices, that was an output that fell behind, was pulled back at the full ±1000 ppm and lost its place every few seconds. Keep these loops as they are.

**A new main output is a new tap.** A rebuild, a device switch or a default device that moved opens another stream at maybe another rate: its thread announces it, the worker makes its history and offers each follower a source for it, and a follower takes it once it has faded out of the last one. The added outputs' own streams stay open through it.

**The worker** ([`ExtraOutputs::reconcile`](../../src-tauri/crates/app/src/audio/extra_outputs/mod.rs)) is the only thing that opens or closes an added device, so a slow open (a Bluetooth endpoint) holds neither the main output nor a command. Everyone else changes what is asked for under a mutex the callbacks never see, and wakes it; it makes the devices match, and looks again each time it is woken, and every second while an output is open (a stream's error callback only raises a flag, since it can run on the audio thread). What must not wait for it does not: whoever turns the outputs off, deselects a device or moves a volume silences the copy and sets the open outputs' gains itself (`settle`), so the worker only has devices left to close, each after a 30 ms fade. A device that would not open, or whose stream failed, is left alone for 5 s whatever wakes the worker meanwhile, counted from the moment the failure is seen: an open that took longer than that to fail is not tried again at once.

A pass opens **one device at most, and last**. An open blocks for as long as its driver takes, so the outputs that are open get their history and their volume first, and the next device is opened by the pass that follows at once, which has read again what is asked for: a device unticked while another one opened is not opened. What still waits behind an open is a main output replaced during it: the open outputs get its history when the open returns, and are silent until then. An open that may take a device for itself (`spawn_output_with_mode` with exclusive or DoP asked) first has the added outputs closed, waiting up to a second for them, and they stay closed for as long as the output that opened owns its device.

## Channel layouts

A channel is a speaker, not a number. [`ChannelLayout`](../../src-tauri/crates/core/src/playback/channels.rs) names the speaker behind each interleaved channel, in the order the samples come, and every stage that treats channels differently goes through it. There are two of them per stream:

- **The source's**, from the decoder's own report (`Channels::Positioned` is a WAVE mask, so a file's "side" and "back" stay apart) or from the count when it gives none. `dsd_channel_layout` reads a DSF's type and a DFF's channel identifiers.
- **The output's**, published by whichever backend opened it in `SharedPlayback.output_layout` (one nibble per channel in a `u64`, next to the other atomics), or the count's WAVE order when that is zero.

| Backend            | What the output's layout comes from                                                                                                                                                                                                   |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| cpal, Windows      | The count, in WAVE order: cpal takes the mix format's channel count and asks for the channels as they come. Measured on a 7.1 headset, whose driver folds to two channels ahead of the capture point: each channel lands on its side. |
| cpal, Linux        | ALSA's default order (`FL FR RL RR FC LFE SL SR`), which the PipeWire ALSA plugin states for every count and maps accordingly (measured against an 8-channel sink). The count is the sink's, see below.                               |
| cpal, macOS        | The count, in WAVE order. Not checked against a real surround device.                                                                                                                                                                 |
| WASAPI exclusive   | The channel mask the driver accepted, which `is_supported_exclusive_with_quirks` may have changed from the one asked for.                                                                                                             |
| ALSA exclusive     | The PCM's channel map, or ALSA's default order when it states none.                                                                                                                                                                   |
| CoreAudio hog mode | The count, in WAVE order. Not checked against a real surround device.                                                                                                                                                                 |

**The ring holds the output's channels, in the output's order.** The decoder mixes to that layout, so nothing after it permutes anything: the callback stays a pop and a scale, and a backend whose device numbers its speakers differently only has to say so.

**Linux opens at the sink's width.** cpal's default configuration prefers stereo above anything else, and the sound server's ALSA plugin offers every count from 1 to 128, so a shared stream used to be stereo even on a 7.1 sink. [`linux_layout::widen_to_sink`](../../src-tauri/crates/app/src/audio/output/linux_layout.rs) asks `pactl` how wide the sink is (`PIPEWIRE_NODE` or `PULSE_SINK` when set, as the plugin honours them, the default sink otherwise) and only for the devices that lead to the server (`default`, `pipewire`, `pulse`). No answer in 500 ms, no `pactl`, or a sink past 7.1 (a "Pro Audio" profile, whose channels are not speakers): stereo, as before.

## Ring buffer sizing

`RING_FRAMES = 48_000` frames is what the decoder keeps queued ahead of the output, ~1 s at 48 kHz on any output — plenty of headroom for the decoder while keeping the delay of a moved setting low. `RING_CAPACITY` is that many frames of a 7.1 output, 384 000 `f32` samples, or 1.5 MB. The ring is built before a backend knows what the device will accept, so it has one size, and [`ring_reserve`](../../src-tauri/crates/app/src/audio/output/mod.rs) is how many slots the decoder leaves free for the queue to hold `RING_FRAMES` on the output actually open. A stereo output queues the 96 000 samples it always did.

A plain 96 000-sample ring gave 8 channels 272 ms at 44.1 kHz, 125 ms at 96 kHz and 62 ms at 192 kHz, all of it the time a busy machine had to catch up in. Measured once on a busy machine with a 7.1 file at 96 kHz (debug build, 8 cores, 10 busy loops): 8.8 s of silence in 30 s, up to 3.4 s at a stretch, with the old size, and 3.5 s, up to 458 ms, with this one. Idle, neither has a gap. The release decoders run far ahead of real time on these formats (FLAC 7.1 at 96 kHz 92×, Opus 7.1 42×, DSD64 5.1 10×), so what the queue buys is time against the scheduler, not against the codec.

The bulk pop of the [drain](#drain-modes) only ever finds the queue, about 0.2 ms for a whole 7.1 queue (0.5 ms at worst, measured in release), so one callback still clears it.

## Drain modes

Two reasons to suppress audio output without tearing the stream down:

| Flag            | Behaviour                                                                      | Use                                                                                                                                                   |
| --------------- | ------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `paused_output` | callback fades out over 5 ms, then writes silence and **doesn't pop** the ring | Pause — resume picks back up exactly where the fade left off.                                                                                         |
| `drain_silent`  | callback fades out over 5 ms, then **bulk-pops** the ring AND writes silence   | Track switch / seek / stop — the 5 ms fade still reaches the device; the rest of the ring is thrown away, so the previous position's tail never does. |

The bulk-pop in `drain_silent` (vs the previous one-pop-per-output-slot) is what makes seeks feel instant on multi-channel output devices. The decoder's wait for an empty ring is what tells it the fade has played: the ring only empties once it has, or once it has run dry mid-fade, which ends the fade there so that what the decoder brings next fades in from silence. A move made on a ring that is already empty has nothing to drain, yet the last period may have taken the last sample without running dry and left the fade open: the decoder then bumps `fade_restart` instead, before pushing anything of the new position, and the renderer reads the count at each frame, once it has seen the ring hold a sample and before playing it: the ring's write index is published with release and read with acquire, so a sample of the new position never arrives without its bump, and a new count starts it from silence. A frame that finds the ring empty pops nothing, even if the decoder fills it meanwhile: it plays silence, and the next frame looks again.

## Micro-fades and the output latency

Both live in [`output::period`](../../src-tauri/crates/app/src/audio/output/period.rs), state each output carries from one period to the next on its own thread: no atomics inside, no allocation, no lock.

**Fades.** Pause, seek, skip, track change and stop used to cut the signal between two samples, a step from whatever the waveform was to zero. Measured on a full-scale 997 Hz sine at 48 kHz: a jump of 0.84 at the pause, where the sine never moves more than 0.13 from one sample to the next. Now a raised `paused_output` or `drain_silent` first plays 5 ms more of the ring under a gain falling to zero (one step per frame, counted in frames so it ends exactly at silence), and only then goes silent or drops the ring; a fade longer than the period carries on into the next. Whatever follows silence — a resume, the first audio after a seek, a load or an underrun, a freshly opened output — fades in over the same 5 ms, and so does whatever follows a drain, wherever its fade had got to. The largest step in the same measurement, through a pause, a resume and a drain, is then the sine's own. The volume ramps linearly from the gain the last period ended on to the new one, instead of stepping at the period boundary, under a fade as well.

What is not faded: a crossfade, an AutoMix transition or a gapless hand-off raises neither flag, so the ring plays through at full gain and the decoder's own mix is what is heard; DoP never comes here.

**The clock.** A pause's fade is heard and the resume carries on after it, so it advances `samples_played`. A drain's does not: the clock was restarted (a seek, a load) or the track is ending (a stop) before the drain began, so what the fade plays belongs to a position the clock has already left.

**The latency.** Each backend reports, every period and before handing it over, how long the period's first sample will take to be heard:

| Backend          | Reading                                                                                                                                                                                                                                    |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| cpal (shared)    | the callback's `playback` instant minus its `callback` instant: on WASAPI the frames buffered against the device clock plus `GetStreamLatency`, on ALSA the PCM's delay, on CoreAudio the device buffer plus its safety offset and latency |
| WASAPI exclusive | frames written against `IAudioClock`'s position, which is the frame at the speakers, so the stream latency is already in it                                                                                                                |
| ALSA exclusive   | `snd_pcm_delay`                                                                                                                                                                                                                            |
| CoreAudio hog    | the device's latency + safety offset + buffer size + its first output stream's latency, read once at open (a HAL call the render thread must not make)                                                                                     |
| DoP              | none                                                                                                                                                                                                                                       |

The reading is bounded at 500 ms (a figure past a Bluetooth link's 150-250 ms is a backend misreading its clock) and smoothed over about ten periods. From it the output follows what the device holds of ours: a queue of runs of audio and of silence in the order they were handed over (a fixed array, so the callback never allocates), which the device plays out from its far end once it holds more than the latency plus the period (the whole period is still to be heard behind its first sample). The audio in it is `output_in_flight`. Full of audio while playing, it runs down to nothing over a pause and builds up again after one; after a resume quicker than the latency, the audio left before the pause still plays out first, then the pause's silence. Silence and audio keep their order, so audio handed over just ahead of an underrun's silence is not taken as heard. [`current_position_ms`](../../src-tauri/crates/app/src/audio/state.rs) takes it off the position, which is therefore what is heard; it is read between periods, while the device plays on, so it trails what is heard by up to a period, half of one on average. It never reads below a floor the clock restart sets: a seek or a load (`restart_clock`) puts it at the new start, since what the device still holds then is the old position's audio; a crossfade or a gapless hand-off (`hand_off_clock`) opens it, since that audio is the stretch just before the new start, ring emptied or not; a change of speed or pitch and the end of an episode's speed leave it where it was, so one right after a seek still waits for the old audio to clear. `written_position_ms` keeps the old meaning, for what restarts the clock where the decoder left off (a speed or pitch change, the end of an episode's speed, the A-B loop): the device plays out what it holds, so restarting from the heard position would play it twice. That restart (`rebase_clock`) keeps what the device holds as the audio just before its start, so the heard position carries on instead of jumping by the latency; the stretch is counted at the new speed, so a change of speed moves it by the difference over the latency. The spectrum adds the latency to each frame's delay. An output that opens forgets the last one's figures, so DoP and an output that cannot measure leave the position as it was.

A wait for a file that stopped answering mid-track uses neither flag: the decoder stops pushing, the callback plays what is queued and then underruns into silence it does not count, so the clock stops on its own. The decoder writes a short ramp down to zero just before the ring runs dry and ramps the first frames up once the file is back ([playback / A read that fails for a moment](../features/playback.md#a-read-that-fails-for-a-moment)); the output side is unchanged.

## Crossfade dual-decoder

When the user enables crossfade, the decoder maintains a `pending_next: Option<ActiveStream>` set by an `AudioCmd::SetNextTrack` from the analytics task — sent again whenever the queue changes before the fade starts, and dropped by the decoder when it was prepared after another track ([playback / The next track follows the queue](../features/playback.md#the-next-track-follows-the-queue)). On each iteration it tops up persistent `primary_resampled` and `secondary_resampled` buffers (one packet each), then mixes the minimum of both with `equal_power_gains(t)`. The window is clamped to `min(user_ms, primary.duration / 2)` so 30 s clips don't start mixing at 18 s.

The mix itself is [`MixWindow`](../../src-tauri/crates/app/src/audio/crossfade.rs): a fixed fade ramps from its first frame; an AutoMix one is entered half a second early and lands the ramp and the incoming track's first frame on the frames its plan put on the beats, the outgoing track playing alone at full gain until then ([playback / AutoMix](../features/playback.md#automix-beat-aligned)).

Per-stream ReplayGain is applied **before** the mix so the loudness of the two tracks doesn't drift mid-fade. Each `ActiveStream` carries the track's gain and peak as metadata rather than a baked-in scalar, and [`replay_gain::effective_linear`](../../src-tauri/crates/core/src/playback/replay_gain.rs) turns them into a multiplier once per decoded buffer — that is what lets the pre-amp and clipping settings take effect mid-track. Full behaviour in [playback](../features/playback.md#replaygain).

## Why not async for the decoder?

The decoder is a tight CPU + I/O loop with no benefit from `Future` polling. Spawning it as a `std::thread` keeps it off the tokio runtime (so a stuck packet read can't starve other tasks) and lets it own its `Producer<f32>` and `ActiveStream` without `Send + Sync` gymnastics. The interface to the rest of the app is a single `crossbeam::channel`.
