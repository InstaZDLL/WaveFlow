# Crate layout

`src-tauri/` is a Cargo workspace with four members:

```text
src-tauri/
├── Cargo.toml         (virtual workspace root)
├── Cargo.lock
├── migrations/        (sqlx schema, per-profile + app-level)
├── vendor/            (smb2 0.39.0 encryption fix)
└── crates/
    ├── core/          (waveflow-core — portable business logic)
    │   └── src/
    │       ├── analysis.rs            (peak / loudness / ReplayGain / BPM)
    │       ├── artwork/               (thumbnail pipeline + shared metadata cache)
    │       ├── audio_format/dsd/      (DSF + DFF parsing, 1-bit → 24-bit PCM)
    │       ├── domain/                (Track, Album, Artist, Playlist, Profile, Library DTOs)
    │       ├── error.rs               (CoreError + CoreResult)
    │       ├── handoff.rs             (the playback another player hands over: `--handoff <file>`)
    │       ├── lan.rs + lan/          (the LAN listener: address filter, TLS, code exchange, tokens, mDNS; `lan` feature)
    │       ├── enrichment/            (MusicBrainz matching, gap filling, decisions; `musicbrainz` + `sqlite`)
    │       ├── lyrics.rs + lyrics/    (lyrics document model, LRC / Enhanced LRC / TTML readers + writers)
    │       ├── metadata/              (Deezer / Last.fm / LRCLIB / MusicBrainz / Cover Art Archive HTTP clients)
    │       ├── playback/              (track decoding, resampler, channel conversion, ReplayGain; `playback` feature)
    │       ├── repository/            (storage traits + sqlite implementations)
    │       │   ├── library.rs / playlist.rs / profile.rs / track.rs
    │       │   └── sqlite/            (Sqlite* impls of each trait)
    │       ├── scanner/               (file extract + upsert helpers, no orchestration)
    │       ├── smart_playlists/       (Daily Mix, On Repeat, custom rule eval, cover composer)
    │       └── wavesync.rs + wavesync/ (WaveSync's protocol: the host's log, replicas, frames, the clock)
    ├── syncedlyrics/  (waveflow-syncedlyrics — query-based lyrics providers)
    │   └── src/
    │       ├── lib.rs                 (provider orchestration + search options)
    │       ├── http.rs                (size caps + redirect host pinning + url redaction)
    │       ├── providers/             (Musixmatch / LRCLIB / NetEase / Megalobiz / Genius)
    │       └── utils.rs               (LRC detection, scoring, text helpers)
    ├── plugin-sdk/    (waveflow-plugin-sdk — wasmtime Component Model runtime + manifest schema)
    │   └── src/
    │       ├── lib.rs                 (RuntimeConfig, manifest parsing, world ids)
    │       └── ...                    (WIT worlds + bindings live in wit/ next door)
    └── app/           (waveflow — Tauri 2 application)
        ├── Cargo.toml                 (produces the `waveflow` binary)
        ├── tauri.conf.json
        ├── capabilities/  icons/  build.rs
        └── src/
            ├── audio/                 (real-time cpal + rtrb pipeline, EQ, exclusive backends)
            ├── commands/              (#[tauri::command] handlers, thin over core)
            ├── db/                    (per-profile pool wiring + migration_heal + pre_migration_backup)
            ├── dlna/                  (MediaServer worker thread)
            ├── discord_presence.rs    (Rich Presence named-pipe client)
            ├── media_controls/        (souvlaki → SMTC / MediaRemote; SMTC shuffle + repeat; our own MPRIS over zbus)
            ├── notifications.rs       (Tauri notification plugin bridge)
            ├── paths.rs               (AppPaths via tauri::AppHandle + dirs)
            ├── scrobbler.rs           (Last.fm scrobble worker)
            ├── startup/               (setup hook, tray, pre-flights, window and run events)
            ├── state.rs               (AppState — held by Tauri)
            ├── taskbar_buttons.rs     (Windows taskbar thumbnail playback buttons)
            └── watcher.rs             (notify-driven fs watch)
```

The full workspace builds with `cargo check --workspace --all-targets --manifest-path src-tauri/Cargo.toml`. CI runs the same command (`.github/workflows/ci.yml`).

## What goes in `waveflow-core`

Anything that could run inside an axum handler in the future `waveflow-server` (RFC-001 §6.2) without dragging Tauri or `cpal` along. Specifically:

- **Domain types** — the DTOs the UI sees. Plain `serde::Serialize`/`Deserialize` plus an opt-in `sqlx::FromRow` derive (via the `sqlite` feature) so the same struct backs `query_as` calls without a parallel row type.
- **Repository traits** — `ProfileRepository`, `LibraryRepository`, `PlaylistRepository`, `TrackRepository`. Each lives in `repository/<entity>.rs` and is implementation-agnostic. Two implementations ship alongside: `repository/sqlite/` (compiled when the `sqlite` feature is on, what the desktop crate uses) and `repository/postgres/` (compiled when the `postgres` feature is on, what `waveflow-server` uses). Both submodules implement the same traits, so a swap of `Box<dyn ProfileRepository>` at runtime is the only line that differs between consumers.
- **HTTP clients** for the third-party metadata sources we enrich the local library with (`metadata/{deezer,lastfm,lrclib}.rs`). Pure `reqwest` over rustls; no Tauri.
- **Scanner helpers** — every pure function the file-walker calls per track (`scanner/extract/` for the lofty / blake3 / cover-extraction side, `scanner/upserts/` for the SQL writes and the album-grouping policy). The Tauri-aware orchestrator (`scan_folder_inner` + the `scan:progress` emit) stays in `app/commands/scan/folder.rs` until a future `ScannerEventSink` decoupling.
- **Smart-playlist engine** — Daily Mix generator, On Repeat regen, custom rule evaluator, cover composer. The `PathsContext` struct decouples the engine from `AppPaths`; the app constructs one from its `state.paths`.
- **Audio analysis** — per-track peak / loudness / ReplayGain / BPM (`analysis.rs`). Symphonia-based, no `cpal`.
- **Audio format conversion** — DSD parser + decimating FIR (`audio_format/dsd/*`), used by playback, analysis and the scanner.
- **Formats symphonia does not read** — WavPack and Monkey's Audio readers and decoders (`audio_format/{wavpack,ape}.rs`), behind the one probe and codec registry those three open streams through.
- **Decoders symphonia lacks** — Opus over libopus (`audio_format/opus.rs`) and the AAC symphonia refuses over `rusty_aac` (`audio_format/aac.rs`), both behind the one registry.
- **Decoding for playback** (`playback`, behind the feature of the same name) — `ActiveStream` (open a track, decode it packet by packet to interleaved `f32`, seek, DSD to PCM and DoP, the end-of-stream tolerance of #898, the network pre-load, and `packets_read`, running totals of the compressed bytes and frames decoded, never reset, from which another player reads a live bitrate), the rubato resampler, the time-stretch stage and its limiter (`playback::stretch`), channel conversion with the Lo/Ro downmix, `TrackGain` / ReplayGain, and `playback::fan_out`, the device-free half of playing one output on several devices (the history a main output copies its periods into, the follower that reads it at another rate and holds its distance while two clocks drift, the devices of a profile). Shared so a second player built on WaveFlow decodes exactly as the desktop app does. The real-time half stays in `app/src/audio/`: the decoder thread and its `LoadIntent` commands, the crossfade mix, the cpal and exclusive outputs, the EQ and the events.
- **The parametric equalizer** (`parametric_eq`) — the setting and its bounds, the filters designed and run (`chain`, `f64` biquads and their response) and the Equalizer APO text format read as hostile input and written (`text`). No I/O and no thread: the app holds the setting and runs the chain in its decoder thread.
- **The handoff contract** (`handoff.rs`) — what another player built on WaveFlow (QuickPlay) writes to hand its playback over, and what the desktop app reads: the queue, the track, the position, playing or paused, versioned. Here so the sender and the receiver cannot drift apart. The app's half, waiting for the player and taking over, is in `launch_args.rs` and `external_playback.rs`.
- **The LAN listener** (`lan`, behind the feature of the same name, RFC-010 lot 0, the foundation of RFC-008 too) — one machine accepts, others join, on the LAN or a private VPN: the address filter (`address::PeerFilter`, the table of RFC-010 Decision 1, `100.64.0.0/10` only with the user's switch and an address of the machine's own in it), TLS 1.3 with a certificate the machine makes (`cert::Identity`, its SHA-256 `Fingerprint`), a WebSocket on top, and the code exchange (`exchange`: SPAKE2 with the code, then an HMAC confirmation each way over the TLS exporter, the host first, so neither an impostor nor a relay passes and the code is never sent), with a doubling wait per address after a wrong code (`backoff`). A connection that opens with anything else is handed over unverified for the feature to judge (a returning guest's token, `token::TokenHash`). `mdns` advertises and browses with its own responder, not Avahi. In the core rather than the app so its tests run where the app's test binary does not start (Windows); `examples/lan_probe.rs` runs it between two machines. Offline mode and the host's approval are the caller's.
- **The WaveSync protocol** (`wavesync`, [RFC-010](../rfcs/RFC-010-wavesync.md)) — a session as values in, values out, with no socket, file, clock or randomness: the host as the single writer (`Host` turns a participant's `Action` into numbered `Op`s or a `Refusal`, and the host's own play queue into a `mirror` or a `transport` through `Host::mirror`), the replica every guest holds (`Replica`, which notices a gap and starts again from a checked `Snapshot`), what is readable (an entry the cursor has not passed), the JSON control messages and the binary ranged-read frames, and the arithmetic of following the host (`clock`: the offset from the fastest round trips, and whether to load, seek, pause or leave the player alone). Here so that every participant runs the same code on the same ops; the listener, the connections and the audio are the app's.
- **Lyrics documents** (`lyrics`) — one model for a lyrics document (singers, sections, word and syllable timing, backing vocals, translations, romanization), with readers and writers for plain text, LRC, Enhanced LRC and TTML, and the format sniffer the app reads stored lyrics with. The in-app lyrics editor edits this model and writes it back; what the _renderer_ will follow in a stored document is judged app-side, against the frontend parser's rules ([integrations.md](../features/integrations.md#in-app-lyrics-editor)). `waveflow-syncedlyrics` keeps a sniffer of its own: it depends on nothing in the workspace.
- **Artwork pipeline** — the shared blake3-keyed metadata cache + the SIMD thumbnail variants (`artwork/{metadata,thumbnails}.rs`).
- **Error type** — `CoreError`. The desktop's `AppError` wraps it via `#[from] CoreError` so `?` flattens automatically across the boundary.

## What goes in `waveflow-syncedlyrics`

Lyrics providers that are query-based rather than exact metadata clients. The crate is deliberately independent from Tauri and SQLite: callers pass a free-form query plus a provider list, and receive raw lyrics content with a detected format (`plain`, `lrc`, or `enhanced_lrc`).

- **Provider adapters** — Musixmatch, LRCLIB search, NetEase, Megalobiz, and Genius. Network requests stay inside `providers/`.
- **Search policy** — `SearchMode` controls plaintext vs synced-only vs synced-preferred results; `enhanced` asks Musixmatch for word-level karaoke before falling back to regular synced lyrics.
- **Format/scoring helpers** — LRC / Enhanced LRC detection, timestamp formatting, rough token-set scoring, and small HTML text decoding helpers.

## What stays in `waveflow` (`crates/app/`)

Anything tied to the Tauri runtime, the real-time audio engine, or the desktop OS:

- **Every `#[tauri::command]`** — even when the body is a thin call into a core function. The IPC bridge contract is desktop-specific.
- **Real-time audio engine** — `audio/{decoder,output,engine}/` and `audio/{crossfade,eq,spectrum,state,analytics}.rs`, plus the per-OS exclusive backends `audio/wasapi_exclusive/`, `audio/alsa_exclusive/` and `audio/coreaudio_exclusive.rs`. The `cpal` callback and the exclusive output threads must not allocate / log / lock; the surrounding decoder + state machinery only makes sense alongside them. What the decoder thread drives — opening and decoding a track, resampling, channel conversion, ReplayGain — is `waveflow_core::playback`.
- **OS media controls** — souvlaki on Windows / macOS, an MPRIS object of our own over zbus on Linux (`media_controls/`), Discord Rich Presence named-pipe client (`discord_presence.rs`), system notification plugin bridge (`notifications.rs`).
- **DLNA / UPnP MediaServer** — `dlna/` is integrated as a worker thread driven by the Tauri runtime.
- **Filesystem watcher** — `watcher.rs` wires `notify` events into `library:rescanned` Tauri events.
- **DB pool wiring** — `db/{app_db,profile_db,migration_heal,pre_migration_backup}.rs`. Migrations themselves live at `src-tauri/migrations/` and are compiled in by `sqlx::migrate!(...)` from app; moving migrations into core is a later cleanup once nothing app-side needs to point at them with a relative path.
- **Paths** — `paths.rs::AppPaths` derives the on-disk layout from `tauri::AppHandle` + `dirs::data_dir()`. The server will have its own path resolver.
- **Tray, single-instance, updater, mini-player WebviewWindow** — all platform-specific Tauri wiring.

## Re-export shims

Several files in `crates/app/src/` are one-line re-exports of code that moved to core, kept in place so existing `crate::*` imports across the app keep resolving without churn:

- `app/src/thumbnails.rs` → `waveflow_core::artwork::thumbnails`
- `app/src/metadata_artwork.rs` → `waveflow_core::artwork::metadata`
- `app/src/analysis.rs` → `waveflow_core::analysis`
- `app/src/audio/mod.rs` → `pub use waveflow_core::playback::replay_gain`, so `crate::audio::replay_gain::*` still resolves
- `app/src/smart_playlists.rs` → `waveflow_core::smart_playlists::*` (submodules re-exported individually so the `cover` / `custom` / `generator` / `on_repeat` paths still work)

Likewise the domain types in `commands/{track,playlist,library,profile}.rs` and `commands/scan/mod.rs::canonical_name` stay reachable through `pub use waveflow_core::...` lines at the top of their original files.

These shims are cosmetic — they keep the diff small while the migration lands. Future cleanup PRs can collapse them by walking the call sites.

## When to split `waveflow-core` into its own repo

Not now. RFC-001 §5 plans for `waveflow-core` to live in this repo until its public API stabilises (estimated 2-3 months of `waveflow-server` consumption). At that point it moves out in a single `git filter-repo` pass and starts publishing to crates.io; both `waveflow` and `waveflow-server` switch from `path = "../core"` to a git or crates.io dependency.

Until then: anything `waveflow-server` would need lives at `waveflow_core::*` already.

## Feature flags on `waveflow-core`

| Flag          | What it enables                                                                                                                                                                                                                                                                                                                                               |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sqlite`      | `sqlx`'s `sqlite` + `runtime-tokio` features (so `repository::sqlite::*` compiles), `scanner::upserts` and the smart-playlist materialisers in `smart_playlists::{custom,generator,on_repeat}` (all `SqlitePool`-bound), and the `sqlx::FromRow` derives on the domain types (via `cfg_attr`).                                                                |
| `postgres`    | `sqlx`'s `postgres` + `runtime-tokio` features (so `repository::postgres::*` compiles), and the same `sqlx::FromRow` derives. Mirrors `sqlite` in scope but ships only the repository implementations — schema-aware surfaces like the scanner upserts and smart-playlist materialisers stay sqlite-only until the server grows a parallel ingest job.        |
| `opus`        | **In the default set.** The libopus decoder (`opusic-sys`, built from vendored source, which needs cmake) behind `audio_format::opus::codecs()`. Without it the same function answers the registry minus Opus, so playback, analysis and the scanner's probe still ask one registry and simply cannot decode Opus. `AUDIO_EXTENSIONS` admits Opus either way. |
| `playback`    | `playback::*`: the stream decoder, the resampler (`rubato`, the one dependency it adds), time-stretch (the headers under `crates/core/vendor/signalsmith-stretch`, compiled with `cc`), channel conversion and ReplayGain. The desktop crate turns it on; `waveflow-server` leaves it off, since it decodes through FFmpeg.                                   |
| `lan`         | `lan::*`, the LAN listener: `tokio` (net, time, sync), `tokio-rustls` and `rcgen` over aws-lc-rs ([the one TLS provider](invariants.md#one-tls-provider-installed-before-the-first-connection)), `tokio-tungstenite`, `mdns-sd`, `spake2`, `hmac`, `sha2`, `if-addrs`, `socket2`. The desktop crate turns it on; the server, which listens on no LAN, does not.                                                                                                    |
| `musicbrainz` | `metadata::{musicbrainz, coverartarchive}` and `enrichment::{extract, resolve, tags}`: the clients pace themselves to the service's one request a second, which needs tokio's timer — the one thing here that asks tokio for `time`. `enrichment::matching` needs no feature; `enrichment::store` needs `sqlite`. The desktop crate turns it on.              |

The desktop crate opts in with `features = ["sqlite", "plugins", "playback", "musicbrainz", "lan"]` and keeps the default set, so `opus` stays on. `waveflow-server` builds with `default-features = false`: it decodes through FFmpeg, so it compiles no libopus and needs no cmake. It enables no backend feature today either; its v2 keeps its own SQLite layer and takes the scanner and metadata helpers. The two backend features are mutually compatible — Cargo's feature unification means a downstream wanting both backends in one build (e.g. a future migration tool) gets a single `sqlx` build with both drivers. Trait definitions under `repository/` stay storage-agnostic; only the per-backend submodules live behind a feature flag.

A small pure helper module (`scanner::canonical`) sits outside both feature gates so the postgres-only build can still consume `canonical_name` from `scanner::extract`. Backwards-compatible re-export from `scanner::upserts` so existing imports keep working.

## Tauri config + bundle paths

The `tauri-build` crate reads `tauri.conf.json` from the directory containing the building `Cargo.toml`, so after the workspace split it had to move next to `crates/app/Cargo.toml`:

```text
src-tauri/crates/app/
├── tauri.conf.json   (frontendDist + licenseFile up two extra levels)
├── build.rs          (changelog generator + capabilities writer)
├── capabilities/     (default.json + generated updater.json)
└── icons/
```

The Tauri CLI looks for `tauri.conf.json` via Cargo discovery, which can't see the file from the project root in this layout. A small wrapper at [`scripts/tauri.mjs`](../../scripts/tauri.mjs) injects `--config src-tauri/crates/app/tauri.conf.json` for the three subcommands that load it (`dev` / `build` / `bundle`) and passes everything else through unchanged; `package.json::scripts.tauri` points at it. Contributors keep typing `bun run tauri build`.
