# Playback engine

The audio path lives in [`src-tauri/crates/app/src/audio/`](../../src-tauri/crates/app/src/audio). It is a 3-thread lock-free pipeline; see [audio architecture](../architecture/audio.md) for the wider topology and invariants.

## Decoding & output

- **Decoder** — [`symphonia 0.6`](https://crates.io/crates/symphonia) over MP3, FLAC, WAV, AIFF, OGG Vorbis, AAC, ALAC (M4A), plus **Opus**, **WavPack** and **Monkey's Audio** through out-of-tree decoders, and the [AAC symphonia refuses](#aac-beyond-symphonia) through another (see below). Source samples are converted to interleaved `f32`, [mixed to the output's speakers](#multichannel) by name (BS.775 for what has to fold), then resampled to the device rate by [`rubato 5.0`](https://crates.io/crates/rubato) (`Fft<f32>` + `FixedSync::Input`, with a fast `Passthrough` variant when source rate already matches the device). At the end of a track the resampler's tail — the input short of a whole chunk plus the filter's delay, up to ~25 ms at 48 kHz — is pushed out and cut to the track's length ([`Resampler::finish`](../../src-tauri/crates/core/src/playback/resampler.rs)), so the end is heard and the zeros that pushed it out never become a gap before the next track. A seek resets the resampler as well as the decoder (`ActiveStream::reset_decoder`), so nothing of the old position plays at the new one. A new logical stream inside one source — a chained Ogg radio stream changing song — rebuilds the decoder from the new track list, as symphonia's contract asks, instead of ending the track, and a call that passes over 64 foreign or undecodable packets, or spends 25 ms doing so, hands back to the decoder loop so a damaged file still lets stop and seek through. A share read directly rather than mounted goes through the same pre-load, with a cache behind it: [network shares](library.md#playback-and-the-cache). **Network pre-load**: when the source lives on a network share (Windows UNC / mapped `DRIVE_REMOTE` drive, or a Linux gvfs / SMB mount), [`ActiveStream::open`](../../src-tauri/crates/core/src/playback/stream/mod.rs) pulls the whole file into RAM (under a 512 MiB cap) in large sequential reads and decodes from that buffer instead of streaming — high-latency per-packet reads over the link would otherwise stutter mid-playback. The transfer runs on a thread of its own ([`ReadAhead`](../../src-tauri/crates/core/src/playback/read_ahead.rs)) and the decoder reads the buffer as it fills, so opening the track waits only for its header. A read more than 1 MiB ahead of the transfer — a seek into the middle, or a container whose index sits at the end (an M4A with its `moov` last, read at open) — goes to the file through a second handle instead of waiting for everything before it. Reading it whole first froze the decoder thread for the transfer: the next track is opened a few seconds before the current one ends, and with about a second of audio queued, a FLAC on a NAS over Wi-Fi cut the current track short and held stop and seek until it had arrived. Dropping the stream stops the transfer. Best-effort: oversize / unreadable files fall back to ordinary streaming. DSD keeps streaming (multi-GB files would blow the cap).
- **Stray bytes after the last frame (#898)** — some FLAC files carry a few bytes past their final frame. The FLAC reader needs the next frame header to know where the last frame ends, so it returns `UnexpectedEof` instead of the end of the stream, and the last frame (at most one packet, ~0.1 s) is lost with it. `ActiveStream::decode_next` treats that error as the end of the track when `StreamExtent` puts the decoder within one packet of the container's declared end (`start_ts` plus the track's `duration`, or `num_frames` when it has none), measuring with the longest packet seen, seeded with the codec's `max_frames_per_packet` (or 16 384 frames, the FLAC streamable subset's largest block, since symphonia's FLAC reader declares none) so a seek straight to the tail still has a measure. The first packet read replaces that seed, and only a packet that decoded moves the position, so a generous fallback never widens the window for the rest of the track and a skipped packet never counts as played. All of it is counted in the track's time base, the unit of a packet's `pts` and `dur`: lengths given in frames are converted, since that base is the sample rate's reciprocal for FLAC but not for every container. Earlier than that it is a truncated file and stays an error; with no declared length it stays an error too. Before, the whole song played and then reported "cannot play this track" without advancing the queue.
- **DSD pipeline** — symphonia doesn't decode 1-bit DSD, so DSF (Sony) and DFF (Philips) containers route through [`audio/dsd/`](../../src-tauri/crates/core/src/audio_format/dsd/): a custom container parser reads the layout (DSD64 → DSD1024, mono / stereo / multichannel, with the channel type of a DSF and the channel identifiers of a DFF, whose order is the file's), and a windowed-sinc FIR with a Blackman-Harris envelope (256 taps by default, user-selectable up to 1024 / 2048 via Settings → Audio → Audio output — persisted in `profile_setting['audio.dsd_precision']`, mirrored into the `SharedPlayback.dsd_taps` atomic and read at stream-open by [`DsdToPcm::new_with_taps`](../../src-tauri/crates/core/src/audio_format/dsd/pcm.rs); DSD-only, symphonia formats ignore it, and more taps buy a sharper transition band at linear CPU cost) decimates the bitstream by 64 to land DSD64 at 44.1 kHz, DSD128 at 88.2 kHz, etc. The resulting PCM joins the same channel-convert + resample + ring-buffer pipeline as symphonia output. **A DSF ends on the samples its header counts**, not on its payload: Sony's format fills the last block of every channel out with zero bytes, and a zero bit is a −1 sample, not silence, so decoding the payload to its end played up to a block (11.6 ms at DSD64) of full-scale negative DC on every channel at the end of each track. Each read takes only what is left of `samples_per_channel` (`samples_in_chunk`, then [`DsdToPcm::decode_samples`](../../src-tauri/crates/core/src/audio_format/dsd/pcm.rs)), after a seek and a reopen as well; a DFF has no padding and plays every byte. `ActiveStream` carries a `StreamBackend` enum (Symphonia / Dsd / Dop) so seeking and decoder reset stay uniform from the engine's perspective. **Limitation**: real audiophile players use multi-stage halfband cascades for lower CPU at the same SNR; ours prioritises code clarity.
- **Native DSD via DoP** (DSD over PCM, #495, opt-in `profile_setting['audio.dsd_dop']` default OFF) — when the toggle is on AND the active output has exclusive device access AND the DAC accepts the format, a DSD track skips the FIR entirely: [`DsdToDop`](../../src-tauri/crates/core/src/audio_format/dsd/dop.rs) repackages the raw 1-bit stream into 24-bit DoP frames (marker `0x05`/`0xFA` alternating per frame, payload MSB-first — DFF verbatim, DSF bit-reversed) at `dsd_rate / 16` (DSD64 → 176.4 kHz, DSD128 → 352.8, DSD256 → 705.6), and the DAC reconstructs the 1-bit stream in hardware (truly bit-perfect, nothing on our side filters / resamples / gains it). The DSF padding above never reaches the DAC either: `DsdToDop::encode_samples` takes the whole bytes the counted samples fill, and drops the last byte they share with the padding (under 8 samples) and a last byte left without its pair. **Per-platform exclusive backend** — DoP needs a mixer-free path to the DAC, so each OS has its own: **Windows** = WASAPI Exclusive ([`run_dop_event_loop`](../../src-tauri/crates/app/src/audio/wasapi_exclusive/event_loop.rs)); **Linux** = a raw `hw:` ALSA device at `S32_LE`, marker MSB-justified ([`alsa_exclusive`](../../src-tauri/crates/app/src/audio/alsa_exclusive/mod.rs)); **macOS** = CoreAudio **hog mode** + a forced physical stream format at the DoP rate in 32-bit int, fed through an `AudioUnit` render callback ([`coreaudio_exclusive`](../../src-tauri/crates/app/src/audio/coreaudio_exclusive.rs)); that format is a property of the **device**, so the previous one is saved and restored on teardown — otherwise the rest of the machine keeps talking to a DAC clocked for DoP — and device loss normally arrives through an `IsAlive` property listener, with a periodic `get_hogging_pid` query as the fallback when the listener can't be registered. All three ship the DoP words MSB-justified (marker in the top byte) and share the byte/idle packing in [`audio/dop_pack`](../../src-tauri/crates/app/src/audio/dop_pack.rs), which is also where the `0x05`/`0xFA` marker is **re-stamped** onto every outgoing frame from a single running counter: the encoder's own phase restarts on each seek and never sees the idle frames generated on pause / underrun, so letting both sides number frames independently would repeat or skip a marker exactly at those seams and drop the DAC out of DSD lock. On a cold `LoadAndPlay`, [`maybe_switch_dop_output`](../../src-tauri/crates/app/src/audio/decoder/dop.rs) parses the DSD header for the DoP rate and asks the engine to re-open the exclusive output at that exact format ([`AudioEngine::switch_output_for_track`](../../src-tauri/crates/app/src/audio/engine/output_switch.rs), which hands the fresh ring producer straight back rather than via the `SwapProducer` channel); the backend ships the words bit-exact and emits marker-carrying DoP idle frames (`0x69` payload) on pause/underrun so the DAC keeps DoP lock. **Linux: the card is asked for, not given up on.** PipeWire / PulseAudio hold every card from login, so the raw `hw:` open returned `EBUSY` on any desktop and DoP fell back silently — the toggle did nothing and said nothing. [`device_reservation`](../../src-tauri/crates/app/src/audio/device_reservation.rs) now takes the `org.freedesktop.ReserveDevice1.Audio<N>` name on the session bus, which is the protocol both servers watch in order to release a device, then the open is retried for up to a second while the server finishes letting go (releasing is asynchronous on its side). The reservation is bound to the stream and released with it. No session bus, or an owner that refuses to be replaced, lands exactly where the code was before. **Fully fail-soft**: a DAC that refuses the DoP rate, a non-exclusive output, or a platform without a DoP backend all fall back transparently to the DSD → PCM path above. The two load paths that never negotiate a format — remote files and HTTP streams — force the output back to PCM before opening, since a leftover DoP output would read their PCM samples as 24-bit words and ship them to the DAC as noise. On Windows DoP rides the separate WASAPI Exclusive opt-in; on Linux and macOS the DoP toggle itself engages the exclusive path (raw `hw:` / hog mode). DoP tracks never crossfade / gaplessly prefetch (the words can't be mixed), so they always transition through a cold load + output re-open; EQ / ReplayGain / normalize / mono / balance / stereo width / speed are bypassed (bit-perfect, volume is the DAC's job — and playback speed is pinned to 1× for the track, since the resampler that implements it isn't in the chain and only the reported position would move). Seeking is the one transport action that survives untouched, so **A-B loop works on DoP tracks** just like on PCM ones. The pipeline popover shows a "Native DSD" card sourced from `player_get_state.dop_active` — what actually engaged, not just the opt-in. **Playing DoP to a non-DoP DAC produces white noise**, so the toggle is opt-in and default OFF for users who know their DAC supports it.
- **Output** — [`cpal 0.18`](https://crates.io/crates/cpal) on a dedicated thread because `cpal::Stream` is `!Send` on Windows. Samples cross the thread via an [`rtrb 0.4`](https://crates.io/crates/rtrb) SPSC ring that keeps `RING_FRAMES = 48 000` frames queued ≈ 1 s @ 48 kHz on any channel count ([sizing](../architecture/audio.md#ring-buffer-sizing)).
- **Hot-path rules** — the cpal callback never allocates, locks or logs. It only reads the `rtrb::Consumer` and `Atomic*` fields in `SharedPlayback`.
- **Integer output and dither** — the exclusive backends turn the `f32` stream back into integer PCM through [`audio/pcm_scale`](../../src-tauri/crates/app/src/audio/pcm_scale.rs), which multiplies by the same power of two symphonia divided by, so an untouched source reaches the device bit for bit. **16-bit output is dithered** (TPDF, one step peak, `Dither16`) wherever the chain moved a sample off a 16-bit step — volume, ReplayGain, the EQ, a fade. Rounding alone leaves an error that follows the signal and is heard as distortion on quiet passages and fade-outs; the noise turns it into a steady hiss at about −96 dBFS. A sample that already is a 16-bit value is left alone, so a 16-bit track nothing altered stays bit-perfect (every one of the 65 536 values is tested). 24- and 32-bit output is not dithered: its step sits below any converter's own noise. The shared-mode output is converted by cpal and the system mixer, not by us.

## A read that fails for a moment

A file on a USB drive that drops off the bus for a second, or a network mount whose link hiccups, fails a read in the middle of a track. Every read error used to end the track at once. Now a read error that a new handle may mend carries the track on from where it was ([`ActiveStream::reopen`](../../src-tauri/crates/core/src/playback/stream/resume.rs), [`ReadRetry`](../../src-tauri/crates/app/src/audio/decoder/read_retry.rs)):

- **What is tried again.** An I/O error from the reader (`DecodeError::is_transient`), on a track with a length and a path that is a file. Not a damaged file (`InvalidData`, `InvalidInput`, `UnexpectedEof`), an unsupported one, a lack of memory, a live radio, or a [share track](library.md#playback-and-the-cache): a share has its own patient reads and reconnection, and a read it gave up on (`READ_RELEASED`) is not doubled here.
- **Three tries, 0.5 s, 1 s and 2 s apart.** Each opens the file again through the same path as a first open (`open_file_source`: the [network pre-load](#decoding--output) on a network path, `audio_format::probe()`) and seeks back to the end of the last packet decoded. A reader that cannot land there exactly lands eight packets before, the decoder starts over and the frames before the place are decoded and dropped, so a lossy decoder has its history (an MP3's overlap and bit reservoir) by the time it gets there; this also covers a last packet ending in the padding, past where a reader lands. The track goes on from the same frame: the output after a reopen is sample for sample the output of a clean read, for WAV, MP3 (a tone, not only silence), WavPack, Monkey's Audio and DSF (tested). The decoder, resampler and channel mixer are kept. A DSD stream is opened again at the same byte. After the third failure the track fails with the read's own error, as before; a file that is really gone costs the 3.5 s of waits, then the usual handling; a share that hangs in each open costs up to 10 s more per try, about 33.5 s in all. The count is per place, not per failure: a read that fails again at the very place the last one failed (a bad sector the reopen does not reach, a network transfer that breaks at the same byte, the same spot reached again after a seek back) goes on with the tries already made, so it ends the track instead of opening the file every half second forever. `is_available` is not touched.
- **The player listens while it waits.** The wait is a loop on the decoder thread that keeps reading its commands every 5 ms: a stop, a next, a new load or a seek is taken at once, the reopen included. The reopen runs on a thread of its own (`ActiveStream::reopen_job`, the opened reader put in place by `apply_reopened`), since an open on a share that hangs lasts as long as it hangs; one with no answer within 10 s counts as a failed try and is left to finish unused. A seek made during the wait reads nothing through the reader that failed (`seek_when_reopened_ms`: an MP3 reading its way to the place could hang as the share does); it lands once the file is back, and the clock goes back to the place asked for: a reopen made before it is dropped, whatever it answers, not counted, and made again from the new place, whose tries the series then follows. At most three reopens are alive at once in the whole process, so opens left hanging by a share do not pile up from track to track; a try that cannot start for that counts as failed. The reopen is not a load: it claims no `LoadIntent` and stays under the track's own.
- **The ring runs dry quietly.** The output plays what is queued, about a second, then silence, which it does not count, so the clock stops where the audio stopped. Just before the ring runs dry, a 5 ms ramp from the last frame pushed down to zero is written after it, and the first 5 ms after the file is back rise from zero: no click either way. The ramp is counted by the output like any audio, so the clock is put back where the track stood when the file is back, and the time listened keeps its value. That place is read when the read fails, while the ring holds audio at the speed it was made at. A speed changed during the wait is taken at once, as it is when nothing waits: the ring is emptied, the clock rebased where it stands, and that place recorded for the reopen without reading through the reader that failed; the resampler is rebuilt once the file is back. Left to the reopen, the ring played on at the old speed while the clock counted it at the new one, and the track came back off by the difference. While the ring plays out, the position is emitted as it is while the end of a track plays out, and it stays still once the ring is empty. During a fade, a speed change empties both tracks' buffers whether or not a read failed, as it always has.
- **During a fade**, a read that fails on the incoming track holds the mix as well, and the retry is dropped if the incoming track is dropped.
- **One line per try** in the log, at `info`, from the decoder thread: the file (a path, never an address in clear), the error, the try and the wait.

Not covered: native DSD over DoP (`play_dop_track`) still ends on the first read error.

## Spectrum visualizer

Real-time FFT curves surfaced in the immersive Now Playing overlay. Implementation:

- Backend: [`audio/spectrum.rs`](../../src-tauri/crates/app/src/audio/spectrum.rs) runs on the decoder thread (NOT in the cpal callback — too constrained). Post-EQ samples go through `SpectrumAnalyzer::feed`, which mono-mixes, applies a Hann window, runs a 4096-pt real FFT via `realfft`, then buckets the magnitudes into 48 log-spaced bands (30 Hz → 16 kHz). The window slides by a fixed 1024 samples (75% overlap), so the longer window does not slow the update. One frame per ~33 ms of **audio**, counted in frames slid rather than on a wall clock: the decoder fills the ring in a burst after every load and seek, and a wall-clock throttle let two or three frames through for that whole first second.
- **Bass resolution (#715).** At 2048 points a bin is 21.5 Hz wide at 44.1 kHz, and the twelve bands between 30 and 144 Hz were fed by six distinct bins: they moved in identical pairs. At 4096 a bin is 10.8 Hz, and a band still narrower than a bin reads the spectrum at its centre frequency, interpolated between the two nearest bins, so no two bands report the same number.
- **Steadied over time.** Each band's power is averaged over the last frames (one-pole, ~30 ms, about one frame) before it is scaled. One FFT window's estimate of a steady sound wanders on its own from one window to the next — a single bin of noise swings by half its value — and none of it was averaged before. On steady pink noise, where every movement is that wandering, the drawn shape moved 0.65 of its height per band per second at 60 Hz, against 1.06 on a real track: most of what moved on screen was the estimate, not the music. Averaging power over ~30 ms (with the display release below) brings the first down to 0.51 and the real track to 0.88, while a kick, which holds its energy for ~100 ms, keeps 97% of its rise and fall. Longer averages were steadier still (0.30 at 60 ms with a 120 ms release, 0.42 at 40 ms with 90 ms) but read as slow against the music in the immersive view, whose wide curve glides where small bars would jump. The first frame after a load, a seek or a re-enable starts the average afresh, so nothing of the previous position leaks in.
- **Level (#715).** Bands are scaled against a running reference that follows the loudest band — up in ~250 ms, down over ~15 s, with a floor so silence is never amplified into noise — plus 15% headroom. It replaced a fixed reference of 250, which a quietly mastered track never approached. **The release is the length of a passage, not of a beat**: at 3 s the reference was back at the floor a few seconds into a verse or a bridge, which was then scaled back up to the height of the chorus around it; at 15 s a quiet passage is drawn quieter than the loud one before it for the whole of a typical verse, and a new track still starts from the floor. **Above 0.8 the scale bends instead of clipping** (`soft_limit`, hyperbolic): the reference takes a fraction of a second to catch a sudden hit, and clipping it to 1 put every band of the hit on the same flat plateau at the top — compressed, they approach the top without reaching it and the loudest still stands above its neighbours. Hyperbolic rather than exponential because an exponential is within `f32` rounding of 1 a few times past the reference, which is the very transient it is for. The goal is the right movement, not more of it: the React side keeps its own attack / release, and the reference resets on track change.
- Output is a `player:spectrum` Tauri event carrying a `Vec<f32>` of normalised band magnitudes (0..1, never reaching 1 — see the soft limit above) and `delay_ms`.
- **Shown when heard, not when computed.** The decoder runs up to a ring's length (about a second) ahead of the output, and every frame used to be drawn on arrival: each beat showed a second early, which on a steady rhythm reads as a second late. `delay_ms` is how long until the middle of the frame's window is played (what the ring holds, plus the buffer being fed, minus how far the window's middle sits before that buffer's end). The frames wait until then in [`spectrumFeed`](../../src/lib/spectrumFeed.ts), a module-level queue that `PlayerProvider` starts with the window. It lived in the visualizer at first, which only listens once mounted: the immersive view then opened onto a second of nothing, its first frame being a ring away. The queue holds still while playback is paused, as the ring does, following `player:state` itself so a pause taken with no visualizer open still counts, and a frame due sooner than those already waiting means the ring was emptied by a seek or a load, so the later ones are dropped. The device's own latency is added on top ([audio / Micro-fades and the output latency](../architecture/audio.md#micro-fades-and-the-output-latency)): tens of milliseconds on a wired output, but 150-250 ms over Bluetooth, which put every beat visibly ahead of the sound.
- A `SharedPlayback::visualizer_enabled` atomic gates the entire path: when off, `feed` returns at the first atomic load — zero allocations, zero FFT cost. Persisted in `profile_setting['ui.visualizer']`, default ON (1.8.0): the spectrum is found without a trip to Settings, and off still costs nothing.
- Frontend: [`SpectrumVisualizer`](../../src/components/player/SpectrumVisualizer.tsx) drives a `<canvas>` with `requestAnimationFrame`; on each animation frame it takes the frame that is due from `spectrumFeed` (`takeDueFrame`) rather than listening to the event itself. Asymmetric decay (jump up fast, fall slow) so transients pop without looking glitchy, as **time constants** — ~21 ms up, ~80 ms down — applied over the time since the previous animation frame. It was a fraction per animation frame, so a 144 Hz display followed the frames more than twice as fast as a 60 Hz one and moved 1.7x as much on the same music. On pause it holds the last shape, as the music does.
- **On a music video (#1259).** The track is paused under its clip and the clip's sound is the webview's, so the decoder analyses nothing and the shape used to stand still for the whole clip. While one is open the frames come from [`clipSpectrum`](../../src/lib/clipSpectrum.ts): a copy of the `<video>`'s sound (`captureStream`) in a Web Audio analyser whose context has no output device, run through the same bands, averaging, level and curve as `spectrum.rs` (**a change to one goes in both**). The element still plays to the output by itself, and the copy is taken before its volume, so the slider does not shrink the shape. It asks that the element be loaded with `crossOrigin`, which the asset protocol and `media_loopback` both answer. A clip whose sound cannot be read settles onto the flat line: every clip on macOS and Linux (WebKit has no `captureStream` on a media element, and `createMediaElementSource` would put the sound itself through the graph), and a bound server's clip, whose origin does not let the page read it.
- Drawing style (issue #699): per profile via [`useVisualizerStyle`](../../src/hooks/useVisualizerStyle.ts) — `Wave` (**default**) is one Catmull-Rom curve through the 48 band tops, emitted as cubic Béziers and filled underneath with a gradient that fades out — its control points are held inside the drawing band, because Catmull-Rom overshoots between two tall bands and the canvas edge used to cut the curve flat there (a Bézier segment never leaves the hull of its control points); `Mirrored` reflects it around a centre line as a single closed shape, so it reads as a waveform rather than a histogram; `Bars` keeps the original rectangles, with rounded caps. Stored in `profile_setting['ui.visualizer_style']` and cycled from a [`VisualizerStyleButton`](../../src/components/player/VisualizerStyleButton.tsx) beside the colour one, under the same "only when the visualizer is on, only once the stored value has loaded" gate. **The default changes the look for existing installs**, unlike the colour choice below: the complaint in #699 is the bars themselves, so defaulting to them would ship the fix switched off — and they are one click away on the same button. The analysis is untouched; only the drawing changed.
- Render cost: it runs at display refresh rate for as long as the immersive view is open, so **the frame loop allocates nothing**. A canvas gradient is bound to the coordinates it was built with, so it is rebuilt on resize / colour change and cached otherwise; the curve is emitted by index straight into one path rather than through an array of points; and the mirror's lower edge flips a sign the helpers read instead of taking a fresh closure sixty times a second. `prefers-reduced-motion` damps both halves of the smoothing rather than animating harder, and in [high contrast](ui.md#high-contrast) the stroke doubles and the fade-to-transparent fill becomes a flat wash — a fill that fades out is exactly the low-contrast edge that mode exists to remove. The contrast state is read off the `data-contrast` attribute the rest of the window is painted from, not through the profile-setting hook: a decorative canvas has no business holding one open.
- Bar colour (issue #468): user-selectable per profile via [`useVisualizerColor`](../../src/hooks/useVisualizerColor.ts) — `White` (the historical `rgba(255,255,255,0.85)`) → `Emerald` → `Orange` → `Aqua` → `Magenta` → `Rainbow` (per-bar 0–300° hue sweep, the default since 1.8.0), stored in `profile_setting['ui.visualizer_color']`. A [`VisualizerColorButton`](../../src/components/player/VisualizerColorButton.tsx) next to the like/★ in [`ImmersiveNowPlaying`](../../src/components/player/ImmersiveNowPlaying.tsx) cycles through them (loops back to `White`); it only appears when the visualizer toggle is on. Rationale: the immersive backdrop is derived from album art, so no single fixed colour reads well over every cover — the user picks one that contrasts.

## Crossfade

Real dual-decoder mix in [`decoder/track.rs`](../../src-tauri/crates/app/src/audio/decoder/track.rs), with the gain curves in [`crossfade.rs`](../../src-tauri/crates/app/src/audio/crossfade.rs). When the user enables crossfade, the decoder maintains two `ActiveStream`s during the fade window and feeds an equal-power gain pair (`cos(t·π/2)` / `sin(t·π/2)`) into each so the summed RMS stays flat — no mid-fade dip. The window is clamped to `min(user_ms, duration / 2)`, so a 10 s clip with a 12 s setting mixes over its last 5 s instead of from its first second. That duration is the outgoing track's, so the incoming one can be shorter than the window (a jingle under a long fade). Either side that ends before the window does counts as silence for the rest of it ([`crossfade_mix_frames`](../../src-tauri/crates/app/src/audio/decoder/track.rs)): the outgoing track finishes its fade, then the queue moves on. An incoming track that ran out used to stall playback, the mix waiting for frames that never came. Only a library track hands over to the library queue: the prefetch is not answered for a remote track or a file played without importing it, whose own queue advances at its end — it used to fade or hand off into whatever the library queue held.

**The position clock at the hand-off.** The new track is already playing under the fade, and the end of the mix is still queued in the ring when the decoder swaps streams. The swap therefore restarts the clock at the track time the fade covered, with the queued samples as a lead-in ([`SharedPlayback::restart_clock`](../../src-tauri/crates/app/src/audio/state.rs)): the position reads fade − queue at the swap and reaches the fade length once the output has played the queue. The gapless swap does the same with a base of 0, since what is queued there is the finished track's tail. Restarting at 0 used to leave the seek bar, the lyrics, the resume point and every external surface a fade behind the audio (≈ 4.7 s with a 5 s fade) until the next seek.

**The end of a track is timed on the decoder, and played out before it is declared** (#932). The decoder runs up to a ring ahead of the output, about a second. Two things went wrong because of it, and together they cut the last second of every track that was followed by another.

- **The triggers read the heard position**, a ring behind what the decoder had reached. Gapless asked for the next track at 500 ms before the end _as heard_, which the decoder reached only after its EOF: the swap never ran. A crossfade started a ring late and was a ring shorter, and one shorter than the ring never started at all. Both now read [`SharedPlayback::decoded_position_ms`](../../src-tauri/crates/app/src/audio/state.rs): the heard position plus what is queued.
- **A natural end was declared at the decoder's EOF**, with the end of the track still queued. The advance that followed sent `LoadAndPlay`, whose drain is right for a skip and threw that audio away here. Now `play_track` and `play_dop_track` wait at EOF until the output has played the ring out ([`TailDrain`](../../src-tauri/crates/app/src/audio/decoder/control.rs)) before emitting `player:track-ended`. The top of the loop keeps serving commands (a pause holds the wait, a seek or another track ends it), and a gapless next track that arrives meanwhile still takes over. The wait gives up when the ring has not moved for 1.5 s of watching it play, so a lost device cannot hold an end forever. A pause blocks the loop in `drain_commands` until Resume, so a gap between two checks longer than 250 ms restarts that clock rather than counting as a stall: otherwise a pause near the end would cut the rest on resume. An A-B jump made while the end plays out clears the EOF flag like a seek does, so the loop goes back to A instead of ending the track. This also puts the sleep timer's end of track and `listened_ms` on the end that was heard.

Measured on a file queue, which always goes through the natural end: seeking 4 s before the end of a 139.2 s FLAC, the position used to stop at 138.9 s with 3.82 s heard, and it now reaches 139.15 s with 4.09 s heard. That machine's 8-channel output then had a 0.27 s ring, the reporter's stereo one a 1 s ring.

### Smart crossfade (album-aware skip)

A separate `SharedPlayback::smart_crossfade_enabled` toggle (default OFF — opt-in because it's an opinionated behaviour change, persisted in `profile_setting['audio.smart_crossfade']`) suppresses the fade for two consecutive tracks belonging to the same album — concept records / live sets hand off naturally instead of getting smeared. Mechanism:

- The analytics worker's `PrefetchNext` handler looks up the current track's `album_id` and the upcoming track's `album_id` and sends the boolean result inside `SetNextTrack`; the decoder stores it in `SharedPlayback::pending_next_same_album` together with the stream it describes, so a [revised next track](#the-next-track-follows-the-queue) never keeps the hint of the one it replaced.
- The decoder, at mix-decision time, checks both atomics: if smart crossfade is on AND the prefetched track shares an album, it skips the mix branch and falls through to the existing gapless EOF swap (which already handles a sample-accurate hand-off when `pending_next.is_some()`).
- The hint is naturally one-shot: each new prefetch overwrites it, and `LoadAndPlay` paths (manual user clicks) don't go through the mix decision at all, so a stale value can't bleed into an unrelated transition.

### Dynamic crossfade (tempo-aware)

A separate `SharedPlayback::dynamic_crossfade_enabled` toggle (default OFF, persisted in `profile_setting['audio.dynamic_crossfade']`) scales each upcoming fade by the BPM gap between the current and next tracks. Same one-shot hint pattern as smart crossfade:

- The analytics `PrefetchNext` handler reads `track_analysis.bpm` and `bpm_confidence` for both tracks. If either tempo is missing, zero or **not trusted** (`waveflow_core::mood::is_trusted`, confidence ≥ 0.4 — which rows from before tempo confidence existed are not), no override is written and the decoder falls back to the user's static `crossfade_ms`. An untrusted tempo is often an octave out, and a 170 BPM track read at 85 made its 170 BPM neighbour look 85 BPM away and cut the fade to its shortest. The pure rule is `dynamic_crossfade_ms` in [`audio/analytics.rs`](../../src-tauri/crates/app/src/audio/analytics.rs).
- When both BPMs are known, the worker scales `crossfade_ms` by a tier factor (≤8 BPM gap → 100%, ≤20 → 75%, ≤40 → 50%, otherwise 30%) with a 1500 ms floor (clamped against the base when the user picked a shorter window). The result rides in `SetNextTrack` and the decoder stores it in `SharedPlayback::pending_next_crossfade_ms` with the stream.
- The decoder reads the override as the effective `cf_ms` when non-zero and clears it the instant the mix actually starts so the next prefetch starts from a clean slate. Toggling dynamic OFF also clears any in-flight override so the next transition snaps back to the static window immediately.

Smart and dynamic crossfade compose: the album skip wins (it's a hard "no fade" decision); when the album differs, the dynamic scaling applies.

### AutoMix (beat-aligned)

A third toggle, `SharedPlayback::automix.enabled` (default OFF, persisted in `profile_setting['audio.automix']`, Settings → Playback → Transitions), places each fade on the beats both tracks' analysis stored (`track_analysis.beats`, [library / Beats](library.md#beats-analysis-version-4)). Like the other two it refines the crossfade, so it only acts while a crossfade length is set, and that length bounds it. The plan is pure and lives in core ([`waveflow_core::automix`](../../src-tauri/crates/core/src/automix/mod.rs)); the decoder only mixes the window it is handed ([`MixWindow`](../../src-tauri/crates/app/src/audio/crossfade.rs)).

- **The grids.** A least-squares line through the outgoing track's last 32 beats and the incoming track's first 32 (`Grid::fit`), at least 8 each. A grid whose beats scatter more than a tenth of a period around its line is not trusted (a tracker that slipped half a beat, a tempo that moves): the tracker's usual 10–20 ms scatter stays under a twentieth, and the fit averages it out.
- **Where the outgoing track leaves.** One beat after its last beat. The beat list is trimmed where the beats fall to under half their typical strength, so its end is where the energy drops — an outro, a fade-out, the silence before the end of the file — rather than the end of the file. Never more than 30 s before the end (`MAX_EARLY_EXIT_MS`): a longer section without beats is a coda or a hidden track, and the transition falls back instead of cutting it.
- **How long the fade lasts.** A whole number of the outgoing track's beats — 32, 16, 8 or 4, the longest whose length plus the incoming track's intro fits in the crossfade setting and in half the outgoing track. A setting too short for 4 beats gets 2 or 1.
- **Where the incoming track starts.** From its first sample, as always (nothing is skipped, no seek), at the moment that puts one of its beats on one of the outgoing track's in the middle of the fade, where both are loudest. Its intro, up to its first beat, plays under the outgoing track as part of the fade; an intro too long for the setting falls back.
- **Tempos, without time-stretching** (not before 2.1). The incoming period is folded onto the outgoing one by ×½, ×1 or ×2, so double and half tempo mix — the slower track's beats land on every other beat. The two grids then drift apart over the fade by the tempo gap times the beats from the anchor, and the fade is shortened until its ends drift no more than 30 ms (`MAX_DRIFT_MS`, where two attacks start to read as a flam; at the ends one side is the quieter by far). That sets the threshold: a pair whose 4-beat fade would still drift further falls back. With the anchor in the middle that is `30 ms / (2 × period)` of tempo gap — 3 % at 120 BPM, 2 % at 80, 4.3 % at 174 — and 16 beats at 120 BPM need 0.75 %.
- **The fallback** is the transition without AutoMix: the smart crossfade (the album rule below, the static window, the dynamic one if that toggle is on). It is taken when either track has no grid (not analysed, analysed before version 4, no tempo), a grid is not steady, the tempos are too far apart, the intro or the outro is too long, or the plan was missed (a seek past its start). The analytics task logs the plan or the reason (`automix: transition planned` / `automix: falling back`).
- **No fade inside an album**, as with smart crossfade: with AutoMix on, two consecutive tracks of the same album hand over gaplessly whether or not smart crossfade is on.
- **An armed A-B loop holds the plan back** (the mix is never looped, and a fade ending early would cut a B placed after it); a loop that outlasts the planned start leaves the transition to the plain fade.
- **The next track is chosen earlier.** It has to be known by the planned start, so with AutoMix it is asked for up to the outro's length (at most 30 s) plus the crossfade length before the end, against the crossfade length plus half a second without. A queue change after that still reaches the transition, as it does for the plain fade and the gapless hand-off ([below](#the-next-track-follows-the-queue)): the plan is made again for the new pair, or falls back.

How it reaches the decoder, which cannot read the database:

- **The cue.** When a library track starts with AutoMix on, the decoder sends `AnalyticsMsg::AutoMixCue`; the analytics task reads its beats and leaves, keyed on the track, the moment to ask for the next one: the earliest a fade can start (the exit less the crossfade length) less 2 s. The decoder sends `PrefetchNext` at that cue or at the usual moment, whichever comes first, since a fade that ends on the last beat can start well before the usual window. A track without a usable grid gets no cue.
- **The plan.** The `PrefetchNext` handler plans the pair and sends `(fade_start_us, fade_end_us)`, in the outgoing track's time, inside `SetNextTrack`, with the smart and dynamic hints; the decoder stores it keyed on both track ids with the stream. No plan — the switch off, an album, a fallback — clears the slot. Turning AutoMix off clears it too.
- **Entering the mix on the planned frame.** The decoder works a packet at a time, so it enters the mix half a second ahead (`AUTOMIX_ENTER_US`) and counts frames from there: the outgoing track plays alone at full gain through the mix up to the planned frame, where the ramp and the incoming track start. The outgoing position is the decoder's clock less how far before the asked position the last seek landed (`ActiveStream::seek_ms` now reports the landing: the packet that holds the position plays from its start), plus its resampler's delay; the incoming track starts its own resampler's delay earlier, once its first packet has built it. Without that, a 44.1 kHz track mixed into a 48 kHz output lands 6.7 ms late. At the end of the fade the rest of the outgoing track is dropped, its gain having reached zero.

**Measured** with click tracks decoded by `ActiveStream` and mixed by `MixWindow` as the decoder drives them (`audio/crossfade/alignment_tests.rs`; the outgoing track clicks on the left channel, the incoming one on the right): same tempo, 0.00 ms between the two tracks' clicks at 48 kHz and 0.02 ms with the incoming track resampled from 44.1 kHz; 120 against 118.5 BPM (1.3 %), an 8-beat fade whose clicks drift 25.3 ms at its ends, as the plan predicted; half tempo (128 / 64 BPM), 0.12 ms on every other beat; ±15 ms of scatter put on both beat lists while the clicks stay on time, 3 ms. The planner's own tests (`core/src/automix/tests.rs`) pin the threshold either side (2.9 % mixes over 4 beats, 3.2 % falls back at 120 BPM), the fold, three against two refused, an unsteady grid, a long outro and intro. Not measured here: real music against the tracker's own beats (≈ 75 % F-measure, downbeats not detected, so a fade can start on any beat of the bar), which is for listening.

### The next track follows the queue

The next track is handed to the decoder before the transition: near the end of a track for the plain crossfade and the gapless hand-off, earlier for AutoMix. A queue change made after that — "Play next", "Add to queue", a reorder, a shuffle or repeat change, an MPD client clearing, deleting or moving entries — used to leave the prepared track in place: it played, while the cursor moved to what the queue now named, so the player showed one track and played another. Now every such change sends the answer again ([`next_track::revise`](../../src-tauri/crates/app/src/audio/next_track.rs)), with what the queue names now:

- **While the decoder holds a request.** `SharedPlayback::next_wanted` is set when the decoder sends `PrefetchNext` and cleared when a track starts; outside that window a queue change sends nothing, and the next track is prepared at the usual moment from the queue as it is then.
- **The same computation as the prefetch** ([`next_track::send_next`](../../src-tauri/crates/app/src/audio/next_track.rs)), with its hints: the same-album flag, the dynamic length and the AutoMix plan are worked out for the new pair, or fall back. A queue that now ends is grown by autoplay first, as the prefetch grows it. A queue with no next track any more sends `ClearNextTrack`, and the track ends on its own.
- **The decoder keeps, replaces or drops** ([`judge_next`](../../src-tauri/crates/app/src/audio/decoder/control.rs)): the same track keeps its open stream and takes the new hints; another one is opened in its place (one that fails to open leaves nothing prepared rather than the old one); and the answer is dropped when it was prepared after a track that is no longer playing (`SetNextTrack.after`), or once the fade has started.
- **A fade that has started plays to its end.** From the moment the decoder enters the mix (`SharedPlayback::mixing`, an AutoMix lead included) the track fading in is the next one; a queue change then is not heard in this transition. The cursor still moves to the queue's next entry at the hand-off, as before. The gapless hand-off has no such window: it swaps at the end of the track.
- **Never ahead of a newer load.** Both the prefetch answer and a revision are worked out and sent under the engine's publish lock, which every producer moving the cursor holds through its claim, cursor write and load: an answer reaches the decoder after any load sent before it, and is dropped there by its `after`. Nothing is sent while the queue's cursor is not on the track playing — a step between moving the cursor and loading — since that answer would be for a track about to be replaced. The queue edits themselves take the same lock ([`next_track::edit_queue`](../../src-tauri/crates/app/src/audio/next_track.rs)) — "Play next", "Add to queue", a reorder, a shuffle, and an MPD client's `clear`, `delete`, `deleteid`, `move`, `moveid`, `shuffle` and `random`: an edit landing between a prefetch's read and its send would leave the decoder a track the queue no longer names, past reach of the revision once the fade has started, and one landing inside an autoplay top-up, which draws its picks over several queries before appending them, would be followed by picks appended to the queue a `clear` had just emptied.

Not covered: removing a library folder deletes its tracks' queue rows by cascade, without going through these commands; a prepared track from that folder still plays.

ReplayGain is applied **per-stream before the mix** so the two tracks can have very different gains without the louder one swamping the fade.

### The next track's disk is woken first

An external drive that spun down during a long track takes a few seconds to answer the next track's first read, and the [network pre-load](#decoding--output) only covers network paths. Thirty seconds before the next track is prepared (that is, 30 s plus the crossfade or the AutoMix lead before the end), the decoder sends `AnalyticsMsg::WakeNext`; the analytics task asks the queue for the next track as the prefetch will, and a thread of its own ([`next_track::wake`](../../src-tauri/crates/app/src/audio/next_track.rs)) reads the first 4 MiB of that file into nothing ([`stream::wake`](../../src-tauri/crates/core/src/playback/stream/mod.rs)). The disk is awake when the decoder opens it, and the head of the file is in the OS cache. Nothing is kept in memory, the cap of the pre-load is not involved, and on an SSD the cost is one 4 MiB read. A share track is left to its own prewarm, and a guest's track that WaveSync plays next has nothing local to wake. A seek or a new track sends it again; a sleep timer due before the end does not. One read at a time: a wake asked for while another reads (a disk that does not answer holds it) is dropped. A track that autoplay adds to the end of the queue is added when the prefetch asks for it, after the wake, and is not woken: adding it 30 s earlier would change the queue the user sees. A wake that took a second or more is logged at `info`.

Reading whole files ahead for every disk was the other way: up to 512 MiB of memory and a full read per track, on an SSD for nothing, when what the drive needs is to be woken, not read.

## Multichannel

[`playback/channels.rs`](../../src-tauri/crates/core/src/playback/channels.rs). A [`ChannelMixer`](../../src-tauri/crates/core/src/playback/channels.rs) is the list of gains from the source's layout to the output's, worked out on the decoder thread when a track's first packet arrives and kept until either changes ([layouts](../architecture/audio.md#channel-layouts)).

| Case                                 | What happens                                                                                                                                                 |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Same layout                          | Copied, bit for bit. 5.1 side on 5.1 back is routed at unity too: one surround pair on each end is the same speakers, whichever word the file or driver uses. |
| Channel the output has               | Routed to it at unity, by name.                                                                                                                              |
| Mono                                 | The front pair at full level, as on a stereo output.                                                                                                         |
| Fewer channels than the output       | The rest stay silent. There is no upmix. A 5.1 on 7.1 keeps each pair on the speakers of its own name.                                                       |
| 7.1 on 5.1                           | The side and back of each side share the surround at −3 dB each, which keeps their combined power.                                                           |
| Centre with no centre speaker        | The front pair at −3 dB each.                                                                                                                                |
| Surround with no surround speaker    | The front on its own side at −3 dB.                                                                                                                          |
| Rear centre                          | The nearest pair (back, side, then front) at −3 dB each.                                                                                                     |
| Anything on mono                     | ITU-R BS.775: 0.707 L, 0.707 R, 1.0 C, 0.5 for each surround.                                                                                                |
| LFE with no LFE                      | Dropped, as BS.775 says.                                                                                                                                     |
| Past 7.1, no name                    | Folded alternately left and right, so no channel is lost.                                                                                                    |

**Measured end to end** on a Linux desktop, the whole app playing into temporary PipeWire sinks of 8, 6, 4 and 2 channels and the sink's monitor analysed: 7.1 FLAC, Opus and Vorbis, 5.1 back and side, stereo, each channel on its own speaker, a 7.1 on 5.1 at −3 dB per surround source, a 5.1 on quad and on stereo at BS.775's relative levels, nothing from the LFE. On Windows, a 7.1 headset endpoint in shared mode, whose driver folds to two channels ahead of the capture point: each channel lands on its side, and balance, width and mono do what is written below. Not measured on a real surround amplifier, on WASAPI exclusive or ALSA `hw:` at more than two channels, nor on macOS: the settings card's [test tone](#output-test-tone) is how to check a room.

**A fold never clips.** When the gains into one output channel add up past one, the whole mixer is scaled so that the heaviest channel sums to one: 5.1 on stereo plays 7.7 dB lower than its Lo/Ro, 7.1 on stereo 9.9 dB, 7.1 on 5.1 3 dB. The balance of the mix stays BS.775's, and a hot master no longer meets the final clamp as hard clipping. ReplayGain is worked out on the source's channels and does not know about any of this. This is the same bargain as [widening](#balance-and-stereo-width): quieter, never distorted.

**What each decoder delivers**, measured with a file carrying one frequency per channel (FFmpeg-encoded, except the DSD ones):

| Format      | Layout reported                               | Order delivered                                                      |
| ----------- | --------------------------------------------- | -------------------------------------------------------------------- |
| WAV         | The file's mask, the count's without one      | WAVE, a 5.1 side told from a 5.1 back                                |
| FLAC        | By count (the format's own table)             | WAVE. Up to 8 channels, 6.1 with a rear centre.                      |
| ALAC        | By count (symphonia's table for each)         | WAVE order for its layouts: 8 channels are 7.1 _wide_, in symphonia. |
| Vorbis      | By count (the format's own table)             | WAVE, reordered by symphonia from Vorbis order.                      |
| Opus        | By family: 1 is positioned, 255 discrete      | WAVE: our decoder permutes the family 1 table (see below).           |
| DSF         | By type, a 3.1 told from a quad               | WAVE for every type                                                  |
| DFF         | By identifier, in the order of the file       | The file's, which the mixer reads by name                            |
| AAC         | By configuration or PCE, discrete if unnamed  | WAVE, sorted by `rusty_aac` from AAC element order (see below).      |

A DSD 5.0 or 5.1 on a 7.1 output keeps its surrounds on the back pair at unity, with no LFE made up for the 5.0 and the side pair silent: the [DSD mapping](../architecture/invariants.md#a-channel-is-a-speaker-not-a-number) lists every DSF type and DFF identifier, and synthetic files with one tone per channel check it through the playback path.

**DoP is not mixed.** A multichannel DSD track on DoP keeps the file's channels in the file's order, as DoP has to: a DSF is in WAVE order, and the output is opened with the same count and a WAVE mask. On a raw ALSA device whose map differs, that is a known limit.

## Opus (#581)

symphonia reads Opus containers perfectly well — `symphonia-format-ogg`
ships a complete Opus mapper, so tags and durations were already right
— but it ships no Opus decoder, and `symphonia-codec-opus` does not
exist. So [`audio_format::opus`](../../src-tauri/crates/core/src/audio_format/opus.rs)
implements one over **libopus 1.6.1**, vendored and built statically by
[`opusic-sys`](https://crates.io/crates/opusic-sys).

**Why a C binding.** Two pure-Rust decoders were measured against a
libopus reference rather than assessed from their READMEs. `libopus-rs`
covers CELT only and refuses honestly outside that range — too narrow
to ship, but it fails loudly. `opus-rs` decodes everything and **never
returns an error**, including on the files it gets wrong: a 48 kb/s
stereo file that is 94 % CELT and 6 % hybrid scores 30 dB. Silent audio
corruption with nothing for the player to catch.

**Static on every platform**, which is a packaging decision rather than
a technical one: the Linux packages repackage the release binary rather
than building from source, so a system libopus would mean a runtime
dependency added to three packaging manifests and a library bundled
into the AppImage, to gain nothing. The cost is `cmake` at build time. It is
installed explicitly by the five Linux workflows and listed in
[CONTRIBUTING](../CONTRIBUTING.md); on the Windows and macOS runners it
comes with the image. The one place it is taken on trust is the Flatpak
SDK — **no CI job builds that manifest**, so a Flathub build is the
first thing that would ever say otherwise.

**Surround is put in order here.** Mapping family 1 lays its channels out in Vorbis order (front left, centre, front right, surrounds, LFE last), and the decoder used to hand them over as discrete channels, in that order, which the rest of the pipeline read as WAVE: on a 5.1 file the centre played from the front right speaker, the front right from the centre, the LFE from a surround. libopus writes output channel `i` from table entry `i`, so `decoder_order` permutes the table and the buffer comes out in WAVE order, named by `channel_layout`. Family 255 stays discrete, which is what it says. BS.1770 loudness now also weighs an Opus file's surrounds and leaves out its LFE.

**The pre-skip is ours to drop, and that is not obvious.** Every Opus
stream opens with encoder priming that must never be played. The Ogg
reader turns `OpusHead`'s pre-skip into `Track::delay` and hands each
packet a `trim_start` — which is exactly how the Vorbis decoder next
door disposes of its own priming — but the Opus packet parser in
`symphonia-format-ogg` 0.6.1 reports a discard of **zero** for every
packet, so that trim is always empty. Measured: a 3-second file decoded
to 144 312 frames instead of 144 000, the difference being precisely
the 312-frame priming. The decoder counts it itself, credits whatever
the reader did report against what is owed so a future upstream fix
cannot make it drop twice, and does **not** re-apply it after a seek,
where there is nothing to drop and doing so would eat real audio.

RFC 7845 also suggests decoding ~80 ms before a seek point and
discarding it so the decoder has converged. We deliberately do not:
that is audio the listener asked for, and the convergence artefact is
brief and bounded where the loss would not be.

`OpusHead`'s output gain is applied, by libopus itself — RFC 7845 says
a player SHOULD always apply it, because it is part of the file's
intended level rather than a ReplayGain-style suggestion.

**One registry for the whole app.** Playback, the analysis pass and the
scanner's probe each used to reach for `symphonia::default::get_codecs`.
They now share [`audio_format::opus::codecs`](../../src-tauri/crates/core/src/audio_format/opus.rs),
because those three have to agree on what this build can play — a
disagreement between them is what puts an unplayable track in a library.

## WavPack and Monkey's Audio

symphonia reads neither container and decodes neither codec, so both come
as a reader and a decoder of ours, registered in
[`audio_format::probe`](../../src-tauri/crates/core/src/audio_format/mod.rs)
and [`codecs`](../../src-tauri/crates/core/src/audio_format/opus.rs) for the
three places that open a stream. Both are for files on this disk for now: a
scan of a [WebDAV or SMB share](library.md#network-shares) does not offer them.

**Chosen on a measure, not on a README.** Each candidate decoded a corpus
the reference encoders made (music-like signals, 8 / 16 / 24 / 32-bit integer
and 32-bit float, mono to 7.1, 44.1 to 192 kHz, every compression level), and
its output was compared byte for byte with `wvunpack` 5.9.0 or `mac` 13.45:

| Crate                             | Files | Bit-exact | Stops or refuses | Wrong audio, reporting success |
| --------------------------------- | ----- | --------- | ---------------- | ------------------------------ |
| `symphonia-codec-wavpack` 0.1.1   | 84    | 38        | 40               | 6                              |
| `wavicle` 0.1.0, as the crate is  | 84    | 60        | 24               | 0                              |
| `wavicle` 0.1.0, as used here     | 84    | 84        | 0                | 0                              |
| `ape-decoder` 0.3.2, as used here | 68    | 60        | 8                | 0                              |

The first crate's six are 32-bit files with the low 8 bits of most samples
wrong; its forty stops are a false end of stream, on every stereo file above
the default setting among others. To measure a new version the same way, [`examples/format_conformance.rs`](../../src-tauri/crates/core/examples/format_conformance.rs)
writes what the decoder outputs. Both crates are pinned exactly for that
reason, and neither is behind a feature: they are pure Rust, so a build that
leaves out libopus has no reason to leave them out as well.

`wavicle` 0.2.0 was measured that way before it replaced 0.1.0, on a new
corpus from `wavpack` 5.9.0: 13 sample formats (8, 16, 24 and 32-bit integer,
32-bit float, mono to 7.1) at six settings from `-f` to `-hh -x6`, plus one
hybrid format at the same six. Both versions, as used here, decoded the 78
lossless files byte for byte like `wvunpack`, and both refused the 6 hybrid
ones. At 44 seeks a file, every seek landed on the same samples as a full
decode.

**What each refuses.** A local file in these families stays out of the library,
through [`is_scannable_audio`](../../src-tauri/crates/core/src/scanner/extract/mod.rs),
which only ever judges a path on this disk, and fails cleanly when opened directly:

- Hybrid WavPack, with or without its `.wvc`: lossy without it, so it never
  gets the chance to pass for lossless. A hybrid file with its correction
  file beside it is refused too, since `wavicle` reads neither half.
- WavPack holding DSD, and WavPack older than 4.0.
- Monkey's Audio at 32 bits with more than one channel. `ape-decoder` keeps
  its first-order filter's output in 32 bits where the reference uses 64, so
  frames fail their CRC from the first loud passage on. 32-bit mono is fine.
- Floating-point Monkey's Audio (marker `MACF`). The samples sit behind a bit
  transform the crate leaves to its caller, and its CRC runs before that
  transform: it would report success on noise.
- Monkey's Audio older than format 3950 (2002).

`wavicle` itself stops at stereo and at 16 bits, for reasons that have nothing
to do with how the samples decode. A multichannel stream is a run of ordinary
mono and stereo blocks, refused only on seeing a channel count above two, and
the stored width takes no part in decoding. So
[`decodable_block`](../../src-tauri/crates/core/src/audio_format/wavpack.rs)
hands it a copy with that sub-block renamed or the width field raised; the
table's 84 includes those 24 files.

**Monkey's Audio decodes ahead of the packets.** A frame only decodes whole,
from its start, and frames are long: 73 728 samples up to High, 294 912 at
Extra High and 1 179 648 at Insane, 27 s of audio at 44.1 kHz. The output ring
holds a second of stereo at 48 kHz, half that at 96 kHz, so decoding a frame
when it comes due stops the sound on a file that decodes far faster than real
time. [`ApeReader`](../../src-tauri/crates/core/src/audio_format/ape.rs) keeps
a worker thread on the frame after the one playing and cuts decoded frames
into packets of 4 096 samples of PCM, and `ApeDecoder` only unpacks those. A
seek abandons the worker rather than wait out a frame nobody wants any more.
Measured on a 12-thread desktop while other builds ran:

| File, Insane unless noted | Speed | One frame | Longest wait, played at real time |
| ------------------------- | ----- | --------- | --------------------------------- |
| 16-bit, 44.1 kHz, stereo  | 21×   | 1.5 s     | 9 ms                              |
| Same, at Extra High       | 54×   | 0.2 s     | 17 ms                             |
| 24-bit, 96 kHz, stereo    | 7.7×  | 2.0 s     | 51 ms                             |
| Same, at Extra High       | 24×   | 0.2 s     | 325 ms                            |
| 24-bit, 192 kHz, stereo   | 6.3×  | 1.6 s     | 33 ms                             |
| 16-bit, 48 kHz, 7.1       | 7.5×  | 3.8 s     | 31 ms                             |

A seek's first audio takes one frame's decode, two near a frame's end (below), and
nothing inside the frame already decoded. WavPack blocks are short and fast: 40 to 1 000 times
real time, a few milliseconds a block.

**A seek does not land on the last moments of a frame alone.** Frame by frame, the
worker is always a frame ahead, but a seek puts it behind: what is left of the
landing frame plays, then the output runs dry while the next one decodes, and a
few milliseconds of audio between two silences sound like a click. Measured 20 ms
before a frame's end at 96 kHz, on a device with a 270 ms ring: 13 to 33 ms of
silence up to High, 73 to 83 ms at Extra High, 253 ms at Insane, and up to 73 ms
with WavPack, whose blocks decode on the decoder thread. So a landing in the last
quarter of a Monkey's Audio frame waits for the next frame before handing out any
audio, which makes the seek's own silence longer and takes that wait out of the
middle of the sound, and a WavPack landing with less than 250 ms left of its block
takes the next blocks along in the same packet.

**A file cut short ends where it ends.** A download or a copy that stopped early
still announces its whole length, in Monkey's Audio's header and seek table as in
WavPack's first block. What is missing is not damage to skip over: both readers
work out what the file really holds, the Monkey's Audio one from the seek table and
the WavPack one from the last block in the file's tail, and declare that length, so
the track ends with its last whole frame or packet and the queue moves on. The
WavPack reader looks for that block in the last 2 MiB of the file: when it finds
none there, behind a large tag for one, the length the header announces stands. A frame
damaged in the middle of a whole file is still skipped and what follows still plays.
A seek into the missing part lands on the end at once, decoding nothing. The scanner
and files played directly take their length from there too
([`held_duration_ms`](../../src-tauri/crates/core/src/audio_format/mod.rs)), since
lofty repeats the header, and the analysis measures what the file holds. A file cut
inside its first frame or packet plays nothing, and is refused like a broken one.

**A run of damaged frames does not hold the commands up.** `decode_next` hands back
after 64 skipped packets or 25 ms of skipping, whichever comes first, so Pause, Stop
and the next track are served between two failures. A failure takes as long as the
frame takes to decode, and that one frame cannot be interrupted, so a command can
still wait for it. Measured in the app on whole files with a long run of frames damaged at their ends, Pause, Stop and the next track took 9 to 45 ms at Normal, 4 to 113 ms at Extra High and 33 to 714 ms at Insane, where it was 0.5 to 0.8 s, 3 to 5.7 s and 9 to 11 s when only the count bounded them.

**Seeks land on the exact sample.** Both readers answer `actual_ts ==
required_ts`, WavPack by carrying the head of its block as `trim_start` and
Monkey's Audio by starting its cursor inside the frame, so a seek plays nothing
from before the point asked for. Measured at 44 targets on each of 144 files
against a full decode. There is no priming to remove and the sample count is
in the header, so a track ends where it ends. Gapless has one cost at Insane: the
next track's first frame starts decoding when it is opened, shortly before the
current one runs out, and the join stays clean as long as that decode takes less
than what the output ring still holds plus that half second. That holds at 44.1
kHz (0.8 s on an idle core) and can leave a short gap on a hi-res Insane album.

**The first seek into a WavPack file walks its block headers** up to the
target, and remembers them. The format has no index.

**Tags** are APEv2 on both, written through the concrete file by
[`patch_file`](../../src-tauri/crates/app/src/commands/edit/patch.rs) like any
other container, so a field no reader models survives, and both keep their tag
after the audio, so the audio's bytes are not touched. ReplayGain is read from
that tag by the scanner's usual path, whatever the case of its keys. Three things
lofty gets wrong on APEv2 are handled on our side, each with its reason in the
code: it removes 32 bytes of audio when it replaces a tag with no header, the
kind Monkey's Audio writes
([`tagio::ape`](../../src-tauri/crates/core/src/tagio/ape.rs)), and its generic tag
holds neither a rating nor the pictures, so
[`read_tagged_file`](../../src-tauri/crates/core/src/scanner/extract/mod.rs) adds
them from the concrete one and a rating is written there. It also reports 0
channels for a multichannel WavPack file, which the scanner asks the decoder
about instead.

**A debug build plays these too.** Both crates are optimised in the `dev`
profile (`src-tauri/Cargo.toml`): unoptimised, one Insane frame takes 55 s.
`ape-decoder` has overflow checks off there, as in a release build, because its
neural filter relies on 32-bit wrap-around the way the C++ reference does.

**A frame being decoded cannot be interrupted.** Skipping to the next track
while the first frame of an Insane file is decoding waits for that frame, one
or two seconds at most. Once a track is playing the worker is ahead, so this
only shows right after a load or a seek. The first packet of a track waits for
the same frame, so it is also how long an Insane file takes to start.

## AAC beyond symphonia

symphonia's AAC decoder covers AAC-LC, mono or stereo, with a plain channel configuration, and refuses the rest when it is opened: more than two channels ("aac too complex"), a program config element, explicit SBR, Main, LTP, LD, ELD. lofty reads the tags of all of those, so such a file entered the library and failed the first time it was played; the analysis failed with it. [`audio_format::aac`](../../src-tauri/crates/core/src/audio_format/aac.rs) replaces symphonia's entry in the [one registry](../architecture/invariants.md#one-codec-registry-for-the-whole-app), asks symphonia first and hands what it refuses to [`rusty_aac`](https://crates.io/crates/rusty_aac), pure Rust and Apache-2.0, pinned to one release. A stereo AAC file decodes exactly as it did. Two more cases go to `rusty_aac`: SBR declared the backward-compatible way (object type 2 plus a sync extension), which symphonia does not read and plays without its upper band (−3 dB and 23 dB against FFmpeg on two ISO streams, 129.7 and 133.8 dB through `rusty_aac`), and syntax symphonia refuses at a packet rather than at the open (a coupling channel, a program config element inside a stereo stream).

**Chosen by measure, not by README.** Every candidate decoded the same packets, out of symphonia's demuxer, against FFmpeg and against the reference PCM of FFmpeg's FATE suite: 22 files from FFmpeg's encoder and Media Foundation, mono to 7.1, then the ISO/IEC 14496-26 streams.

| Decoder | Licence | Result |
| --- | --- | --- |
| `rusty_aac` | Apache-2.0 | ≥ 120 dB against FFmpeg on every stream it takes here, ≤ 2 LSB of 20 reference PCMs, all multichannel ones included; speakers in the right place, checked by giving each channel its own tone |
| `syom` | MIT | AAC-LC right at 130 dB; every HE-AAC stream fails, Main and LTP refused |
| `filmcraft-aac` | MIT or Apache-2.0 | LC only, HE-AAC decoded as its core at half the rate without an error |
| FAAD2, through a binding from 2020 | GPL-2.0-or-later | Drops the first frame, loses the centre of 3.1 (−2.9 dB), upmixes mono |
| FDK AAC and its ports | FDK licence | Not measured: FFmpeg treats that licence as incompatible with the GPL |

Two readings of those numbers would mislead. FAAD2 and `filmcraft-aac` score 21-39 dB against FFmpeg on a file with PNS and 132 dB or better without it: PNS is noise a decoder invents, so it says nothing about either. The same goes for a seek: on a file with PNS, what follows reads about 30 dB against the uninterrupted decode, and on one without, it is identical from 4 096 frames on.

**Which release those numbers are of.** 2.0.1. The pinned one, 2.3.1, was compared with it on 26 streams (LC, LD, ELD and SBR, mono to 7.1): the same bits on every one, and at least 135.9 dB against FFmpeg on the 22 where that comparison means something (one is silent, three carry made-up SBR data). They part only after a missing packet, where the windows of two frames no longer match: since 2.1.6 each frame keeps its own window, as ISO/IEC 14496-3 has it, where FFmpeg makes one slope of the two.

**Damaged input.** 41 616 corrupted packets and 200 000 random configurations, overflow checks on: no panic, no non-finite sample. A damaged packet can yield a very large sample, which the decoder thread's final clamp is for. Damaged HE-AAC can also yield a NaN, which that clamp lets through: 3 of 120 damaged copies of streams with made-up SBR data held two to four such frames, on 2.0.1 and 2.3.1 alike.

**Speakers.** `rusty_aac` outputs channels sorted by their bit in the channel mask, the order a positional layout means, and [`speakers`](../../src-tauri/crates/core/src/audio_format/aac.rs) reads that mask from the crate's layout tables, or from the first packet when an ADTS stream keeps its layout in-band. FFmpeg's encoder writes a program config element for a layout with no channel configuration, and for some of them (3.1, 4.1, 5.1 with side surrounds, 6.1, 7.1 wide) that element files the LFE as a side channel, so nothing in the stream can name the speakers. Those stay discrete, in the order they were encoded.

**Not covered:**

- **xHE-AAC** (USAC). A separate codec, and no candidate decodes it. The registry refuses it, and [the scanner does not list it](library.md#scanning).
- **A stream declaring plain stereo AAC-LC, with SBR that nothing declares,** stays on symphonia, which plays its core at half the rate: a 48 kHz file comes out at 24 kHz, without its upper band. Seeing it takes decoding. Fixing that means replacing symphonia's decoder for every AAC file, which is a measure of its own.
- **FFmpeg's unnamed layouts downstream of the decoder.** Discrete channels get the usual layout for their count: right for 5.1 with side surrounds and 7.1 wide, wrong for 3.1, 4.1 and 6.1, whose LFE or back centre then folds to one side of a stereo output. The analysis weighs the LFE of all of them like any other channel.
- **The low-delay SBR of AAC-ELD.** `rusty_aac` decodes the core and plays it at the core's rate, without an error.
- **Main or LTP in ADTS.** symphonia's reader drops the header's profile, so the decoder assumes LC: 269 and 111 failed packets on two files remuxed from the ISO streams. Neither is a file an encoder writes by default; the same streams in MP4 decode right.

## ReplayGain

Off by default; the switch lives in Settings → Audio → Volume and persists in `profile_setting['audio.replaygain']`.

**Two sources, one scale.** The gain comes from the file's own tags when it has them and from our analysis pass otherwise — [`TrackGain::prefer_tag`](../../src-tauri/crates/core/src/playback/replay_gain.rs). The scanner reads `REPLAYGAIN_TRACK_GAIN` / `_TRACK_PEAK` / `_ALBUM_GAIN` / `_ALBUM_PEAK` and the Opus/Vorbis `R128_*` pair through [`scanner::replay_gain`](../../src-tauri/crates/core/src/scanner/replay_gain.rs) into four columns on `track`, refreshed on every (re)scan. An `R128_*` value is a Q7.8 integer of 1/256 LU referenced to −23 LUFS; it is converted to dB against −18 LUFS on the way in, so everything downstream — tags, `R128`, our own measurement — is on the ReplayGain 2.0 scale. Where both exist the textual tag wins, since it is already on that scale and is what other players will use on the same file. Each field falls back independently: a tagger that wrote a gain but no peak still gets clipping prevention from our analysis.

**Opus, since the decoder landed (#581)**: the stream header also carries an `output gain` that RFC 7845 requires a decoder to apply, and until there was a decoder there was nowhere to apply it — so a file with a non-zero header gain was simply declared unsupported, and got no gain from us at all rather than a doubly-applied one.

That is no longer the shape of it. The header gain is applied inside libopus, by the decoder, as part of producing the samples; `R128_TRACK_GAIN` is defined relative to those samples, so the scanner's tag rides on top of it rather than competing with it. A file with a non-zero header gain is handled now, not excluded. Taggers still overwhelmingly leave the header at 0 and write the tag, which remains the common case.

**Track gain or album gain** (#587, `profile_setting['audio.replaygain_mode']`).
Track gain levels every track against every other one, which is what
you want when a song comes up shuffled between two unrelated things. On
a record mastered as a whole it is the wrong answer: the hushed
interlude gets pushed up to meet the single, flattening exactly what
the mastering engineer put there. Album gain applies one gain across
the whole record instead.

Which is right depends on **why** the track is playing, and that was
already known where the gain is applied — `queue_item.source_type`
travels all the way to the decoder. So the default is `auto`: album
gain while a record plays through, track gain otherwise, with no
setting for the listener to manage. Shuffle-by-album counts as a record
playing through, since that is precisely what it produces. `track` and
`album` force the choice.

**A session a generator built out of whole records counts too** (#647),
and it needed a third input to say so. An album-mode Mood Radio is
enqueued as `'radio'` and an album-mode Daily Mix plays as
`'playlist'`, because each `source_type` value already means something
to `play_event` and neither may claim to be `'album'` — so a session
playing records in disc order looked exactly like a shuffled playlist
and got track gain. A per-queue `queue.album_ordered` flag is written
by `fill_queue` on **every** replacement, true or false, and mirrored
into `SharedPlayback` next to the shuffle grouping, where
`listening_to` reads it as the third input. Each generator supplies it
differently: Mood Radio answers with the session
(`start_mood_radio` returns `{ trackIds, albumOrdered }`), while a
Daily Mix outlives its own generation, so the generator records
`album_mode` in the playlist's `smart_rules` and the play path reads it
back weeks later. Both describe **what was produced**, not what was
asked for: album mode is a preference and both generators fall back to
individual tracks when no record qualifies. Shuffle still answers
first, so a session of records taken apart track by track is not one
any more — and a `'manual'` row never reads as a record whatever the
session is, because "Play next" wedges a hand-picked track into
whatever is running and it is not part of the record it landed beside.

**The clipping cap switches with the gain**, and this is the part that
is easy to get wrong. In album mode it caps by the **album** peak,
which is the same number for every track on the record, so the cap is
uniform. Capping each track by its own peak would pull tracks down
according to their own loudest sample — re-introducing exactly the
per-track variation album mode exists to remove.

Album numbers are tag-only: our analysis pass measures one track at a
time and has no notion of a record, so a file gets album gain when a
tagger wrote `REPLAYGAIN_ALBUM_GAIN` into it and otherwise falls back
to its track gain — album mode would otherwise do nothing at all on a
half-tagged library. The peak falls back with it, which is a deliberate
trade the other way: an uneven cap is cosmetic, and the cap only ever
binds where the alternative is audible clipping.

**Three knobs on top of the switch** (`player_set_replaygain_options`, persisted per profile, clamped to ±15 dB on the way in and again on the way out of the database):

| Knob                                 | Why                                                                                                                                                                                                                                                                                                                                                                        |
| ------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Pre-amp**                          | −18 LUFS is quieter than most systems are set for, so a correctly-normalised library otherwise sounds like it lost volume the moment the switch goes on.                                                                                                                                                                                                                   |
| **Fallback gain**                    | Applied to tracks that have no gain from either source, so a half-tagged library doesn't jump every time playback crosses the line.                                                                                                                                                                                                                                        |
| **Clipping prevention** (default ON) | A boost on a track that already peaks near full scale pushes samples past 1.0, and the decoder's final clamp flattens every one of them into distortion. Knowing the peak, the gain is capped at `-20·log10(peak)` instead — the loudest sample lands exactly at full scale. It only ever lowers a gain, so a quiet-peaking track that measured loud is still turned down. |

**A peak we cannot vouch for** (#586). Clipping prevention is only as good as the peak it reads, and rows measured before the BS.1770 switch took theirs over a mono downmix — which under-reports an out-of-phase mix, so the cap derived from it is too generous and the boost it allows clips. Those rows are recognisable because they carry no `analysis_version`; `TrackGain::peak_unverified` marks them — and marks, more generally, any version that isn't the one this build knows, since a row left by a different generation is equally unaccounted for. The limiter then reads the value as a **lower bound** instead of a measurement: the headroom is capped at 0 dB, so no boost survives, while any attenuation the value asks for is still applied in full — a downmix already reading above full scale describes a master that clips harder still. The flag travels with the peak it belongs to, so a file carrying its own `REPLAYGAIN_TRACK_PEAK` clears it. Re-measuring the track is what lifts the restriction, and the library sweep now picks those rows up on its own — the ones _older_ than the current version, at least: a profile carried back from a newer build holds measurements this one has no better replacement for, so the sweep leaves them alone while the limiter still declines to boost them.

The total is bounded to [−30, +12] dB regardless, which is what stands between a corrupt tag that got past the parser and a pair of speakers.

The scalar is recomputed **per decoded buffer** rather than baked into the stream at load time, so moving the pre-amp is audible immediately instead of at the next track. One `powf` per buffer, on the decoder thread — never in the cpal callback.

**A music video takes the same gain** ([`SharedPlayback::clip_gain`](../../src-tauri/crates/app/src/audio/state.rs)). The clip plays in the webview, outside the engine, so nothing above reaches it: on its own it played at the slider alone, and switching from a track ReplayGain turned down to its clip made it jump by that whole attenuation. `get_clip_gain` hands the frontend the factor the engine puts on that track besides the slider — the decoder's own `replay_gain_linear` (the one formula, mode, pre-amp, fallback and clipping prevention included) times the normalization — and the element multiplies its volume by it ([UI → Music videos](ui.md#music-videos)). The clip of the track the engine is on takes the gain of that load, under its own listening context, so a server track or a file opened without importing it gets what its stream gets; the clip of another track takes that track's library gain as one track on its own, and a server row none, like the engine. The four ReplayGain and normalization commands emit `player:loudness-changed` once applied (the two switches also store their atomic directly, as the volume does, so the answer read at the event is already the new one), and the clip asks again.

## Equalizer

[`audio/eq.rs`](../../src-tauri/crates/app/src/audio/eq.rs): six peaking biquads in series (60 / 150 / 400 / 1000 / 2400 / 15 000 Hz, Q 0.707, ±12 dB per band, RBJ cookbook), on the decoder thread next to ReplayGain. Gains are atomics the sliders write; the coefficients are recomputed on the decoder thread when a band moves or the sample rate changes. Off, the stage is skipped entirely. This is the equalizer everyone gets; the [advanced one](#advanced-equalizer) takes its place while its own switch is on.

**Headroom.** A boost raises a loud master past full scale, and the decoder's last stage clamps the signal to ±1.0, so +12 dB of bass used to be heard as hard clipping. The chain is now preceded by an automatic preamp equal to the peak of its own response, measured on the cascade (1 024 log-spaced points from 20 Hz to 20 kHz, plus each band's centre) rather than taken from the largest slider: adjacent bands overlap and their boosts add up, so the Bass booster preset (+6 / +5 / +3 dB) peaks near +8 dB. A boosting setting also takes 1 dB more for transients: the response peak bounds a steady signal, and a sharp full-scale pattern through +12 dB at 15 kHz overshoots it by 0.9 dB (measured). The strict bound, the sum of the impulse response, would cost every boosting setting 2 to 4 dB more for patterns music does not contain, so the margin covers the measured worst case and the final clamp stays the backstop. Bass booster thus plays about 9 dB lower. A setting that only cuts, or a flat one, keeps a preamp of exactly 1.0. The preamp drops at once when a setting asks for more attenuation, since the new boost acts from the next sample, and comes back up over one buffer when less is needed, so a slider moved during playback never clips and never clicks. Recomputing the response costs about 60 µs (release build), once per change, on the decoder thread. The cost is that a boosting setting plays quieter than before; that is the level at which it no longer distorts.

### Advanced equalizer

A switch in the same card (Settings → Playback → Equaliser, **Advanced equaliser**, `profile_setting['audio.eq_advanced']`, default OFF) puts parametric filters in the place of the six bands. The two settings are kept apart and never summed: turning the switch off gives back the six bands as they were left, and while it is off the signal goes through them exactly as before the advanced equalizer existed (compared bit for bit with the previous code over every preset, four rates and four channel counts). The equalizer's main switch cuts both, so the advanced switch can be set while it is off and is heard once it is on.

**What a setting is** ([`waveflow_core::parametric_eq`](../../src-tauri/crates/core/src/parametric_eq/mod.rs), saved whole as JSON in `profile_setting['audio.eq_parametric']`): a preamp, automatic or set by hand (−40 to +12 dB), and up to 32 filters, each with a type (peaking, low shelf, high shelf), a frequency (10 Hz to 24 kHz), a gain (±30 dB), a Q (0.1 to 30) and a switch of its own. 32 is one more than the widest graphic layout (31 bands) and three times what a published headphone correction holds. Every setting that comes in, from the screen, the database or a file, goes through `ParametricEq::sanitized`: values are brought into their bounds and one that is not a number is replaced.

**The chain** ([`parametric_eq::chain`](../../src-tauri/crates/core/src/parametric_eq/chain.rs)). RBJ biquads in series, in `f64`: at 192 kHz the poles of a 20 Hz filter are so close to 1 that `f32` coefficients miss its response by up to 12 dB. The tests hold each type to its analog prototype, measured on tones at 44.1, 96 and 192 kHz. A filter at or over the Nyquist frequency becomes the limit of the one just under it: nothing for a bell or a high shelf, the whole gain for a low shelf. Each channel has its own memory, whatever their number. The automatic preamp follows the rule of the six bands (the peak of the response plus 1 dB, and nothing for a setting that boosts nothing). That peak is searched for, not only sampled: a shelf of high Q rings beside its own frequency (a low shelf at 1 kHz, +12 dB, Q 30 reaches 39 dB at 708 Hz), so the sweep also goes over the poles and zeros of every filter, on the axis of the analog prototype, where a filter next to the Nyquist frequency is no narrower than another, and each crest is followed to its top. It comes within 0.01 dB of a sweep a hundred times finer (20,000 random settings), and the curve on screen goes through the same crests. The response itself is written on the half angle, from whichever end of the band is nearer, since its terms cancel at both. The 1 dB of margin covers a bell on any pattern; a high shelf set low can still take a full-scale square wave 4.5 dB over full scale, which only the final clamp catches. With a preamp set by hand, the card says by how much the chain can exceed full scale, and the clamp stays.

**Changing it during playback.** The setting has no fixed size, so it is not made of atomics: `EqShared` holds an `Arc` behind a mutex, and a version number. The decoder thread reads the version once per buffer and only when it moved takes the lock, with `try_lock`: a setting being replaced at that instant is picked up by the next buffer. The new chain is then faded in over 20 ms beside the old one, starting from what the old one remembers for the filters they share and for one moved a little (up to an octave and twice the Q); a filter sent further starts from silence, since what it held at 10 kHz rang at over ten times full scale at 30 Hz (measured). What is taken over is brought to the level the filter is now given at its own frequency, the preamp and the filters before it included, but never made louder by more than the preamp was: what a filter remembers may come from beside its frequency, where a narrow cut taken out before it did nothing (with −30 dB, Q 30 at 30 Hz taken out from before a bell of +12 dB, a tone of 0.3 at 50 Hz came out at 1.51 instead of 0.31). Left as it was, a second bell of +12 dB at 30 Hz, which takes the automatic preamp from −13 to −25 dB, let a tone at 0.9 out at 1.24. Clearing the memory behind every filter that changed is worse than leaving it (on random pairs, one drag step of a filter then overshoots by 3.9 instead of 1.7 in the worst hundredth, for narrow filters in the bass; rescaled, 1.4), since a drag would empty the next filters every 20 ms. That holds for a filter moved, added or removed, for a file imported, and for going from one equalizer to the other or cutting the advanced one with the main switch. A setting that arrives during a fade waits for its end, and only the last of several is taken. On an output's new rate or channel count the filters are designed again.

**Cost**, release build on a desktop CPU, as a share of one core for real-time playback: 10 filters take 0.13 % at 44.1 kHz stereo and 32 take 0.5 % (the six bands: 0.09 %); the worst case, 32 filters on 8 channels at 192 kHz, takes 9 %. Designing 32 filters and finding their peak takes 0.1 to 0.25 ms, once per change.

**Files** ([`parametric_eq::text`](../../src-tauri/crates/core/src/parametric_eq/text.rs)). Import reads the text format of Equalizer APO, which AutoEQ publishes in, and export writes it with the preamp in force spelled out. When that one is the automatic one, a comment on the last line says so (`# WaveFlow: automatic preamp -61.0 dB`), which other programs pass over: read back here, the preamp is automatic again as long as the `Preamp` line still has that value, even when it is lower than one set by hand can go. A file is hostile input: at most 256 KiB are read, 32 filters kept, and every number is checked against the bounds of the setting — no exponent, no `inf`, no `nan`, a point or a comma before the decimals. In a frequency in Hz, exactly three digits after the only separator are thousands, as Equalizer APO has it: `Fc 10.000 Hz` and `Fc 10,000 Hz` are both 10 kHz, while `1.250 kHz` is 1,250 Hz. A value can go without its unit, but one in another unit refuses its line (`Fc 100 MHz` is not 100 Hz, nor `Gain 3 %` 3 dB). `PK`, `LSC`, `HSC`, `LS` and `HS` lines are read, the last two brought from the corner of the shelf to its middle, with a Q, a slope or, for a bell, a bandwidth. An `OFF` filter is imported switched off. **A line that is not used is counted, and the first 20 are shown with their reason** (an ellipsis stands for the rest): a type WaveFlow has no filter for (band-pass, notch, `GraphicEQ`, `Include`…), a filter under a `Channel`, `Device`, `Stage` or `If` that restricts it (a choice made under an `If` still counts after its `EndIf`), a value out of bounds or in an unknown unit, one filter too many, a line that cannot be read. Several `Preamp` lines add up; when one of them cannot be used the others are left out with it, counted and shown as such, since part of a preamp is another preamp. A file with no usable `Preamp` gets the automatic one, and a file with no usable filter changes nothing (`ShownKind::EqFileNoFilter`). An import replaces the filters, with an undo.

**What is saved and what plays.** Every command of the equalizer, six bands included, holds the lock all the audio settings share (`SETTING_TURN`, [below](#how-an-audio-setting-is-saved)) from its row to the engine, so of two changes at once the one saved last is the one heard. A change knows its profile before it waits for that lock: the id the page sends with it, or that of the profile active as it is asked for. If another profile is active when its turn comes it fails with `ProfileChanged`, and neither the rows nor the sound of that profile change; the id alone is kept over the wait, since a switch waits for the leases of the profile it leaves. On the frontend, the Settings card and the player bar's panel change it through the same store and the same lanes (`EQUALIZER_CHANGES` in [`settingSources.ts`](../../src/lib/settingSources.ts)), so a pick in the panel waits behind a write of the editor instead of racing it.

**On screen** ([`ParametricEqEditor`](../../src/components/views/settings/ParametricEqEditor.tsx)). The response is drawn by the backend (`player_eq_response`), from the very design the decoder runs, so there is no second copy of the maths to disagree with. It is asked for again each time an output is opened (`player:audio-mode-changed`), since another rate makes other filters of the same setting. A filter is dragged on the curve or set by its fields, which the arrow keys step: everything the curve does, the keyboard does too. The curve leaves the preamp out; set by hand, the preamp is a dashed line, above which the sound can clip.

**Named settings.** Up to 50, in `profile_setting['audio.eq_profiles']`, saved from the editor and picked there or in the [player bar's panel](ui.md#player-bar-layout). A save replaces the setting of the same name only when the button said so; undoing a deletion never does, and says that the name is taken instead (`ShownKind::EqProfileNameTaken`). A settings reset leaves them alone, as it is the user's own work.

**Outputs.** Both equalizers run in shared and exclusive mode alike. A DSD track sent as DoP goes through neither: its samples are not PCM.

## Balance and stereo width

[`audio/stereo.rs`](../../src-tauri/crates/app/src/audio/stereo.rs): the stage that decides what each left / right pair of speakers gets, on the decoder thread right after the EQ and before the final clamp to ±1.0. Nothing of it runs in the cpal callback. Settings → Audio → Stereo image, two sliders with a button each (and a double-click on the slider) that puts them back on neutral; both are plain range inputs, so the arrows, Page Up / Down, Home and End move them from the keyboard, and each announces its value as text ("L 30 %", "Mono").

- **Surround.** Every pair of the output is balanced and widened alike, found by name in the [layout](../architecture/audio.md#channel-layouts): the room moves or narrows as a whole. What has no side (the centre, the LFE, a rear centre) stays where it is, and only takes the width's headroom so it keeps its level against the pairs.
- **Mono first.** The mono switch is folded here, before the balance: the frame becomes one signal, which the front pair plays and every other channel leaves silent. A stereo or mono track on a wider output is folded from the front pair alone; a surround track with BS.775's mono gains, LFE out, scaled so a full-scale frame stays in range. A plain average took 12 dB off a stereo track on a 7.1 output and played it out of the LFE. It used to be done by the output, after everything else, which made mono plus balance — the pair someone hearing on one side reaches for — erase a channel instead of moving the sound: a hard-right balance left the source's right channel alone, and the output then averaged it back over both speakers at half level. Folded first, the balance moves the folded signal. The output now applies only volume and normalisation, and the switch takes effect after the audio already queued (about a second), like the EQ.
- **Balance**, −100 % (left) to +100 % (right), `profile_setting['audio.balance']` (int, default 0). The far channel is attenuated by `cos(|b| · π/2)` — −3 dB at half travel, silence at the end stop — and the near one stays at unity. A constant-power pan law was set aside on purpose: normalised to unity at the centre it lifts the near side by up to 3 dB, which drives a full-scale master into the clamp. A balance control trims; it never boosts, so it cannot clip what it is given.
- **Width**, 0 % (mono) to 200 %, `profile_setting['audio.stereo_width']` (int, default 100). Done in mid/side: `M = (L + R) / 2`, `S = (L − R) / 2 × width`, then `L = M + S`, `R = M − S`. Since `|M| + |S|` is the larger of `|L|` and `|R|`, a width `w` above 100 % can raise a peak by up to `w` — +6 dB at 200 % — and a hard-panned part of a loud master clipped at the final clamp. Above 100 % the frame is scaled by `1 / w`, worked out from the width each frame is played at so a ramp keeps the bound too: widening plays quieter, as an EQ boost does, and never clips.
- **Neutral is no stage at all.** With mono off, balance 0 and width 100 % the buffer is not touched — the mid/side round trip is not bit-exact in floating point — so bit-perfect output is kept, exclusive mode included. Native DSD over DoP never goes through the stage (the words are not PCM); DSD converted to PCM does, like any other track.
- **Mono sources and outputs.** A track with a single channel is not widened at all, nor is anything once the mono switch has folded it: there is no side, and the `1 / w` headroom would only make it quieter. Below 100 % a frame with `L == R` comes out bit for bit anyway. The balance still acts on it, as a speaker balance. A single-channel output is never touched. During a crossfade the width is skipped only when both tracks are mono.
- **Changes ramp** linearly across one buffer, so a slider moved during playback does not click; a buffer with no whole frame in it (a resampler holding back a short packet) leaves the change for the next one rather than using it up. The first buffer of a track starts at the target, so a track opening with the balance hard to one side does not leak its first buffer through the other.
- **Saved, then applied**, [like every audio setting](#how-an-audio-setting-is-saved). `player_set_balance` / `player_set_stereo_width` write the row first and return its error; a refused value never reaches the engine and the card reads back what the engine still holds, unless a newer move of the same slider is still on its way. The engine is told through `AudioCmd::SetBalance` / `SetStereoWidth`, which the idle loop and the test tone take through `apply_setting` and a playing track through `drain_commands`. `restore_profile_audio_settings` puts both back at launch and on a profile switch, neutral when the row is missing. Both are in the settings registry, so the Audio header counts them and its reset puts them back.
- The audio-pipeline popover shows a `Balance` / `Stereo width` card while either is off neutral on an output with two channels or more, which also withholds the bit-perfect pill. The output test tone does not go through the balance or the width — it exists to check which channel is which — but it is folded when mono is on.

## Seek

`format.seek()` + `decoder.reset()` + `resampler.flush()`. The cpal callback enters `drain_silent` mode: it fades the old position out over 5 ms, then (since 70c1968) drains the rest of the ring in **one bulk `while consumer.pop()` pass** instead of one sample per output slot — total perceived gap on seek dropped from ~270 ms (one full ring at 44.1 kHz × 8 ch) to ~10-15 ms (one cpal callback period), and the new position fades in. Pause, resume, skip and stop get the same 5 ms fades, so none of them clicks ([audio / Micro-fades and the output latency](../architecture/audio.md#micro-fades-and-the-output-latency)).

**The position is what is heard.** The device holds audio of its own: tens of milliseconds wired, 150-250 ms over Bluetooth. Each output reports that latency, and `current_position_ms` takes what the device still holds off the clock, so the progress bar, the word-by-word lyrics, the resume point and the spectrum follow the speaker rather than what was handed to it. After a seek the position waits at its target while the old audio still in the device plays out. Over a pause the correction runs down as the device empties, so the position resumes from where the sound stopped.

After the drain, MP3 sources will emit a few `invalid main_data_begin, underflow` warnings from symphonia: the bit reservoir is invalidated by the seek and the codec recovers within 3-4 frames. Inherent to the format; not a bug.

## Output device picker

[`commands/player/output.rs::list_output_devices`](../../src-tauri/crates/app/src/commands/player/output.rs) → cpal device enumeration. The display name uses `description().extended()[0]` (Windows `DEVPKEY_Device_FriendlyName` — `Speakers (Logitech PRO X Wireless Gaming Headset)`) instead of `description().name()` (`DEVPKEY_Device_DeviceDesc` — just `Speakers`) so multiple endpoints in the same device class stay distinguishable.

The chosen device's name is persisted in `profile_setting['audio.output_device']`. `startup::setup` reads it during boot and forwards it to the audio engine, so playback resumes on the user's preferred sink without waiting for the frontend to settle.

On Linux, enumeration uses ALSA's hint database (`snd_device_name_hint("pcm")`) instead of cpal's `output_devices()` to avoid a 1-2 s freeze + `pcm_dmix` / `pcm_route` stderr spam from probing every PCM card.

**One key per device.** Everything that compares devices — the pin, each listed row's `id`, the OS default and the device that actually opened — goes through `output::device_key`. On Linux that is the ALSA PCM id (`pipewire`, `hw:CARD=PCH,DEV=0`), which cpal carries as the description's `driver`; elsewhere it is the display name the listing keys on. The hint rows are keyed on the PCM id, so a pin is one, while cpal's lookup and the "opened" / "default" reports used the hint's description ("PipeWire Sound Server"). Nothing ever matched: a pinned device was not found when the output opened and fell back to the default every time, the menu called the pin unavailable, and the OS default was never marked.

**A sound-server route is the default card to the exclusive backend.** `default`, `pipewire` and `pulse` are routes into the system's mixer, not cards; `alsa_exclusive::is_system_route` names them, and a pinned route opens `hw:0,0` exclusively — the same reading as no pin — instead of being refused. Only `default` used to be recognised, so a pinned "PipeWire Sound Server" failed back to shared mode on every rebuild while the launch, reading no pin, opened the card: the output flapped between the two.

### What the Linux list shows, and what it hides

The hint database answers with ALSA's whole namespace, and most of it is not a device. One sound card came back as six lines — `hw:`, `plughw:`, `dmix:`, `dsnoop:`, `surround40:`, `front:` — under names that mean nothing to the person choosing, and three of those route through the software mixer, so picking one **silently defeats the exclusive output the user has just turned on** (#594).

`present_alsa_hints` is that filter, pure and unit-tested, applied to the rows after the walk rather than during it — the enumeration itself must not change, since reading hints instead of opening every PCM is what keeps the menu from freezing. Three passes:

1. **Routing families go.** `plughw` (a conversion plug), `dmix` / `dsnoop` (the mixer itself), `surround*`, `usbstream`, `null`, and the rate/format plugins. What deliberately stays: `default`, `pulse` and `pipewire` — not hardware, but the right answer for most people most of the time, and on a PipeWire desktop often the only one that works; and `hdmi` / `iec958`, which are how those outputs are reached at all.
2. **A wrapper over hardware already on the list goes.** `front:CARD=PCH,DEV=0` beside `hw:CARD=PCH,DEV=0` is the same output twice, and the `hw` spelling is the one exclusive output can use. The names share nothing, so the pairing is done on the **card token** — the closest thing a hint carries to a driver identity — with a missing `DEV` read as `0`, which is what `sysdefault:CARD=X` means. A card with no `hw:` row keeps its wrapper: hiding the only way to reach a device would be worse than showing an alias.
3. **Rows that would read identically are disambiguated.** Two of the same DAC describe themselves with the same string; the ids differ so both picks work, but the list showed one line twice and the second device was effectively invisible. The card token is appended to both.

### What a device says it can do

The picker listed names, and someone choosing between three outputs on an audiophile player is choosing on facts a name does not carry (#593). `audio/capabilities.rs` answers for one device at a time: the formats it accepts, the rates **each of those formats** runs at, the channel count, and the smallest period the device will take — one quantity asked the same way of every backend, since a sheet showing a minimum on one platform and a maximum on another invites a comparison that means nothing.

**Asked on demand, never during enumeration.** Filling a capability table while listing would bring back exactly the one-to-two second freeze the ALSA-hint shortcut exists to prevent — for every device, every time the menu opens. So it is its own command, called per device once the menu is open, answered on the blocking pool, and memoised for the session. On Windows the questions themselves go to a thread of the probe's own, which opens a multithreaded COM apartment for them and closes it when they are answered: a pool thread cpal has enumerated devices from stays in a single-threaded apartment until it exits, and the probe's `CoInitializeEx(MTA)` was refused there (`RPC_E_CHANGED_MODE`), so the sheet read unavailable as soon as the output menu had been opened once. Only real answers are memoised: a device another client was holding must be asked again rather than remembered as unavailable for the rest of the run.

**And the sheet says which question was asked**, because what a driver _declares_ and what it will _accept in exclusive mode_ are different questions, and a shared-mode path can advertise rates it reaches by resampling. `CapabilitySource` carries that:

| Platform | How                                                     | What it means                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| -------- | ------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Windows  | `is_supported_exclusive_with_quirks` per (format, rate) | The strongest of the three: the same call the real open makes, quirks and all (#405). Nothing is initialised, so it is safe while the device plays — including while we hold it exclusively.                                                                                                                                                                                                                                                                                 |
| Linux    | `snd_pcm_hw_params` on the raw `hw:` device             | The hardware itself, with no plug layer. Opened **non-blocking** so a busy device answers `EBUSY` at once instead of waiting — which also means the device we are playing on exclusively cannot answer, and says so. A name the plug layer _routes_ rather than names — `default`, or no pin at all — has no hardware sheet to show: it resolves to card 0, which is not necessarily what it plays through, so it answers unavailable rather than describing the wrong card. |
| macOS    | the physical stream formats and nominal rates           | What the device reports to the HAL. There is no exclusive-mode question to ask: hog mode takes the device as it is rather than negotiating a format.                                                                                                                                                                                                                                                                                                                         |

The rates are kept **per format**, not per device, because the two are not independent: a DAC that takes 32-bit to 96 kHz and 24-bit to 192 kHz accepts neither pair the two maxima would suggest. In the menu, each row therefore carries its deepest format and the top rate _that format_ runs at, with the Hi-Res marker decided on that same pair; the sheet behind it adds the channel count, the smallest period the device takes, the formats as a set, and the rates **grouped into named tiers** — CD quality, Hi-Res, Studio, Ultra Hi-Res — with the numbers themselves on the tooltip. A column running from 44.1 to 384 tells an expert something and a normal user nothing; the tiers tell both.

### The pin and the endpoint are two different things

Every open path falls back to the default endpoint when the pinned name is no longer enumerated — `build_stream_inner` in shared mode, `pick_device` under WASAPI, `resolve_device` under CoreAudio — and each used to leave nothing behind but a `warn!`. `OutputHandle` kept the **requested** name, deliberately, so the pin survives until the device comes back; the picker read that field and ticked a device that was playing nothing (#612).

So the handle now carries both. `device_name` is still the pin. `opened_device` is what the backend actually opened, and each backend fills it with what it can honestly claim:

- **cpal shared** — the display name read back off the device that was chosen, so a fallback names the endpoint it landed on.
- **WASAPI** — `Device::get_friendlyname()` on the endpoint `pick_device` returned.
- **ALSA** — the pin itself: `resolve_hw_device` either places it on a real card or fails outright, never quietly taking another. An absent pin lands on card 0, which has no name in the picker's terms, so it reports unknown.
- **CoreAudio** — the pin when it matched, unknown after the fallback: a device id is all we have there, and inventing a name would be the very bug.

`player_list_output_devices` flags `is_active` from the opened device (falling back to the pin, then to the OS default) and `is_pinned` from the pin. They differ exactly during a fallback, which is what lets the menu mark the pinned row rather than pretend it is playing.

A pin that has vanished matches no enumerated row, so the listing appends it as a row of its own — `is_pinned`, never `is_active`, since it isn't there to be playing, and `is_present: false`, the one row that carries it. Without that the flag would be absent in the one case it exists for, and the menu would say nothing at all about the fallback. The menu calls that row "Pinned, unavailable"; a pinned row that **is** listed but not active is a device that has come back and is not playing yet ([below](#a-pinned-device-that-comes-back)), and it says "Pinned" only — it used to say unavailable too, on a headset sitting right there in the list (#1165).

Both names come from `current_output_devices()`, which reads them under a **single** lock. Two separate reads let a rebuild swap the handle in between, and the listing would then describe one stream's endpoint next to another stream's pin.

### The pin outlives the handle

`self.output` holds an `OutputSlot`, not a bare handle: the installed stream **and** the device the user picked, under one lock.

The pin needs to survive the handle because the handle really does go away — `publish_output_lost_if_gone` exists for exactly that state, and both `force_rebuild_output` and `set_output_device` reach it when a spawn fails after the old stream was released. While the pin lived only inside `OutputHandle`, the engine answered "nothing pinned" in that window: a forced reopen targeted the OS default rather than the user's device, the picker could not flag the pinned row it had just failed to open — the very case the marker above was written for — and MPD reported no device at all (#630). The persisted `profile_setting['audio.output_device']` was read exactly once, at startup, and never consulted again.

`OutputSlot::pinned_device()` answers from the live handle first and falls back to the seeded pin, and it is what `RebuildDevice::Pinned`, the DoP re-open and both accessors resolve through. Two details are deliberate:

- **One lock, not two.** A separate mutex for the pin would let a reader pair "nothing is playing" with a pin read after a new stream was installed — the same shape of defect the single-lock read above had to fix.
- **`set_output_device` still compares the _handle_, not `pinned_device()`.** With no stream installed, picking the pinned device again has to reach the rebuild; comparing against the pin would early-return on the equality check and leave the user no way back. And the handle's request is not enough either: after a fallback it still names the pin, so picking the pinned device that had just come back was a no-op (#1165). `pick_is_noop` short-circuits only when the stream is **open on** the device asked for (`opened_device`); an output that cannot name what it opened keeps the no-op, since the picker ticks the pinned row then and its click goes to the reopen below.

### Reading the device under the lock that replaces it

`set_exclusive_output` used to read the active device with one acquisition, release it, then take the lock again to rebuild. In between, `player_set_output_device` could install **and persist** device B; the toggle then rebuilt on A, the name it had captured, and the stream contradicted the saved preference until something else rebuilt (#629). It now resolves its target from the slot **after** taking the lock, the same cure `reopen_output_device` took with `RebuildDevice::Pinned`.

That leaves the whole surface honest: `set_output_device` holds one acquisition throughout, and the device-error recovery computes its own target deliberately. Those three are every entry point that changes the **device**; `switch_output_for_track` replaces the handle too — it is the DoP re-open, driven by the track rather than by the user — and it follows the same discipline, resolving its target from the slot inside the acquisition it rebuilds under.

### Re-selecting the active device

`set_output_device` returns early when the pick equals the current pin, which is right — but the picker also disabled its active row, so a user whose audio had drifted onto another endpoint had no way to force a fresh lookup except picking another device and coming back. The row is now clickable and calls `player_reopen_output_device`, which goes to `force_rebuild_output` — the same path device-error recovery uses. It changes no preference, so nothing is persisted.

Two details make that reopen safe. It carries the guards every deliberate swap needs and that `force_rebuild_output` doesn't own — `begin_deliberate_output_change()` around it, cancelled if nothing was installed, and the exclusive preference ANDed with the `#322` session suppression so a click can't revive a mode a flap storm gave up on. And it names its target as `RebuildDevice::Pinned` rather than reading the pin beforehand: that read would take the output lock and give it back, and a device pick landing in the gap installs _and persists_ another device, after which the rebuild would reinstall the stale one. `Explicit` keeps the recovery path's own deliberately computed target. The same window still exists in `set_exclusive_output`, which predates this and does its teardown inline — #629.

### Following the OS default

A stream opened with no pin is bound to whatever endpoint was the default **at that moment**, and it stays there. cpal 0.17 exposed no notification API at all, so before #627 a default that moved — a headset waking, an HDMI sink appearing — left playback on the old device; after #612 the picker at least said which one that was.

[`audio::default_device`](../../src-tauri/crates/app/src/audio/default_device.rs) is the subscription, one implementation per platform:

| Platform | Mechanism                                                                                                                                                        |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Windows  | `IMMNotificationClient` registered on the `IMMDeviceEnumerator`, on a thread of its own: `OnDefaultDeviceChanged`, plus `OnDeviceAdded` and `OnDeviceStateChanged` to `ACTIVE` for a [returning pin](#a-pinned-device-that-comes-back) |
| macOS    | HAL property listeners on `kAudioHardwarePropertyDefaultOutputDevice`, and on `kAudioHardwarePropertyDevices` for a [returning pin](#a-pinned-device-that-comes-back)                                                           |
| Linux    | nothing to follow — PipeWire and PulseAudio move a running stream to the new default sink themselves, and ours is one of their clients (cpal opens the `default` alias); measured on PipeWire 1.6. What Linux watches instead is the device going away: [`sink_watch`](#a-device-that-goes-away-under-a-sound-server) |

Four things about it are load-bearing:

- **Only the console role.** Windows fires `OnDefaultDeviceChanged` once **per role** for a single physical change, and we keep `eRender` + `eConsole` only — because that is the role both of our open paths ask for: cpal's `default_output_device` calls `GetDefaultAudioEndpoint(flow, eConsole)`, and so does `wasapi::get_default_device` on the exclusive side. Reacting to multimedia or communications would rebuild for a default we would never have opened.
- **The listener rebuilds nothing.** Both platforms hand the event to `output::schedule_default_device_follow`, which takes the same 300 ms backoff and the same `RebuildGate` the device-loss recovery takes. That matters more here than there: one physical change can produce several notifications, and our own reopen makes the outgoing stream fail, which schedules a recovery rebuild of its own.

  Two details keep the shared gate honest in both directions. It is armed **only once the cheap checks say a rebuild will really happen** — arming for a follow that turns out to be a no-op would open a settle window a genuine `DeviceNotAvailable` gets swallowed by, dropped and never retried, which is silence until the user intervenes. And a gate that is busy makes the follow **defer, not drop**: `FollowOutcome::Deferred` sends the scheduler back after the settle window, three times at most. A default moved twice inside two seconds is two notifications, not a repeating signal, so a dropped one would leave the stream on the intermediate device for good. Every retry re-reads the pin and the default, so it converges on the current state rather than replaying a stale one.

- **Only while nothing is pinned**, and the decision is made **inside the lock that installs pins**. A user who picked a device asked for that device: a pinned output goes to the [pin's return](#a-pinned-device-that-comes-back) instead, and an endpoint arriving (`OutputEvent::EndpointArrived`) moves no default, so with nothing pinned it does nothing. `AudioEngine::follow_os_default_output` reads the pin first, but that read is advisory — a pick landing between it and the rebuild would slip through; `RebuildDevice::OsDefaultIfUnpinned` asks again under `force_rebuild_output`'s own acquisition, and that answer is the binding one. Same lesson as #629 above.
- **Nothing that changes is left unchanged, nothing else is touched.** A default that is already the endpoint we are playing on is not reopened (a rebuild is an audible gap), and a default that vanished entirely is not followed at all — rebuilding onto "no device" would drop audio we still have, and a device we really lost arrives as `DeviceNotAvailable`, which owns its own recovery. `should_follow_default` is that decision, pure and unit-tested. Exclusive output follows the preference minus the #322 session suppression, but does **not** reset it and does **not** record a flap: the system moving its default is not a device resetting under us, and counting it would let a few legitimate switches disable exclusive for the session.

### A pinned device that comes back

Every open path falls back to the default endpoint when the pin is not enumerated, and keeps the pin as the request so that it "survives until the device returns". Until #1165 nothing made it return: a Bluetooth headset that dropped (`DeviceNotAvailable`, then the recovery falling back to the speakers) and reconnected left the music on the speakers, because the follow above answered every notification with "a device is pinned; staying on it" without asking whether the stream was **on** it — and clicking the headset in the menu was the no-op described [above](#the-pin-outlives-the-handle).

`AudioEngine::return_to_pinned_output` is that question, asked for a pinned output on every event the listeners report — a default change, and an endpoint arriving (a reconnecting Bluetooth headset sends `OnDeviceStateChanged` to `ACTIVE`, and is not always made the default again, nor listed yet when it is). Same discipline as the follow:

- **already on the pin?** A lock read, and the end of it for every notification but the first of a burst.
- **a device loss in flight?** The recovery owns the rebuild for `DEVICE_LOSS_OWNERSHIP`. Deferred rather than settled, unlike the follow: the recovery reopens the pin only if it is already back, and a pin returning a moment later would otherwise be missed for good.
- **is the pin listed?** `should_reopen_pin`: a pin still absent would only fall back again, an audible gap for every unrelated device that comes and goes; an output that cannot name what it opened is reopened, since CoreAudio hog mode reports exactly that after its fallback.
- **the gate**, armed only now and deferring when busy; the rebuild is `RebuildDevice::PinnedIfElsewhere`, re-checked under the lock that installs pins, so a pick or a reopen landing in between is not undone. The cause is `Deliberate`: landing on the device the user chose pauses nothing, and a session the loss parked (#617) stays parked.

A reopen that fails, or lands on another named endpoint again, is **deferred** (`pin_reopen_outcome`): a Bluetooth endpoint can be listed a moment before it opens, and sends nothing more once it does. So is a listing that fails, which says nothing about the pin. The scheduler comes back after the settle window, three times at most, the same bound the follow has.

A failed open that had already released the old stream — an exclusive one, which has to go first — would otherwise leave no output at all, so the pin's return puts back the endpoint it was on inside the same rebuild, the way `set_output_device` already did for a pick: the session resumes or stays parked, and the error still reaches the caller. Both now reopen through `rollback_target`: the endpoint the old stream really opened, by name, rather than its request. After a fallback the request is the pin, which is the device that just refused; and the OS default is no better, since a returning Bluetooth headset is often the default again by then. The old request is written back onto the new handle, so the endpoint's name never becomes the pin; an output that cannot name what it opened falls back on its request.

Linux has no such listener: the sound server moves the stream itself, and [`sink_watch`](#a-device-that-goes-away-under-a-sound-server) watches the device going away, not coming back. There, as everywhere, picking the pinned device in the menu reopens it.

## Simultaneous audio outputs

The same music on several devices at once: headphones and a virtual cable into a voice chat, two pairs of speakers. One output stays what it always was, the **main** one, and it is the clock; the devices ticked beside it **follow** it. [`audio/extra_outputs/`](../../src-tauri/crates/app/src/audio/extra_outputs/mod.rs) opens the devices, and the audio is [`waveflow_core::playback::fan_out`](../../src-tauri/crates/core/src/playback/fan_out/mod.rs)'s ([audio / Simultaneous outputs](../architecture/audio.md#simultaneous-outputs) has the mechanism and its figures).

| Rule | What it means |
| --- | --- |
| Off by default, and off again at every launch | The switch is never saved. A launch and a profile switch leave it off, whatever is selected: music never reaches another device, a voice chat's input for one, unless it was asked for since. The selection, the volumes and the delays are kept, so the switch brings everything back in one click. Only the switch turns them on: ticking a device does not, or it would start every device ticked last week with it. Within a session, a rebuilt main output and the end of an exclusive or DoP track give them back as they were. |
| Nothing changes for who leaves it off | No history is made and the output hands its device the same bits as before: a digest of two thousand periods, taken on the renderer before the feature existed, is a test (`an_output_that_is_not_copied_plays_the_same_bits_as_before`). |
| A volume of its own | Each added output has a volume from 0 to 100 that the main volume does not move: the copy is taken **before** the main volume, so turning one's headphones down does not turn the voice chat down. Two things do reach them all: a main volume of **zero**, which is how the player is muted, silences every output, and the sleep timer's fade lowers them with the main one. The −3 dB of "Normalize volume" is in the copy, since it is a property of the sound. |
| A delay of its own | Up to 1000 ms **behind** the main output. A delay can only hold an added output back, so the slowest device, often Bluetooth headphones, has to be the main one. Reported device latencies are not used to align anything: they are wrong too often to be trusted with a setting the user then cannot explain. |
| Three at most | Three added outputs, four in all. |
| An added output never goes elsewhere | One whose device is unplugged, or that fails, is closed, shown as not connected and tried again 5 s later, and again, **on its own device**; it never falls back to the default one. The main output and the other added ones play on. |
| The same device is not opened twice | A selected device that the main output is playing on (the system default moved onto it, or it was picked as the main one) is left closed and shown as "already the main output"; it opens again when the main output goes elsewhere. |
| Not with an output that owns its device | In **exclusive mode** and during a **DoP** track nothing is copied and every added output is closed, with the reason shown: an exclusive stream is promised that nothing reads it but the device, and a DoP word is not audio. An exclusive output that was asked for and refused plays shared, so they stay available. They come back by themselves once the main output shares its device again. |
| Windows and macOS | On Linux the feature says it is not available yet: under a sound server the hardware PCMs belong to the server and the one PCM that reaches it plays on the default device, so a second device needs a write loop of ours on `pipewire:NODE=…`, which is not written. |

What follows from reading **behind** the main output rather than beside it: a pause, a resume, a seek, a crossfade, an AutoMix or gapless hand-off, a change of speed or pitch, a radio stream, a podcast episode, the test tone and a WaveSync session are all already in what the main output plays, so an added output has nothing to be told and nothing to get wrong. What is **not** in it: a [music video](ui.md#music-videos)'s sound, which is the page's and not the engine's, so it comes out of the main output only.

**The settings** are one `profile_setting` row, `audio.extra_outputs`: a JSON list of the devices the user selected or adjusted (`id`, `name`, `selected`, `volume`, `delay_ms`), the deselected and the disconnected ones included, so a device comes back with the volume and delay it had. It is read as hostile ([`Choices::parse`](../../src-tauri/crates/core/src/playback/fan_out/config.rs): out-of-range values brought back in, a device listed twice kept once, no more than three selected, 64 remembered). A device is named by the same key as the output picker ([`device_key`](#output-device-picker)).

**The commands** are in a file of their own, [`commands/player/extra_outputs.rs`](../../src-tauri/crates/app/src/commands/player/extra_outputs.rs): `player_get_extra_outputs`, `player_set_extra_outputs_enabled` (not saved), `player_set_extra_output` (one device: selected, volume, delay, each optional) and `player_reset_extra_outputs`. Each takes the `expected_profile_id` the other engine setters take, waits for a turn of its own (the row is read, changed and written again), saves before the engine gets anything, and answers with a snapshot; every change, the engine's own included (a device lost, an exclusive track), is announced on `player:extra-outputs`. Deselecting the last device turns the outputs off; selecting one never turns them on. Turning them off, deselecting a device and moving a volume or a delay are heard at once, whatever the thread that opens the devices is doing.

**In the log**, at `info`: each device opened or lost, and once a minute how each open one follows the main output (`correction_ppm`, `off_by_us`, `placements`, the `distance_us` it holds and its stream's own `latency_us`, beside the main output's), which is what a report of two devices drifting apart, or of one heard late, needs.

## Output-stream lifecycle & recovery

**A stuck stream is dropped, then rebuilt on a backoff.** cpal calls the stream's error callback once per error, and its ALSA loop answers a `POLLERR` by erroring again at once: a VM's sound device produced 3.7 million `alsa::poll() returned POLLERR` in an evening, each one logged and each one sent to the webview as `player:state` + `player:error`. The day's log reached 680 MB and the app sat at half a core. `StreamErrorStorm`, one per stream, reports the first error as before (log, UI events, a rebuild on `DeviceNotAvailable`, plus the same stall signal: since cpal 0.18 a lost ALSA device reports once and stops, and a single rebuild request falls through while the gate settles), keeps quiet about the rest, and turns 50 errors within a second into a stall signal to the output thread. Silencing the errors was not enough: the loop itself kept that thread at 77 % of a core. So the output thread drops the stream, which ends the loop, and then asks for a rebuild through the usual gate, again and again until one replaces it — the gate turns a request down while another rebuild is settling, and the dropped stream no longer produces the errors that used to carry the retries. A stream that had been playing for 10 s is rebuilt at once; one that stalls right after its own rebuild waits 3 s, then 6, 12… up to a minute, and a stream that holds for 10 s resets that streak. A rebuilt output starts a fresh count, so a device that fails again is reported again — at that pace, not the error loop's.

**An underrun is not a fault (#1103).** PipeWire underruns its clients whenever it reshapes its graph: another app opening a stream (a voice call starting), a quantum change, the theater view starting a video. cpal 0.17's ALSA loop raised `POLLERR` on the first one and never re-prepared the PCM, so the stream stayed stuck, about two million errors a second, until the storm's rebuild ended it: a 1-2 s cut each time. Measured on PipeWire 1.6 with `clock.force-quantum` raised above the period: 0.17 went silent for good after one `BufferUnderrun`, 0.18 reported 24 `ErrorKind::Xrun` a second and played on, back to none once the quantum was restored. cpal 0.18 recovers before it reports, so the error callback sorts its errors (`stream_error_class`): an `Xrun` is counted, not reported — no `player:error`, no pause; `DeviceChanged` and `RealtimeDenied` leave the stream playing and are counted too. On ALSA and WASAPI the error callback runs on the audio thread, so it logs nothing of these: it notes them (`StreamNotices`) and the output thread writes one line per kind every 30 s, and the invalidation below as it drops the stream; `StreamInvalidated` (0.18 on macOS pauses the stream itself when another app changes the device's sample rate) goes to the output thread like a storm: it drops the stream and asks for a rebuild until one replaces it, which resumes playback — the device-loss rebuild would have been turned down while the gate settles, and an invalidated stream never says anything again; everything else goes to the storm as before. Xruns make a storm of their own only past 1000 a second, a rate no recovering stream reaches (one underrun a period at most), so a backend that loops on them is still dropped and rebuilt.

**The default device is opened as a fixed endpoint.** cpal 0.18's `default_output_device` on Windows and macOS returns a handle that follows the system default by itself and reports each move as an error (`StreamInvalidated` on WASAPI, `DeviceChanged` on CoreAudio). Following the default is the engine's job ([below](#following-the-os-default)), so `default_output_endpoint` opens the enumerated device with the default's id, as 0.17 did.

**Formats.** With no `F32`, cpal 0.18 ranks the integer formats by width (`I32` > `I24` > `I16`), and prefers 48 kHz to 44.1 kHz for the default rate: the ALSA `default` PCM, which offers every rate, now opens at 48 kHz where 0.17 opened it at 44.1 kHz (measured on PipeWire). The shared output writes `F32`, `F64`, `I32`, `I24` (24 bits in a 32-bit container, bounded just under +1.0: the conversion does not saturate, and +1.0 would wrap to the most negative value), `I16` and `U16`.

**Thread priority on Windows.** cpal 0.17 raised its WASAPI render thread to time-critical by itself; 0.18 does it only under its `realtime` feature (MMCSS `Audio` task, time-critical as the fallback), so the Windows build enables that feature. On Linux it does nothing without D-Bus, and the macOS render thread is CoreAudio's.

Three paths replace the output stream, and they must all end in the same place: `exclusive_output_active` updated and a `player:audio-mode-changed` event emitted, because that event is the only thing that keeps Settings' output-mode cards honest ([`ExclusiveModeCard`](../../src/components/views/settings/ExclusiveModeCard.tsx) re-reads on it).

The toggle shows the **preference** and says when it did not engage, from `player_get_exclusive_output_state` (`requested` + `engaged`). It used to show only what engaged, so after a refusal it read "off" while exclusive stayed requested: every rebuild tried the device again, and switching it "on" changed nothing, `set_exclusive_output` returning early on an unchanged preference. While exclusive is engaged the card also says the system volume no longer applies — the device plays at its own hardware level, wherever the sound server last left it. On a PipeWire laptop that was `Master` at −44 dB: an exclusive stream that played, and could not be heard.

| Path                   | Trigger                                 | Order                                                                                                       |
| ---------------------- | --------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| `set_output_device`    | user picks another endpoint             | order from `must_release_before_reopening`; a failed open after releasing first reopens the previous device |
| `set_exclusive_output` | user toggles the mode                   | order from `must_release_before_reopening` — see below                                                      |
| `force_rebuild_output` | automatic recovery after a device error | the same rule                                                                                               |

[`must_release_before_reopening`](../../src-tauri/crates/app/src/audio/engine/rebuild.rs) owns the order, and answers "release first" in **two** cases:

- **The old stream is exclusive**, on any platform. It owns the device outright, so nothing — shared _or_ exclusive — can open that device until it lets go. Re-opening the **same** endpoint while an exclusive stream still holds it always fails, and when that failure landed inside `set_exclusive_output` the command returned `Err` before persisting anything, leaving the toggle latched on the mode the user was trying to leave (#405). This is the #322 / #405 lesson.
- **We are entering exclusive on macOS**, even from a _shared_ stream. CoreAudio registers hog mode against a **PID**, not a stream, so the client it would have to evict is our own cpal stream in this very process — and it evicts nothing. The new `AudioUnit` then comes up on a device the old one is still driving and renders nothing: no sound, position counter frozen. On Windows a shared client is no obstacle at all (measured on Windows 11: an exclusive `Initialize` succeeds alongside one of our own shared streams on the same endpoint) and Linux's reservation protocol makes the sound server hand the card over, so neither needs the widening — which is exactly why the macOS case stayed hidden until PCM hog mode existed.

Spawn-first is the order we want everywhere else: a failed open then costs nothing, because the stream the user is listening to is still installed and still playing. Releasing first costs less than it looks in the macOS case, because `spawn_output_with_mode` falls back to shared mode on its own — so a refused exclusive open still leaves the caller holding a stream. It is only when the shared fallback _also_ fails that there is no output thread at all, and that path is the one described at the end of this section.

`set_output_device` needs the first case too (#604): a pinned device that has vanished falls back to the default endpoint, which can be the very one the old exclusive stream still holds. Releasing first there gives up the rollback spawn-first had, so the switch buys it back: when the new device won't open at all, it reopens the previous one and still returns the error, so the new choice isn't persisted. If the previous one won't reopen either, it schedules the same rebuild `set_exclusive_output` does, aimed explicitly at that previous device. It decides on the release, not by comparing endpoints — a name is no identity (ALSA reaches one card as `default`, `plughw:0,0` and `hw:0,0`), and a wrong "different" verdict would put the collision back.

Device loss reaches the recovery path from two independent places, since the two backends have separate failure surfaces:

- **cpal shared** — the stream's `err_fn` callback fires on an arbitrary thread.
- **Exclusive backends** — each output loop returns an `ExitReason` whose `DeviceLost` variant is re-checked against the shutdown channel first, so a deliberate teardown isn't mistaken for a failure: [`wasapi_exclusive`](../../src-tauri/crates/app/src/audio/wasapi_exclusive/mod.rs) (a failed `wait_for_event` / `write_to_device`), [`alsa_exclusive`](../../src-tauri/crates/app/src/audio/alsa_exclusive/mod.rs) (a write that fails past recovery), [`coreaudio_exclusive`](../../src-tauri/crates/app/src/audio/coreaudio_exclusive.rs) (the `IsAlive` property listener, with a periodic `get_hogging_pid` query as fallback).

Both then call the shared [`output::notify_device_lost`](../../src-tauri/crates/app/src/audio/output/recovery.rs) (park the player, emit `player:state` + `player:error`, sync the OS media controls) and [`output::schedule_device_rebuild`](../../src-tauri/crates/app/src/audio/output/recovery.rs) (300 ms backoff, then a same-device rebuild).

On Linux the shared stream mostly never fails at all: the sound server moves it instead. That case has [its own watch](#a-device-that-goes-away-under-a-sound-server), which pauses without rebuilding anything.

### What a rebuild puts back

Every rebuild interrupts the decoder with an `Unload` before it can swap the ring producer, so it owes the session something afterwards. `Unload` takes the track away and touches neither the state nor the pause, because the rebuild reads both afterwards to decide what it owes. A `Stop` is the user's or a queue's end: it drops what is queued for the output and lands on `Idle`, whether it finds a track still decoding or one that already ran out and left the player on `Ended`. **What it owes is whatever the decoder was actually holding, not what was playing when the rebuild started** (#634).

The difference is a few hundred milliseconds wide — the cost of an exclusive open — and a track picked inside it used to disappear entirely: it was delivered before the `Unload`, loaded, unloaded by it, and the rebuild's own resume, carrying an older intent, was then dropped on arrival exactly as [the ordering rule](#ordering-the-loads) requires. Nothing played, while the player bar named the track the user had just picked. The engine could not re-dispatch that track either, because only its producer knew the payload — a path, or a URL plus a fallback and a ReplayGain value.

So the decoder records it. `SharedPlayback::last_load` holds the load it most recently **accepted**, payload included, written inside `accept_load` — the one funnel every load passes through, including the auto-advance, which sends straight down the channel without going through `AudioEngine::send`. A gapless or crossfade hand-off writes it too (#1103): the decoder moves to the stream `SetNextTrack` prepared without receiving any load, so `accept_load` never sees it, and a rebuild after a run of such tracks put back the track the run had started from — at the position of the resume before — while the player bar named the one playing. The hand-off records the incoming track as the `LoadAndPlay` it would have been (the stream keeps the path it was opened from, with the gain and the source `SetNextTrack` brought), starting where its clock was restarted, and **under the intent already on record**: no load arrived, so nothing newer has been delivered, a pick claimed since still outranks it, and the rebuild pairs the live position with it because that intent and the track the decoder has started both match. A rebuild reads it after the swap and re-dispatches it **with that load's own intent**, never a fresh one: an intent already delivered is accepted again (the rule drops what is _older_), while a pick that claimed after it still wins. Minting a new intent there would do the opposite and outrank a selection that had not reached the channel yet.

Two things fell out of that. The resume no longer goes to the database for a file path, so it is synchronous and keeps the gain and the **source** the track came from — a play credited to `device-rebuild` was hidden from every statistic that filters on the source, because the audio device changed. And the position, which has to be read _before_ the stop (opening the replacement writes its own sample rate into the shared block, and a position derived from the old rate's sample count is simply a wrong number), is stamped with the load it belongs to: `resume_start_ms` uses it only when the decoder was on that same load, by intent _and_ by track, and otherwise starts where the load itself asked to.

A rebuild also has to **interrupt** a session that is still loading, and that is a separate question from what it resumes. The decoder is inside `play_track` from the moment it accepts a load, so a track the user picks mid-rebuild is one this decision covers: `Loading` counts as a session, and the load is in `last_load` and goes back out under its own intent.

**A swap that arrives mid-track installs itself** (#639). It used not to: both drains dropped a `SwapProducer` on the floor, on the stated assumption that the engine always sends an `Unload` first and the decoder is therefore parked at the top-level loop when the producer lands. The assumption holds only if nothing gets between the two, and one branch leaves a wide gap — when the current stream is exclusive the old one has to be released before the new one can open (#322), so the `Unload` and the swap are separated by a full exclusive device open. Pick a track inside that window and the decoder is back inside `play_track` when the producer arrives; dropping it left the decoder writing into a ring whose consumer had gone with the old output thread — every push succeeding, nothing ever read, silence until something else rebuilt the output. The drains now install the producer and **end the current track**: the resampler is built against the output's sample rate, so a producer swapped in underneath a running track would play it at the wrong speed. It ends exactly as the `Unload` the rebuild already sends does — the queue does not advance, and a listen is credited under the same 15-second rule as any other interruption, which a track picked inside a device open cannot have reached — and the rebuild's own resume re-dispatches `last_load`, by then the track the user picked.

### What a rebuild does **not** put back

Two sessions are parked instead of resumed, and `AudioEngine::park_session` handles both: it keeps the load so play picks up _this_ session, lands the state on `Idle` (it cannot stay `Paused` — the `Unload` took the track and the decoder ignores a `Resume` with nothing loaded, so the button would be dead), and writes a library track's resume point so the session survives a restart. `resume_last` prefers that park over the persisted resume point, which is what lets a radio station or a server track be parked at all: the resume point is always a _library_ track's, so before #617 parking one of those brought back the last local track instead, and they were resumed unconditionally. **A seek moves the park.** Every seek a user asks for — the progress bar, the OS overlay, MPD, Previous's restart — goes through `AudioEngine::seek`, which moves a parked session's start rather than sending a `Seek` to a decoder with nothing loaded, where it was dropped: dragging the bar after a device change during a pause did nothing, and leaving a [music video](ui.md#music-videos) brought the track back at the moment the clip had been opened whenever the output was rebuilt under it. What reads the position to act on it — a relative seek, Previous's three-second rule — reads `AudioEngine::position_ms`, the park's position while one is held, since the decoder's own is no longer the session's.

- **The user had paused it** (#611), whichever rebuild is running. The question is asked of two sources, because one of them lags: `paused_output` is the decoder's answer, raised when the `Pause` is _processed_, and `AudioEngine::pause_pending` is the user's, recorded at the `send` boundary. A rebuild reading only the first inside that gap decided `Play` for a session that had just been paused — and its resume then cleared the flag and started the music. `notify_device_lost` has turned a playing session into `Paused` by the time the recovery runs, so the decision reads `paused_output`, which on the playback path only the decoder's own pause raises. Resuming these started music on whatever device the system fell back to — and the same was true of a _deliberate_ rebuild: picking a device or flipping the exclusive toggle while paused started the track, because those two paths asked "was something loaded" rather than "was it playing". All three now run the same `rebuild_resume` and park what they should not start.
- **The device went away and the fallback is a different one** (#617), while `audio.pause_on_device_loss` is on — it is, unless the profile says otherwise. This is the reported case: headphones off, Windows moves the output to the built-in speakers, the album keeps playing out loud. A device that flaps and comes back is _not_ this case: the rebuild reopens the same endpoint, `endpoint_moved` says no, and the automatic recovery of #175 works as it always did. An endpoint neither side can name never counts as a move either — a wrong "moved" stops the music for a user who asked for none of this, a wrong "not moved" only costs the pause.

The resume point is written against the profile that was active when the rebuild ran (`require_profile_pool_for`), and skipped when that can't be read without waiting — a switch is then under way, and must not receive it.

### A device that disappears is not a default that changes

On Windows and macOS, unplugging raises both signals at once: the stream breaks, **and** the system default moves (on Linux it raises neither — [below](#a-device-that-goes-away-under-a-sound-server)). They arrive on two independent paths — the device-loss recovery above, and the [default-device follow](#following-the-os-default) — and each one takes the same `RebuildGate`, so whichever armed first decided what happened: the pause would land, or not, on a coin toss.

`notify_device_lost` therefore stamps `AudioEngine::note_device_loss` at the moment of the error, before either backoff, and the follow stands down for `DEVICE_LOSS_OWNERSHIP` (3 s). It settles rather than defers: the recovery ends on the endpoint the system fell back to, which is the very endpoint this follow would have opened. The follow keeps its own job — a default the user re-points elsewhere while the device they were on is still there is not a loss, and playback follows it without pausing.

### A device that goes away under a sound server

On Linux the shared stream is a client of PipeWire or PulseAudio (cpal opens the ALSA `default` alias), and the server, not the stream, decides what happens when a device disappears: it moves the stream to another sink. Measured on PipeWire 1.6 with an ALSA `default` stream (#1158):

- **A sink removed under the stream** (a USB headset unplugged, a Bluetooth one switched off): the stream moves to the new default. On the ALSA side, nothing at all — no error, no underrun, every write succeeds. cpal has nothing to report, so `notify_device_lost` never ran, `audio.pause_on_device_loss` did nothing, and the album went on through the speakers.
- **A default picked in the system settings, or the stream moved by hand** in the system mixer: the same move, and no sink removed.
- **The headphone jack of a built-in card** is not a sink: the card has one sink with a speaker port and a headphone port, whose availability comes from jack detection. Unplugging marks the headphone port unavailable and makes the speaker port active, on the same sink. Nothing moves.

So the only party that knows is the server, and [`audio::sink_watch`](../../src-tauri/crates/app/src/audio/sink_watch/mod.rs) asks it. It speaks the PulseAudio native protocol — pipewire-pulse serves it on PipeWire systems, PulseAudio itself elsewhere — through the pure-Rust `pulseaudio` crate, so the packages gain no runtime dependency. One thread (`sink-watch`, started by `default_device::spawn` where the other platforms start their default listener) subscribes to sink, stream and card events on one connection; on each event it reads the server's streams, clients and sinks on a second one — streams first, because the server removes a sink before it moves the streams off it, and the other order could see the old sink still listed under a stream already moved — then the card of any sink that left. Each reply is read whole before it is decoded: the client refuses a card port with a negative latency offset, and a reply abandoned halfway would put every later one out of step, so a card that cannot be read counts as present with no ports, and a reply that cannot be read skips one picture. **Our streams** are those whose client carries our process id in `application.process.id`, a property the ALSA plugin fills from inside the process, so it matches inside a Flatpak sandbox too.

[`decision::Tracker`](../../src-tauri/crates/app/src/audio/sink_watch/decision.rs) compares each picture with the last, stream by stream, and calls a loss only when what the stream played through is no longer there:

| What happened to the stream                                                        | Verdict                                                     |
| ---------------------------------------------------------------------------------- | ----------------------------------------------------------- |
| moved off a sink that still exists                                                 | not a loss — the default changed, or someone moved it       |
| moved off a sink that is gone, whose card went too (or which had none)             | **loss** — the device itself left                           |
| moved off a sink that is gone, on a card still here, whose port is now unavailable | **loss** — an HDMI or jack port unplugged, profile switched |
| moved off a sink that is gone, on a card still here, whose port is still usable    | not a loss — a profile switch (a Bluetooth call profile)    |
| same sink, and the port it played through became unavailable                       | **loss** — the jack pulled out                              |
| same sink, the active port changed and the old one is still usable                 | not a loss — a port picked by hand                          |

Four details keep it honest. It is keyed on the **stream's index**: an output WaveFlow rebuilds — a device picked in the app, the exclusive toggle, a recovery — closes the stream and opens another, which starts with no history, so a change made in WaveFlow is never judged as a move. A port counts as lost only on its way to unavailable: one already unavailable when first seen never does. And a stream that names a sink the server no longer lists is between the removal and the move, so the verdict waits for the next picture. And a card that stays when the sink goes is kept in view for two seconds (`DEPARTURE_GRACE`): the server removes a device's sinks before the device, so a picture can catch the stream moved and the card still listed, and the card vanishing — or the port dying — inside that window is the loss after all, wherever the server has moved the stream since; past it, or once the stream is moved off a sink of that card that is still there (someone chose to leave the device), the profile switch stands.

**What a loss does.** The stream is healthy, only somewhere else, so nothing is rebuilt. With `audio.pause_on_device_loss` on and something playing or loading (or a [music video](ui.md#music-videos) open), it pauses through `player_actions::pause` — the media keys' pause, which reaches the clip when one is open — and posts the same `paused-device-lost` notice the rebuild posts on the other platforms. Play resumes on the device the server chose, as it does there after a park. **WirePlumber may pause first.** Since 0.5 it pauses a media player itself, over MPRIS and matched by process id, when the sink its stream played on is removed (`linking.pause-playback`, on by default) — measured: its `Pause` reached WaveFlow before the watch's verdict. It covers a sink that goes, not a jack pulled out of a built-in card, where no sink does: the reported case, which only the watch catches. When the verdict finds playback paused less than two seconds ago (`SharedPlayback::paused_within`), that pause is the loss's own, and the watch only posts the notice. **Fail-soft**: with no server to ask, or one that restarts, the thread logs once, retries with a backoff (5 s, doubling up to 5 min), and playback behaves as it did before. A reply that takes more than five seconds counts as a server that hung, and the connection is dropped and made again; the events connection has no such limit, since a quiet server is a normal one. The socket is looked for as libpulse decides it: a `PULSE_SERVER` that is set is the only choice, followed when it names one local socket (`unix:/path` or `/path`, as a Flatpak sandbox sets it) — a list, a remote server or a machine prefix is resolved by libpulse at connect time, and rather than guess and watch another server than playback's, the watch stays off; otherwise `$PULSE_RUNTIME_PATH/native`, then `$XDG_RUNTIME_DIR/pulse/native`.

Not covered: a PipeWire system without pipewire-pulse (the watch finds no socket); a jack on a card without jack detection (the port stays `unknown`, and the server does not switch away from it either); and a music video's own sound, which plays from the webview's process — it is paused only through our stream, so not when the engine's output is pinned to another device than the one that left.

Two gates keep the recovery from thrashing:

- **`RebuildGate`** (`REBUILD_SETTLE_WINDOW`, 2 s) — one rebuild per burst of device errors, and also the gate a default-device change goes through (see above). `begin_deliberate_output_change()` opens the same window around a mode toggle, because seizing the endpoint exclusively kicks the outgoing shared client off it and that self-inflicted `DeviceNotAvailable` would otherwise schedule a rebuild that undoes the switch. Both paths that arm the gate release it through `RebuildGateGuard`, on every exit including a panic — a rebuild that bailed out while `armed` stayed latched would leave no later device event able to schedule anything.
- **`FlapWindow`** (`EXCLUSIVE_FLAP_THRESHOLD` / `EXCLUSIVE_FLAP_WINDOW`) — a device that resets on every exclusive grab gives up on exclusive for the rest of the session (session-only: the persisted preference is untouched, so the next launch tries again). Cleared by an explicit toggle or device switch.

Every failure path that ends with no output thread at all publishes `exclusive_output_active = false` + the event before returning the error — a toggle describing a stream that no longer exists is the exact shape of #405.

### Saying what actually happened

Playback can become something other than what was asked for, and for a long time the only trace was a log line — `player:error` reached a `console.error` and stopped there, and the three exclusive backends each fall back to shared mode on their own. #597 closes that, with two registers that must not be confused:

- **`player:error` is a fault.** The device went away, the file would not open, the decoder crashed. It carries a technical `message` — kept, because that is what a bug report needs — and a `kind` (`device-lost`, `track-failed`, `stream-failed`, `decoder-crashed`, `decoder-stopped`, `offline`) the UI turns into a sentence in the user's language. The message rides in the tooltip; the sentence is what is on screen. An unknown kind falls back to a generic sentence rather than rendering a raw key, so a frontend and a backend of different vintages still say something sane.
- **`player:notice` is not.** Exclusive requested and refused, DoP refused by the DAC, playback parked because the device went away (#617). Nothing failed — playback works — it simply contradicts a choice the user made, and that reads differently. `AudioEngine::publish_output_mode` decides, because it is the single place a successful open records what it opened _as_, and `announce_output_notice` emits **only on a transition**: a DAC that never accepts exclusive says so once, not at every track.

`AudioEngine::output_mode` is the same question asked as state rather than as an event: `shared`, `exclusive`, `dop`, or `exclusive-refused`. It is computed in the engine, under one acquisition of the output lock, so the badge in the player, the notice and the Settings card cannot drift apart. `exclusive-refused` is precisely the state the UI could not name before: `player_get_exclusive_output` reports what _engaged_, and nothing reported what was _asked for_.

**And why it was refused.** "Refused" alone sent people looking in the wrong place, so each backend marks the cause it can see on the error it returns (`AppError::ExclusiveRefused { reason, detail }`, `ExclusiveRefusal`): **busy** — another application holds the device (WASAPI `AUDCLNT_E_DEVICE_IN_USE` 0x8889000A, ALSA `EBUSY` that the reservation did not release, CoreAudio hog mode owned by another process); **not allowed** — Windows forbids exclusive use of the device (`AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED` 0x8889000E, the "Allow applications to take exclusive control" box); **format** — the device offers nothing the stream could use (WASAPI `AUDCLNT_E_UNSUPPORTED_FORMAT` or the format probe, an ALSA hardware parameter rejected); **unknown** otherwise. WASAPI reads the `HRESULT` in its error text, the codes being stable; ALSA and CoreAudio set the reason where they detect it. `spawn_output_with_mode` stores it on `SharedPlayback::exclusive_refusal` when it falls back (cleared before every open), the notice becomes `exclusive-refused-busy` / `-not-allowed` / `-format` (plain `exclusive-refused` for unknown), and `player_get_exclusive_output_state` returns it as `refusal`, so the Settings card says what to do: close the other app, turn the Windows option on, or nothing — the device cannot.

**A track that will not open is the decoder's to report, however it was reached.** A queue step, an auto-advance and the first track of a queue just started (`play_tracks_with_intent`, behind a double-click, an album or playlist play, files opened from the system) all hand the track to the decoder, whose failed open emits `player:error` — `track-failed` for a file deleted since the scan, `network-source-lost` for a share known to be down, answered from memory without asking the network — and leaves the player `Idle` on that track ([`open_failure_report`](../../src-tauri/crates/app/src/audio/decoder/mod.rs)). Until #1065 the start of a queue checked the file itself and returned an error without sending anything: the queue was already replaced and the player bar already showed the new track, while the previous one played on and nothing was said. The only check left before the decoder is the linked server copy of a local file that is gone (`server_stand_in`), which plays instead when there is one; a track the user set to play `server_first` is opened from the server copy before that ([Where a linked track plays from](library.md#matching-with-the-server)). Nothing here marks the row unavailable — `is_available = 0` belongs to a scan that can vouch for the folder, and a drive that is merely unplugged is not a deleted file. On the frontend, `playTracks` still shows the clicked track before the round-trip; when the command is refused before reaching the decoder (no profile, a database error), it puts back the track that is still playing, re-reads the engine's state and raises the generic alert, unless a newer pick or event has replaced the label since.

On screen, `PlayerContext` owns both listeners and keeps one slot — the newest message describes the situation, and stacking them would nag. `PlaybackAlertToast` renders it in the two registers; `AudioQualityFooter` carries the badge, for the three modes that say something. Shared mode gets no chip: it is the normal case, and a badge on every track is noise rather than information.

### Playing at the track's own rate

Exclusive output takes the system mixer out of the path, but the sample rate stayed a **preference**: every backend opened at a rate the _device_ offered and the decoder's resampler met it. Better than the system doing it — it is our resampler and nothing else is mixed in — but not the same as the source reaching the DAC untouched, which is why the word "bit-perfect" left the exclusive-output copy in #577.

`audio.match_source_rate` (#600) is the other half, and it is **off by default**. Not because it is worse: reopening the device costs an audible gap, so every rate change becomes a break in the music, and for most listeners our resampler with nothing else in the path is the better trade. The preference is what decides, and the decision is stated rather than discovered.

It avoids the resampler rather than abolishing it: a transposition, or a speed other than 1× with **Keep pitch** off, feeds rubato a deliberately false source rate whatever the device is opened at, and that is the user asking for it. With it on, the decoder asks for the track's rate **after** `ActiveStream::open` — that is when the container has told us what it is — and before the first packet, because the resampler is built against whatever the output ends up at. Four conditions rule it out, in order: the preference, a DoP format that already pinned the rate (a demand must not be fought by a preference), an output that does not own its device (in shared mode the mixer is in the path whatever we open at), and a container that declares no rate at all — AAC in MP4 only reveals its rate once decoding starts, and re-clocking a DAC to a guess is worse than resampling.

`RequestedFormat` is what carries either demand to the backends, and the difference between them is what a refusal means: DoP fails the open (the caller then plays DSD → PCM), a rate request falls back to a rate the device does offer. Per backend:

- **WASAPI** — the track's rate goes to the head of the candidate list, on each layout the device offered, with the device's own rates kept behind it (`layouts_at_requested_rate`, pure and unit-tested). Deduped on the (rate, channels) pair actually probed, since each probe is a COM round trip.
- **ALSA** — the rate rides into `open_pcm_negotiated` as the one to ask the card for, ahead of whatever the last stream opened at. `set_rate` is asked with `ValueOr::Nearest`, so a card that cannot do it opens at what it can.
- **CoreAudio** — the device is re-clocked through the same `find_matching_physical_format` + `set_device_physical_stream_format` the DoP path uses, with the same guard putting the old format back on every exit path. Without that, quitting a 96 kHz track would leave every other app on the machine talking to a DAC clocked at 96 kHz.

**The guard that keeps this from thrashing** is `AudioEngine::last_requested_rate`: the next track compares against what the last open _asked_ for, never against what it got. A device that refused 96 kHz has its own rate installed, and comparing against that would tear the output down and rebuild it for every single track, forever. It is recorded inside `publish_output_mode`, so an open that asks for nothing in particular — a device switch, a mode toggle — clears it rather than leaving a stale rate behind. A track-level request that names no rate — the DoP check every PCM track goes through, a remote or HTTP load putting the output back on PCM, the test tone — only ever reopens to leave DoP and leaves the rate alone (`track_needs_reopen`). It used to read as a request for "no rate in particular", which differs from any matched rate, so with the preference on every track reopened the output twice: to the device default for the DoP check, then to its own rate.

The pill in the pipeline popover needs no change: it already compares the source rate against the output rate, so it starts telling the truth when this is on and stops the moment a device refuses.

## Output test tone

**Settings → Output → Test the output** plays a 1 kHz beep on the left, then on the right, then on both, or on a surround output a beep on each speaker in turn, and the card shows which beep is sounding along with the format it was generated at: the device, the rate, the sample format, the channel count, and whether the stream is exclusive or shared. In shared mode the card says that the system mixer converts to the device's own format afterwards, since what we hand over is then not what the DAC receives.

- **Generated, not decoded.** [`audio/test_tone`](../../src-tauri/crates/app/src/audio/test_tone.rs) is pure arithmetic on frame numbers: the stream's rate and channel count, −18 dBFS, 800 ms beeps with 300 ms gaps and 15 ms raised-cosine ramps so neither edge clicks. The beeps go to speakers rather than to channel numbers, since an output can be in another order ([`ToneSequence`](../../src-tauri/crates/app/src/audio/test_tone.rs)): the front, the LFE on a 60 Hz beep that a subwoofer can actually play, the back, then the sides. A single-channel output plays all three stereo beeps on that channel, and so does the front pair of a wide output with the mono switch on, which leaves the other speakers nothing to come out of. No resampler, ReplayGain, EQ, balance or stereo width runs on it. Volume and normalize still apply, because the output applies them to everything it plays, and the mono switch folds the tone the way it folds a track, so the card warns when mono is on.
- **Its own loop on the decoder thread.** `AudioCmd::PlayTestTone` is handled from the idle loop by `play_test_tone`, never through `play_track`: there is no file, no play to credit, no position for the player bar. It is not a load, so it carries no intent and is never recorded as the last load, and a rebuild never replays it. It first empties the ring silently (a paused track's tail may still sit there) and puts a DoP output back on PCM, since a DoP output reads every ring value as a DSD word. Each beep is reported on `player:test-tone` when the output **plays** it, which is what was pushed minus what still waits in the ring, not when it is pushed a ring's length earlier. The output's sample counter is put back afterwards: the tone is nobody's position. A load, a `Stop` or an output rebuild ends it at once, and a load is handed back through `pending_cmd`. A setting sent meanwhile (volume, normalisation, mono, crossfade, ReplayGain, gapless, speed, balance, stereo width) still lands, through the same `apply_setting` the idle loop uses: with no track to apply them to, both loops used to drop every one of them, so the engine kept the old value until the next launch restored the row while the switch on screen said otherwise.
- **A track in progress is parked, not lost.** `AudioEngine::play_test_tone` reads the position, sends `Stop` and parks the session exactly as a rebuild parks a paused one ([What a rebuild puts back](#what-a-rebuild-puts-back)). The track shows as stopped, and Play picks it back up where it was.
- **The sample format is published by every backend** next to the rate: `SharedPlayback::sample_format` (`OutputSampleFormat`). WASAPI and ALSA report the format they negotiated, CoreAudio and cpal the one they hand to the system (`f32` in hog mode, whatever the device's default config is in shared mode), and a DoP stream `dop`.

## Keeping the computer awake

A desktop that sees no input for its idle delay suspends whatever is playing — reported on GNOME, where the idle suspend runs in the middle of an album. [`power.rs`](../../src-tauri/crates/app/src/power.rs) holds a sleep inhibitor while the player is `Playing` and releases it on pause, stop, idle, or when **Settings → General → Listening behaviour → Keep the computer awake while playing** is turned off (`profile_setting['playback.keep_awake']`, on by default, read on every profile load). It never blocks a suspend the user asks for: closing the lid or choosing Sleep still suspends.

- **Linux** — the XDG desktop portal's `Inhibit` with the suspend and idle flags, which GNOME and KDE route into their own power management, and which works inside the Flatpak without extra permissions; released with `Request.Close` on its handle. A logind `idle` lock would not reach GNOME's auto-suspend, and a logind `sleep` lock in `block` mode would refuse even a requested suspend. Without a portal (a bare window manager) the call fails, is logged, and nothing else changes.
- **Windows** — `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`, cleared with `ES_CONTINUOUS`. That state belongs to the calling thread, which is why one worker thread (`waveflow-power`) owns the inhibitor for the life of the process.
- **macOS** — nothing: `coreaudiod` holds its own assertion while audio plays.

**The display, for the theater view.** The [theater mode](ui.md#theater-mode) of the immersive view asks for more while it lasts (`player_hold_display`): the screen kept on too, so a display read from across the room does not go dark between two songs. The worker holds one of two levels, decided by a pure `wanted(playing, enabled, display, seen)` (unit-tested): nothing while paused; the display while the theater view holds it and the main window is on screen, whatever the setting, which is about a suspend in the middle of an album; otherwise the system, if the setting is on. "On screen" comes from `webview_memory::sync` (not minimized, not hidden to the tray), on every platform: the page itself still reports `visible` in a hidden WebView2 window. A change of level releases the old inhibitor before taking the new one — on Windows both are the same thread state, and the old one's drop would clear the new. Windows adds `ES_DISPLAY_REQUIRED`; the Linux portal's `idle` flag already keeps the screen from blanking; macOS runs `caffeinate -d -w <pid>`, killed when the hold ends and tied to the process so a crash cannot leave the screen held. Not persisted: the view gives the hold back when it leaves theater mode or closes.

The decoder's `transition_state` feeds it (a non-blocking send), skipping `Loading` so the lock is not dropped and retaken between two tracks. Process-wide like the offline mode, so the profile settings loader reaches it without an `AppHandle`.

## OS media controls

[`media_controls/`](../../src-tauri/crates/app/src/media_controls/mod.rs) bridges the engine to the OS overlay, through [`souvlaki 0.9`](https://crates.io/crates/souvlaki) on Windows and macOS and through an MPRIS object of our own on Linux. A dedicated thread owns the platform backend; the rest of the app talks to it through `MediaControlsHandle` (metadata, playback state, shuffle and repeat).

- **Windows** — SMTC. Now-Playing artwork is served to SMTC over a tiny localhost HTTP shim because Windows expects a URL, not a file path. souvlaki drives the session's buttons, timeline and metadata but never its `ShuffleEnabled` or `AutoRepeatMode`, so [`media_controls/smtc.rs`](../../src-tauri/crates/app/src/media_controls/smtc.rs) handles those two on the same session. Nothing had to be replaced for it: `ISystemMediaTransportControlsInterop::GetForWindow` hands back the window's one session object — measured, a second call on the same window returns the very `IUnknown` souvlaki holds, and a value set through either handle is what the shell reads. The module takes its own handle on the main window, sets the two properties and handles `ShuffleEnabledChangeRequested` / `AutoRepeatModeChangeRequested`; its handlers come off the session when it is dropped. souvlaki also writes a field of the card only when it is given a value, so a track without a cover kept the previous track's thumbnail, and a station (which has no album) the album of the track before it: for a track without a cover the thumbnail is taken off through the session's display updater — the one souvlaki publishes with `Update`, so the card goes out once, without it — and an absent album or artist is written as an empty text. On macOS souvlaki builds the now-playing dictionary afresh on every call and copies the artwork over only when it is given a cover, and the MPRIS object republishes its whole `Metadata`, so neither keeps a field of the previous track. The `windows` features it needs (`Foundation`, `Media`, `Win32_System_WinRT`) are the ones souvlaki already turns on at the same 0.62, so no crate is added.
- **Linux** — MPRIS via D-Bus, published by [`media_controls/mpris.rs`](../../src-tauri/crates/app/src/media_controls/mpris.rs) over zbus as `org.mpris.MediaPlayer2.waveflow` (the name the Flatpak manifest lets the app own). It used to be souvlaki's, whose two Linux backends publish neither `Shuffle` nor `LoopStatus`: KDE's media widget greyed out both buttons for WaveFlow. The properties cannot be added from outside — they live on the same object, under the same bus name, as the rest of `org.mpris.MediaPlayer2.Player` — and a patched souvlaki would have been a fork to carry, so on Linux the object is ours and souvlaki is not a dependency at all. It answers what souvlaki's answered, property for property (a constant `mpris:trackid`, `Rate` 1, `CanRaise` / `CanQuit` advertised and ignored, `Volume` accepted and ignored), plus the two it lacked. The module knows nothing of the player: a call from the bus becomes a request handed to `media_controls`, which maps it.
  The object answers `Position` with the last value it was handed and never advances it, so `playerctl position` (and the lyrics clients built on it) used to read the start of the track until the next seek (#807). While playing, the controls thread re-reads the engine's position once a second (`POSITION_REFRESH`) and republishes it; it reads the engine's own clock, so speed, seeks and crossfade hand-offs are already accounted for, and it skips the publish when the engine has already left `Playing`. Each publish re-announces `PlaybackStatus` whether it changed or not, as souvlaki did: that announcement is what tells a widget to re-read `Position`, which by the specification never signals.
- **macOS** — MediaRemote (NowPlayingInfoCenter).

**Shuffle and repeat.** Shown in the overlay and changed from it, both ways where the platform library allows it:

| Platform | Shuffle                                                              | Repeat                                                       |
| -------- | -------------------------------------------------------------------- | ------------------------------------------------------------ |
| Linux    | `Shuffle`, read-write                                                | `LoopStatus`, read-write                                     |
| Windows  | `ShuffleEnabled` + `ShuffleEnabledChangeRequested`                   | `AutoRepeatMode` + `AutoRepeatModeChangeRequested`           |
| macOS    | `changeShuffleModeCommand` (souvlaki's `set_shuffle`)                | — souvlaki has no repeat command                             |

Repeat maps one to one: `off` ↔ `None`, `all` ↔ `Playlist` (MPRIS) / `List` (SMTC), `one` ↔ `Track`; an SMTC value this build does not know is ignored rather than read as off. Shuffle is a boolean on every platform while WaveFlow has three modes: on reads as either grouping (tracks or whole albums), and turning it on picks the grouping the listener last chose, as the player's own button and MPD's `random` do. A request for the state already in force does nothing (`ShuffleMode::switched`): a widget may write back the value it just read, and going through `set_shuffle_mode` again would re-shuffle the queue under the listener.

A request from the overlay goes through `player_actions::set_shuffle` / `set_repeat`, under the publish lock like the in-app commands, and is **saved before anything is told**. The overlay then learns the mode in force from `emit_options_changed`, which every change of shuffle or repeat already passes through, whichever surface made it (the in-app buttons, MPD, the overlay itself), and which also emits, before letting go of that lock, the `player:options-changed` every window's `PlayerContext` follows, so the windows hear two changes in the order the overlay does. `player_get_state` pushes the modes too, at launch and after a profile switch, and puts the very values it handed over in its snapshot. A change asked for in the shell is likewise a request on Windows: the SMTC events leave the published value alone, and `smtc` sets the new one when `emit_options_changed` hands it over. On Linux a write of `Shuffle` or `LoopStatus` is therefore a request, not a write: the setter forwards it and leaves the published value alone, so the `PropertiesChanged` zbus sends right after the `Set` still carries the old value, and the new one follows once it is saved. A request that fails to save leaves the widget showing the mode really in force. An unknown `LoopStatus` is refused with `InvalidArgs` rather than read as `None`. Only a value that changed is announced.

Tested over the D-Bus protocol itself, with no bus: the object is served on one end of a socket pair and a client on the other reads, writes and watches `PropertiesChanged` (zbus's `p2p`, a test-only feature). By hand, against the running app, `busctl --user` reads and writes the two properties on `org.mpris.MediaPlayer2.waveflow` (`get-property` / `set-property` on `/org/mpris/MediaPlayer2`, interface `org.mpris.MediaPlayer2.Player`), and `busctl --user monitor org.mpris.MediaPlayer2.waveflow` shows the signals. On Windows the shell's side is `Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager` — what the media flyout and quick settings read: a session's `GetPlaybackInfo()` gives `IsShuffleActive` and `AutoRepeatMode`, and `TryChangeShuffleActiveAsync` / `TryChangeAutoRepeatModeAsync` send the requests a click there sends.

Initialised after the main window exists (needs an HWND on Windows). State transitions are driven through `transition_state()` so the OS overlay flips at the same instant as the in-app controls; the brief `Loading` state is skipped to avoid a 50 ms "controls flash off" between tracks.

Play and Toggle from the overlay go through [`player_actions`](../../src-tauri/crates/app/src/player_actions.rs) rather than sending `AudioCmd::Resume` to the engine. The decoder only handles `Resume` inside its pause loop, so with nothing open it was dropped and Play did nothing at all — after a launch, and at the end of the queue (#609). `player_actions::play` resumes or loads the persisted resume point and never pauses; Toggle follows the tray's rule.

The overlay also learns about the restored track **at launch**: `player_get_state` publishes it paused, at its persisted position, starting no audio — and only while the engine holds nothing, since once a track is loaded the decoder's own transitions own the overlay, and that command runs again on profile switch and re-hydration. Before that the only caller of `update_metadata` outside live radio was `emit_track_changed`, on an actual track start, so there was no session for Play to appear on (#609). What the overlay is still never told is to advertise Previous / Next only when they would do something: `CanGoNext` / `CanGoPrevious` are always true.

The same `transition_state()` hook also feeds [`discord_presence.rs`](../../src-tauri/crates/app/src/discord_presence.rs) so the user's Discord profile mirrors the playing/paused state. Documented separately under [Integrations → Discord Rich Presence](integrations.md#discord-rich-presence).

## Playback speed and pitch

Speed from 0.5× to 2×, transposition from -12 to +12 semitones, and a switch for whether the speed keeps the pitch. **At 1× with no transposition none of this code runs**: no stretcher exists, no resampler is told anything but the true rate, and the samples are the ones they were, to the bit, in exclusive mode as anywhere. DoP stays at 1× with no transposition whatever the settings say, since its words cannot be processed ([`DopSpeedPin`](../../src-tauri/crates/app/src/audio/decoder/dop.rs)); the settings wait for the next PCM track, and the pipeline popover does not show them. What the track puts back at its end is the speed due then (`SharedPlayback::unpin_dop_speed`: a WaveSync session's 1×, an episode's, or the user's), not the one it found when it started.

### Mechanism

Two stages, in this order, each with one job ([`TimeShift`](../../src-tauri/crates/core/src/playback/stretch/mod.rs)):

- **The resampler** is told a fake source rate. Playing a file as if it were at `rate × factor` raises every partial by exactly `factor` and takes `factor` times less time. That is the transposition, and with **Keep pitch** off it is the speed too, as on tape: 1.5× lifts the pitch by about 7 semitones and costs next to nothing.
- **The stretcher** (Signalsmith Stretch, on the decoder thread) changes time only, by whatever the speed still needs: `speed × source rate / the rate the resampler was told`. The two together are always the speed, to the frame, so the clock, the analytics and every fade keep the one formula they had.

The library can transpose by itself, and does not here: measured on pure tones at 120 ms blocks, it is out by up to 5 cents at 440 Hz and 12 cents at 110 Hz, by a different amount per note. Through the resampler a tone lands within 0.2 cents at any of them. A transposed rate is rounded to a multiple of 10 Hz (under 0.4 cents): the ratio of a semitone is irrational, and unrounded the rate shares next to nothing with the output's, which grows rubato's FFT to a second long.

The stretcher sits on [`ActiveStream`](../../src-tauri/crates/core/src/playback/stream/mod.rs), after the resampler and before ReplayGain, so it works at the output's rate on the output's channels whatever the source: one instance per stream, any channel count, the phases of a 7.1 kept together. During a crossfade each track has its own, and the mix comes after. All of it stays on the decoder thread, and the clamp remains the last stage.

- **No delay, no length of its own.** The library needs 40 ms of input ahead of what it plays and answers 40 ms late, which left alone is a hole in every gapless hand-off and a clock that lags the audio. The first frames go in as pre-roll, its output delay is dropped, the resampler's delay is dropped on the way in, and the end is cut at `input / tempo`. Measured over a 62 s click train at 0.75×, 1.25× and 2×: the frame count exact, the speed within 2 ppm, no click more than 1 ms from where the speed says.
- **A limiter, on this path only.** A phase vocoder moves the phases, and with them the peaks: on a master limited to full scale they come out near 2.0, 0.2 to 0.5 % of the samples over 1, which the clamp would clip hard in about a third of all 10 ms blocks. [`PeakLimiter`](../../src-tauri/crates/core/src/playback/stretch/mod.rs) takes them under 0.98 with 2 ms of look-ahead and an 80 ms release, one gain for all channels. It is told the ReplayGain to come, so a loud master that gain brings back under keeps its peaks. Such a master plays about 1.4 dB quieter stretched than at 1×; the quiet ones are not touched.
- **80 ms blocks**, not the library's 120: on speech at 1.5× and 2× and on music at 2× the spectrum stays markedly closer to the source, at the same CPU.

Why this library is in [Choosing the library](#choosing-the-library).

### A change during a track

`SharedPlayback::speed_dirty` is polled once per `'pkt` iteration, and the pitch settings are compared there with what the stream was built for, whoever wrote them: the profile restore writes them too, with nothing to tell it. DoP has no stream to compare; the next PCM track takes the current values when it opens.

Every active stream is rebuilt (primary and prepared next), the local buffers are cleared and the ring is drained, so the audible transition is < 20 ms. Changing the pitch lock at 1× with no transposition changes no audio, and costs nothing (`TimeShift::same_audio`).

**The file goes back to the position handed to the device** (`written_position_ms`). What the ring and the buffers held was the audio right after it, and the device plays out what it holds, so going back to the position heard would play that again. Decoding on from where the decoder had got to skipped that audio, up to a ring's worth per change, with the clock staying behind: the lyrics ran late after each one. Not during a fade (the swap at its end restarts the clock on the incoming track), nor on a live stream, which has nowhere to go back to.

### Position continuity

`set_playback_speed` snapshots the position handed to the device (`written_position_ms`) **at the old speed**, rebases `samples_played` to 0 and stores the snapshot in `base_offset_ms` before flipping the speed atomic. Without this, the next call to `current_position_ms()` would re-scale the existing samples_played counter by the new factor — the progress bar would jump backwards (slowing down) or forwards (speeding up) at the exact moment the user changed speed. What the device still holds is the audio just before that snapshot, so the heard position plays it out rather than jumping to the snapshot (`rebase_clock`); it is counted at the new speed, which moves the heard position by the difference over the latency. Tested in [`audio/state.rs::speed_change_preserves_position_continuity`](../../src-tauri/crates/app/src/audio/state.rs). The pitch lock and the transposition leave the position alone: it scales by the speed however the speed is made.

### Analytics accounting

Both `current_position_ms()` and `session_listened_ms()` multiply the wall-clock delta by the active speed, so analytics credit and the 15 s "Recently played" threshold fire on **track-time covered**, not wall-clock listened. Listening to a 6 min track at 2× for 3 min wall-clock counts as 6 min of that track for the heatmap / Top Tracks aggregates. A change of speed or pitch during a listen keeps what was heard (`SharedPlayback::rebase_clock`, carried as time because it was counted at the old speed): it used to start the count over, so a change at 4:50 of a 5:00 track left 10 s of listening, no completion and no scrobble. A seek or a new track does start over.

### Fades and AutoMix

Nothing is turned off. `MixWindow::automix` places a fade in output frames from track time and the speed, and `faded_track_ms` sums what the fade has taken at the speed of each chunk, both of them unchanged, since a frame out is still `speed` frames of track. A plain fade is its length of track time too (`MixWindow::over_track_time`), so at 1.25× a 6 s fade lasts 4.8 s on the output, as long as what is left of the track. A stretched stream starts on its first frame, so `ActiveStream::output_delay_frames` is 0 there and AutoMix has no delay to take off. The gapless swap hands over at the exact end of the outgoing track.

### Persistence & commands

`profile_setting['audio.playback_speed']`, a decimal stored as text (`value_type = 'string'`, like `ui.zoom_level` and the two ReplayGain gains): the table's CHECK has no decimal marker, and the `'float'` it used to be written with was refused on every write, silently, so the speed and the two gains reverted on each launch. `audio.keep_pitch` (bool, default on) and `audio.pitch_semitones` (int, default 0) sit beside it. Restored at launch and on a profile switch via a raw atomic write — NOT through `set_playback_speed`, because the rebase would otherwise move the persisted resume point off the persisted value. A speed sent while nothing plays is stored the same way. Tauri surface: `player_set_speed(value)` + `player_get_speed`, `player_set_keep_pitch(enabled)` + `player_get_keep_pitch`, `player_set_pitch_semitones(value)` + `player_get_pitch_semitones`. Frontend hydrates all three on mount and on a profile switch. The pitch lock and the transposition count among the Settings' "n modified · Reset" under Playback; a reset tells `PlayerContext` by `PITCH_RESET_EVENT`. A podcast episode [holds a speed of its channel's](podcasts.md#speed) for as long as it decodes: this setting is `SharedPlayback::user_speed_bits` meanwhile, not what plays, and the slider writes the channel's.

### UI

Speed lives inside the player-bar overflow ("⋯") menu — range slider (step 0.05) + five preset buttons (0.75 / 1 / 1.25 / 1.5 / 2) — with the **Keep pitch** switch and a **Transpose** stepper under them, rather than a dedicated pill, since most users never touch it. The stepper's value goes back to 0 when clicked. When speed ≠ 1×, the "⋯" trigger surfaces a compact `1.25×` badge in emerald so the user keeps a live indicator without opening the menu, and `+3` when only the pitch is moved. In the pipeline popover either one takes the bit-perfect pill away, and shows its own card. During a podcast episode a transposition does neither, since [it is not applied](podcasts.md#speed): the stepper is disabled and says so.

### Choosing the library

Measured over 1 368 renders, on a real podcast, four genres of music and synthetic signals, streamed in decoder-sized chunks on one thread. `LSD` is the spectral distance to the source realigned in time, lower is closer: an indicator, not a listening test.

| Engine                | Licence    | Build                                | CPU, stereo | CPU, 7.1 | LSD, speech 1.5× / 2× | LSD, music 1.25× | Why not                                                                  |
| --------------------- | ---------- | ------------------------------------ | ----------- | -------- | --------------------- | ---------------- | ------------------------------------------------------------------------ |
| **Signalsmith, 80 ms** | MIT        | C++14 headers                        | 1.3 – 1.6 % | 5 – 6 %  | 1.93 / 3.03           | 1.12             | chosen                                                                   |
| Rubber Band R3        | GPL-2+     | C++, one file                        | 12 – 24 %   | 45 – 57 % | 1.73 / 2.36           | 0.88             | closest to the source, ten times the CPU, 40 to 64 ms for its worst block |
| Rubber Band R2        | GPL-2+     | same                                 | 4 – 6 %     | 18 %     | 2.35 / 3.12           | 1.59             | tones 14 cents out, a sine at 0 dB SINAD                                 |
| Bungee                | MPL-2.0    | C++20, cmake                         | 1.3 – 2.7 % | 4 %      | 1.86 / 2.79           | 0.99             | 125 to 400 ms of delay; its crate forces `/MT`, which will not link here |
| SoundTouch            | LGPL-2.1   | C++                                  | 0.3 %       | 2 %      | 2.18 / 2.93           | 1.30             | 2 to 12 ms of jitter on attacks                                          |
| libsonic              | Apache-2.0 | Rust                                 | 0.05 %      | 0.15 %   | 1.77 / 2.48           | 1.13             | for speech: harmonics at 5 to 18 dB HNR on music                         |
| wsola                 | MIT        | Rust                                 | 8 %         | 38 %     | 1.92 / 2.71           | 1.25             | no pitch control                                                         |
| timestretch           | MIT        | Rust                                 | 2 – 5 %     | refused  | 2.80 / 3.02           | 2.19             | stereo only, speed 1 000 to 1 650 ppm out                                |
| pitch_shift           | MIT        | Rust                                 | 1.6 – 4 %   | 11 %     | 6.3 / 2.7             | 4.67             | level down by up to 12 dB, stereo phase broken                           |

The crates that wrap these C++ libraries generate their bindings with `bindgen`, which needs libclang, and neither `org.gnome.Sdk` nor the `rust-stable` extension has it (`signalsmith-stretch` fails to build there, reproduced). So the headers are vendored under [`crates/core/vendor/signalsmith-stretch`](../../src-tauri/crates/core/vendor/signalsmith-stretch), `build.rs` compiles a small shim with `cc`, and the FFI is declared by hand. Upstream version: 1.3.1.

**It is the only C++ in the app, and on Windows that matters.** The Windows binary links its C runtime statically and needs no redistributable; a `std::vector` makes it import `MSVCP140.dll` for one function, and then it does not start on a machine without one. The shim defines that function and `build.rs` stops the header from declaring it imported. `the_cpp_runtime_is_not_imported` fails if anything brings the import back. Linux and macOS link their system C++ library, which WebKitGTK and the system already need.

## How an audio setting is saved

A setting lives twice, in a `profile_setting` row and in the engine's process-wide state, and [`commands/player/settings.rs`](../../src-tauri/crates/app/src/commands/player/settings.rs) is the one way from either to the other. `SettingType` can only name a marker the table's CHECK accepts.

- **Saved, then applied.** `save_then_apply` writes the rows of a change in one transaction, then hands the value to the engine, and returns the write's error: a value the database refuses never reaches the engine, and the control rolls back to what both still hold. Two exceptions: the equalizer applies first, because the engine is what expands a preset into its gains, and undoes the change when the save fails (the `player:eq` that follows resyncs every EQ surface); the output device is saved after the switch, since opening the device is what tells a usable choice from one that is not.
- **One turn for all of them.** `SETTING_TURN` is held from the row to the engine. Without it two changes of one setting, two quick clicks on a switch or the same one in two windows, could be saved in one order and applied in the other: the switch then said one thing and the sound another, until the next launch. The exclusive output, the output device and the volume are not under it.
- **A restore takes the same turn.** `restore_profile_audio_settings` runs at launch, on a profile switch and in every `player_get_state`, so each time a page opens. It reads every row, then applies them in one step, and applies nothing once another profile is active: a change made while a page opened is no longer put back, nor are the settings of a profile that was just left. A page opening (`SettingsRestore::Rehydrate`) leaves the speed as it is: a change of it is the decoder's to apply, which moves the clock at the speed before it. A launch or a switch (`SettingsRestore::Activate`) also sends the settings that go through the decoder's queue, after storing them: a change made in the profile being left can still be waiting there, behind a track slow to open, and would be applied over them.
- **The volume is heard first.** A slider cannot wait for the database, so `player_actions::set_volume` applies the level at once and saves it after. Of two levels the row keeps the one set last in its profile (`save_volume`, ordered by the count of the user's volume writes), and a level is saved into the profile it was heard in (`hear_volume`: both under the profile lock). A profile switch does not put the row back over a level set since the switch, and a page opening leaves the volume alone: the profile's own came back when it was activated, and what the engine holds since is newer than the row.


## Playing files without importing them

A file can play without becoming a library track: opened from the system (a double-click, "Open with WaveFlow", `waveflow song.flac` in a terminal) or from the app. [`external_playback`](../../src-tauri/crates/app/src/external_playback.rs) holds the rules; [`player_play_paths`](../../src-tauri/crates/app/src/commands/player/external.rs) is the command.

- **What plays.** A file as it is, a folder as the audio files under it in name order (its `.waveflow` branch skipped, as the scanner skips it), at most 5 000 files. Anything else named is passed over.
- **A library file stays a library track.** When **every** file opened is an available library track (matched on `track.file_path`), they play through the ordinary queue (`player_play_tracks`), keeping likes, ratings, history and lyrics cache. A mix plays them all as files rather than split one open across two queues.
- **Otherwise nothing is written.** The files' queue lives in memory on the same `DetachedSession` the remote queue uses ([`remote_playback`](../../src-tauri/crates/app/src/remote_playback.rs)), so it takes over next / previous, media keys and the end of a track while active, under the same ordering rules (#622): nothing is installed for a superseded intent, and an install the user overtook while it started is undone only if still ours. Starting one clears the other, and a channel's episodes ([podcasts](podcasts.md#playing-an-episode)) are a third such queue; a library track, a radio stream or a profile switch clears them all. The sleep timer's "end of this track" stops either queue at the end of the track, as it stops the library one; until now a remote queue played on past it. Each file plays under a fresh negative id, through `AudioCmd::LoadRemoteFileAndPlay` with `DetachedOrigin::File`, so it records no `play_event`, no statistics and no scrobble — the decision for a file played in passing, like radio.
- **Once the last file has ended, Play goes back to the library** (#1134). The files' queue is not kept as a resume point (the resume point only ever names a library track), so `resume_last` loads the library's stored point, the last library track and where it was left, and that track replaces the file in the player bar. To hear the file again, open it again. A seek made on the ended file is not held for that Play, which would start the library track at its position (#1129).
- **Its tags are read when it plays**, not when it is queued (a folder of a thousand files reads one): title (else the file name), artist, length, ReplayGain, and the cover — embedded, else the folder's — written under its hash into the metadata artwork cache, where the asset protocol can serve it. DSD reads its own container; a file whose tags cannot be read still plays, its length from the decoder's probe.
- **On screen** it is told apart by `isFileTrack`: a negative id with a `file_path` (`player:radio-metadata` carries `is_file` and the path; radio and remote tracks leave the path empty). It has no library affordance (`isStreamTrack` covers it: no ♥, no start radio, no slideshow, no file menu), keeps Previous / Next / Repeat like a remote track, no Shuffle, and its queue shows in the remote queue's view (`RemoteQueueView source="file"`, in the panel and the mini-player). Its lyrics are its own first, then looked up by artist and title, and render synced (#1128): `fetch_file_lyrics` runs the local tiers of the [lyrics waterfall](integrations.md#lyrics-providers) on the file itself — the tag, the sidecar beside it, the description — and only then the query lookup Web Radio uses; `lyrics.prefer_lrclib` swaps the two, as for a library track. With no row to key it on, nothing local is cached, and the path is read only when it is a file of the session's queue. It used to go straight to the query lookup, so offline, or for a song no provider has, the panel stayed empty with the `.lrc` right beside the file.
- **From the app.** A drop on the window offers two targets, **Play now** and **Add to the library** (see [Drag-and-drop import](library.md#drag-and-drop-import)); the "Play without importing" button in the sidebar's _My music_ header opens a menu with **Play files…** and **Play a folder…**, also bound to `Ctrl+O` and `Ctrl+Shift+O`. All of them end in [`playWithoutImporting`](../../src/lib/openToPlay.ts), which hands the paths to `player_play_paths`; the file picker offers the extensions the scanner takes. A failure, from the picker or from the command (a folder with no audio file in it), goes through the playback alert as `files-failed` / `picker-failed`, emitted as a `player:error` from the frontend, since none of these paths has anything else on screen to show it.
- **The command line.** [`launch_args`](../../src-tauri/crates/app/src/launch_args.rs) reads the files a launch was opened with — the first launch from its own arguments once the profile is open, a later one from what the single-instance plugin hands the running instance, relative paths taken from its working directory. Options are skipped; the Flatpak's `%U` arrives as `file://` URIs and is converted. macOS passes no arguments: it sends `RunEvent::Opened` with file URLs, at launch as well as later, read by `paths_from_urls`. **Files that arrive together play together**: Windows starts the program once per file when several are opened at once, so each reaches the running window on its own, a moment after the last, and played as they came each would replace the queue the one before had started. `play_when_ready` gathers them until none has arrived for 400 ms (at most 3 s once the player is up; the wait for the player at a cold start gathers too), each file once, then plays them as one queue: in the order given when one launch brought them all, in path order when several did, since those reach the window in no reliable order (installed and measured: three files opened together arrived third, second, first). The open's load intent (#622) is claimed as soon as the engine exists, not when the files finally play: a track the user picks during the wait is the newer choice, and the files give way to it. On macOS the window is brought forward when files are opened, as the single-instance callback does elsewhere, except while the splash still stands at a launch, whose handoff reveals it once painted.
- **Opened from the system.** The installers offer WaveFlow for the formats it plays (mp3, flac, wav, aiff/aif, ogg/oga, opus, m4a, aac, wv, ape, dsf, dff) and make it the default for none: the default player stays the user's choice. `.mp4` is left out, since it is a video type first.
  - **macOS**: `bundle.fileAssociations` in [`tauri.macos.conf.json`](../../src-tauri/crates/app/tauri.macos.conf.json), one per format with its MIME type, role `Viewer` and rank `Alternate` (`LSHandlerRank`): listed under _Open With_, never picked over the owner. No `exportedType`, so WaveFlow declares none of these types as its own. **They are declared for macOS only, on purpose**: on Windows Tauri's associations write each extension's default class (NSIS `APP_ASSOCIATE`, advertised `ProgId`s in the MSI), making the installer the default player for every format. A `tauri.windows.conf.json` setting them to `null` cannot remove them: the CLI merges the base config, then the platform file, then the `--config` overlay — and [`scripts/tauri.mjs`](../../scripts/tauri.mjs) passes the whole `tauri.conf.json` as that overlay, which puts them back.
  - **Linux** (.deb, .rpm and the AppImage, so the AUR and COPR packages too): a desktop template of our own ([`linux/waveflow.desktop`](../../src-tauri/crates/app/linux/waveflow.desktop)) lists the same formats as `MimeType`, with the legacy aliases (`audio/x-flac`, ...). Tauri's default template has `Exec=waveflow` with no field code, so "Open with WaveFlow" started an empty window; ours passes `%F`. The Flatpak's own entry lists the same types and launches with `%U`.
  - **Windows**: NSIS hooks ([`windows/open-with.nsh`](../../src-tauri/crates/app/windows/open-with.nsh)) and a WiX fragment for the MSI ([`windows/open-with.wxs`](../../src-tauri/crates/app/windows/open-with.wxs)) write instead the `WaveFlow.Audio` ProgID, `.ext\OpenWithProgids` (the _Open with_ entry), `Applications\<exe>\SupportedTypes` (no entry for other types), and `Capabilities` + `RegisteredApplications` (WaveFlow listed in _Settings > Default apps_, where the user can choose it). NSIS writes under the hive its install mode picked and tells Explorer (`SHChangeNotify`); the MSI installs per machine. Uninstalling removes only WaveFlow's own values: the extension keys are shared with the other players, and an update leaves them in place, as it leaves the shortcuts.
- **Handed over by another player.** QuickPlay, the standalone player that opens a file in a blink, can hand what it is playing to WaveFlow and stop: WaveFlow carries on with the same queue, the same track, at the same position, playing or paused as it was. The contract is [`waveflow_core::handoff`](../../src-tauri/crates/core/src/handoff.rs), so both programs build it from the same code: a `Handoff { version, paths, index, position_ms, playing }` the sender writes to a file in the temporary directory, then `waveflow --handoff <file>`. A file rather than the JSON on the command line, which Windows caps at 32 767 characters, a few hundred paths. [`launch_args::open_when_ready`](../../src-tauri/crates/app/src/launch_args.rs) sees the option before any file and reads the handoff, at a cold start or through the single-instance plugin, without the gathering: it names its whole queue. The file is removed after reading only when it is one the sender writes (its name, in the temporary directory), so `--handoff` cannot delete anything else. [`take_over`](../../src-tauri/crates/app/src/external_playback.rs) drops the paths no longer there, keeps the current track's place (else the next one's, and then from its start), and plays as `player_play_paths` would: library tracks through the queue when every file is one, files otherwise. The position rides on the file's load; for the library queue a `Seek`, then for a paused handoff a `Pause`, follow the load down the channel, and the decoder reads both before its first packet, so nothing is heard. Neither goes out for a load the user overtook. A field added to the format later is ignored by an older WaveFlow; a format newer than it reads (`version`) is refused, rather than played wrong.

## Live radio: pausing it, and HLS

A station is not decoded from the socket. [`audio::live`](../../src-tauri/crates/app/src/audio/live.rs) opens it on the decoder thread, then a thread of its own (`radio-ingest`) reads it into a bounded buffer ([`waveflow_core::playback::timeshift`](../../src-tauri/crates/core/src/playback/timeshift.rs)) and the decoder reads the buffer. A pause stops the decoder, not the stream, so playing again resumes where the pause was, behind the live edge by as long as it lasted. Before, a paused station sat on an unread socket: measured on two Icecast servers, both dropped the connection within five minutes, and resuming played 8 to 12 s of stale audio before the stream ended.

- **Compressed bytes, bounded at 30 minutes.** What is kept is what the station sent — 16 KB/s at 128 kbit/s, 40 KB/s at 320 kbit/s (measured), so 29 MB and 72 MB for the whole span; decoded PCM would have been 635 MB. The bound is the station's rate times 30 minutes, between 4 MiB and 96 MiB; the rate is `icy-br` when the server sends it, otherwise measured over 20 s past the connect burst, and for HLS the bytes per second of segment duration. Only what the decoder has not read is kept — there is no rewinding past the pause point — so a station listened to live costs a few seconds of buffer. Past the bound the oldest audio goes and the reader jumps forward: MP3 and ADTS resynchronise on the next frame (measured: at most one undecodable packet).
- **How far behind live** is the time spent paused, up to the capacity: pausing is the one way to fall behind, since the stream keeps arriving and nothing reads it. `AudioEngine::send` tells the playing station's buffer when the pending pause changes (`live::note_paused`, the lifecycle of `pause_pending`: a `Pause` raises it, a `Resume` or a load clears it), and a station whose buffer did not exist yet — an HLS station takes a couple of seconds to open — starts paused if that is the last word. It is not read off the unread level: what a listener who never paused has in hand — the server's burst, the network's slack, the segments an HLS stream starts behind — measured between 2.7 s (FIP over Icecast at 128 kbit/s) and 17 s (an HLS stream of 10 s segments), so a level-based figure needs a floor to subtract, and a pause in the first seconds was taken for that floor and never shown. The ingest says it on `player:radio-timeshift` (`behind_ms`, `capacity_ms`) at most once a second, when it moved by a second or more, and every five seconds regardless, for a view mounted since (the frontend keeps the last report for the whole webview). The progress row, which a station has no use for, shows "Live" or "1:23 behind live" instead ([`LiveStatus`](../../src/components/player/LiveStatus.tsx)); **Back to live** is in the overflow menu, shown only while behind, and plays the station again — a new load with its own intent, which drops the buffer with the stream it replaces.
- **ICY titles are timed with the audio.** [`HttpMediaSource`](../../src-tauri/crates/app/src/audio/http_source.rs) hands each `StreamTitle` change to the buffer, which records it at the offset it arrived at and hands it back when the reader passes it; the source emits `player:radio-metadata` then. A time-shifted listener sees the title of what they hear.
- **An Ogg station names its songs in the stream.** It changes song by starting a new logical stream, whose comment header holds `TITLE` and `ARTIST`, and Icecast sends the current header to whoever connects. [`ActiveStream::watch_tags`](../../src-tauri/crates/core/src/playback/stream/mod.rs) hands them from the decoder thread to [`audio::live`](../../src-tauri/crates/app/src/audio/live.rs), which emits `player:radio-metadata`: the first stream's at the first packet, not at the open, so a load that overtook this one is served first; each later one when the reader reports the change, with the audio before it decoded and the audio after it not. A time-shift needs no bookkeeping: the reader reaches the header when the listener does (measured: a pause across a change held the new title back until the audio, 46.3 s against 47 s expected, where the server had moved on at 20 s). The title leads the sound by what the ring holds, about 0.5 s. The values are bounded at 512 bytes, on one line, and dropped unless a letter or a digit is left: stations do send an empty `TITLE`, or a lone `" -"`. A `TITLE` with no `ARTIST` is split on `" - "` like a `StreamTitle`, the shape Liquidsoap sends; a stream with no title clears the line back to the station, even if it names an `ARTIST` (a station's own name, often). Ogg only: a tag at the head of another stream says nothing about what plays now. Reading the headers also drains symphonia's metadata log, which nothing read before and which grew by a revision per song. **How many:** 624 of the directory's 62 397 stations (1 %) and 26 of its 3 000 most played declare Ogg. Of 45 listened to for 7 to 12 minutes, all really Ogg (Opus, Vorbis, FLAC): 14 carry a `TITLE` at the connection, some only the station's name, 10 changed it along the way, and the others name nothing but an encoder. Nine of the 45 also interleave ICY blocks in the Ogg pages when asked; of the four read, three carry a `StreamTitle` and one an empty one. So one gate takes both ([`TitleGate`](../../src-tauri/crates/app/src/audio/live.rs)): a change goes out once, since each starts a cover lookup, and once ICY has named a song it decides. What the stream said never reaches the log.
- **A dropped stream is reopened.** When a continuous stream ends or fails, the ingest waits 1, 2, 4, 8 then 15 s and opens it again; the new bytes follow the old ones, and the decoder resynchronises. After five attempts with no byte in between — a station that answers and closes at once counts as failing — the buffer ends with the reason and the track ends once what is left has played. Offline mode stops the ingest. A command that replaces or stops what plays (`AudioEngine::send`), and the `Unload` an output rebuild sends past it, release a decoder blocked on an empty buffer (`live::release_starved_reader`), so a click or a device change does not wait for a station that is reconnecting. Released once the command is queued, and the decoder serves a waiting command before it declares a stream's end, so the released stream ending is never taken for a track that finished.
- **Nothing here is the audio callback.** The ingest thread writes and the decoder thread reads under one mutex, held only to copy bytes; the callback never waits on either.

**HTTP Live Streaming.** 305 of the 3 000 most-played radio-browser stations (10 %) stream over HLS, and none played before: symphonia probed the `.m3u8` text and found no format. A URL whose path ends in `.m3u8`, or an answer typed `application/vnd.apple.mpegurl` / `audio/x-mpegurl`, is now polled as HLS ([`playback::hls`](../../src-tauri/crates/core/src/playback/hls/mod.rs)):

- **The playlist.** A multivariant playlist plays an audio rendition when it declares one (`#EXT-X-MEDIA:TYPE=AUDIO`), else its audio-only variant with the most bandwidth, else — video only — its lightest variant. Playback starts three segments from the live edge, as the specification asks; the playlist is asked again every target duration, half of it when nothing new appeared. Segments that fell out of the window during a stall are skipped and logged; new segments are told by the URI of the last one taken, so a playlist that numbers nothing (every reload starting at 0) is followed, and a numbering that went back (an encoder restarting at 0) picks up near the live edge again rather than waiting for it to catch up. A playlist with `#EXT-X-ENDLIST` ends the track once read. **Refused**: encrypted segments (`#EXT-X-KEY` other than `NONE`), fragmented MP4 (`#EXT-X-MAP`) and byte ranges of one file (`#EXT-X-BYTERANGE`, where fetching each URI would fetch the whole file) — none of 37 stations probed used any.
- **The segments.** Of the 37 probed, 30 were MPEG-TS (all AAC), 7 "packed audio" (ADTS behind an ID3 tag). [`ts::TsDemuxer`](../../src-tauri/crates/core/src/playback/hls/ts.rs) follows the program table to the first AAC (`stream_type` 0x0F) or MPEG audio (0x03 / 0x04) stream and appends its PES payloads; packed audio loses its ID3 tag. The decoder sees one ADTS or MP3 stream, hinted from the first segment. Demuxing measured 0.2 ms per 4–6 s segment; the three TS captures decoded without an error.
- **Bounded requests**: a playlist is read up to 1 MiB, a segment up to 16 MiB, each request within 30 s. Durations that are not ones (`inf`, `NaN`, over an hour) fall back to the target, and a byte rate outside 800 B/s – 1 MB/s is not trusted with the bound or the lag. An HLS station has no ICY: its title stays the station's.
- **The address rule of a station added by hand**: when the URL played is public, every playlist entry and every redirect must be public too (`web_radio_custom::may_open`) — a playlist on the internet cannot make the player reach the user's router; a station on the local network may name local segments.

**Not covered.** symphonia decodes AAC-LC only, so an HE-AAC stream — BBC 6 Music, several HLS stations, and the Icecast stations the directory lists as "AAC+" (335 of the 3 000) — plays its LC core at 22.05 or 24 kHz, without its upper band. That was already so before this and it stays so: [`rusty_aac`](#aac-beyond-symphonia) has an SBR decoder, but an ADTS header cannot declare SBR, so these streams read as plain AAC-LC and stay on symphonia.

## A-B loop

Musicolet-style intra-track loop. Two `AtomicU64` endpoints on `SharedPlayback` (`loop_a_ms`, `loop_b_ms`) — when both are set and `b > a`, the decoder loop in [`audio/decoder/track.rs::play_track`](../../src-tauri/crates/app/src/audio/decoder/track.rs) checks the playhead once per packet and seeks back to A whenever it crosses B. Skipped during a crossfade because the loop is a single-track concern (looping mid-fade would fight the cross-track mix). Auto-cleared on every `LoadAndPlay` so the new track doesn't inherit stale endpoints from the previous one.

Three commands cover the lifecycle: `player_set_ab_loop` (set one or both endpoints), `player_clear_ab_loop`, `player_get_ab_loop`. Each one emits `player:ab-loop` so the UI button + ProgressBar markers stay in sync across views without polling.

UI is a tri-state click cycle in [`AbLoopButton`](../../src/components/player/AbLoopButton.tsx) — idle → A captured (amber) → A+B armed (emerald) → clear — with an "A" / "AB" badge over the icon. The PlayerBar's [`ProgressBar`](../../src/components/player/ProgressBar.tsx) renders the endpoints as coloured pin markers (amber A, rose B) with a tinted region between them so the loop is legible at a glance. By default the button lives in the player-bar overflow ("⋯") menu wrapped as a labelled row; pinning it to a primary slot is a one-click toggle in Settings → Appearance → Player bar (`profile_setting['ui.show_ab_loop']`).

## Sleep timer

Two modes from the player bar: **in N minutes** (at most 720), and **at the end of this track**. The timer is the backend's ([`sleep_timer.rs`](../../src-tauri/crates/app/src/sleep_timer.rs)), not the page's: the main window's webview can be gone while the music plays ([Free memory in the background](ui.md#free-memory-in-the-background)), and a timer that died with it would let the music play all night.

- **In N minutes**: a task sleeps until the deadline the views count down to; a timer replaced or cancelled before then aborts it (spawned and kept in the same hold of the timer's lock as the change, so an abort never reaches a task already fading). At the deadline it fades the engine's volume to silence in 50 steps over 5 s, the last one at zero (`AudioCmd::SetVolume`, announced on `player:volume-changed` so the sliders follow, never written to `player.volume`), pauses through `player_actions::pause` — the pause the tray sends, which an open music video or a WaveSync host takes over — and puts the volume it started from back. After the pause the level goes back through the decoder only, behind the pause in its queue: the output applies the shared volume to what is left in the ring, and setting it at once would play the last milliseconds at full level. A cancel during the fade stops it and puts the volume back at once; a fade that starts before an older one has put its level back starts from that level, not from the lowered one — unless the user has set a level since, which is newer and is the one it starts from. `player_get_state` (which a page mounting reads, the main window rebuilt from the tray or the mini-player) never puts the stored level back, under a fade or not (`SettingsRestore::Rehydrate`); a launch or a profile switch does (`SettingsRestore::Activate`), and counts it as a level the user chose, so the fade leaves it.
- **The user's volume wins**: `player_actions::set_volume` counts every level the user sets, under the lock the fade also takes for each step. A count that moved since the fade began means the user chose a level: the fade stops touching the volume and does not restore over it. A count, not a comparison of levels, since the decoder applies queued volume commands late and a level read back can be the fade's own.
- **At the end of this track**: the engine's one-shot `pause_after_current_track`, which the analytics worker consumes instead of advancing (library, remote and file queues alike); it then calls `sleep_timer::track_end_reached`, which sends the pause to the host when following a WaveSync session (the guest would otherwise follow the host to the next track) and turns the timer off. The worker takes the flag outside the timer's lock, so for that moment the mode still says end-of-track with the flag down; `track_end_reached` settles it under the lock, and leaves the mode armed when the flag is up again by then. Arming, cancelling and `track_end_reached` write and read the flag only under that lock.
- **A generation per arming**: every arming, cancel and end bumps it, so a task that slept through one stands down. The move to fading keeps it, the fade being that timer's; and a fade cancelled midway still puts its starting volume back, as the bullet above says.
- **The interface only shows it**: `sleep-timer:changed`, announced under the timer's lock so two racing changes arrive in order, followed first and then `sleep_timer_get` once (`off` / `duration` with `remainingMs` and `totalMs` / `end-of-track` / `fading`); [`useSleepTimer`](../../src/hooks/useSleepTimer.ts) counts a duration down between two events. Arming goes through `sleep_timer_set_duration`, `sleep_timer_set_end_of_track` and `sleep_timer_cancel`, the only way to the engine's flag.
- **Volatile**: nothing is stored, and a restart forgets it.

## Queue

[`queue/`](../../src-tauri/crates/app/src/queue/mod.rs) — persistent SQLite-backed queue with shuffle (Fisher-Yates with seeded xorshift), repeat (off/all/one), auto-advance and drag-and-drop reorder.

**Shuffle is three-way** (#618): off, tracks, albums. In album mode
only the order of the records is randomised — inside each one the
tracks are put back into disc and track order, so a record that arrived
in the queue scrambled still plays the way it was pressed. The record
you are in carries on rather than restarting: the current track keeps
position 0, the rest of its album follows, and the tracks before it
come round at the end. A track with no album is its own record, so
loose files still shuffle like tracks instead of being welded into one
block that always plays together. The grouping is a pure function
([`album_runs`](../../src-tauri/crates/app/src/queue/shuffle.rs)) so it is
testable without a database and nothing about it depends on chance.

Persisted as the existing on/off switch crossed with a grouping rather
than one three-valued key. `player.shuffle` stays authoritative for "is
shuffle on", which is what MPD's `random` flag maps onto and what an
older build reads; `player.shuffle_grouping` is remembered while
shuffle is off, so a preference for whole records survives an off/on;
and a profile that predates this needs no migration. MPD's `random 1`
therefore turns shuffle on **without** forcing tracks — a remote that
cannot express the grouping should not quietly undo it.

**A reorder keeps each row.** The shuffle used to write every row back
as `source_type = 'manual'`, which threw away the source a `play_event`
is attributed to and the boundary "Add to queue" uses to tell queued-up
items from the source queue around them — so shuffling an album
silently cost both. A shuffle and its undo now move the rows themselves
([`write_row_order`](../../src-tauri/crates/app/src/queue/shuffle.rs)):
each keeps its source, whether it was queued by hand, when it was added
and its `id`, which MPD clients hold as the entry's `Id`. The
pre-shuffle snapshot records those entry ids (`Preshuffle::Rows`), so
the undo gives every entry back its own position, each copy of a track
queued twice included. Matching by track id swapped the two copies of
a track that was both in the list and queued by hand, which put the
queued one behind the cursor, where the next list dropped it as
played. A snapshot written before that (`Preshuffle::Tracks`, a plain
array of track ids) is still read, matched one entry per occurrence in
queue order. Either way an entry removed since (a folder's removal
cascades to the queue without touching the snapshot) is skipped, where
it used to be queued again.

**Edits keep the cursor where it was read.** A cursor left past the
end of the queue is read as the last row, the track playing. "Add to
queue" and "Play next" write that clamped position back before they
insert, so the out-of-range value cannot land on a row they just added
and make it the current track. The frontend operates on a virtualised list so a 6000-track shuffle doesn't lock the UI.

**User queue vs context tail.** Every `queue_item` carries a `source_type` (`'album'`, `'playlist'`, `'manual'`, …) and `queued_by_hand`, set on the rows "Play next" and "Add to queue" write. The source alone cannot draw the Spotify-style split: a selection, the history, the Release Radar and files opened from the system fill the queue as `'manual'` too, and those are a context like an album.

- `fill_queue` (Play album / Play playlist / Play smart, any track started from a list) populates the queue with `source_type = 'album' | 'playlist' | …` from the current view.
- `insert_after_current` (Play next, context-menu action) drops the picks at `current_index + 1`, queued by hand — pushes the rest of the queue down by N.
- `append_to_user_queue` (Add to queue, context-menu action) finds the boundary `MIN(position) WHERE position > current AND queued_by_hand = 0` — i.e. the first context-tail item — and inserts the new picks right before it, queued by hand. Goes after the last row when the entire post-cursor tail is already queued by hand (or there's nothing past the cursor), and builds the queue when it is empty.

Net effect matches Spotify's behaviour: the user queue stacks between Now Playing and the album / playlist tail. "Play next" pushes to the top of that block, "Add to queue" stacks at the bottom, and the album resumes once the user queue drains. No tracks get banished to the very end past the rest of the album any more.

**The user queue outlives the list it was added to** (#1168). Starting another list — a double-click in the library, an album, a playlist, a radio or mix, a selection, the history, a file opened from the system — used to replace the whole queue, and the tracks queued by hand went with it. `fill_queue` now keeps the ones still to come (past the cursor) and writes them right after the track that starts, in their order, ahead of the rest of the new list; the cursor stays on the started track. One of them that is the track starting is dropped, since it plays now — one copy only, as a track queued twice was asked for twice. What was queued by hand and already played goes with the old queue. The one fill that drops them is a queue handed over by another player ([`take_over`](../../src-tauri/crates/app/src/external_playback.rs)), whose order is what was handed over. Emptying the queue (MPD's `clear`) still empties it. With shuffle on, the new list is shuffled right after the fill, and a shuffle — tracks or albums, from the toggle as from a fill — leaves the user queue still to come right after the current track and mixes only the rest. `queue.album_ordered` describes the new list and stays true with the user queue in it: those rows say `'manual'`, which the gain never reads as a record playing through. A queue written before the column existed has every row unmarked, so its tracks queued by hand behave as context until played or replaced: a `'manual'` row cannot say which of the two it was.

**Both actions confirm themselves.** The queue is usually out of sight, so a click on "Play next" or "Add to queue" with no word back read as a click that did nothing — and was repeated, queueing the tracks twice. Once the backend accepted the tracks, `playerPlayNext` / `playerAddToQueue` dispatch `waveflow:queue-added` (`{ mode, count }`), and [`QueueToast`](../../src/components/common/QueueToast.tsx) shows "3 tracks play next" / "3 tracks added to the queue" for 2.5 s above the selection bar (`role="status"`, polite). In the wrappers rather than at each call site: the context menus, the selection bar and the folder browser all queue tracks, and the next place that does is covered without knowing it.

### Autoplay at the end of the queue

`profile_setting['playback.autoplay']` (bool, default off), Settings → General → Listening behaviour. With it on and repeat off, a step past the last entry first adds tracks to the queue and then plays the first of them, where it used to stop (`player_next: queue exhausted, no-op`). [`autoplay.rs`](../../src-tauri/crates/app/src/autoplay.rs).

- **One call, every surface.** `autoplay::top_up` is called by every producer that advances, under the engine's publish lock and before it peeks at the next entry: the Next button (`player_next`), the non-frontend surfaces through `player_actions::step` (tray, media keys, taskbar buttons, MPD `next`), a track ending on its own (the analytics task's auto-advance) and the gapless / crossfade prefetch, which tops up while the last track is still playing so the hand-off reaches the added track without a gap. Each step then claims its dispatch as before ([Claiming the dispatch](#claiming-the-dispatch-before-publishing-it)), so the load carries its intent like any other; a step that gives up — it loses its claim, or reading the next entry or writing the cursor fails — takes the batch back out (`autoplay::undo_if_added`), so a newer selection never finds ten tracks nobody played at the end of the queue, and the change is announced with the step's own `player:queue-changed`. The prefetch claims nothing and announces its batch at once. Files played without importing them and a remote queue are not extended: autoplay is the library queue's.
- **Real queue rows.** The added tracks are appended with `source_type = 'radio'` (the seed radio's name for generated picks; the queue's `CHECK` has no other, and not being `manual` keeps "Add to queue" ahead of them) and show in the queue panel, where they can be removed. Nothing plays that is not in the queue.
- **Played as `manual` from every surface.** The Next button and the prefetch always load the next track as `manual`; the end of a track used to pass its own source on, which across this boundary played a pick as part of the album before it — album gain on a lone track in ReplayGain's `auto` mode, and the play credited to the album. Stepping from a session into the picks (`autoplay::reaches_picks`, or the batch the step has just added) now loads them as `manual` too.
- **What is picked** reuses what the radios already know rather than ranking anything new. The seed is the last track of the queue. Up to three tracks by its primary artist, then tracks by the artists the similar-artists cache lists for it (`waveflow_core::similar`, read offline — a top-up never waits on the network), then any track of the library, at random within each tier. With [AutoMix](#automix-beat-aligned) on, the key breaks the ties: each tier draws eight candidates per pick instead of one and puts first those whose key (the tag's, else the analysis's) sits beside the seed's on the Camelot wheel — the same key, a step round the same ring, or the relative major or minor ([`automix::harmonic`](../../src-tauri/crates/core/src/automix/harmonic.rs)) — so a mixed transition is more often a harmonic one. Never across tiers, and never anything the user queued or the shuffle order: only picks that were random anyway. Never a track already in the queue, and not one played in the last three hours unless nothing else is left: the seed artist's cap gives way before that rule does, so more of the seed artist comes before a track just heard. Ten per top-up: enough that a top-up is rare, few enough that the queue panel does not fill with picks the user did not ask to see. A library with nothing left adds nothing, and the queue ends as before.
- **Off is off.** The setting is read at each top-up, so switching it off stops the next one; tracks already added stay in the queue. An empty queue is never topped up: nothing was playing to continue from.

### Ordering the loads

Handing a track to the decoder is never immediate: a profile snapshot, the
queue read, a ReplayGain lookup — and for a remote queue a reconciliation
lookup and a streaming ticket — all happen first. Seventeen sites do this,
and each of them used to send its load whenever its own preparation
finished, so two loads started close together reached the decoder in the
order they got _ready_, not the order they were asked for. Press Play from a
stopped player and then Next within a few tens of milliseconds, or send
`play` then `next` from a client, and the slower of the two ended up in
charge: the track the user had already left behind started playing (#622).

Every load now carries a **`LoadIntent`**, a monotonic number claimed from
`AudioEngine::next_load_intent` **when the intent starts** — before the
first await, not before the send. The decoder keeps the highest intent it
has been handed in `SharedPlayback::newest_load_intent` and drops any load
below it, so a preparation that finishes late is discarded instead of
overwriting a newer selection.

**Where "the intent starts" actually is** takes care in three places that
are not a Tauri command:

- **The auto-advance** starts when the track _ends_, so the decoder claims
  the intent there (`handle_playback_outcome`) and it travels inside the
  `TrackEnded` / `RemoteTrackEnded` message. Claiming it in the analytics
  task instead would put it after the channel hop _and_ after the
  `play_event` write, the repeat-mode read and the queue advance — ranking
  the auto-advance above a Next the user pressed in between.
- **An output rebuild** (a device error, a device switch, the exclusive
  toggle) claims its intent with the **track snapshot** it will
  re-dispatch, before the stop, the device open and the producer swap. An
  exclusive open costs tens to hundreds of milliseconds, and an intent
  claimed after it would rank the resume above a track the user picked
  while the device was reopening.
- **The remote module's shared tails** claim none of their own. `advance`
  takes the intent from its caller, because a Next claims it when the key is
  pressed and the auto-advance when the track ended; `play_entries` takes it
  for the same reason — `start` and `play_track_ids` read their entries out
  of SQLite first (one query per track, for a whole album), and an intent
  claimed at the end of that would outrank a local track the user picked
  while it ran.

Three details are what make it hold:

- **The token is compulsory.** `LoadIntent`'s field is private, so a load
  command cannot be built without asking the engine for one. Serialising
  only the two paths a bug report names would leave the other fifteen
  reordering exactly as before, while reading as though ordering were
  guaranteed.
- **Arbitration happens at receipt, not at execution.** The drain returns
  `ControlFlow::LoadNext`, which stops the current track before anything
  looks at the payload; a load discarded any later would leave the decoder
  with nothing playing at all. The three receive points — the idle loop,
  the drain between packets, the drain inside the pause loop — all go
  through `accept_load`.
- **The comparison is against what arrived**, never against the engine's
  allocation counter. An intent can be claimed and never sent — Next on an
  exhausted queue, a track row that has since vanished — and that must not
  silence a load still on its way.

**A producer must not publish for a load that will be dropped.**
`resume_last` is the one path that publishes state ahead of the decoder —
it parks the player on `Loading` so a second Play cannot read `Idle`
(#609) — and it now checks `load_intent_superseded` first: a resume whose
load the decoder is going to drop emits no track change and touches no
state, because relabelling the player bar over the track that is actually
playing, or parking `Loading` on top of the decoder's own transition, would
leave every surface that gates on `Loading` dead for the session. The check
is best effort by nature (only the decoder knows what it was handed), so
the `Loading` write itself goes through `SharedPlayback::try_set_state`: a
compare-exchange, so it can never overwrite a transition published for
another track. The same rule covers the one producer whose publication is
not cosmetic: starting a **remote session** installs a queue that takes
over next / previous and end-of-track for every surface, so
`remote::playback::play_entries` installs nothing when its intent is
already superseded, and rolls its install back — through
`RemotePlayback::clear_if`, which fires only while the session is still
the one it installed — when it is superseded during the ticket
round-trip. "Still the one it installed" counts navigations, not just
installs: a jump or a step inside that session makes it the navigator's,
and a rollback that ignored them would clear the queue the user can
hear. Without that, a remote start the user had already
abandoned would reinstall itself on top of the clear
`emit_track_changed` performs, which is the invariant that module
documents. A **station** claims like any other load, under the lock, and only
then clears the sessions and names itself to the OS overlay. One that lost its
turn publishes none of that and `player_play_url` answers `null`, so Web Radio
does not light its row. Its time-shift buffer, its titles and an HLS playlist
are opened by the decoder from the load, so none of them starts, and the station
on air keeps its own.

### Claiming the dispatch before publishing it

Dropping the load was only half the cure. The producer of that dropped
load had already published: `emit_track_changed` had put its title in the
player bar, and the queue paths had already written `queue.current_index`.
So the interface named one track while another played, and the cursor sat
on a row nothing was playing — which is where the _next_ auto-advance
stepped from (#632).

So the arbitration moves one step earlier, to the producer:
`AudioEngine::claim_dispatch` is a compare-and-set on the **same**
high-water mark the decoder reads. It succeeds only for an intent at least
as new as the newest already claimed, publishes that claim in the same
operation, and is called immediately before the **first side effect** —
after which a `false` means give up entirely. It does not replace the
decoder's check: two claims can succeed in order and still reach the
channel out of order, and only the decoder sees what was delivered.

The shape every producer takes:

```
peek where the step lands   →  fetch ReplayGain
  →  take the publish lock  →  claim  →  write the cursor  →  emit  →  send
```

Two things make that sequence hold:

- **Peek and commit are separate.** `queue/mod.rs` grew `peek_step`,
  `peek_jump` and `commit_index` beside `advance` / `jump_to`, with the
  arithmetic itself in a pure `stepped_index` (so wrap-around, repeat-one
  and the empty queue are unit-tested without a database). A producer
  that never claims still uses the old pair.
- **The publish half runs under one lock**
  (`AudioEngine::lock_publish`), held across the claim and everything it
  authorizes. The claim cannot order that by itself, for two reasons that
  both bite: `commit_index` is a database write, so an older producer can
  be overtaken _during_ it and land its cursor write last; and the
  runtime is multi-threaded, so "no await between the claim and the send"
  buys nothing against a producer running on another worker. Under the
  lock, claim order **is** publish order — and the claim keeps its own
  job, because lock acquisition can invert intent order and something has
  to tell the older one to stop.

**What the lock covers is the queue snapshot and everything downstream of
it.** It is taken before the `peek_*` that reads the queue, so the index a
producer commits always belongs to the queue it read that index from —
committing it after somebody else replaced the queue would put the cursor
on a track this load never resolved. The ReplayGain lookup sits inside the
serialized section at the stepping paths (`player_next`,
`player_previous`, `player_jump_to_index`, `player_actions::step`, the
auto-advance), because it happens after the lock is taken; it is a single
indexed read, and the alternative — dropping the lock for it and taking it
again — would reopen the window it exists to close.

What stays outside is the preparation that precedes the queue: the profile
snapshot and the pool lease. Three paths are shaped differently, each
because one genuinely slow step must not be serialized:

- **`player_play_tracks` claims twice.** It cannot peek — replacing the
  queue _is_ its effect — so it claims before `fill_queue`, the last
  moment at which giving up is free, and holds the lock across the
  replacement — `fill_queue` is inside the serialized section, and a Next
  pressed during it waits, then steps through the album it was given
  rather than the one it replaced. The lock then goes back the moment the
  queue is replaced and the panel told, because what follows can be slow
  in a way no other surface should wait on: the ReplayGain read, and, when
  the file is gone, an HTTP round-trip to mint a streaming ticket. Both
  branches re-take it and re-claim immediately before they publish, and
  the same intent re-claims successfully as long as nothing newer did.
- **A remote session rolls back instead.** `play_entries` claims and
  installs under the publish lock, then mints a streaming ticket over HTTP
  outside it; holding the lock across a network call would park every other
  surface, so it keeps the `load_intent_superseded` + `clear_if` rollback
  described above. A start that failed puts back the queues it replaced, files
  and episodes included (waking the episode's position watcher), since what
  they were driving is still playing and a queue nothing plays from would
  take over Next. Not once the session was cleared meanwhile: a profile switch
  and the hand-off of a crossfade clear every session without claiming, and the
  queues they dropped are no longer this start's to put back.
- **A step or a jump in a remote queue takes the lock twice.** Once to look
  for a session and claim, in that order since a claim with no load behind it
  would have the decoder drop an older load still on its way, and to move the
  cursor, an overtaken move moving nothing, with the ticket round-trip outside
  it. Again only if that fails: a jump puts the cursor back and what was playing
  goes on, a step has nothing to go back to and stops the player and drops the
  session. Neither does anything once the intent has been superseded or the
  session is gone (a profile switch and the hand-off of a crossfade drop it
  without claiming), since
  the failure is then nobody's business. Under the lock because a local producer
  claims and sends as one move, and a `Stop` decided outside it could land after
  that load.

`SetNextTrack` takes no claim: it arms the gapless prefetch rather than
taking over, and dropping one would cost a gapless hand-off to prevent
nothing audible. It is still worked out and sent under the publish lock,
and ordered by the track it follows: `after` names it, and the decoder drops a next track prepared
after a track no longer playing ([the next track follows the
queue](#the-next-track-follows-the-queue)), which is what lets a queue
change send it again. The decoder's own repair path (a
reconciled file that will not open, falling back to the server) re-sends
under the **same** intent it was handed — it is continuing that load, not
starting a newer one.

### Resume point

Where playback was, kept in two `profile_setting` rows — `player.last_track_id` and `player.last_position_ms`, written by `queue::persist_resume_point`. `queue::restore_state` prefers that pair at mount, falls back to the queue's current track at 0 ms when the track is gone, and gives up when the queue is empty too. A stored position in the last two seconds of the track (`resume_position`, #898) starts it over instead: that is a track that was finished, or one that failed on its way out, and resuming it would play a blip and end, or, for a file that cannot decode its tail, fail again within a millisecond on every press of Play. A session a rebuild or the test tone parked resumes under the same rule (`ParkedSession::into_command`), for a local or remote file; a stream keeps its position, which its resume ignores anyway. `player_actions::resume_last` loads the same pair, so every surface that offers to pick playback back up — the in-app Play from idle, the tray, the taskbar buttons, the OS overlay, MPD — starts from it.

A track that **ran to its end** is the exception, in both directions (#1109). `SharedPlayback` marks the track finished when the decoder reaches `Ended`, keeps the mark through the `Idle` a `Stop` puts it on, and drops it with the next load. While it holds, `resume_last` asks `queue::resume_target` for that track from 0 instead of reading the pair, and the exit event and the ticker below save it at 0 (`SharedPlayback::resume_point`); the device-loss rebuild never parks an ended track. The pair alone could not say it: the ticker writes it every ten seconds, so right after the end it named wherever its last write had landed, anywhere in the last ten seconds — or the track before, for one shorter than that — and Play replayed that stretch and stopped again, or started the track over when the write had happened to land in the last two. Saving 0 rather than the end also keeps a restart from depending on the duration on record matching the end the decoder reached. A tail that will not decode (#898) is not an end: it fails to `Idle` without the mark, and `resume_position` still starts it over.

**A seek with nothing loaded is held for Play** (#1129). After a launch the restored track shows paused at its resume point, and after an end the finished one, but in both the decoder is in its idle loop with nothing open, and drops a `Seek`: dragging the bar did nothing, and Play started from the stored point. `AudioEngine::seek` keeps such a seek instead, on an engine in `Idle` or `Ended` with no park to move, with the newest load claimed at that moment, the load the decoder last accepted and how many loads had started (`SharedPlayback::loads_started`, counted on every move to `Loading` once it is published, and read before the state and again after, so a load that starts meanwhile shows). Checked and written under its own lock, which a profile switch's clear also takes. Not while a claimed load is still on its way to the decoder: a `Seek` sent then follows it down the channel and lands on it, which is how MPD's `seek` from a stop, a play followed by a seek, keeps working. Nor on a source Play does not resume — a file played without importing it, a station, a server track, all with a negative id: Play then loads the library's resume point, and the seek was made on something else. `resume_last` reads the marks under `lock_publish`, before its own claim (`idle_marks`), takes the held seek once that claim is made (`take_held_seek`, so a seek that lands in between is the one taken), and starts the track there, over the stored point and over a finished track's 0, its last two seconds included, as a parked seek is. It does only while no other load has claimed the dispatch, been accepted or started since: a track picked, Next or the queue moving on at an end all claim one, and the seek was made on what showed before; a load the decoder had accepted and not yet started when the seek landed starts after it, and the seek was its own. A Play that fails before its claim, or is superseded there, leaves it for the next. A podcast episode resumed by Play does not take it: that branch returns before the library's resume point is read. `AudioEngine::position_ms` and `player_get_state` report it meanwhile (the latter only on a snapshot that read the player idle or ended), so a relative seek adds up and a window that mounts shows the bar where it was left. A profile switch drops it in the swap itself, under the profile's write lock (`activate_profile_with`), so a Play during the old pool's drain cannot pair the new profile's track with it, and holds none from its start to its end (`close_seek_holds`): the bar still shows the old profile until the switch returns, and a seek made on it then goes to the idle decoder and is dropped, as before. A switch that fails to activate keeps the seek it found. It lives in memory only: quitting before Play keeps the stored point.

Three sites write it, and none coordinates with the others, because writing the same pair twice costs nothing:

- **`RunEvent::Exit`** in [`startup/events.rs`](../../src-tauri/crates/app/src/startup/events.rs) — every way out of the app reaches it. Until #624 the only writer was `WindowEvent::Destroyed`, which `AppHandle::exit` (the tray's Quit) never triggers and a close-to-tray X never reaches either, so the pair sat at its initial `0` and every launch fell through to the queue's current track at the start.
- **A ten-second ticker** spawned in `setup` — a crash, a kill or a power loss leaves no exit event to hook at all. It skips the write while neither the track nor the second it sits on has moved, so a paused or idle session doesn't wake the [single SQLite writer](../architecture/invariants.md#single-writer-to-sqlite) for nothing.
- **The device-loss rebuild** in [`audio/engine/resume.rs`](../../src-tauri/crates/app/src/audio/engine/resume.rs) — parks a user-paused library track idle with its position saved, pinned to the profile that was active when the rebuild ran (see [Output-stream lifecycle & recovery](#output-stream-lifecycle--recovery) above).

Only a real library track is worth saving: radio and the remote queue use negative ids and nothing loaded is `0`, and `restore_state` has no `track` row to find for either, so the write is skipped there.

Two details keep concurrent writers honest. Each write is **pinned to the profile that was playing** — the id is captured before the await, without waiting for the lock, and a lock that can't be taken means a switch is under way, so the write is dropped rather than landing this track's position in the profile being switched to (#485). And `persist_resume_point` sets both rows **in one transaction**, so two writers can't leave one track's id beside another's position. The ticker only remembers a point that actually landed, so a write lost to a busy database is retried on the next tick instead of being skipped as unchanged.

### The last play at exit

A play is credited when it ends (`play_event`, then the scrobble queue), and quitting ends it: the decoder answers `Shutdown` like a skip, crediting 15 s or more of listening through the analytics task. Until 1.8.2 the process exited with that message still in the channel, and the window close was the only path that sent `Shutdown` at all, so the last track listened to before quitting never reached the history, the stats or Last.fm.

`RunEvent::Exit` silences the output, writes the resume point, then calls `AudioEngine::shut_down_and_flush`. It sends `Shutdown`, waits for the decoder thread to finish (each `Shutdown` return re-queues the command so the decoder loop ends once the credit is sent, instead of waiting for the next command), then queues an `AnalyticsMsg::Flush` behind the credit and waits for its answer: the channel is FIFO, so the answer means the credit was handled — written, or failed and logged, since there is no retrying a write once the process is on its way out. The whole wait is bounded at 2 s; a decoder stuck in a slow read loses that play, as before, rather than holding the process open. Only the decoder credits, so a close that already sent `Shutdown` is not counted twice.
