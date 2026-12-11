# Database & paths

## On-disk layout

```bash
<app_data_dir>/waveflow/                 # AppPaths::root
├── app.db                       (global registry + app settings)
├── avatars/                     (created at startup, never written)
└── profiles/
    └── <profile_id>/
        ├── data.db              (per-profile database)
        ├── avatar.png           (the profile's picture, 256 px square, when it has one)
        ├── motion/              (motion covers the user picked, never evicted)
        ├── canvas/              (Canvas clips the user picked, never evicted)
        └── remote-downloads/    (offline copies the user asked for)

<cache_root>/                            # AppPaths::cache_root — `root` unless moved
├── metadata_artwork/            (shared remote artwork cache, blake3-hash-addressed)
├── motion_cache/                (shared animated-cover LRU)
├── canvas_cache/                (shared per-track Canvas LRU)
└── profiles/
    └── <profile_id>/
        ├── artwork/             (per-profile embedded artwork cache)
        ├── remote-artwork/      (per-profile remote cover cache)
        ├── remote-stream/       (per-profile remote audio cache)
        └── podcast-downloads/   (episodes downloaded, fetched again if lost)
```

`<app_data_dir>` resolves via Tauri's `app_data_dir()`, which honours the bundle identifier (`app.waveflow`):

- Windows: `%APPDATA%\app.waveflow\waveflow\`
- macOS: `~/Library/Application Support/app.waveflow/waveflow/`
- Linux: `~/.local/share/app.waveflow/waveflow/`

The inner `waveflow/` segment is a hardcoded subdirectory in [`paths.rs`](../../src-tauri/crates/app/src/paths.rs). Don't rename it — existing user libraries point at it. The product display name is `WaveFlow` ([`tauri.conf.json`](../../src-tauri/crates/app/tauri.conf.json)) but the path stays lowercase for backwards compatibility.

## Moving the caches (#619)

Artwork landed on the system drive whatever drive WaveFlow was installed on, and a `C:` that is critically low on space takes the machine down with it. Settings → Storage and backups → Folders and caches can point `cache_root` elsewhere; the choice lives in `app_setting['storage.cache_root']`, app-wide.

**The split is not "big things move" — it is _evictable moves, chosen stays_.** Everything under `cache_root` is content-addressed or LRU-evicted, or in the case of a podcast episode downloaded, kept under a quota and fetched again from its host, so the worst case of a failed move, a missing drive or a half-copy is a re-fetch. Databases, hand-picked motion covers and Canvas clips, and offline downloads would have to be recreated by hand, so moving them would be a migration rather than a setting — that is the heavier option the issue offers, and deliberately not the one taken.

Five things follow from that, each of which is a silent failure if skipped:

- **The move copies, persists, restarts, and only then deletes.** `AppState` hands out a plain `AppPaths` captured at boot and ~95 call sites read it directly, so the running process cannot adopt a new root; the old tree is removed by a startup pass (`cleanup_moved_caches`) once a fresh process is reading the new one. Power loss between any two steps leaves a whole copy on disk and a setting naming a whole copy. The copy announces itself to the task bar (`cache_move`) with a progress counted in files, and can be stopped between two files; a stopped copy takes the same rollback as a failed one — the setting is only written once everything is copied — and the card comes back showing the location unchanged.
- **The asset scope has to be widened at runtime.** See below.
- **A missing drive falls back without forgetting.** `resolve_cache_root` drops to the default location for that session and leaves the stored choice alone, so plugging the drive back in is enough. The Settings card says so: caches reappearing at the default location is, from the user's side, indistinguishable from them having been wiped.
- **`reset_app` has to wipe both roots.** It removes `AppPaths::root`, which stopped being the whole story here; `wipe_targets_outside_root` covers the difference.
- **Nothing outside the app-data tree is deleted without an ownership marker.** The cache layout is a set of ordinary names — `metadata_artwork`, `motion_cache`, `profiles` — under a folder the user picked in a file dialog, so a root that already contains a `profiles/` directory would otherwise have it removed by a reset. `.waveflow-cache` at the root says WaveFlow created the tree; a folder holding one of those names _without_ the marker is refused at adoption rather than silently taken over, and every recursive delete checks for it first.

The startup order matters and is easy to get backwards: `app.db` lives at the _default_ root, so it is opened first, and only then is the cache root read out of it. `ensure_dirs` therefore runs after that read — running it before would create the cache tree at the default location a moment before learning it belongs somewhere else.

## What is on disk, item by item

Settings → Storage and backups → Disk space ([`DiskUsageCard`](../../src/components/views/settings/DiskUsageCard.tsx), [`commands/disk_usage.rs`](../../src-tauri/crates/app/src/commands/disk_usage.rs)) measures each item apart, when the page opens and on demand, on the blocking pool. Per-profile items are the active profile's; shared caches and the databases cover every profile. The items fall in two lists, and the line between them is the one above — what rebuilds itself and what the user would have to redo:

- **Rebuilds itself**, with an Empty button that goes through the command the item already had: the animated-cover and Canvas caches (plugins fetch them again; the frontend forgets the local paths it remembered), and for a server account its cover thumbnails and the streams kept from playing (the server still has them).
- **Your data**, shown without a button — each has its own card where removing it is explained: the library's covers (the database points at them; unused ones go through the artwork maintenance group), downloaded artist pictures, the clips and covers set by hand, a server's offline copies, the [podcast episodes downloaded](../features/podcasts.md#downloads), the databases with their journals, the copies taken before a schema upgrade (`*.pre-<version>.bak`), the backup archives, the logs, the plugins.

The databases and the backups are counted one level deep, by name — `app.db*` / `data.db*`, and `*.waveflow` in the backup folder — never as a tree: the backup folder can be the user's Documents, and a recursive walk would count all of it.

## Two databases

### `app.db` (global)

- `profile` — profile list (one row per profile): name, `color_id`, `avatar_hash` (the BLAKE3 of the profile's picture at `profiles/<id>/avatar.png`, `NULL` without one — in the initial schema and unused until the [picture](../features/ui.md#picture) was added, so no migration), `data_dir`, timestamps.
- `app_setting` — typed key/value: `app.last_profile_id`, `lastfm_api_key`, `lastfm_session_key`, `app.theme`, `integrations.discord_rpc`, …
- `deezer_artist` / `deezer_album` — shared metadata cache (Deezer enrichment + Last.fm bios), 30-day TTL via `expires_at`.
- `lyrics` — shared lyrics cache, kept for good except a partial miss, which carries a `retry_after` date ([integrations](../features/integrations.md#which-providers-are-asked-for-which-tracks)). `source_url` is the page the lyrics come from, for a provider whose terms ask for a link back (Megalobiz), `NULL` otherwise; written on every write of the row ([integrations](../features/integrations.md#megalobiz-through-its-public-api)).
- `radio_lyrics` — the Web Radio's lyrics cache, by artist and title ([integrations](../features/integrations.md#web-radio-now-playing-lyrics)), with the same `source_url`.

Migrations: [`src-tauri/migrations/app/`](../../src-tauri/migrations/app).

### `data.db` (per-profile)

- Library: `library`, `library_folder`, `track` (which also carries the ReplayGain the file's own tags declare, in `rg_track_gain_db` / `rg_track_peak` / `rg_album_gain_db` / `rg_album_peak` — a property of the file, refreshed by every scan, as opposed to what `track_analysis` measured — and the track and disc totals the file declares, `track_total` / `disc_total`, for the [album completeness](../features/library.md#album-completeness) check: on the track because a track total is the size of its disc, which is also why `album.total_tracks` / `total_discs` from the initial schema stay unwritten), `artist`, `album`, `genre`, `track_artist`, `track_genre`, `track_tag` (custom tags read from the user's own files, #588 — one row per `(track_id, key)`, written by the scanner from the _concrete_ tag's remainder, cascade-deleted with its track), `artwork`, `track_analysis`, `playlist`, `playlist_track`, `playlist_placeholder` (an imported playlist's entries the library does not hold — see below), `liked_track`, `sidebar_pin` (an album, artist or local playlist the user pinned to the sidebar — see below), `mood_override` (a track put into a Mood Radio mood or taken out of one by hand — one row per `(mood, track_id)`, cascade-deleted with its track), `queue_item` (whose `queued_by_hand` marks the rows "Play next" and "Add to queue" wrote, which a new list keeps — see [playback.md](../features/playback.md#queue)), `play_event`, `scrobble_queue`, `release_radar_artist` + `release_radar_release` (the Release Radar's working state — see below), `profile_setting`, `track_fts` (FTS5, **trigram**-tokenised and content-owning since #579 — see [library.md](../features/library.md#search) for why neither is optional).
- Network shares ([library.md](../features/library.md#network-shares)): `network_source` (a WebDAV or SMB address, its credentials, and whether the user accepted plain `http://`). Its uuid is what a `wfnet://` locator in `library_folder.path` and `track.file_path` names. `secret` is in clear, never reaches the webview, and is blanked in an exported or backed-up copy. Migration `20261102120000_network_source.sql`. `network_cover_seen` (one row per album on a share, cascade-deleted with it) holds the name, size and modification time the listing last showed of the album's sidecar cover, so that a rescan [reads an image only when they moved](../features/library.md#folder-cover-reconciliation). Migration `20261103170000_network_cover_seen.sql`.
- Podcasts ([podcasts.md](../features/podcasts.md)): `podcast_channel` (a followed feed: its address, the `feed_key` hash it is known by, what the feed says about itself, the picture's hash in the shared artwork cache, the validators of its last answer, `last_error`, one word from a fixed list, and the `playback_speed` its episodes start at) and `podcast_episode` (cascade-deleted with its channel: the `item_key` hash of its guid, the enclosure's address, what the feed says, then `position_ms` / `played_at` / `deleted_at`, the downloaded file's name inside `<cache_root>/profiles/<id>/podcast-downloads`, blanked in an archive since the file stays behind, and the chapter and transcript sources and caches). An episode has no `track` row and touches no table of the library. Every address column is nullable, because an exported or backed-up copy blanks them; the two hashes survive that, so subscribing again finds the rows. `profile_setting` holds `podcasts.last_check_at`, which the six-hour timer counts from, and `podcasts.download_quota_gb`. Migration `20261104100000_podcasts.sql`.
- Tag workshop ([tag-workshop.md](../features/tag-workshop.md)): `tag_workshop_batch` (one row per batch the workshop wrote), `tag_workshop_file` (each file a batch touched, its status and the BLAKE3 hash the write left — an undo refuses a file that no longer hashes to it; `track_id` is `ON DELETE SET NULL`, so the record outlives the track) and `tag_workshop_field` (the old and new value of every field written; `old_values`, a JSON array, when the field held several values, so an undo writes back every Album Artist value, #1082). Migrations `20261030180000_tag_workshop_journal.sql` and `20261112120000_tag_workshop_old_values.sql`.
- `artist.mbid` — the MusicBrainz id the audio files' own tags give the artist (#1076), `NULL` until a scan meets a file that carries one; unique where set. It is what keeps two artists of one spelling apart, see [library.md](../features/library.md#multi-artist). Not the enrichment engine's `musicbrainz_artist.artist_mbid`, which is a proposal to review.

- Enrichment ([enrichment.md](../features/enrichment.md)): `musicbrainz_album` (one decision per album — applied, review, rejected, no match — with the release it names, what it fills and the `filled_*` flags that say what it actually wrote), `musicbrainz_track` (the recording a track was paired with), `musicbrainz_filled_genre` (the genres the engine gave a genre-less track, kept apart from `track_genre`, which the scanner empties and refills), `track_credit` (performers, writers, producers as names, not `artist` rows) and `musicbrainz_artist` (one decision per library artist, with the facts shown once accepted). Side tables, cascade-deleted with the album, track or artist they are about; the scanner never reads them.

### Inside the user's library (issue #695)

A clip the user set **by hand** can live with the music instead, when **Settings → Storage and backups → Folders and caches → Keep clips with the music** is on:

```text
<library folder>/
  .waveflow/
    canvas/<hash>.mp4     (per track)
    motion/<hash>.mp4     (per album)
```

- **Hand-set only.** The plugin caches stay where they are: they are LRU, and an eviction pass deleting files out of somebody's music folder is not a behaviour worth having. What the user chose is never evicted; what a plugin fetched is a cache and keeps behaving like one.
- **The disk decides where a clip is read from, not a column.** Both locations are hash-addressed, so [`existing_media_file`](../../src-tauri/crates/app/src/commands/library_media.rs) stats the library first and falls back to the profile directory. The setting governs only where the _next_ write goes — which is why switching it moves nothing, needs no migration, and has no half-moved state to recover from. An album is looked up in **every** folder its tracks came from, since which one comes first can change on a rescan.
- **A library that refuses the write does not lose the file.** A read-only mount, a share that went away, a permission the user does not have: the clip lands in the app directory instead and a line says why. Failing the set would mean the file the user picked simply did not take.
- **The webview cannot read it without being told.** The asset-protocol scope in `tauri.conf.json` is static and names the app's own directories, so a path under a library folder is granted at the moment it is handed out ([`allow_asset_scope`](../../src-tauri/crates/app/src/commands/library_media.rs)) — folders can be added while the app runs.
- The scanner and the watcher both leave `.waveflow/` alone; see [`library.md`](../features/library.md#the-reserved-directory).

### Elsewhere

- Remote covers (`sync_v2`): `profiles/<id>/remote-artwork/`, an evictable disk cache of the server's hash-addressed cover art. Unlike `motion/` and `canvas/`, nothing here was chosen by the user — every file is a reproducible download ([RFC-005](../rfcs/RFC-005-remote-source-and-sync-v2.md#cover-art-is-cached-on-disk-not-inlined)).
- Remote source (`sync_v2`): `remote_binding`, `remote_playlist`, `remote_playlist_track`, `remote_favorite`, `remote_rating`, `remote_history`, `remote_queue`, `remote_queue_track`, `remote_share`, `remote_share_track`, `remote_track`, `remote_album`, `remote_library`, `remote_mutation`, `remote_track_link`. All derived from the server and droppable — dropping them and re-fetching a snapshot is always a valid recovery. `remote_track.in_catalogue` marks the rows the catalogue walk owns, so purging the mirror cannot take a playlist's titles with it ([RFC-005](../rfcs/RFC-005-remote-source-and-sync-v2.md#the-catalogue-mirror)). `remote_track.has_clip` is whether the server says the track has a music video: `1`, `0`, or `NULL` when the server has said nothing, which a later silence never overwrites ([ui.md](../features/ui.md#music-videos)).
- Profile-scoped pool: every command that touches user data goes through `state.require_profile_pool().await?`, or `state.require_profile_snapshot().await?` when it also needs the profile id — one lock acquisition for both, so a profile switch cannot pair one profile's database with another's id ([invariant](invariants.md#profile-scoped-pool)).

Migrations: [`src-tauri/migrations/profile/`](../../src-tauri/migrations/profile). Applied via `sqlx::migrate!()` at boot for each opened pool.

#### Listening history outlives its tracks

`play_event.track_id` used to be `NOT NULL … ON DELETE CASCADE`, so removing a folder (`DELETE FROM track WHERE folder_id = ?`) or a library silently erased the matching history. One beta tester lost their stats five times that way, and no backup helps: the archive restores the _old_ library, not the history plus a fresh scan (issue #367).

`track_id` is now nullable with `ON DELETE SET NULL` — deleting a track **orphans** its history instead of destroying it — and every event carries a snapshot of how to find its track again: `snapshot_hash`, `snapshot_path`, `snapshot_artist`, `snapshot_title`. The snapshot is written at insert time by `insert_play_event`, which is the only moment that information is guaranteed to still exist; by the time a folder is deleted, the row it would have been read from is already gone.

[`reattach_orphaned_play_events`](../../src-tauri/crates/core/src/scanner/upserts/play_events.rs) runs after every scan and gives orphans their track back, strongest key first:

1. **`file_hash`** — same bytes, moved or re-added. Exact, but a tag edit rewrites the file through lofty, so the blake3 changes even though the music didn't.
2. **`file_path`** — catches exactly that case: same file, different hash. Fails if the user reorganised their folders.
3. **artist + title** — a re-rip or a different encoding. Loosest, deliberately last: it can't tell a live version from the studio one.

Each step only claims what the previous one left, so a strong match is never overwritten by a weak one, and only `is_available = 1` tracks are matched (attaching to a vanished file would just re-orphan on the next pass). Within a key the lowest track id wins, and artist and title compare as `NOCASE` does (ASCII letters folded).

An orphan whose file never comes back is looked for again after every scan, so the search must not hold the write lock: neither `track.file_path` alone nor the title is indexed, and the three correlated `UPDATE`s it once was scanned the whole `track` table per orphan, inside one transaction (500 orphans on 20 000 tracks: 9 s of lock, on every scan). The pass reads the orphans, then the available tracks a page at a time keeping only the keys an orphan waits for, and writes only the events that found a track, in short transactions that start with their write and check that the event is still an orphan and the track still available.

This gives stats a coherent split, worth knowing before writing a new query: **aggregate totals** (play count, listening time, the monthly histogram) read `play_event` directly and therefore survive a library delete — which is the whole point. **Per-item breakdowns** (top tracks, top artists) join `track` and so exclude orphans, because a row you can't name can't be rendered; they come back when the files are re-scanned.

#### Cover provenance lives on the album, not the artwork row

`artwork` rows are deduped on the content hash alone and `source` is only written on INSERT, so that column records **whoever put those bytes in the library first** — not where a given album got its cover. An image embedded in one album's tags and shipped as a `cover.jpg` beside another is a single row labelled `embedded`, which used to make the sidecar album look untouchable to [`refresh_folder_covers`](../../src-tauri/crates/core/src/scanner/upserts/folder_covers.rs) and freeze its cover permanently (issue #401).

Provenance is a property of the **link**, not of the bytes, so `album.artwork_source` carries it. Every site that writes `album.artwork_id` writes it too — the scanner, the tag editor, Deezer enrichment, manual upload, and the sidecar pass. `artwork.source` stays as a rough origin label for the bytes; do not read it to decide what may be overwritten.

`track.artwork_id` (#1100, `20261114120000_track_artwork.sql`) is the track's own picture, the fallback of every track query when its album has no cover or it has no album: `COALESCE(album.artwork_id, track.artwork_id)`. It carries no provenance of its own (it is only ever written from the file's tag or its folder), and nothing prunes profile `artwork` rows, so no sweep has to count it. `artwork.format` is `bin` on a WebP stored before that change; `upsert_artwork` corrects it from `bin` only.

`artist` deliberately has no such column: its guard is `artwork_id IS NULL` ([`link_local_artist_image`](../../src-tauri/crates/core/src/scanner/upserts/artist_images.rs)), which never consults a source.

> **Never `DROP TABLE` a parent in a migration.** Widening `artwork`'s uniqueness to `(hash, source)` was the other candidate fix and needs the create-copy-drop-rename rebuild. The profile pool opens connections with `foreign_keys = ON`, and SQLite's `DROP TABLE` performs an implicit `DELETE` that **fires foreign-key actions** — verified against a real database, inside a transaction and out: rebuilding `artwork` blanks `album.artwork_id` and `artist.artwork_id` across the whole library, and `PRAGMA foreign_keys` cannot be toggled from inside the transaction sqlx wraps migrations in. Prefer `ALTER TABLE … ADD COLUMN`.

#### Sidebar pins point at one row and go with it

`sidebar_pin` (migration `20261026120000_sidebar_pin.sql`) holds one row per pin, with three nullable foreign keys — `album_id`, `artist_id`, `playlist_id`, each `ON DELETE CASCADE` — a `CHECK` that exactly one is set, and a partial unique index per column. A table rather than a flag column on each parent: the sidebar lists the three kinds as one list in pinning order (`pinned_at`, then `id`), which three columns could only give back through a `UNION` over three tables; and the cascade cleans a pin up with its target, so deleting a playlist or an artist needs no code here. Parent tables are untouched, which keeps the migration an `ADD`, never a rebuild.

Two cases are handled rather than left to the cascade. **An album merged away** — the post-scan [`merge_implicit_compilations`](../../src-tauri/crates/core/src/scanner/upserts/album_artist.rs) folds same-titled albums into the lowest id and deletes the others — carries its pin onto the survivor first ([`carry_album_pin`](../../src-tauri/crates/core/src/repository/sqlite/sidebar_pin.rs), `UPDATE OR IGNORE`, so a survivor already pinned keeps its own place). **An album or artist left with no available track** (every track re-tagged onto another album, a library folder unplugged) keeps its pin but is left out of `list_sidebar_pins`, so the sidebar never shows a row that opens on nothing; the row comes back with its tracks. A generated playlist is refreshed in place by `upsert_smart_playlist` when its rule matches the row's — a Daily Mix slot, On Repeat — so its pin survives every regeneration and goes only when the generator removes the mix for want of tracks. A themed mix is keyed on its seed (an artist, a decade): one whose seed changes is another playlist, and the sweep that deletes the old row takes its pin.

#### Placeholders keep their place in the tracks' numbering

`playlist_placeholder` (migration `20261027120000_playlist_placeholder.sql`) holds the entries of an imported playlist the library does not hold yet ([playlists.md](../features/playlists.md#placeholders)). A table of its own rather than a nullable `playlist_track.track_id`: that table's key is `(playlist_id, track_id)`, and every reader of it — smart playlists, the M3U export, the conversion to a server playlist, the auto-cover, the counts — would have had to learn to skip a row naming no track. Here they see nothing, which is what a placeholder is to them. `ON DELETE CASCADE` on `playlist_id` takes them with their playlist.

`position` is in `playlist_track.position`'s numbering: a placeholder sits just before the real track holding the same position, or at the tail when none does, and `ordinal` orders the placeholders of one gap. So every write that shifts real tracks shifts these the same way, inside the same transaction: `remove_track_conn` and `reorder_track_conn` call `shift_after_removal` / `shift_for_move` ([`playlist_placeholder.rs`](../../src-tauri/crates/core/src/repository/sqlite/playlist_placeholder.rs)). When the track between two gaps goes — removed, or moved away — the two gaps become one, the ordinals of the later one renumbered to follow the earlier one's. An append needs nothing — it lands at the tail, after the tail's placeholders, because a placeholder sorts before the track it shares a position with. Filling one inserts the track at its position and pushes the rest down one, the placeholders after it in its own gap included. A track deleted by a cascade leaves a hole in the numbering, as it always did; the view lists available tracks only, so it places a placeholder by the available track it precedes (`before_track_id`, computed by `list`), not by counting.

#### Release Radar

`release_radar_artist` and `release_radar_release` (migration `20261030141700_release_radar.sql`) hold what the [Release Radar](../features/smart-playlists.md#release-radar) learnt from MusicBrainz. `release_radar_artist` is one row per artist the radar has asked about: the MusicBrainz id it read off a release credit (`mbid`, `NULL` until one was unambiguous) and when MusicBrainz last answered (`checked_at`, the scan's cursor — `NULL` is "ask on the next scan"). `release_radar_release` is one row per release group, keyed by its MusicBrainz id, with the library artist it was found for, its title, credit, first-release date (`YYYY`, `YYYY-MM` or `YYYY-MM-DD`, as given), types, and its cached Cover Art Archive front (`cover_hash` into `metadata_artwork/`, `cover_checked_at` for the weekly retry of a missing one).

Tables of their own rather than columns on `artist`: what the radar learns is its working state, and the library's own identifiers are the enrichment's to write. Both reference `artist(id)` with `ON DELETE CASCADE`, so an artist that leaves the library takes its radar rows with it, and `artist` itself is untouched — the migration only adds. Whether a release is playable is **not stored**: it is the presence of a match against the available tracks, computed on every read, so an album imported or removed changes it with no write here.

#### Pool lifecycle across a profile switch

`activate_profile` swaps the active [`ActiveProfile`](../../src-tauri/crates/app/src/state.rs) under the write lock, then closes the previous pool. Closing it _immediately_ used to race any command that had already cloned it, surfacing as `PoolClosed` mid-command (issue #332).

The pool is therefore handed out **leased**. `require_profile_pool` / `require_profile_snapshot` return a `ProfilePool` that holds a refcount on the epoch it came from; the close path (`ActiveProfile::close_when_idle`) waits for that count to reach zero before calling `pool.close()`. Because the swap happens first, no new lease can be issued against the outgoing epoch, so the drain always terminates.

**One switch at a time.** The swap is atomic, but a switch is more than the swap: `switch_profile` stops the watchers, swaps the pool, then restores watchers and audio settings from whichever profile is active by then, and the pre-migration question ([below](#migration-policy)) can hold it open for as long as the user takes. `AppState::profile_switch_lock` is held from its first step to its last, on success and on failure, and by the other commands that change or depend on which profile is active — `deactivate_profile`, `delete_profile` (whose "not the active profile" check must still hold when its sweep runs) and `reset_app`, from before its pre-reset safety backup to the restart. Creating or importing a profile opens its database without activating it, and does not take it.

Three properties worth keeping in mind when writing commands:

- **The lease releases on drop**, including via `?`. Keep the handle bound for as long as you query — `let _ = state.require_profile_pool().await?;` releases it on the spot.
- **`ProfilePool` derefs to `SqlitePool`**, so it passes anywhere a concrete `&SqlitePool` is expected. sqlx's query methods are generic over `E: Executor` and deref coercion does not fire against a type variable, hence the explicit `&*pool` at query sites.
- **The wait is bounded** by `LEASE_DRAIN_TIMEOUT` (5 s), so the guarantee is time-bounded rather than absolute. A library scan legitimately holds its pool for minutes, and a leaked lease would otherwise wedge profile switching outright — so the timeout degrades to the pre-#332 behaviour (close anyway, race whatever remains) and logs at WARN rather than blocking forever. A command that can outlive the timeout must still tolerate `PoolClosed`; what the lease buys is that ordinary multi-step commands no longer race the close at all.

Holding a lease is not on its own enough for a **batch**: re-resolving the active pool inside the loop reintroduces the same straddle at a different layer, since the work list came from one profile and the remaining writes would land in whichever profile is active by then. Read the list and do the work against the same pool — [`enrich_artist_deezer_with_pool`](../../src-tauri/crates/app/src/commands/deezer/artist.rs) exists for exactly that reason.

To give an owned pool to a `waveflow-core` type that knows nothing about leases, split it with `into_parts()` and park the lease alongside the value in `state::Leased<T>` — see the repository helpers in [`commands/library.rs`](../../src-tauri/crates/app/src/commands/library.rs) and [`commands/playlist.rs`](../../src-tauri/crates/app/src/commands/playlist.rs).

`into_unleashed()` deliberately opts out, for handles a worker holds for the life of the process rather than for the span of a command. Its only caller is the DLNA server: leasing there would stall every profile switch for the drain timeout without making the worker any more correct, because it does not re-resolve its pool on switch at all — a running server keeps serving the profile it was started with, and its pool is closed underneath it. That gap predates the lease work and is tracked in issue #399.

## Settings

Two flavours, two stores:

| Store                             | Scope       | Used for                                                                                                                                                                                                                                                               |
| --------------------------------- | ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `app_setting` (`app.db`)          | App-wide    | API keys, session keys, theme, last-active-profile, the version whose [What's new](../features/ui.md#whats-new) this installation is past (`whats_new.seen_version`, absent on anything updated from a 1.x)                                                            |
| `profile_setting` (per `data.db`) | Per-profile | Output device, crossfade, normalize / mono / replaygain toggles, onboarding dismissal, first-steps ticks, tips and the player bar tour seen (`discovery.*`, `tips.*`, `tour.*`), the What's new choices (`ui.whats_new_auto_open`, `ui.whats_new_button`), sort memory |

Both follow the same `INSERT … ON CONFLICT DO UPDATE` typed-value pattern (`value_text` / `value_int` / `value_real` / `value_bool` columns + a `kind` discriminator).

## Migration policy

- One numbered SQL file per change, name format `YYYYMMDDHHMMSS_<short_description>.sql`. Sequential; sqlx records applied versions in `_sqlx_migrations`.
- Migrations are **append-only** in normal use. Schema is never re-baselined — new columns are added with `ALTER TABLE`, defaults provided so existing rows stay valid.
- Destructive changes (drop / rename) only after a backwards-compat shim has been live long enough that the worst-case downgrade window is closed.
- **Downgrades are refused, not survived.** Append-only means a database names the newest build that ever opened it, so an older binary always finds a `_sqlx_migrations` row it has no migration for. [`db::schema_guard`](../../src-tauri/crates/app/src/db/schema_guard.rs) catches that before the migrator runs — and before the checksum heal pass writes anything — so startup can show a dialog and exit instead of panicking out of the Tauri `setup` hook (#526). [`preflight`](../../src-tauri/crates/app/src/db/schema_guard.rs) asks the same question from `run`, before the event loop exists — inside `setup` a native dialog deadlocks on Linux instead of appearing, measured on Fedora 44, and macOS is expected to fail the same way — read out of `rfd`'s sources, never run (#529), so `setup` keeps the guard and exits, while the sentence the user reads comes from the earlier pass. It applies to both databases and to every path that opens one, so importing a profile archive exported by a newer build says so too, rather than failing on a checksum. A build that ships _different SQL under the same migration id_ is the other half of the same accident — sqlx calls it `VersionMismatch` — and `ensure_no_foreign_migration` gives it the same dialog, minus anything the heal pass is about to fix on its own.
- **A copy before every upgrade.** When a database has migrations pending, [`db::pre_migration_backup`](../../src-tauri/crates/app/src/db/pre_migration_backup.rs) writes a `VACUUM INTO` snapshot next to it — `app.db.pre-<version>.bak`, `profiles/<id>/data.db.pre-<version>.bak`, `<version>` being the first migration the copy predates — after the guards above (a refused database is never copied) and before `Migrator::run`. The three newest per database are kept. An up-to-date database costs one query and a brand-new one is not copied. A profile is copied the first time the new build opens it, not all at launch. The copy is written under a `.<pid>.partial` name of its own — the pre-flight runs before the single-instance lock, so a second launch during a long copy must not delete or verify the first one's file; partials a crash left a day ago or more are removed — then **read back** — opened `immutable`, so no `-wal` / `-shm` is left beside it, and put through `PRAGMA integrity_check` — and renamed over the target only once it passes, so one cut short by a crash, or one the disk did not keep, never stands in for a good one. A copy left by an earlier launch that stopped at the same migration is retaken rather than trusted — the user may have gone back to the previous build and kept listening since — and a replacement that fails or does not verify leaves it where it was. Restoring is manual: quit, rename the `.bak` over the database, and run the previous build.
- **No copy, no migration — unless the user says so.** A snapshot that fails or does not verify stops the open in `ensure_backed_up`, and the user is asked: **Try again** (after freeing space, say), **Continue without a backup**, or **Quit** — **Cancel** once the app is running, which gives up that open and leaves the database as it was. Closing the dialog counts as the last. Each answer is logged (`pre-migration backup: …`). At launch the question has to come from the pre-flight in `run`, before the event loop, for the same reason as the refusals above (a native dialog from inside `setup` deadlocks on Linux, #529): [`preflight`](../../src-tauri/crates/app/src/db/schema_guard.rs) copies `app.db` and the profile startup will open, through [`backup_prompt::ask_at_launch`](../../src-tauri/crates/app/src/backup_prompt.rs) (`rfd`, English like the refusals — there is no frontend yet — shown by a child process, the binary run again with `--ask-pre-migration-backup`, because a toolkit touched in-process before the event loop makes `tao` panic: [invariants](invariants.md#migrations-are-immutable-once-merged)), and remembers the answer so the open `setup` makes a moment later neither asks nor copies again. After `setup` has built the state, `backup_prompt::install_running` puts the same question behind the dialog plugin for every later open — a profile switched to for the first time since the upgrade, an imported archive replaying its migrations; a switch given up that way leaves the current profile active, its folders watched again. In between, inside `setup`, nothing can be asked: a database that reaches it neither copied nor settled (the pre-flight could not read it) is refused and the process exits, which the log says. Without a display server the answer is **Quit**. Copying before the event loop means an upgrade launch shows nothing until the copy and its check are done, a few seconds on a large library.
- **One launch at a time copies and migrates a database.** The pre-flight runs before the single-instance lock, so two launches at once (a double click, an autostart and a click) both reach it, and the second used to copy the database while the first was already migrating it: named for the same migration, its copy replaced the only one taken before the migration, and the next launch had no way back. The copy and the migration after it now run under an exclusive lock on a file beside the database (`app.db.migrate.lock`, `profiles/<id>/data.db.migrate.lock`, [`MigrationLock`](../../src-tauri/crates/app/src/db/pre_migration_backup.rs), `std::fs::File::lock`, released by the OS when the process ends, a crash included). The pre-flight takes it and hands it, with the settled answer, to the open `setup` makes, which keeps it until `Migrator::run` returns. A pre-flight that finds it held waits for it, as long as it is held: what holds it is a copy, a migration, or the copy question on screen. Waiting is what keeps the order right: the launch holding the lock reaches the single-instance lock first, becomes the instance and migrates, and this one then finds nothing pending and is turned away, its arguments (a file to open, a QuickPlay handoff) handed over to the instance; should the holder quit at the copy question instead, this one takes the lock and asks its own. Skipping the copy would let the second launch get there first, become the instance and wait in `setup` for the lock, which the first keeps while it spends 10 s failing to hand its arguments over to that blocked instance; giving up after a while and quitting would lose those arguments, and going on past the wait would reach `setup` with a copy no dialog can answer for. An open that finds it held waits as long as it takes, then finds the migrations applied and copies nothing. An open with nothing pending takes no lock and waits for none: every launch takes `app.db`'s before its profile's, and an `app.db` open with nothing to migrate that waited anyway would hold the profile's (settled by its pre-flight) while waiting for `app.db`'s, so another build sharing the databases, with an `app.db` migration this one lacks and holding `app.db` while it waited for the profile, would leave both launches stuck. The lock file is never deleted: removing one would let a launch that had just opened it lock a file no other launch sees. One that cannot be opened (a read-only folder) leaves the launch unlocked, as before, and the copy beside the database fails and asks.

## Log files

[`logging.rs`](../../src-tauri/crates/app/src/logging.rs) writes one file per UTC day, `waveflow.YYYY-MM-DD`, under `~/.local/share/app.waveflow/logs/` (Linux), `%LOCALAPPDATA%\app.waveflow\logs\` (Windows) or `~/Library/Logs/app.waveflow/` (macOS). Two bounds, because something that logs in a loop is the one case where a log matters and the one case where it can fill a disk — a VM's audio device once wrote 680 MB of the same line in an evening:

- **7 files are kept.** The appender deletes the oldest as a new day starts.
- **50 MB per day.** `CappedWriter` counts the day's bytes, starting from the size today's file already has so a restart does not reset it. The write that would cross the limit is replaced by one line saying so, and the rest of the day is dropped.

A line's time is the local clock with its offset from UTC, `2026-11-15T08:00:00.362923+08:00` (`LOG_TIME_FORMAT`, on the terminal and in the file alike), so a user far from UTC reads the time their own clock showed and the instant stays exact (#1108). The days stay UTC: the appender names its files that way, and the daily cap counts the same days. Settings → Diagnostics says both under "Application log".

## Asset protocol scope

Files under `metadata_artwork/` and `profiles/**` (the per-profile artwork and the profile's `avatar.png`) are served to the renderer via Tauri's asset protocol (`tauri.conf.json::app.security.assetProtocol`). The scope's `deny` list takes each profile's database back out of it — `data.db`, its `-wal` / `-shm` and its pre-migration copies, which hold everything the profile knows and are never drawn: a pattern that allows a directory allows everything in it, and a deny wins over any allow, including the ones granted at runtime below. Frontend code uses [`convertFileSrc()`](https://tauri.app/v2/api/js/core#convertfilesrc) to map an absolute path to an `asset://` URL the `<img>` tag can load.

Smart-playlist covers reuse `metadata_artwork/` (no extra scope needed).

The scope says which files the protocol serves; the webview's [Content Security Policy](invariants.md#the-webview-runs-under-a-content-security-policy) says which pages may load from it, and names it under both of its schemes (`http://asset.localhost` in WebView2, `asset://localhost` in WebKit).

**The declared scope is static, and a moved cache root matches none of it.** `tauri.conf.json` lists `$APPDATA/…` and `$APPLOCALDATA/…` patterns only, so artwork on another drive fails to load with no error and no console message — just an image that never appears. `commands::storage::grant_asset_scope` widens the scope at startup through `asset_protocol_scope().allow_directory(…)`. It runs on **every** launch: a scope grant lives in the process, not on disk.
