# Cross-cutting invariants

The contract the rest of the codebase is built on. [`CLAUDE.md`](../../CLAUDE.md) carries the one-line version of each rule; this page is the long form — the _why_, the failure mode it prevents, and the exceptions.

Rules are grouped by layer: [IPC & state](#ipc--state) · [Database](#database) · [Audio](#audio) · [Frontend](#frontend) · [Network & sync](#network--sync) · [Plugins](#plugins).

---

## IPC & state

### Tauri commands

`#[tauri::command]` lives in `commands/*.rs`, is registered in `lib.rs::generate_handler![]`, and is called from React with `invoke("command_name", { args })`. Frontend uses camelCase, backend snake_case — Tauri converts at the boundary. A command missing from `generate_handler![]` compiles fine and fails at runtime.

That `invoke` is [`src/lib/tauri/invoke.ts`](../../src/lib/tauri/invoke.ts)'s, never `@tauri-apps/api/core`'s (an ESLint rule holds it): see the next section for what it adds.

### An error shown to the user carries a kind

An `AppError` crosses the IPC as its `Display` text, which is English, and a view that put it on screen showed English in every locale (#1157: "offline mode is on; the plugin store is unavailable" in a Chinese interface). An error that is **meant for the user** — something they can act on or should understand: offline mode refusing a request, a file they picked that is too large or not an image, a token the service refused — is built with `AppError::shown(ShownKind::…, "<English message>")`, plus `.with_param("name", value)` for each `{{name}}` its sentence needs. It crosses as `{ kind, message, params }`; the `invoke` wrapper turns that into a `BackendError` whose text is still `message`, so a caller that reads the error as text — `String(err)`, `err.message`, a `.includes(…)` match — reads exactly what it read before. The view shows it through [`backendErrorText(err, t)`](../../src/lib/backendError.ts), which says `errors.<kind>` in the user's language and falls back to the caller's own sentence or the English text for any other error, including a kind this build does not know.

- **One kind, one sentence, 17 locales.** `ShownKind` serializes in `snake_case`, the key under `errors`; a test in `error.rs` fails when a kind has no sentence in a locale.
- **The English message stays what it was.** It is what the log and a bug report read, and some views still match it (`msg.includes("offline")` for the lyrics prefetch). Converting a site to `shown` changes nothing on the wire but its shape.
- **Not every error is for the user.** A database failure, a decode error or a registry with a bad hash is a bug report, not a sentence: those stay `AppError::Other`. The older ad-hoc forms — `podcast: <word>`, `playlist-import: offline`, `avatar: too-large`, the `FolderOverlap` text — keep working; new user-facing errors use `shown`.

### Profile-scoped pool

`state.require_profile_pool().await?` — every command that touches user data goes through this. The shared `app.db` is for the profile list and cross-profile settings (Last.fm key, Discord opt-in, offline mode, backup config).

It returns a **leased** [`ProfilePool`](../../src-tauri/crates/app/src/state.rs), not a bare `SqlitePool` (issue #332): a profile switch drains outstanding leases before closing the old pool, so a multi-step command holding one across awaits can't fail with `PoolClosed` mid-flight. Consequences:

1. `ProfilePool` derefs to `SqlitePool`, but sqlx query methods take a generic `E: Executor` and deref coercion doesn't fire against a type variable — write `.fetch_one(&*pool)`, not `&pool`.
2. **Keep the handle bound** for as long as you query. Binding to `_` releases it immediately.
3. To hand an owned pool to a `waveflow-core` type, use `into_parts()` and park the lease next to it via `state::Leased<T>` — the repo helpers in `commands/{library,playlist}.rs` show the pattern. `into_unleashed()` opts out on purpose and is only for worker-lifetime handles (the DLNA worker).

**The guarantee is time-bounded.** The drain gives up after `LEASE_DRAIN_TIMEOUT` (5 s) and closes anyway, so a command holding a lease longer than that across a switch — a full library scan — can still see `PoolClosed` and must keep tolerating it. What the lease buys is that _ordinary_ multi-step commands no longer race the close at all.

**A command that needs the profile id too takes both from one call**: `let (pool, profile_id) = state.require_profile_snapshot().await?;`, never `require_profile_pool` followed by `require_profile_id`. Two awaits can straddle a `switch_profile` and pair one profile's database with another profile's id — and with every path derived from it (`profile_artwork_dir`…): a cover set that way lands in the new profile's folder while its `artwork` row goes into the old profile's database, and stays broken. A caller that starts from the id resolves the pool with `require_profile_pool_for(Some(profile_id))`, which refuses a pool that no longer belongs to that profile. A server client is the third half of the pair: the remote source builds it with `RemoteClient::try_build_for(state, profile_id)` for the id it captured, and a stream ticket is minted through `stream::ticket_url` / `raw_ticket_url` with that same id — never `try_build(state)` next to a pool, which would send one profile's rows to the other profile's server.

Same reasoning applies to re-resolving the pool inside a loop: a batch that reads its work list from one pool must keep using **that** pool for the whole run (see `enrich_artist_deezer_with_pool`), otherwise a mid-batch profile switch writes the remainder into the other profile. A batch that runs for hours and spends them on the network does the other half of the same rule: the enrichment pass ([`engine::ProfileDb`](../../src-tauri/crates/app/src/commands/enrichment/engine.rs)) keeps the profile **id** and takes a lease per step through `require_profile_pool_for(Some(id))`, which refuses once that profile is closed — a step can never land in the next profile, and a switch waits for the step in flight rather than for the drain timeout. Holding one lease across the network made every switch during a pass take the full five seconds.

**A command that waits its turn resolves its pool before it waits.** A write ordered behind another one — a rating behind the previous rating of the same track ([`rating_order`](../../src-tauri/crates/app/src/commands/rating_order.rs)) — calls `require_profile_snapshot` first and takes its turn right after, with nothing awaited in between. Resolved after the wait, the pool would be whatever profile is active when the turn comes: a rating queued just before a switch would land on the same track id in the next profile's database, another track or none. And the turn is keyed by the profile as well as the row, since an id is only a row of one profile's database. What decides which of two writes is the newer is when each was asked for, stamped by the caller (the view, at the click) or at the command's entry, never the order the turns are taken in: two commands are two tasks, and the one called first can resume second.

### Persistence of settings

Per-profile settings live in `profile_setting` (typed key-value); app-wide settings live in `app_setting` with the same shape. Write pattern is `INSERT ... ON CONFLICT DO UPDATE`, naming all four columns: `value_type` and `updated_at` are `NOT NULL` with no default, and SQLite checks them on the row the upsert _would_ insert before it looks for the conflict — so a write that leaves them out fails every time, for a key that already exists as much as for a new one. That is how the DLNA settings went unsaved.

**A React preference hook does NOT hand-roll this** (issue #485). Build it on [`useProfileSetting`](../../src/hooks/useProfileSetting.ts) (or its `useProfileBooleanSetting` shorthand), which owns:

- the optimistic update and the serialized write chain,
- read/write cross-invalidation,
- rollback to the last backend-confirmed value,
- the `ready` gate, and `loaded` beside it for a consumer that spreads the value (`ready` flips on a failed read too, which leaves the default in place; `loaded` only on a read that succeeded),
- the profile-switch reset,
- **cross-window propagation** — the write is re-broadcast to every other webview as `profile-setting:changed` and turned back into the window event by [`profileSettingBridge`](../../src/lib/profileSettingBridge.ts), and a hook that mounted before that listener went live re-reads once. `listen()` is asynchronous, so a window is deaf between its first mount and the promise resolving, which is exactly when a window opens (issue #741).

The hand-rolled copies had drifted apart, each carrying a different subset of those guarantees.

**A preference's default is written once, in [`settingsRegistry.ts`](../../src/lib/settingsRegistry.ts).** The hook, the Settings view's initial state and the header that counts the settings differing from their default all read it there; a literal default in a hook is a second copy that drifts from the count. A new preference shown in Settings gets an entry there and an accessor in [`settingsReset.ts`](../../src/components/views/settings/settingsReset.ts) (the accessor map is typed over the registry, so forgetting it does not compile). See [ui.md](../features/ui.md#modified-settings-and-reset).

Converted so far — a sample, not a roster, and deliberately not kept exhaustive: `useVisualizerStyle`, `useEstimatedKaraoke`, `useLyricsLookupSettings`, `useDesktopLyricsStyle`, `useContrastMode`, `useTrackColumns`, `useScrollLongTitles`, `useArtistBioCollapsed`, `useHiddenKpis`, `useCoverSlideshow`, `useVisualizerColor`, `useArtistHero`, `useWrappedBannerVisibility` (two keys ⇒ two instances, each on its **own** broadcast channel — sharing one would make a write to either key re-read the other and clobber its in-flight optimistic value).

Still standalone, by shape rather than by oversight: `useWebRadioFavorites` (persists through the plugin-favorites commands, not `profile_setting`), `useHiResBadgeVisibility` (module-level store + subscription so a non-React consumer can read it), `useSortMemory` (many dynamic keys), [`useProfileScopedToggle`](../../src/hooks/useProfileScopedToggle.ts) (the engine toggles push their value to the audio threads on the way in, so they own their own commands rather than going through `profile_setting`; it carries its own serialized write chain, below), and the direct `setProfileSetting` calls in `ThemeContext` / `SkinContext` / `shortcuts.ts` / a few Settings cards.

The hook also passes the captured profile id to [`set_profile_setting` / `get_profile_setting`](../../src-tauri/crates/app/src/commands/profile.rs), which validate it through [`AppState::require_profile_pool_for`](../../src-tauri/crates/app/src/state.rs) **under the same lock `switch_profile` takes**. A JS-side "is this still my profile?" check runs before the IPC hop, so only the backend can stop a queued write from landing in the profile the user just switched to. Passing `None` opts out and targets whatever is active — correct for a fresh user action, wrong for anything that awaited first.

**The engine setting commands take the same id** (issue #996). Each `player_set_*` that saves a `profile_setting` row and then hands the value to the engine — every setter in [`commands/player/sound.rs`](../../src-tauri/crates/app/src/commands/player/sound.rs) but the volume, and the match-source-rate, pause-on-device-loss and keep-awake ones in `output.rs` — takes an optional `expected_profile_id`. The `sound.rs` ones go through [`save_then_apply`](../../src-tauri/crates/app/src/commands/player/settings.rs): the pool is leased through the same check (`state::lease_profile`), a profile that changed fails the command with `ProfileChanged` before anything is saved or applied, the rows are saved, and the engine is touched only while the profile they went into is still the active one, under the profile lock a switch takes for writing (`state::while_profile_is`). A switch that lands after the lease leaves the rows in the profile they were made for and skips the engine step, and the command still succeeds: the setting was saved where it belongs. A command that lost the race to a switch therefore never overwrites the values `switch_profile` restored for the next profile. `None` keeps the contract these commands always had: whatever profile is active, and with none at all the value is applied without being saved. The three `output.rs` ones keep requiring a profile instead: with none active they fail before anything is applied, with `NoActiveProfile` under `None` and with `ProfileChanged` (`active: None`) under an id. Every frontend caller passes the id it captured — the Settings handlers, the settings reset, the stereo-image card, the speed control — and the handlers check that the profile is still theirs before rolling back a failure, since a refused write now fails where it used to land in the wrong profile. Still on whatever is active: the exclusive output and the output device (applied by a blocking device rebuild), the EQ and the volume.

[`useProfileScopedToggle`](../../src/hooks/useProfileScopedToggle.ts) also chains its writes (issue #995): one at a time, a queued write that a later click superseded is skipped, a write whose profile is no longer active is not sent, and a failure that is still the last decision rolls back to the value the backend last confirmed. Saved first, then applied, as each command does it — the chain only orders the commands.

### Events

The backend emits Tauri events; the frontend listens via `listen()` from `@tauri-apps/api/event`:

`player:state` · `player:position` · `player:track-changed` · `player:queue-changed` · `player:options-changed` · `player:volume-changed` · `player:error` · `player:ab-loop` · `player:spectrum` · `track:updated` · `track:liked-changed` · `track:liked-bulk-changed` · `track:bulk-updated` · `artist:updated` · `profile-setting:changed` · `library:rescanned` · `scan:progress` · `lyrics:updated` · …

**The playback position is not context state.** `player:position` ticks four times a second; held in `PlayerContext`, each tick re-rendered every `usePlayer()` consumer (38 of them, the library view included) to redraw the handful that show it. It lives in a small external store instead, [`usePlayerPosition`](../../src/hooks/usePlayerPosition.ts): a component that renders the position calls `usePlayerPosition()`, and code that only needs it in a handler calls `getPlayerPosition()` and does not re-render at all. `PlayerProvider` is the store's only writer. Putting `positionMs` back in the context value brings back the 4 Hz re-render of the whole tree.

**Shared state needs an event, because there is more than one window.** The mini-player is a second webview with its own provider tree, so anything a user can change from both places has to be broadcast or the two copies drift — the engine stays right, the two UIs disagree, and the user "fixes" the one that looks wrong and breaks the one that was. `player:options-changed` (repeat + shuffle), `player:volume-changed` and `track:liked-changed` all exist for that reason, and are emitted by the in-app commands too, not only by external surfaces like MPD (#523).

The window that made the change has already updated optimistically, so it receives an echo of what it holds — a no-op. With one exception: volume is pushed through a 60 ms debounce, so a returning value can be one the user has already dragged past. That window therefore ignores `player:volume-changed` for 500 ms after its own last change. Discrete toggles need no such guard.

**Subscribe first, then snapshot.** When a listener keeps a set in sync and a command loads its initial value, the two must be ordered, not fired in parallel: `listen()` is a round-trip and Tauri replays nothing emitted before it resolves, so a change landing in that gap is missed by the event _and_ can be missed by a read that raced the write — the copy stays wrong until something else forces a refetch. [`useLikedChanged`](../../src/hooks/useLikedTracks.ts) returns a readiness flag its callers gate their fetch on; anything committed before the snapshot is in it, anything after arrives as an event. Changes that land between the two are replayed on top of the snapshot rather than overwritten by it.

### Non-frontend control surfaces go through `player_actions`

The tray menu, the OS media keys, the Windows taskbar thumbnail buttons, the system-wide shortcuts and the MPD server all need the same sequence the frontend gets from `commands::player`: advance the queue → `emit_track_changed` → `emit_queue_changed` → hand the track to the decoder.

That sequence was copy-pasted in `lib.rs` and `media_controls` until #471 (the second copy was literally commented "Mirror of `lib.rs::spawn_next`") and the two had already drifted. Forgetting one emit leaves a surface showing the previous track — exactly the bug duplication kept producing. So a new surface calls [`player_actions::{next, previous, play_at_index}`](../../src-tauri/crates/app/src/player_actions.rs) rather than re-deriving it. The same goes for the volume (`player_actions::set_volume`, which emits `player:volume-changed` so every window's slider follows — MPD's `setvol` used to skip that) and for liking the current track (`toggle_like_current`).

They're `async` and await rather than spawn: sync callers (the OS media controls, tray, taskbar buttons) wrap in `tauri::async_runtime::spawn` themselves, async ones report the outcome back to their client. `player_actions::toggle_play_pause`, shared by the tray and the taskbar buttons, is sync: it pauses or resumes directly, and only spawns `player_actions::resume_last` from `Idle` / `Ended`. From those states the decoder has no track open and drops `AudioCmd::Resume`, so resuming means loading the persisted resume point — what the in-app Play button does through `player_resume_last`.

`player_actions::play` is the same shape for surfaces with a _separate_ Play button (the OS media overlay, MPD's `play` / `pause 0`): it resumes or loads the resume point and never pauses, so Play on a playing track does nothing instead of pausing it. Sending `AudioCmd::Resume` straight to the engine from those surfaces is what #609 was.

Both funnel into `resume_last`, which holds a one-at-a-time guard (`AudioEngine::begin_resume`, released on every exit path). Two Play events landing together would otherwise each read `Idle`, each await the database, and the second would restart the track the first had just started.

While a [music video](../features/ui.md#music-videos) is open, `play_and_wait` (and so `play`), `toggle_play_pause` and `player_actions::pause` (the overlay's separate Pause) hand the press to the clip as a `clip:control` event instead of driving the engine: the frontend raises the flag with `player_set_clip_open`. A new surface with a play or pause control goes through these three for that reason too, or its Pause would start the track under a playing video.

### The main window's page may not exist while the music plays

With "Free memory in the background" on ([ui.md](../features/ui.md#free-memory-in-the-background)), close-to-tray destroys the main window, and with it every timer, listener and piece of state its page held, while the engine plays on. Anything that must keep happening while the music plays — advancing, stopping, fading, recording, announcing — lives in the backend; a page only shows it and asks for it. The sleep timer was the one thing that did not, and moved to [`sleep_timer.rs`](../../src-tauri/crates/app/src/sleep_timer.rs) for that reason; a music video, whose sound is the page's, and work only the page holds (the tag workshop's edits not yet applied) keep the window hidden instead: the close hides it, asks the page what it holds at that moment, and destroys it only on an answer of nothing (`main_window::ask_release`). What the page asked of the backend and gives back only from its own cleanup — the theater view's display hold — is given back by `main_window::on_destroyed`.

On the backend side: a `get_webview_window("main")` may find nothing, and showing the main window goes through `main_window::show`, never a `show()` on what that lookup returns, which would leave a released window released. A window is built again under its label only after its `Destroyed`, as the desktop lyrics overlay already waited: Tauri forgets a window by label (`AppManager::on_window_close`), so an old window still on its way out takes the new one's entry, listeners and channel queue with it (#726).

---

## Database

### Anything WaveFlow writes into a library folder goes under `.waveflow/`

`mp4` is in `AUDIO_EXTENSIONS` and [`is_scannable_audio`](../../src-tauri/crates/core/src/scanner/extract/mod.rs) takes it **on sight** (only `ogg` / `oga` pay for a header read), so any clip written into somebody's music folder becomes a track on the next scan. The walk has no other directory filter, and a leading dot is a display convention rather than something a file walker obeys — so the single reserved name in [`scanner::reserved`](../../src-tauri/crates/core/src/scanner/reserved.rs) is what keeps our own files out of the library, and both walkers honour it: `collect_scannable_files` prunes the branch, the fs watcher drops an event whose every path is inside it.

Two rules that are easy to get wrong: the check is **rooted** (a library that itself lives under a directory of that name is still an ordinary library, and testing every component of an absolute path would empty it), and the walk never prunes **its own root** for the same reason. Writing anywhere else in a library folder needs the same treatment or it will be indexed — including by the watcher, which would otherwise answer our own writes with a rescan. Layout: [`storage.md`](storage.md#inside-the-users-library-issue-695).

### A stored track path may be a locator, not a file

`track.file_path` and `library_folder.path` hold `wfnet://<uuid>/<path>` for a [network share](../features/library.md#network-shares). Code that opens, writes or creates anything from a stored path asks [`network_locator::is_locator`](../../src-tauri/crates/core/src/network_locator.rs) first, or goes through `netlib::refuse_if_network` (writes) or `netlib::local_copy` (a read of the whole file). Most reads fail softly on their own, but not every platform agrees on why: on Linux a locator read as a path is a relative one, so `create_dir_all` beside it would make `wfnet:/` in the working directory. A share is read-only: nothing is ever written on it, `.waveflow/` included. Never parse a locator as a URL (`#` and `?` are ordinary characters in it), and never join to it with `Path::join`, which would mix separators on Windows.

**`is_available = 0` means the share answered and the file is gone**, never that the share does not answer: that value hides a track everywhere, so a listing that failed, stopped or came back empty writes nothing. Reachability lives in memory, in `netlib`.

### A folder that does not answer hides nothing

`is_available = 0` hides a track everywhere, and the scan's sweep writes it for whatever the walk did not find, so the sweep only runs on a walk that can vouch for what it left out. A root that cannot be read stops the scan before any write, with `AppError::FolderUnreachable`; a directory further down that cannot be read leaves its tracks out of the sweep. A stop leaves all of them out, and a share has [its own rule](#a-stored-track-path-may-be-a-locator-not-a-file). An emptied folder is the case that must still work: a root that lists fine and holds nothing means the files are gone. So never turn a walk's error into an empty list, and never make "empty" alone a reason to refuse. Deep dive: [library § scanning](../features/library.md#scanning).

### A moved file is relinked only on one reading

A row and a file are one track when the row's file is gone, the size matches, the bytes match, and neither could be anything else: two copies link nothing. [`relink_moved_files`](../../src-tauri/crates/app/src/commands/scan/moved.rs) never compares `track.file_hash` to one digest, since the column holds two algorithms with nothing to say which. Gone means asked of the disk with the row's library folder answering, never a share, and never `is_available`. Deep dive: [library § a file that moved](../features/library.md#a-file-that-moved).

### Library folders never overlap

No library folder is, lies under or holds another, in any library of the profile. A folder owns the tracks its scan finds (`track.folder_id`), and removing it deletes them. Two folders where one holds the other both claim the files they share: each scan reads them again, the last to run takes them, and removing either can take tracks the other still shows — with their likes, ratings and playlist places.

`add_folder_to_library` refuses an overlap with `AppError::FolderOverlap`, and the drop never registers a folder at all: it copies into the one folder WaveFlow manages ([drag-and-drop import](../features/library.md#drag-and-drop-import)). Compare folders with [`scanner::folders::relation`](../../src-tauri/crates/core/src/scanner/folders.rs), never with a string prefix: `Music2` starts with the characters of `Music` and is not under it, and Windows and macOS ignore case.

### Never `DROP TABLE` a parent table in a migration

The profile pool opens with `foreign_keys = ON` and SQLite's `DROP TABLE` fires an implicit `DELETE`, so `ON DELETE SET NULL` / `CASCADE` on children run — dropping `artwork` blanks every `album.artwork_id`, dropping `artist` empties `track_artist`. `PRAGMA foreign_keys` is a no-op inside the transaction sqlx wraps migrations in, so it cannot be turned off there. Use `ALTER TABLE … ADD COLUMN` (issue #401 took this route for exactly this reason).

A consequence that is easy to miss: a `CHECK` constraint on a parent table is **frozen**. SQLite changes a constraint only by rebuilding the table, which is this `DROP TABLE`. `artwork.source` is one — `IN ('embedded','folder','deezer','manual')` since the initial migration — so its values live in code as the [`ArtworkSource`](../../src-tauri/crates/core/src/scanner/extract/artwork.rs) enum, and a test reads the constraint out of the real migration file to hold the two together. A free string there once wrote `'theaudiodb'`, which the database refused on every write while every test, run against hand-typed fixtures, stayed green (#750).

### Migrations are immutable once merged

sqlx records a SHA-384 checksum in `_sqlx_migrations.checksum` at apply time, so editing a merged migration crashes every existing install at boot with `"migration <id> was previously applied but has been modified"`. For any schema evolution, **create a new dated migration** `YYYYMMDDhhmmss_<slug>.sql`. Same rule for `migrations/app/`.

**Line-ending drift is a non-event.** [`db::migration_heal`](../../src-tauri/crates/app/src/db/migration_heal.rs) reconciles stored checksums against the compiled-in migrator before each `Migrator::run`: when the stored hash matches the LF or CRLF variant of the same SQL (the Windows `core.autocrlf=true` regression), it silently rewrites the row to the canonical hash and logs a warning. A real SQL change still panics, because neither LF nor CRLF normalization will rescue it. Importing a profile archive asks the same question of the archive's `_sqlx_migrations` (`normalise_migration_checksums` in [`profile_io`](../../src-tauri/crates/app/src/commands/profile_io/), through the same `is_line_ending_drift`): line-ending drift is rewritten, any other difference refuses the import and names the migration — rewriting it would have let a schema this build does not know in under its checksum.

**A database from a newer build is refused, out loud.** Because migrations only ever get appended, a database records the newest build that ever touched it, and an older binary finds a `_sqlx_migrations` row it has no migration for. Refusing is right — replaying a newer schema through older code corrupts it — but the refusal used to leave `AppState::init`, and an error out of the Tauri `setup` hook is a panic: the splash painted, the process died with it, nothing explained (#526). [`db::schema_guard`](../../src-tauri/crates/app/src/db/schema_guard.rs) now detects the case ahead of the migrator, `run` asks it once more before the event loop even starts, and the answer reaches the user as a native dialog and a clean exit (#529 is why that ordering is not cosmetic).

**Two shapes, one accident.** A downgrade lands as an unknown `version` only when the builds do not share the migration id. When they do — a migration amended before release, a beta whose file was edited after the stable cut — sqlx reports `VersionMismatch` on the checksum instead, and that one still panicked out of `setup`. `ensure_no_foreign_migration` covers it, next to `ensure_not_from_the_future` and with the same treatment. The version guard answers first when both apply, because naming how far ahead the database is gives the user more to act on. Line-ending drift is deliberately excluded: [`migration_heal`](../../src-tauri/crates/app/src/db/migration_heal.rs) repairs that a moment later, and refusing on it would turn a Windows checkout quirk into a dead install — both passes share the one `is_line_ending_drift` helper so they cannot drift apart on what counts.

Four rules come out of that, in order:

- **Guard before heal, heal before run.** The guard runs first because the heal pass _writes_ — no rewriting checksums into a database this build has already decided not to touch.
- **The guard must not outlive its reason.** `the_guard_fires_on_exactly_what_sqlx_refuses` pins it to sqlx's own `VersionMissing`; if sqlx ever stops refusing, the guard has started deciding policy on its own and that test says so.
- **Say it before the event loop starts.** `setup` runs from _inside_ the loop (`RuntimeRunEvent::Ready`), so nothing queued from there is dispatched until it returns — and a fatal path never returns. One failure per platform. Two are measured: on Linux `rfd`'s GTK backend hands every dialog to a global thread that iterates the _default_ GLib main context, which `tao` owns on the main thread we would be blocking, so no window is ever created and the process hangs (#529); on Windows `TaskDialogIndirect` creates its window and never shows it (`WS_VISIBLE` stays clear, #528). The third is **inferred, never run** — read out of `rfd` 0.16's sources, macOS should fail twice over, since `run_on_main` dispatches to a main queue nobody is draining and panics outright before `NSApplication` is running. There is no macOS job in CI, so treat it as the reason the design avoids the situation rather than as an observation. What _is_ observed, on all three, is the shape that replaced it: the pre-flight dialog was watched appearing on Fedora 44 (GNOME/Wayland) and on macOS 26.6.1, and on Windows in #528 — each time blocking until dismissed, then exiting 1 with the fatal line already flushed to the log file. So the inference above is about the road not taken, not about whether this works. So the explanation moved to [`preflight`](../../src-tauri/crates/app/src/db/schema_guard.rs), called from `run` before `tauri::Builder` is even constructed — no main context held, no splash to hide. The guard inside `setup` stays as a backstop and may only **exit**, never present. One Linux-only precondition survives: `rfd` cannot report a failed `gtk_init_check` — `run_blocking` just parks on a condvar forever — so the dialog is skipped outright when neither `DISPLAY` nor `WAYLAND_DISPLAY` is set. Text is English like the tray's seed labels: the language preference lives in the database we just refused to open. **A dialog the app goes on after is asked from a child process.** The pre-flight also asks whether to migrate without a pre-migration copy ([`storage.md`](storage.md)), and there the answer may be to carry on — which a dialog shown in-process cannot survive: `rfd`'s GTK thread keeps the default GLib main context for the rest of the process, and `tao` then panics failing to acquire it (`Failed to initialize gtk backend!`, measured on Fedora 44); on macOS an alert shown first would create the `NSApplication` before `tao` registers its own (read in the sources, not run). So [`backup_prompt`](../../src-tauri/crates/app/src/backup_prompt.rs) starts the binary again with `--ask-pre-migration-backup`, which shows the dialog, exits with the answer as its status, and takes the toolkit with it.
- **The pre-flight may not create, and may not refuse on its own doubt.** It opens with `create_if_missing(false)` — materializing `app.db` would turn "no install yet" into "install with an empty database" and the first-run path would never run again — and anything short of a verdict (no database, a file it can't read, a query that fails) proceeds to normal startup, where the real guards get the last word. It vets exactly the two databases startup will open, `app.db` and the profile [`resolve_target_profile`](../../src-tauri/crates/app/src/state.rs) picks, sharing that lookup with `bootstrap` rather than re-deriving it: one profile left behind by a newer build is no reason to ground a launch that won't touch it.

### Single writer to SQLite

WAL mode allows concurrent reads but only one writer.

- Big import paths (`scan_folder_inner`) wrap work in a transaction committed every 200 rows. No transaction stays open across a slow read that is not a database one (a folder, the network): `rescan_local_artist_images` searches each artist's folders with none open and links what it found in a short transaction of its own.
- **A long writer lets a waiting one through.** SQLite keeps no queue for its write lock: a waiting connection sleeps and asks again, and a writer that takes the lock back as soon as it commits keeps it out until its 5 s busy timeout — a click on a track during a scan waited that long, then failed. Every connection of the profile pool carries the busy handler of [`db::lock_waiters`](../../src-tauri/crates/app/src/db/lock_waiters.rs) (SQLite's own sleeps and deadline, and a report of the wait), so a writer that holds the lock across many items or across a wait — the scan between two files and while the next one is read — checks `waited_since` / `someone_waits` against the moment it took the lock, and when someone waited, commits, calls `step_aside`, and begins again. The handler's companion, a commit hook, counts the pool's write commits (`lock_waiters::commits`): a writer that commits and takes the lock straight back compares the count across the gap, since a writer that started in it and committed before the first asked again waited for nothing and reported no wait. A new pool on a profile database installs the handler in its `after_connect`.
- **A transaction that reads before it writes takes the write lock first** (`lock_waiters::begin_write`). A deferred one (`pool.begin()`) takes a snapshot with its first read, and if another connection commits before its first write, that write fails at once with `SQLITE_BUSY_SNAPSHOT` (517), which no busy handler waits out: the scan stopped that way when a queue was written between two of its batches. `begin_write` opens with a write that changes nothing in `main`, never `BEGIN IMMEDIATE`, which reserves every database of the connection and so `app.db`, attached to each profile connection, whose own pool would then wait on every scan batch. And if another connection only _holds_ the lock at that first write, it fails at once with `SQLITE_BUSY`, without waiting either: a like or an addition to a playlist during a scan failed in a few milliseconds every time. The scan's batches and the queue's read-then-write transactions (`fill_queue`, `append`, `append_to_user_queue`, `insert_after_current`, `remove_range`, the shuffle's `write_row_order`) go through it, and so does **every transaction a command opens on its leased pool**: `ProfilePool::begin` is `begin_write`, so `pool.begin()` on a `ProfilePool` holds the lock from its start (a transaction that only reads holds it for its short span). A helper that takes a bare `&SqlitePool` and reads before it writes calls `lock_waiters::begin_write` itself (the tag editor's `sync_db_spelled`, `split_artist_inner`, `remove_folder_inner`, …), and a pass in `waveflow-core` calls [`write_lock::begin_write_on`](../../src-tauri/crates/core/src/repository/sqlite/write_lock.rs), the same opening on a table of its own (or `write_lock::begin_write_on_connection` on a connection it has already read on, when it must know through `PRAGMA data_version` whether another connection committed since: the custom smart playlist refresh); a transaction whose first statement writes needs nothing. Nothing in such a transaction waits on the network or a file: with the lock taken first, that wait would be the whole app's.
- **The passes after a scan's last batch hold the lock in short stretches too.** The bar sits at its end while they run, so a write stuck behind one looks like a click that did nothing. Search without the lock and write only what was found (`reattach_orphaned_play_events`, `merge_implicit_compilations`, `refresh_folder_covers`), or go in batches that step aside (the sweep of vanished files).
- Upsert helpers (`upsert_artwork` / `upsert_artist` / `upsert_album` / `upsert_genre`) take `&mut sqlx::SqliteConnection` so they participate in the open transaction — never a pool clone mid-tx.
- The background analyzer ([`commands/analysis.rs::run_analyze_library`](../../src-tauri/crates/app/src/commands/analysis.rs)) is a second writer that MUST stay out of the scanner's way: it parks while [`scan::scan_in_flight()`](../../src-tauri/crates/app/src/commands/scan/progress.rs) is set, batches `track_analysis` writes 16-at-a-time in one transaction, and retries the batch on `SQLITE_BUSY` / `SQLITE_LOCKED` (low-byte `5` / `6`) with backoff so a transient lock never silently drops a decoded result.

Any other long-running background writer follows the same **park-behind-scan + batch + busy-retry** shape.

### Multi-artist queries

The scanner splits a multi-artist tag value on `"; "` **only** (MusicBrainz Picard / foobar2000 / Beets / Mp3Tag convention) into individual `artist` rows linked via `track_artist`. What it splits comes from [`artist_credit`](../../src-tauri/crates/core/src/scanner/canonical.rs), never `Accessor::artist`, which is the first value: every value of the artist tag, or `ARTISTS` when it says more. So an edit of the artist removes `ARTISTS`, or the next scan brings the old names back.

`", "` is deliberately NOT a separator because a comma can be part of an artist name (`"Tyler, The Creator"`, `"Earth, Wind & Fire"`, `"Crosby, Stills, Nash & Young"`). Libraries that comma-joined their multi-artist fields will see those tracks under the combined-name phantom artist until re-tagged with `"; "` — or dissolved in place via the user-driven **Split this artist** action ([`commands/artist_split.rs::split_artist`](../../src-tauri/crates/app/src/commands/artist_split.rs), issue #396), which re-links the phantom's tracks to the individual artists (reusing existing rows by canonical name) and is kept durable across rescans in both branches of the scan: nothing marks a split, so stored credits that account for each of the file's names, whole or in fragments, in the file's order, and hold nothing else ([`is_split_of`](../../src-tauri/crates/app/src/commands/artist_split.rs)) are left alone.

Queries rebuild the display string via `GROUP_CONCAT` over `track_artist` ordered by `position`. `ArtistLink` accepts parallel `artist_name` + `artist_ids` strings so every contributor is individually clickable. **New track queries must follow the same join pattern.**

**An artist is its MusicBrainz id when the file has one, its `canonical_name` when it does not.** Case alone must not merge two artists whose files carry different ids ("LiSA" / "LISA", #1076): every scanner path resolves artists through `upsert_artist_with_mbid` / `UpsertCache::artist_credit_list`, never `upsert_artist` with a name when the file has an id. `UNIQUE (canonical_name)` cannot be dropped (that is a rebuild of a parent table), so a second identity of a spelling is keyed `<key> #<mbid>`; `#` is stripped from every real key, so it never meets another artist's. A scan never rewrites the name of an existing artist; only an explicit tag edit (`respell`) does. A credit is split on `(name, id)` when the ids pair with the names as written (`artist_credit_with_ids` / `artist_credits`), by name alone otherwise: never count or compare a credit's artists with `split_artist_name` when the file may carry ids, or two namesakes on one track collapse into one and the scanner re-splits it on every scan (#1081).

### Album grouping = `(canonical_title, album_artist_id)`

[`scan/folder.rs::upsert_album`](../../src-tauri/crates/app/src/commands/scan/folder.rs) keys on the album artist (Album Artist tag → `is_compilation` → primary artist fallback). `album.is_compilation` is sticky, and `merge_implicit_compilations` collapses ≥ 3 distinct-artist same-title rows into "Various Artists" after every scan, when they hold together as one record: one directory or one stated year, with no place on the record (disc, track) claimed twice. A title alone is never enough, there or in `upsert_album`'s reuse of a compilation row. `edit/db_sync.rs` re-runs `upsert_album` with the OLD album's Album Artist / compilation flags so renames don't re-split — except for the Album Artist when the edit names a new one, which moves the track to the album that name keys, without the old compilation flag.

The tag decides, and a track never overrides it. When a rescan re-splits a track's credits, [`repoint_fallback_album_artist`](../../src-tauri/crates/core/src/scanner/upserts/album_artist.rs) moves the album to the new lead artist only if the album took its artist from _that_ track by fallback: no Album Artist, no compilation flag, and `artist_id` still the track's old lead. When another album already holds the target `(canonical_title, artist_id)` — a `UNIQUE` pair, so re-keying would abort the whole scan transaction — the track joins that album instead, where a fresh scan would have put it. The unguarded version used to re-key a Various Artists record or an explicit Album Artist on the first track to be rescanned.

Deep dive: [library § album grouping](../features/library.md#album-grouping).

### File-write safety on Windows

Any command that rewrites an audio file (`edit::update_track_tags`, `save_lyrics`, the cover, the tag workshop), a rating excepted, MUST pause playback first when the engine reports the edited track as `current_track_id`. Re-hash with blake3 and update `track.file_hash` after the write so the scanner's `(mtime, size)` fast path stays addressable.

**A rating does not pause at all (#1202).** `set_track_rating` writes the file of the track that is playing as it would any other, and the track plays on. Both ways the writer has were measured with the real decoder (`ActiveStream`) reading the file while a rating was written a third and two thirds of the way through: on Linux over every container a rating reaches ([`edit/rating_while_playing_files.rs`](../../src-tauri/crates/app/src/commands/edit/rating_while_playing_files.rs), and 40-second files of each container through its ignored twin), and on Linux and Windows 11 (NTFS) for each way of writing beside the open handle ([`tagio::rating_while_playing`](../../src-tauri/crates/core/src/tagio/rating_while_playing.rs)):

| Write                           | Containers                                                                                                                             | The file                                   | The decoder                                              |
| ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------ | -------------------------------------------------------- |
| In place (`with_writable_file`) | ID3v2 within its padding (MP3, AAC), FLAC comments within its padding, DSF (tag behind the audio, `set_len`)                           | same file, same length except the DSF tail | to the end, bit for bit the samples of an untouched copy |
| Replaced (`rewrite_via_temp`)   | ID3v2 that outgrows its padding, MP4 (AAC, ALAC), Ogg Vorbis, Opus, WAV, AIFF, WavPack, Monkey's Audio, FLAC that outgrows its padding | a new file renamed over the old one        | the same: it reads the old file through its handle       |

Why it holds on Windows: the decoder opens a local file with `std::fs::File::open`, whose share mode is read, write and delete, so the file can be opened again for writing beside it, and replaced by a rename (`MoveFileExW`, then `FileRenameInfoEx` with Unix semantics where the file system has it), the open handle reading the old file to its end. A file system that refuses the rename (one without those semantics) refuses it with the track paused just the same, see below, and the write comes back as `fileWriteFailed` with the rating kept in the library. To measure a platform or a file system again:

```text
cargo test --manifest-path src-tauri/Cargo.toml -p waveflow-core --features playback --lib tagio::rating_while_playing -- --ignored --nocapture
```

**What orders two ratings is a turn, not a pause.** Nothing about the playing track decides which of two ratings of one track lands last: each takes a turn for its track ([`rating_order`](../../src-tauri/crates/app/src/commands/rating_order.rs)) and the one asked for last, by the time the view stamped on it, is the one the file and the row keep — see [profile-scoped pool](#profile-scoped-pool) for why the turn comes after the pool.

**A pause does not release the file.** The paused decoder waits in its command loop with its stream, and so its handle, still open; nothing closes it until the track changes. The other commands above keep their pause as it is, but it is not what makes their writes possible: what it buys is a decoder reading nothing while the file changes, and for the tag editor a save that does not restart the music behind the user.

### Tag writes go through the concrete tag

**Never write a file by mutating `lofty::read_from_path(...)` and calling `save_to_path` on the `TaggedFile`.** Go through [`edit::patch_file`](../../src-tauri/crates/app/src/commands/edit/patch.rs), which reads the concrete file type (`FlacFile`, `MpegFile`, `Mp4File`, …), splits its tag, applies the edit to the generic half and merges the remainder back.

The reason is that `TaggedFile` holds _generic_ `Tag`s, built by splitting each concrete tag into what has an `ItemKey` mapping plus a remainder — and what happens to that remainder is not uniform. `Id3v2Tag` stashes it in the `Tag`'s companion slot and restores it on write; `VorbisComments` does not (`From<VorbisComments> for Tag` is `split_tag().1`), so **every non-standard comment on a FLAC / Ogg / Opus / Speex file is dropped by the round trip** — our own `SYNCEDLYRICS`, `REPLAYGAIN_*` values another tagger left, anything a different player stores. Nothing warns, and no rescan brings it back.

Two rules ride along in the same function:

- **The year goes on the date item**, not `ItemKey::Year`. `Year` has no ID3v2 mapping at all, so writing it there dropped the value silently while the database happily recorded the new year.
- **A cover replaces the front cover, not the artwork.** Clearing `tag.pictures()` to make room for one image also threw away the booklet, the back cover and the artist shot. Only `CoverFront` and the untyped `Other` are removed.
- **A rating stays out of the generic half.** lofty's generic tag holds one as a whole star and its merge skips any other shape silently, so the rating is written on the concrete tag, read back to check it landed, and carried past the round trip of every other edit. Deep dive: [library § ratings](../features/library.md#tag-editing).
- **A FLAC is saved through `tagio::save_flac_comments` or `save_flac_pictures`, never `FlacFile::save_to`.** That writer alone does not rewind before it probes the format, so on a handle it was just read through it fails with "failed to write to file", and it refuses a file with an ID3v2 tag ahead of the stream. `rewrite_via_temp` compares the frames and the other blocks against the original before its rename, whichever way the copy was written.

Containers the scanner indexes but nothing can tag are refused up front with a message that says so, instead of failing later as an unrelated "unknown format". That is `.dff` alone now: `.dsf` has a writer of its own (#592), because its tag is a plain ID3v2 block at an offset the header declares rather than something lofty has to understand.

**Every payload, not just the properties dialog.** Star ratings and lyrics saved into the tag each reached the file by their own route for as long as they existed, and each paid for it the same way: no DSD, no remainder, no rewrite safety — the rule above, broken in two places that predated it. They are `TagPatch` variants now (#644), which is the shape any future payload should take rather than a third private route.

Deep dive: [library § tag editing](../features/library.md#tag-editing).

### A tag is checked before any parser reads it

lofty, symphonia and the `id3` crate each read the frames inside a `CHAP` or `CTOC` with the function that reads the tag, so a chapter inside a chapter recurses once per level. None has a depth limit or an option for one, on the latest release of each (lofty 0.25.5, symphonia 0.6.1, id3 1.17.2). Measured on a 2 MiB stack, the size of a blocking task's: lofty dies at 64 levels in a release build, about two kilobytes of file, the `id3` crate at 128 and symphonia at 2048. A stack overflow ends the process and cannot be caught, and a scan would meet the same file again on the next launch.

- **Before lofty**, call [`tagio::chapter_nesting::check_file`](../../src-tauri/crates/core/src/tagio/chapter_nesting.rs) or `check_reader`. [`read_tagged_file`](../../src-tauri/crates/core/src/scanner/extract/mod.rs), `read_tagged_from`, `read_concrete_tags` and `patch_file` already do: a new read should go through one of them, and a parse of its own needs the check.
- **symphonia is guarded where it reads.** [`audio_format::probe()`](../../src-tauri/crates/core/src/audio_format/mod.rs) holds [`chapter_guard`](../../src-tauri/crates/core/src/audio_format/chapter_guard.rs)'s readers at the preferred tier, ahead of its own ID3v2 reader and of the AIFF reader that parses an `ID3 ` chunk, because a stream has no second look. Another reason never to build a probe of your own.
- **An AIFF is shown to symphonia as its sound alone.** Its reader takes what it wants from a chunk and goes on there, whatever length was declared, and reads a tag as far as the tag declares, so it can be led to a chunk in the middle of the audio. Following it chunk by chunk lost four times, so its reader gets a view holding the `SSND` and then the `COMM`, and stops by its own count before reading anything after them. Searching the whole file would hold too, and read every AIFF to its end to open it: over a share, the whole download before the first sound. An AIFF's markers, text and tag are not in what symphonia reports for it; the library reads them through lofty.
- **A refused tag is a refused file.** It is counted in the scan's errors and stays out of the library, even where the last-resort listing of #873 could still play the audio; an edit fails and leaves the file as it was; a stream does not open. A `.dsf` or `.dff` keeps its audio with no tags, as it does for any tag it cannot read, and refuses a write, which would replace the tag it could not read.

The check counts instead of parsing, because a walk that agreed with one parser could be led past what another one reads: lofty stops inside a chapter at a zero and reads what is left as the next frame. The top level of a tag, laid out by its declared lengths, holds at most one link of any chain, so every other link is the name `CHAP` or `CTOC` somewhere else, and at most three of those are allowed. A name in the body of a frame every parser reads to its end is not counted, as long as every frame before it was one too: a chapter titled "CHAPTER 12" is a title. A chapter frame that declares compression is refused without being inflated. symphonia recurses a second way, on the entries of a table of contents, so a tag also holds at most 64 of them. The `id3` crate reads frames until a count runs out rather than until the tag ends, so it goes through [`read_id3_tag`](../../src-tauri/crates/core/src/tagio/chapter_nesting.rs), never `read_from2` on the file: it gets only the bytes that were checked. An AIFF on a source that cannot seek no longer opens, since its chunks cannot be seen first.

The check is bounded like what it guards. One check reads 1 GiB at the most, wherever the reading comes from, because bytes that repeat the name of a tag make each one read the rest of the file, and holds 65 536 chunk positions at the most; the body of a chunk is not read, and the tag in a chunk is read as far as the tag declares. A file past either bound is refused, like one whose chapters nest. A good file stays far under them, except one read to its end for an APE tag or zeros at its head, and over a gigabyte.

**A bound of the check stops it before a parser would stop, so stopping means refused**, and so does a read that fails partway. It says nothing found in three places only, each because no parser goes further: past the head window (lofty stops at the first audio frame or a kilobyte of junk), on a version other than 2.3 and 2.4, and on a file it cannot open, which the parser then reports. A new bound follows the same rule, with a test that a file just past it does not reach a parser.

The price of counting: an uppercase "CHAP" written four times into a free-form frame, behind a frame no parser is sure to finish, is refused like the real thing.

### A tag is read through `read_tagged_file`, which repairs a legacy code page

A tag that declares Latin-1 over bytes a CJK system code page wrote reaches lofty as mojibake (`Ò¹Çú` for 夜曲), and lofty drops a Vorbis field whose bytes are not UTF-8. The repair lives in [`read_tagged_file` / `read_tagged_from`](../../src-tauri/crates/core/src/scanner/extract/mod.rs) ([`scanner::legacy_text`](../../src-tauri/crates/core/src/scanner/legacy_text.rs)), so a reader that calls `lofty::read_from_path` for text it shows would show a different title from the scan. Read text through them.

- **Latin-1 is the one encoding nothing can prove wrong**, so a text is converted only when it passes every test of the module (a multi-byte CJK encoding, no replacement character, the whole tag's fields together, a code-page look rather than a Western word) and is otherwise left as lofty read it. A new test for a Western spelling goes in `legacy_text/tests.rs`.
- **The guess is over the whole tag**, never one field: a title alone is too short.
- **The repair is before the multi-artist split**: `"; "` is the same byte in every one of these encodings, but a credit split first would be cut inside a character.

Deep dive: [library § tags in a legacy code page](../features/library.md).

---

## Audio

### A channel is a speaker, not a number

Anything that treats channels differently goes through `playback::channels::ChannelLayout`: the mixer, the balance and width, the mono fold, the test tone. **Why:** the same index is a different speaker from one place to the next. Channel 2 is the centre in WAVE and in a FLAC, the front right in an Opus file's table, a rear speaker on an ALSA device. Code that went by number sent the centre of a 5.1 Opus to the right speaker, kept only the front of a 7.1 on 5.1, and would have played a 5.1 out of the wrong speakers on Linux the moment it opened wider than stereo.

**How not to break it:** a backend that opens an output publishes its layout with its channel count (`SharedPlayback.output_layout`, zero for the count's WAVE order). The ring holds the output's channels in the output's order, so nothing after the decoder permutes anything. A stage that needs "the left channels" asks the layout (`pairs`, `front_pair`), never `frame[0]`. A count alone is a guess, and `ChannelLayout::from_count` is where that guess lives: the file's or the device's own word comes first.

**DSD says it in its container** ([`dsd_channel_layout`](../../src-tauri/crates/core/src/playback/stream/dsd.rs)). A DSF carries Sony's `channel_type`: 1 mono (C), 2 stereo (FL FR), 3 FL FR C, 4 quad (FL FR BL BR), 5 FL FR C LFE, 6 5.0 (FL FR C BL BR), 7 5.1 (FL FR C LFE BL BR). Type 5 is the one a count would get wrong, four channels that are not a quad; a type that disagrees with the file's count falls back to the count. A DFF lists one identifier per channel in its `CHNL` chunk, in stream order, and that order is kept, whatever it is: `SLFT` / `MLFT` FL, `SRGT` / `MRGT` FR, `C` centre, `LFE`, `LS` / `RS` BL / BR. An identifier we do not know, or a chunk that names none, falls back to the count. A DSD 5.0 or 5.1 on a 7.1 output keeps its surrounds on the back pair, at unity: no LFE is made up for a 5.0, and nothing is copied onto the side pair, which stays silent. Some amplifiers put a 5.1's surrounds on the side speakers; faithfulness to the source wins over that convention, and it is Sony's word (back) and FFmpeg's (`AV_CH_LAYOUT_5POINT0_BACK` for type 6). `playback::stream::tests::dsd_surround` holds it on synthetic DSF and DFF files, one tone per channel, through `ActiveStream`.

### The audio callback is hot

The cpal callback (and the exclusive render threads) MUST NOT allocate, lock, or log. Only `rtrb::Consumer` reads and `Atomic*` loads. All heavy work (EQ, ReplayGain, resampling, FFT, BLAKE3) runs on the decoder thread before samples reach the SPSC ring. What the output does itself is one stage, [`output::render_period`](../../src-tauri/crates/app/src/audio/output/mod.rs): volume, normalization, the 5 ms fades and the latency estimate, arithmetic on what it pops, its state (`output::period::PeriodRenderer`) built before the stream starts. A latency that needs a system call the render thread must not make (CoreAudio's properties) is read once at open.

The decoder's last stage is a `[-1.0, 1.0]` safety clamp ([`decoder::clamp_to_unity`](../../src-tauri/crates/app/src/audio/decoder/track.rs)) applied to every buffer right before `push_samples` — identity for an untouched stream (so bit-perfect output is preserved), it only bites when a gain stage overshoots unity and would otherwise hard-clip the DAC.

### Every load command carries its intent

A command that hands the decoder a track — `LoadAndPlay`,
`LoadRemoteFileAndPlay`, `LoadUrlAndPlay`, `LoadEpisodeAndPlay` — MUST carry a `LoadIntent`
claimed from `AudioEngine::next_load_intent` **at the moment the intent
starts**: before the profile snapshot, the queue read and the ReplayGain
lookup, not just before the send. The decoder drops any load older than one
it has already been handed.

Taking the token late is the failure mode, not a style question. Every load
path prepares asynchronously first, so a token claimed just before the send
records the order preparations _finished_ — which is exactly the order that
plays the wrong track (#622). The type makes the token compulsory (its field
is private, so no load can be built without one) but it cannot tell whether
you claimed it early enough; that part is on the author of each new load
site.

**And a producer publishes nothing for a load that will be dropped.**
`AudioEngine::claim_dispatch` is a compare-and-set on the same mark the
decoder reads: call it immediately before the first side effect — the
queue cursor, the label, a state change — and abandon the whole dispatch
when it returns `false`. Hold `AudioEngine::lock_publish` across the
claim and everything it authorizes, because the cursor write is an await
and the runtime is multi-threaded: without it, an older producer can be
overtaken mid-write and still land its cursor last. Never hold it across
the preparation that precedes the claim (#632).

**A claim is not a load.** A producer that claims can still give up
before it sends anything (its cursor write refused by a busy database).
What asks "was the track that ended replaced?" — the auto-advance, which
must not move the queue a second time after a step that waited for a
stream ticket — therefore reads a second mark,
`SharedPlayback::published_load_intent`, raised by `AudioEngine::send`
for every load, and by the start of a queue when it replaces the queue
(`mark_published`), never by a claim. It orders nothing and replaces
neither the token nor the claim.

**An output rebuild re-dispatches the decoder's own load, under that
load's own intent.** It is the one place a load is sent without a fresh
token, and deliberately so: the rebuild is putting back what its `Unload`
took away, so it has to be accepted when nothing newer has arrived and to
give way when something has. Read what to put back from
`SharedPlayback::last_load` — written by the decoder at receipt, so it
already names the track a user picked mid-rebuild, and again at a gapless
or crossfade hand-off, which keeps the intent on record and claims
nothing (#1103) — never from a snapshot
taken before the stop, which is what left nothing playing at all (#634).

Detail, and why `SetNextTrack` is excluded: [ordering the
loads](../features/playback.md#ordering-the-loads). What a rebuild puts
back, and the two sessions it parks instead: [what a rebuild puts
back](../features/playback.md#what-a-rebuild-puts-back).

### One codec registry for the whole app

Anything that opens an audio stream MUST go through
[`waveflow_core::audio_format::opus::codecs()`](../../src-tauri/crates/core/src/audio_format/opus.rs)
for its decoder and [`audio_format::probe()`](../../src-tauri/crates/core/src/audio_format/mod.rs)
for its container, never `symphonia::default::get_codecs()` or
`get_probe()`.

There are three such places and they answer three different questions
about the same file: **playback** (`ActiveStream::open`), the
**analysis** pass, and the **scanner**'s probe. They have to agree on
what this build can decode, because the disagreement is not abstract —
a scanner that believes in a codec playback does not have is exactly
how an unplayable track gets into a library, which is the single thing
[`AUDIO_EXTENSIONS`](../features/library.md#scanning) exists to
prevent.

Each of the three used to build its own decoder from symphonia's
default registry, which was harmless only for as long as the app
shipped no decoder of its own. Opus (#581) is one, and so is
[`audio_format::aac`](../features/playback.md#aac-beyond-symphonia), so
it is not harmless any more. WavPack and Monkey's Audio brought the same
question to containers: symphonia reads neither, so a reader of ours has
to reach all three too.

Two consequences worth stating:

- **Adding a decoder means one registration**, not three, and the
  scanner's extension list plus
  [`undecodable_stream`](../../src-tauri/crates/core/src/scanner/extract/mod.rs)
  have to move with it — those two are the scanner's half of the same
  agreement, along with
  [`decoder_channels`](../../src-tauri/crates/core/src/scanner/extract/probe.rs),
  which keeps out an MP4 or ADTS file whose stream the registry refuses,
  since lofty reads the tags of any of them.
  A decoder that only plays part of a format also tells
  [`is_scannable_audio`](../../src-tauri/crates/core/src/scanner/extract/mod.rs)
  what it refuses, the way `wavpack::refusal` and `ape::refusal` do.
- **A reader sure of its marker stays sure of what it refuses.** Its
  [`Scoreable::score`](../../src-tauri/crates/core/src/audio_format/wavpack.rs)
  answers yes for a stream it will then turn down, so the probe stops with
  "unsupported". Answering no sends the probe on through the file's bytes
  until something looks like an MP3 sync word, and that plays as noise.
- **A music video is opened with `clip_probe()`**, the same registry plus a
  Matroska reader for `webm` and `mkv`, when the alignment behind
  [lyrics beside a clip](../features/ui.md#lyrics-beside-a-music-video)
  decodes its sound. It stays out of `probe()`: no track is a Matroska
  file, and the scanner, playback and analysis keep answering one question.
- **The registry lives in `core`**, not in the app, because the
  analysis pass and the scanner are core's and the future
  `waveflow-server` transcoder will want the same answer.

Wider topology: [audio architecture](audio.md).

---

## Frontend

### The webview runs under a Content Security Policy

Every command the backend registers is one `invoke` away from any script the webview runs, so a script that should not be there — an HTML injection that slipped past React, a dependency that pulls code from a CDN — would own the app. [`tauri.conf.json`](../../src-tauri/crates/app/tauri.conf.json) (`app.security.csp`) therefore lists what the app really loads, source by source, and nothing else runs. Tauri sends it as a header on every page it serves (the main window, the mini-player, the desktop lyrics, the splash) and adds two things itself: to `script-src`, a `sha256` hash of every `.js` file in the bundle and of each inline `<script>` (the theme bootstrap in `index.html`), computed at build time; to `style-src`, a nonce for each inline `<style>` (the splash's), drawn per response. It adds nothing else: not its own IPC, not the asset protocol. Those are spelled out, under both of their names, because the scheme differs by platform — `http://ipc.localhost` / `http://asset.localhost` in WebView2, `ipc://localhost` / `asset://localhost` in WebKit.

| Directive                 | Sources                                                                               | Why                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| ------------------------- | ------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `default-src`             | `'self'`                                                                              | The bundle. Anything not named below falls back to it.                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `script-src`              | `'self'` (+ Tauri's hashes)                                                           | The bundle's chunks and the inline bootstrap only. No `'unsafe-inline'`, no `'unsafe-eval'`: nothing in the app evaluates a string.                                                                                                                                                                                                                                                                                                                                                                                           |
| `style-src`               | `'self'` (+ Tauri's nonce for the splash's `<style>`)                                 | The built stylesheet. React, framer-motion and the skins set inline styles through the CSSOM (`element.style`), which a CSP does not govern, so no `'unsafe-inline'`.                                                                                                                                                                                                                                                                                                                                                         |
| `connect-src`             | `ipc:` `http://ipc.localhost`                                                         | Tauri's IPC, which `invoke` reaches with `fetch`. The app has no other `fetch` / `XMLHttpRequest` / `WebSocket`: every network call is the backend's.                                                                                                                                                                                                                                                                                                                                                                         |
| `img-src`                 | `'self'` `asset:` `http://asset.localhost` `data:` `blob:` `https:` `http:`           | Covers and thumbnails through the asset protocol; a remote server's covers, inlined as `data:` URLs, and Editorial's paper grain (a `data:` SVG); the lyrics share preview (`blob:`); and remote images whose host nobody can list ahead of time — a provider's cover, an artist picture, a `ui` plugin's `imageUrl`, a Web Radio station's favicon, which directories still serve over plain `http`. An image cannot run code, so naming every host would buy little and break whatever a plugin or a station brings next.   |
| `media-src`               | `'self'` `https:` `http:`, and `asset:` `http://asset.localhost` on Windows and macOS | Canvas clips and motion covers: a cached clip through the asset protocol (never on Linux, see below), on Linux through the [`media_loopback`](../../src-tauri/crates/app/src/media_loopback.rs) server on `http://127.0.0.1:<ephemeral port>`, which also streams a music video on a network share on every platform; a plugin's clip over `https` (the backend refuses any other scheme before it reaches the webview); a bound server's ticketed clip, whose origin is the server the user typed, `http` on a LAN included. |
| `font-src`                | `'self'`                                                                              | The `@fontsource` faces are bundled into `assets/`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `object-src`, `frame-src` | `'none'`                                                                              | No plugin, no embed, no iframe: a `ui` plugin returns a JSON descriptor that React draws.                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `base-uri`, `form-action` | `'none'`                                                                              | No `<base>`, no form posts anywhere; both would otherwise let injected markup redirect where relative URLs or a submit go.                                                                                                                                                                                                                                                                                                                                                                                                    |

**Linux's `media-src` never names the asset protocol.** Since Tauri 2.13 the Linux bundles carry `libgsttauriasset.so`, a GStreamer source for `asset://` URLs that opens the file the URL names by itself, so the asset protocol's scope never sees the request, and the runtime adds `asset` to `WEBKIT_GST_ALLOWED_URI_PROTOCOLS` so WebKitGTK hands such URLs to GStreamer. WaveFlow plays no media over the asset protocol on Linux (a local clip goes through `media_loopback`) and the bundler has no switch to leave the plugin out, so three things close that path, each on its own for the case it covers:

- **The policy.** [`tauri.linux.conf.json`](../../src-tauri/crates/app/tauri.linux.conf.json) replaces `media-src` with one that has no asset protocol. WebKit checks `media-src` before it creates a media player (`HTMLMediaElement::isSafeToLoadURL`, then `ContentSecurityPolicy::allowMediaFromSource`; wry registers the scheme as secure, not as one that bypasses the policy). Measured on Fedora's WebKitGTK 2.54.2 with the plugin loaded: an `asset://` `<audio>` is refused with a `media-src` violation, and plays once `asset:` is listed. The CLI merges the platform file before the `--config` overlays, and [`scripts/tauri.mjs`](../../scripts/tauri.mjs) passes the whole base as one, so it passes the Linux file again after the base; [`csp_tests.rs`](../../src-tauri/crates/app/src/startup/csp_tests.rs) fails when either merge puts the asset protocol back, and reads the policy `generate_context!` compiled into the test binary. That covers every chain, because the CLI reaches the compile only through `TAURI_CONFIG`, which `get_config` merges over the base and the platform file: `release.yml`, `test-appimage.yml` and `.gitlab-ci.yml` build through the wrapper, whose `TAURI_CONFIG` carries the Linux `media-src`; the Flatpak runs `npx tauri build` with an overlay that names only `beforeBuildCommand`, so the platform file decides; a plain `cargo` build reads the platform file itself; the AUR, COPR and APT packages repackage the release's deb and rpm. Measured on Fedora with the `TAURI_CONFIG` each command really produced, and with the base alone, as the wrapper passed it before, which fails.
- **Deb and rpm: the plugin out of reach.** The package installs it under `/usr/lib/WaveFlow/gstreamer-1.0`, which `Builder::build` lists in `GST_PLUGIN_PATH`. Before that, `preflight_gstreamer_asset_plugin` ([`startup/preflight.rs`](../../src-tauri/crates/app/src/startup/preflight.rs)) sets `GST_PLUGIN_PATH_1_0`, which GStreamer reads in place of `GST_PLUGIN_PATH` whenever it is set, to `GST_PLUGIN_PATH` less any directory that holds the plugin (`tauri dev` lists its own download there before the app starts). Measured: GStreamer then neither lists the plugin nor plays an `asset://` URL, and WebKit fails the element even with `asset:` allowed. A cache that still lists the plugin (written by a launch before this guard, by `tauri dev`, or for another Tauri app's copy, in the shared `~/.cache/gstreamer-1.0`) loses it at the next start: GStreamer rescans its paths and drops every cached plugin the scan did not find again (`gst_registry_remove_cache_plugins`). `GST_REGISTRY_UPDATE=no` skips that rescan and leaves the plugin usable (measured), so the pre-flight drops that value for the app's process.
- **AppImage: the plugin deleted.** There the launcher points `GST_PLUGIN_PATH_1_0` at the bundled plugin directory, which the bundler fills when `bundleMediaFramework` is on, so [`fix-appimage.sh`](../../scripts/fix-appimage.sh) deletes the file and fails the build if it survives the repack. Flatpak runs no bundler and never has it.
- **What only the policy covers.** GStreamer also scans, by itself, the distribution's plugin directory (`/usr/lib64/gstreamer-1.0` on Fedora), `~/.local/share/gstreamer-1.0/plugins` and `GST_PLUGIN_SYSTEM_PATH`. The deb and rpm put the plugin in none of them (`/usr/lib/WaveFlow/gstreamer-1.0`), but a copy something else installed there would load whatever the plugin path says. Measured with one in the user's plugin directory: GStreamer loads it, and `media-src` still refuses the `asset://` element.

The policy alone would not do: it governs the URL the page hands the element, not where the stream goes next (a redirect the stream announces is checked against the page's origin only, `MediaPlayerPrivateGStreamer::loadNextLocation`). So a new way to play local media on Linux goes through `media_loopback`, never by putting the asset protocol back in `media-src` or the plugin back on the path.

**A new kind of load gets its directive and its reason here.** A violation does not throw: the request is refused and the console says `Refused to load …`, so a missing source shows up as an image that never appears or a clip that stays on the static cover. Check the console of a built app (the sandbox, over CDP) after adding one. Do not reach for `'unsafe-inline'` or `'unsafe-eval'`: either one gives back most of what the policy is for.

**Development is not covered.** `bun run tauri dev` loads the Vite server's page directly, without Tauri's protocol in between, so neither `csp` nor a `devCsp` applies to it and Vite's HMR websocket needs nothing. Only a built app (`tauri build`, including `--debug`) runs under the policy.

### Virtual scroll everywhere

`TrackTable` uses `@tanstack/react-virtual` for 6000+ track performance. Virtualized tables consume `usePageScroll()` for the scroll element instead of nesting their own `overflow-y-auto` — that drives a single Spotify-style page scrollbar.

**Where the line is.** "Everywhere" means every list whose length has no natural bound: the library's tracks, albums, artists and playlist grids, `PlaylistView` — a playlist can hold six thousand tracks because someone put them there — the liked tracks, the play history, and the track tables of a genre, a year and an artist. Only a list its entity bounds by nature renders directly: `AlbumDetailView`, because an album is a dozen or two tracks. The line used to be drawn at "a detail view of one entity", which left `GenreDetailView`, `YearDetailView` and `ArtistDetailView` mapping every row, though a genre can be a third of the library and a prolific artist runs to hundreds of tracks. The machinery a page-driven list needs — the scroll element from `usePageScroll()`, a `scrollMargin` re-measured against the page scroller whenever the list, the scroller or the content above it changes size — is one hook, [`usePageVirtualizer`](../../src/hooks/usePageVirtualizer.ts), so a new list takes it rather than copying it (the library tables and the playlist table predate it and still carry their own copy). A grouped list keeps its groups whole: the history virtualizes **days**, each a measured `<section>` whose sticky header still docks under the TopBar and is pushed off by the next day's, and a day is bounded by how much one person listens in one.

The **sidebar** is the deliberate exception on the other side: it is a fixed column with its own scroller, so it neither uses `usePageScroll()` nor virtualizes. Pointing a virtualizer at its nested `overflow-y-auto` would introduce, inside the one component that legitimately has one, exactly the pattern this invariant exists to keep out of the page.

### Modal accessibility

Every modal calls [`useModalA11y(isOpen, onClose)`](../../src/hooks/useModalA11y.ts) — Escape-close, Tab focus trap, focus restoration. The container gets `role="dialog"` + `aria-modal="true"` + `aria-labelledby` (stable heading id) or `aria-label` (conditional heading). Don't roll bespoke `useEffect` Escape handlers.

Focus goes back on close to the control that had it when the dialog opened, unless it has already moved to another control outside the dialog: the folded volume's popover closes when the focus leaves it, and taking the focus back then would undo the move that closed it. A dialog removed with its focused control leaves the focus on `body`, which still restores.

Modals nest — the immersive view is one, and the Canvas picker or the lyrics excerpt dialog opens over it. Every instance listens on `document`, where `stopPropagation` cannot keep the others from hearing the same key, so the hook keeps a stack of the open ones and only the top one answers Escape and traps Tab: Escape closes the dialog on top, not everything beneath it.

### Overlays must be portalled, not just given a big `z-index`

Issue #390. A `z-index` is only compared inside its stacking context, and `position: fixed` escapes layout flow but NOT that context. WaveFlow's chrome is glassy — the TopBar carries `backdrop-blur-md`, and the Pulse / Liquid skins add `backdrop-filter` to the PlayerBar and other containers — and **any** `backdrop-filter` / `transform` / `opacity < 1` / `filter` / `will-change` ancestor creates a context that silently caps everything inside it. So a context menu at `z-100` nested under such an ancestor still paints _under_ the PlayerBar.

Anything at z-100+ — context menus, dropdown popovers, **and any dialog that paints its own `fixed inset-0` scrim instead of going through `AnimatedModalShell`** — renders through `createPortal(…, document.body)` — see [`ContextMenu`](../../src/components/common/ContextMenu.tsx) and [`AnimatedModalShell`](../../src/components/common/AnimatedModalShell.tsx). Portalling is safe for skins because every skin rule is rooted at `:root[data-skin="…"] :where(…)` and `body` stays a descendant of `:root`.

The documented layer scale (in-panel sticky `z-10` → content sticky headers `z-20` → TopBar `z-30` → PlayerBar `z-50` → overlays `z-100`/`z-101`) lives at the top of [`src/app.css`](../../src/app.css) — extend it there, don't invent a bigger number locally.

### A blurred cover is blurred once, not once per frame

A CSS `filter: blur()` is recomputed every time the region it sits in repaints, and anything animating nearby repaints it every frame: a progress line, a wave, a pulsing dot, the lyrics. With a GPU that goes unnoticed. Without one — WebKitGTK's software renderer, where the renderer fallback (#595) and virtual machines put the app — it costs the whole frame: measured with [`scripts/bench/webkitgtk`](../../scripts/bench/webkitgtk/README.md), the Fluid Home drew one frame every 620 ms, and 48 frames a second with its CSS filters switched off; Studio's Home held 12 until either its animation or its blurred glows went.

So a blurred cover goes through [`PrecomputedBlur`](../../src/components/common/PrecomputedBlur.tsx): the image is drawn once into a small canvas (at most 192 px wide) sized against its box, blurred there, and the canvas stretched over the box, redrawn only when the box changes size; the props are the values the CSS filter would have said (`blur` in CSS pixels, `saturate`, `brightness`, `scale`). The drawing ([`lib/precomputedBlur.ts`](../../src/lib/precomputedBlur.ts)) blurs the **pixels** itself first — darkening and saturation per pixel, then three box passes — because the 2D context's `filter` does not exist on WebKitGTK 2.54 or macOS WebKit, the engines the CSS blur hurt; the image is loaded with `crossOrigin="anonymous"` so its pixels can be read, as the cover accent mode reads them. Only when they cannot be (a remote cover served without CORS) does it fall back to `ctx.filter`, and without that to shrinking the image to a few pixels and stretching it back. It never renders a CSS blur. The canvas aura and the suggestion band of the fluid Home, the immersive view's backdrop, the classic suggestion card and Lounge's room use it. A soft glow that is not an image is a gradient, not a blurred shape — the classic Home's banners draw their glows as `.home-orb` radial gradients, and the empty states' and the profile picker's breathing glows as `.soft-glow` ones with the blurred disc's own profile. A CSS `filter: blur()` stays acceptable only on something small that never repaints.

### A blurred lyrics line is a text shadow, not a filter

The fluid layout blurs the lyric lines around the sung one more the farther they are. That blur is a `text-shadow` in `currentColor` over a transparent `-webkit-text-fill-color`, never a `filter: blur()` on the line's button. On macOS, WebKit painted magenta bands along the edges of a filtered line's box, mostly as a hover took the filter off a line (#1074, an M4 MacBook Air on its built-in display; gone under reduced visual effects, which drops the filter). A shadow has no filter region to composite. Every rule that sharpens a line (the sung line, hover and keyboard focus, high contrast, reduced effects, a skin that keeps its lines sharp) sets the fill back to `currentColor` and the shadow to `none`; a sung word inside the line keeps its own opaque fill. `color: transparent` is not a substitute: WebKit then skips the shadow too, and the line vanishes.

The shadow changes in one step; only the fill, the opacity and the colour are transitioned. On macOS, a transition on `text-shadow` left the line that had just stopped being sung drawn with doubled glyphs cut into thin vertical slices and fragments under the baseline, from the moment it settled at its new blur until it moved one line further (#1074, reproduced in the side panel on a MacBook Air, macOS 26). The damage survives a repaint, even a `display: none` and back, and goes once the blur radius differs by a hundredth of a pixel, so what goes wrong is tied to the radius and the animation that reached it, not a stale tile. Measured with the fill, the opacity and the colour each still transitioned: the slices come with the `text-shadow` transition alone and are gone without it. They show only in what the window server composites: a `WKWebView` snapshot, which repaints the page in software, draws the same line clean.

### A lyrics word changes colour smoothly, everything else in one step

As the sung word moves on, a word may transition its colour and nothing else: its opacity and its transform (the sung word's zoom) change in one step. The transition is [`LYRICS_WORD_TRANSITION`](../../src/lib/lyricsLine.ts), and it holds for every surface that lights words — the side panel, the immersive column and its romanization, the background vocals, the mini-player.

WebKit, on macOS and in WebKitGTK, runs an opacity or transform transition on a compositing layer of its own, created when the transition starts and dropped when it ends, and the text of the line is redrawn snapped to the device pixel each time. Every word of the active line then shifts by 0.2 to 0.45 device pixels at each word change, a shake the eye catches at once. The layout does not move — measured in the app on a Mac, every other word keeps its box to the thousandth of a pixel — so nothing in the DOM shows it; Chromium keeps the sub-pixel offset of a composited layer, so Windows never shows it either. Removing the transitions removed the shake on the Mac; removing only the zoom did not. A colour transition is a plain repaint and creates no layer.

The one exception is opt-in: with **Expressive lyrics motion** on (`profile_setting['lyrics.expressive_motion']`, default off), a word rises as it is sung and stays up until its line ends, its transform carried by [`LYRICS_WORD_LIFT_TRANSITION`](../../src/lib/lyricsLine.ts) through `lyricsWordTransform`, in the side panel and the immersive column. That brings the shake back on WebKit, which the setting's description says in every locale; `prefers-reduced-motion` or the reduced effects level turns the rise off (`useReducedFollowMotion`). Every other surface, and these two with the setting off, keeps the rule.

### Right panels are flex siblings, not overlays

`NowPlayingPanel` / `QueuePanel` / `LyricsPanel` / `PodcastTranscriptPanel` are mounted as flex children of the outer row in `AppLayout`. The center column has `min-w-0` so wide tables collapse instead of pushing the panel off-screen.

### A side follows the reading direction

Arabic runs the whole interface right to left: [`i18n/index.ts`](../../src/i18n/index.ts) sets `dir="rtl"` on `<html>`, and flex rows, grids and text flip on their own. A physical side does not. Before this rule the profile menu, anchored `right-0` to a button the flipped top bar had moved to the window's left, opened out of the window; gaps sat on the wrong side of their icons; the switches' knobs left their tracks. So anything placed relative to where reading starts or ends is written with **logical properties**:

- utilities: `ms-*` / `me-*`, `ps-*` / `pe-*`, `start-*` / `end-*`, `text-start` / `text-end`, `border-s` / `border-e`, `rounded-s-*` / `rounded-e-*` (`rounded-ss`… for one corner); `space-x-*` and `divide-x` are logical already;
- inline styles: `insetInlineStart` / `insetInlineEnd`, `marginInlineStart`…;
- skin CSS: `inset-inline-*`, `margin-inline-*`, `padding-inline-*` (a four-value `padding` / `margin` / `inset` whose sides differ is physical too: split it into `*-block` and `*-inline`), `text-align: start | end`, `float: inline-start`;
- a skin rule that overrides a utility uses the same logical property, or in Arabic it adds a second margin instead of replacing the first.

What cannot be logical:

- **`translate-x-*`** moves physically: a knob or a badge pushed toward the end takes `rtl:-translate-x-*` with it, and a skin that overrides the translate adds a `:root[dir="rtl"]` rule.
- **`transform-origin`** has no logical keyword: a menu anchored at `end-0` grows out of `endCornerOrigin("top" | "bottom")` (the right corner, the left one in Arabic), and a strip scaled from where reading starts takes a `:root[dir="rtl"]` origin.
- **A popover placed in JavaScript** reads the direction when it opens: [`lib/direction.ts`](../../src/lib/direction.ts) gives `leftAtPoint` (a context menu at the pointer), `leftBeside` (a submenu after its item) and `leftAligned` (a dropdown lined up with its trigger's start or end), each kept inside the window, and `interfaceIsRtl` for the rest (a keyboard-opened menu's anchor, half a star). A row navigated with the arrow keys asks `forwardArrowKey(element)`, which reads the row's computed direction.
- **An icon that points along the reading order** — back, a breadcrumb or disclosure chevron, previous / next of a carousel, a panel handle, undo / redo — turns with `rtl:rotate-180` (an asymmetric glyph mirrors with `rtl:-scale-x-100`).

**What stays physical, and why.** These keep left to right in every language, inside a container marked `dir="ltr"`, where sides are written physically:

- **timelines**: the progress bar (every variant), the mini-player's seek bar, the desktop lyrics bar — a timeline runs left to right, and the seek maths measures from the rail's left edge;
- **the audio sliders**: the volume (player bar, mini-player), the playback speed, the crossfade, the ReplayGain adjustments, the balance (whose ends are the left and right speakers) and the stereo width — `dir="ltr"` on the `<input>` or the slider itself, so its label and value still follow the page. Any other slider (the desktop lyrics' size, opacity, outline) is a quantity with no physical axis and follows the reading direction, as native right-to-left interfaces do;
- **the transport**: previous, play, next stay in a player's order, the way their icons point;
- **charts**: the statistics bars and heatmap, the spectrogram, the equalizer curve (whose SVG `textAnchor` would follow the page), the spectrum visualizer;
- **the mood radio's tempo axis**: Fluid's band and Lounge's dial put the slowest mood on the left on purpose; each segment's own text still reads in the interface's direction;
- **counters and times written `a / b`** (a task's `12 / 100`, the lyrics editor's `0:12 / 3:45`): the spaces around the slash keep bidi from grouping the numbers, and Arabic would show `100 / 12`, so the text sits in a `dir="ltr"` span; a counter inside a translated string is left to the translation;
- **number fields**: `app.css` keeps `input[type="number"]` and the numeric `inputmode`s left to right;
- **a scrolling title** ([`MarqueeText`](../../src/components/common/MarqueeText.tsx)): its translate is physical, so it stays flush left, and the ping-pong shows both ends of a title whichever way it reads.

A centred overlay (`left-1/2 -translate-x-1/2`) and a box stretched across (`left-0 right-0`, `inset-x-0`) are symmetric and stay as they are.

**`rtl:` and `:dir()`.** Lightning CSS lowers `:dir(rtl)` to `:lang(ar…)`, the interface's language rather than an element's direction (see the karaoke fill in [integrations § lyrics](../features/integrations.md)). Tailwind's `rtl:` variant also matches `[dir="rtl"] *`, so it is right for the interface — but it matches inside a `dir="ltr"` island too: never use it there. Skin CSS writes `:root[dir="rtl"]`, never `:dir()`.

### Adding a new player-bar action

Default it into the overflow ("⋯") menu via [`MoreActionsMenu`](../../src/components/player/MoreActionsMenu.tsx) first; promote to primary only when usage warrants it; add a Settings pin toggle if both modes make sense. See [UI § player-bar layout](../features/ui.md#player-bar-layout).

---

## Network & sync

### Process-wide offline mode

Every outbound HTTP path (Deezer, Last.fm, similar, LRCLIB, the plugin registry, the bound server, the update check) checks `offline::is_offline()` first and short-circuits to an empty payload or the cache. Persisted in `app_setting['network.offline_mode']`. **Treat new HTTP code paths the same way.** A request nobody asked for counts too: building a `RemoteClient` refreshes a lapsed token, so `remote::client::refresh` tests the flag itself, as does the replay after a `401` and the redemption of a sign-in code, which comes minutes after the test `begin_login` made.

### MusicBrainz is paced process-wide

MusicBrainz allows one request a second per IP and throttles anonymous agents first; the Cover Art Archive asks for the same restraint. The rate is the **IP's**, so it holds for the whole app, not for one caller: every client of either service waits on [`musicbrainz::shared_pacer()`](../../src-tauri/crates/core/src/metadata/musicbrainz.rs), which hands out one slot every 1.1 s to whoever asks, in order, and pushes every later slot back when the service answers `503` / `429`. The Release Radar's scan and its cover downloads wait on it too. A second client with a pacer of its own — a feature that looks up one album while an enrichment pass runs — would double the rate and get the whole app throttled, the pass included. The User-Agent names WaveFlow, its version and the project's site (`musicbrainz::user_agent`), as the service requires. A throttled answer is retried and then reported as a failure, never read as "nothing found": the engine remembers a "no match" for a month. See [enrichment.md](../features/enrichment.md#the-services-rules).

### No secret reaches the log

The log file is what a user attaches to a bug report, so nothing in it may let a reader act as them. A URL is logged through [`redact_url`](../../src-tauri/crates/app/src/audio/http_source.rs) — which drops userinfo, query and fragment, and masks the bearer ticket a remote server's stream URL carries in its path (`/api/v2/stream/<ticket>`) — and a `reqwest::Error` through [`describe_http_error`](../../src-tauri/crates/core/src/error.rs) before it is formatted, because reqwest prints the full request URL in both `Display` and `Debug`. That holds for an error that is only _returned_, too: every caller logs what it gets, and some show it in the UI. The metadata providers keep the error itself, stripped with `without_url()` ([`metadata::redact`](../../src-tauri/crates/core/src/metadata/mod.rs)), and render it through the same function.

`describe_http_error` is not `without_url()` plus `Display`: that reads only "error sending request", and the reason the request failed — the refused connection, the DNS failure, the timeout, the TLS handshake — lives in the error's `source()` chain. It takes the URL off the first layer, walks the chain ([`describe_error`](../../src-tauri/crates/core/src/error.rs), depth-capped, a layer restating its parent skipped) and cuts any URL a deeper layer prints anyway — a redirect target in a policy's refusal — down to its origin. Rendering a `reqwest::Error` any other way loses either the secret's protection or the cause; a lyrics provider whose URLs hold a token keeps the stripped error as its variant's `source`, and the caller walks it with `describe_error`. A `reqwest::Error` of another major version, wrapped by a dependency (the updater plugin's), cannot be named here: it goes through `describe_error_without_urls`, the same walk with every URL in it cut to its origin.

### A podcast address reaches no log and no archive

A private feed carries its token in the path as often as in the query, so [`redact_url`](#no-secret-reaches-the-log), which masks the userinfo and the query, is not enough for it. **A feed, enclosure, picture, chapter or transcript address out of a feed is not logged at all, redacted or not**, and neither is a `reqwest::Error`, whose text quotes it. A failure is logged, stored and returned as one word from [`FetchFailure::code`](../../src-tauri/crates/core/src/podcast/address.rs).

The same reasoning keeps addresses out of what leaves the machine without being asked: [`profile_io`](../../src-tauri/crates/app/src/commands/profile_io/archive.rs) blanks them in every archive, on the path a share's password takes, and rebuilds the copy with `VACUUM` once a profile has ever held a channel, since any write that makes a row grow leaves its old bytes behind. An import blanks them again, after dropping the triggers and views the migrations did not make. A guid is stored only as a hash, because it is often the enclosure's address. No row sent to the webview holds an address, and neither does a `podcast:download` event, or a downloaded file's name, which is the episode's id and a suffix from its bytes. An OPML export is the one deliberate way out.

The failure mode is quiet: an address in a debug line looks like any other, and lands in the log file a user attaches to a bug report. Anything a feed names goes through [`podcast::fetch`](../../src-tauri/crates/app/src/podcast/fetch.rs), which judges each hop by `may_open` before contacting it, follows redirects by hand and never from https to http, and bounds the body while reading. An episode does not go through `http_source`, which lets its client follow redirects and logs through `redact_url`, fine for a station: [`podcast::stream`](../../src-tauri/crates/app/src/podcast/stream.rs) is its own source over the fetcher, and `EpisodeLoad`'s `Debug` holds no address, since every logger of a command prints it. A private feed's host can hold its token too, and `reqwest` and `hyper_util` write the host at debug, as `rustls` would if a dependency turned its logging on, so `logging::without_connection_lines` takes all three out whatever `RUST_LOG` says. Test: `a_private_feeds_token_reaches_no_log_line`, every level of every crate captured.

### A server identifier is one path segment

Every identifier the server supplies — track, album, artist, library, playlist, share, upload session — reaches a REST path through [`remote::client::segment`](../../src-tauri/crates/app/src/remote/client.rs), never formatted in raw. The request carries the user's bearer token, and an ID holding `/`, `?` or `#` would move it to another route of the same host, or into its query; a `..` would climb out of the resource. `segment` percent-encodes every byte outside RFC 3986's unreserved set, so the server's router decodes back exactly the ID it sent, and refuses the empty ID and the dot segments, which the URL parser resolves away whatever their encoding (`%2e` is a dot to it too). A refusal is permanent for the drain; a lookup that has a fallback (lyrics, Canvas, the metadata backfill) takes it as it would a 404, and the rest return an error. The artwork hash is the exception that needs none: it is checked to be hex before it is used at all.

### Remote user data never lands in the local tables

[RFC-005](../rfcs/RFC-005-remote-source-and-sync-v2.md). Synchronized state describes the **server's** playlists, favourites, ratings, history, queue and shares, and those reference the **server's** tracks — which have no local counterpart. Writing them into `playlist` / `liked_track` / `track.rating` would leave two options, both wrong: fabricate local track rows for content that only exists on the server, or silently drop every entry. The first corrupts the library, the second makes sync look broken while reporting success.

The projection therefore lives in its own `remote_*` tables and is **reconstructible**: dropping it and re-fetching `GET /api/v2/sync/snapshot` is always a valid recovery, and is what the apply path does when it meets a known event it cannot apply. `remote_mutation` is the one exception — it holds writes the server has not seen yet, so it must survive a projection reset.

Matching a local file to a server track is deliberately out of scope and needs its own RFC.

### A queued write is sent only to the account that queued it

`remote_mutation` names one account's resources, and a sign-in to another account on the same profile empties it ([`binding::clear_account_state`](../../src-tauri/crates/app/src/remote/binding.rs)) in the transaction that writes the new binding and tokens. What reads the queue in memory outlives that commit, so a pass of [`drain`](../../src-tauri/crates/app/src/remote/drain.rs) keeps the [`binding_identity`](../../src-tauri/crates/app/src/remote/binding.rs) of its client — the row's address, account, device or Subsonic user and library, read by [`RemoteClient::try_build_for`](../../src-tauri/crates/app/src/remote/client.rs) in one read with the binding and the tokens it builds from — and reads it again ([`RemoteClient::still_bound`](../../src-tauri/crates/app/src/remote/client.rs)) once it holds the drain's slot, before each request, and under the write lock before it writes a reply. On another one it stops with nothing more sent, the entries it already read included: they are the old account's, which the server would apply, and the queue it would read next is the new account's, which the old token would send to the old account. A reply already on its way is dropped rather than written into the new account's projection. Each of those checks also asks that the entry itself is still queued (`mutation::is_queued`; the ids are `AUTOINCREMENT`, so a purged entry never comes back under its id): forgetting the server empties the queue too, and signing in again to the same account binds the same identity, or one a refresh then adopts, over a queue that no longer holds what the pass read. The replay `RemoteClient::send` makes after a `401` asks the same of the entry its operation identifier names, which only the drain stamps (`mutation::is_operation_queued`): a refresh that adopted the new sign-in would otherwise send the refused entry again under the new device, which the server accepts; with the entry gone the refused token stands and the pass stops on it. A refusal (`422`) is set aside under the same checks, in the transaction that marks it. A refresh that went through but whose result cannot be read back is transient, never the old `401`.

The refresh is held to the same account: [`refresh`](../../src-tauri/crates/app/src/remote/client.rs) adopts a pair another task stored, or writes the pair the server rotated, only while the binding names the server and the account its caller's did; and under the write lock it writes nothing over a pair stored since it read its own (the same account signed in again) nor after a sign-out, handing back what is stored. After any refresh, the one [`try_build_for`](../../src-tauri/crates/app/src/remote/client.rs) starts and the one `send` starts on a `401`, the client reads the binding, its identity and the tokens again in one read (`read_after_refresh`) and takes them as they stand: a refresh that corrected the device is the same account's, so the replay goes under the new device and what the client writes from then on vouches for the new identity, instead of a reply the server accepted being dropped and its entry sent again; and a token is never paired with the device of another sign-in. Another account by then, or a sign-out, leaves the refused `401` standing. An account change the push or the sync stops on is `RemoteAccountChanged`, said to the user in their language. Without it, a `401` during a sign-in to another account handed the old account's pass the new account's token, and the request was replayed with it; and a rotation answered after that sign-in wrote the old account's pair under the new binding.

The read half follows the same rule: [`sync`](../../src-tauri/crates/app/src/remote/sync.rs) writes a snapshot, a page of the journal and the tracks it fetched for the backfill only if `still_bound` holds in the transaction that writes them; otherwise the new account would get the old one's library, its projection marked bootstrapped at the old journal's cursor. A page of the journal also needs the binding to still be bootstrapped and at the cursor it was asked from: forgetting the server and signing in again to the same account binds the same identity afresh, and the page is then dropped rather than applied to the emptied projection, the next sync taking the snapshot. So does the bulk copy of the reconciliation, batch by batch (`ReconciliationBindingChanged`). A new holder of a [`RemoteClient`](../../src-tauri/crates/app/src/remote/client.rs) that writes what it fetched asks `still_bound` in its writing transaction the same way; the catalogue mirror, the uploads and the server's track and artwork caches do not ask it yet. The failure is silent on both sides: the server accepts a well-formed request with a valid token, and the device shows the change where the user made it.

A [network share](../features/library.md#a-transport-not-a-provider) is not covered by this: it has no user data and no catalogue, only files whose tags we read, so its tracks are ordinary `track` rows.

**Two RFCs are numbered 003.** The desktop's [RFC-003](../rfcs/RFC-003-sync-architecture.md) (hybrid logical clocks, superseded) has nothing to do with the server's RFC-003 (sync v2, accepted). Any instruction naming "RFC-003" must name the repository too, or it will be read as the wrong document. On the desktop side the accepted design is **RFC-005**.

### The v1 sync protocol was removed

`crate::sync` is now a permanent no-op stub. The peer-to-peer v1 protocol — ops journal, logical clocks (`lamport` / `hlc`), digest/backfill reconciliation, per-op `snapshots` maps, and the scanner's track emit — was deleted in the RFC-005 cutover once the v2 snapshot bootstrap was proven end-to-end. See [RFC-005 §Decision 8](../rfcs/RFC-005-remote-source-and-sync-v2.md#decision-8--v2-landed-beside-v1-then-replaced-it).

The ~70 CRUD emit call sites still call `crate::sync::*`, but those now resolve to the stub's no-ops and nothing is enqueued. **New CRUD commands do not need to emit anything** — the remote source ([`crate::remote`](../../src-tauri/crates/app/src/remote/mod.rs), RFC-005) never touches local-entity CRUD. The HLC migration columns stay (immutable once merged) but are unused.

---

## Long-running work

### A long operation announces itself to the task registry

Anything that can run for more than a moment — a scan, an analysis sweep, a lyrics prefetch, a catalogue mirror, a reconciliation, an upload, a backup, a thumbnail pass — takes a [`TaskHandle`](../../src-tauri/crates/app/src/tasks.rs) so the status bar above the player can say what the machine is busy with. Before this there were three separate progress surfaces and several tasks that reported nowhere at all, which is why "why is this busy" had no answer.

Four rules, each of which is a visible defect when broken:

- **The handle is held for the whole operation, and dropped by scope.** `Drop` retires the row on every exit path, `?` and panic included. A task that leaves a ghost row behind is worse than one that reports nothing: the user gets a spinner that never resolves and a stop button that does nothing.
- **The registry does not implement cancellation — it routes to it.** Five of these operations already had a `cancel_*` command, each with its own safe stopping point: a reconciliation may only stop between batches, a mirror walk between albums, an upload after the current track. A task registers a **callback**; the safe stopping point stays where it is defined. Every long operation in the app turned out to have one once it was looked at — down to the thumbnail pass, which stops between two files — so `Cancellation` currently has no "cannot be stopped" variant. If a task ever genuinely has none, that variant belongs there and the status bar already renders a row without a button.
- **Cancelling must leave consistent state, and "between two items" is not always enough.** The library scan is the worked example: its missing-file sweep marks everything the walk did not reach as `is_available = 0`, so a scan stopped halfway would mark a working library unavailable _because the user pressed stop_. Its safe point is not between two files — it is **before that pass**, which is why `ScanSummary::cancelled` gates it.
- **Progress is throttled in the registry, not at the call site.** A scan ticks every 25 files; `tasks:changed` goes out at most every 250 ms, except for start, finish and a counter reaching its total, which are immediate so a finished task never leaves a half-drawn bar on screen.

The scan's own toast now shows only the _outcome_ — "412 added, 3 errors" — and leaves live progress to the bar: two surfaces counting the same files is the inconsistency this was written to remove, but a task row vanishes when its task ends, so the summary needs somewhere else to live.

The frontend subscribes to `tasks:changed` **before** calling `list_tasks` — see [Events](#events); Tauri replays nothing to a listener that registered a moment too late.

---

## Plugins

Full surface — worlds, store, options, security model — in [features/plugins.md](../features/plugins.md). The invariants that bite:

- **Plugins load at runtime; distribution is a separate repo.** The wasmtime host ([`waveflow_core::plugin::runtime`](../../src-tauri/crates/core/src/plugin/runtime/mod.rs)) loads WASM components from `<app-data>/waveflow/plugins/` (writable sideload) and `<resource>/plugins/` (installer-bundled, re-seeded at boot). The catalogue and each plugin live in **separate repos** ([`InstaZDLL/waveflow-plugins`](https://github.com/InstaZDLL/waveflow-plugins) + per-plugin repos) — never in this one — so grey-area plugins carry no liability for the signed core and a takedown is one registry commit, plus, on the R2 mirror, which keeps what it copied, a run that allows the removal and the plugin's `plugins/<id>/` deleted ([RELEASING.md](../RELEASING.md#the-plugin-store-mirror)).
- **A plugin's HTTP allowlist judges the parsed URL, part by part.** [`HostPermissions::allowed_http_url`](../../src-tauri/crates/core/src/plugin/host_impl.rs) parses the guest's URL with `url::Url::parse` (the parser `reqwest` uses), refuses one with user info or written otherwise than it parses, compares scheme, host, port and path to each pattern separately, and hands the parsed URL to `reqwest`. A host `*` covers whole domain labels only. Never match a pattern against the raw string: a glob's `*` crosses `/`, `?`, `@` and `\`, so the "host" it matched sat in the path while the connection went elsewhere. See [features/plugins.md](../features/plugins.md) ("How `permissions.http` is matched").
- **The registry is the trusted pin, not the release.** [`commands/plugin_store.rs`](../../src-tauri/crates/app/src/commands/plugin_store.rs) verifies `plugin.wasm`'s blake3 against the registry entry before installing, so a compromised GitHub release fails the hash. The R2 mirror on `download.waveflow.app/plugins/` is a second host for the archives — a copy is tried only when the archive's own download fails (never after a blake3 mismatch) and is verified against the registry like any download — but its registry copy, read after `waveflow.app`'s, is trusted as the registry itself, like the GitHub copies: the registry is unsigned, so the bucket's write token is as sensitive as push access to the registry repository. Both addresses are compiled in and never taken from the registry ([plugins § the plugin store](../features/plugins.md#the-plugin-store)).
- **Every registry fetch honours [`offline::is_offline()`](../../src-tauri/crates/app/src/offline.rs).**
- **A published manifest string must ship its translations in the sibling `*_i18n` field**, never as an inline `{ lang -> text }` map — an older host type-errors on the table and drops the plugin, and for `registry.json` it fails the whole catalogue decode on that build, so the store goes dark. `min_app_version` can't rescue it because it's read _after_ the decode. See [plugins § localized manifest strings](../features/plugins.md#localized-manifest-strings).
- **The localized fallback chain is implemented twice** — `LocalizedString::resolve` (Rust) and [`resolveLocalizedText`](../../src/lib/localizedText.ts) (TS). Change them together.
- **A `ui`-world plugin never gets raw library access.** `waveflow:host/library.list-artists` is a redacted read (names + aggregate track count + opaque id only — no file paths, no per-track rows), gated by the manifest permission `library.read_artists`, clamped by [`MAX_LIBRARY_ARTISTS`](../../src-tauri/crates/core/src/plugin/host_impl.rs), and snapshot-injected so the guest never touches SQLite. The redaction is host-enforced: a plugin without the permission gets `Err("permission denied: library.read_artists")` even with the snapshot present.
- **`ui` plugins return a JSON view descriptor, never HTML/JS/React** — the host draws it with native components, so there is no code-injection surface. A trapping `manifest()` is skipped and logged, never blanks the nav.
- **`canvas`-world fan-out is fail-soft.** [`fetch_track_canvas`](../../src-tauri/crates/app/src/commands/canvas.rs) applies a per-plugin lock + 20 s timeout and runs every URL through the shared `motion_cache::is_safe_motion_url` SSRF guard (the plugin store's `download_url` and every hop of its download go through it too). The guard judges the host `reqwest` will connect to, read by the same WHATWG parser (`url::Url::parse`), never a hand-split of the string: that parser takes every IPv4 shorthand (`2130706433`, `0x7f000001`, `0177.0.0.1`, `127.1`) as the address it is, so a hand parser that reads only dotted quads lets them through as names. Any plugin error / panic / timeout is logged and skipped so playback never breaks — the frontend falls down the backdrop precedence chain.
- **A plugin that cannot load says so, instead of going quiet.** The host runs WASM **components**; a core module is valid wasm in the wrong format, and before the gate existed such a plugin installed cleanly and then did nothing, with only a `warn!` to show for it. It reaches a release more easily than it sounds: the two that did were built with the right command and packaged with the wrong file. [`plugin::binfmt`](../../src-tauri/crates/core/src/plugin/binfmt.rs) tells the two apart from the preamble; the store refuses a non-component at install, `load_plugin` records why a load failed, and the plugin list renders it as `PluginInfo.failure`. Log and surface these errors through `detail()`, never `%err` — wasmtime's outermost message says "failed to parse WebAssembly module" and the layer that names the cause is below it. See [plugins § when a plugin cannot run](../features/plugins.md#when-a-plugin-cannot-run).
- **Plugin option values live in `<state_dir>/.plugin-config.json`** ([`plugin_config`](../../src-tauri/crates/core/src/plugin/plugin_config.rs)), the single source of truth — no `app_setting` row, excluded from the scratch quota. They reach the guest read-only through `waveflow:host/config.get-option`, pinned at instantiate time. The import is additive: a plugin built without it still instantiates.
