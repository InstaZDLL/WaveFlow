# RFC-005 — Remote music source and user-data sync v2

- **Status**: Accepted
- **Date**: 2026-08-10
- **Authors**: @InstaZDLL
- **Supersedes**: [RFC-003](RFC-003-sync-architecture.md) (desktop) — hybrid logical clocks, per-entity CRDT arbitration and digest reconciliation are all dropped, see [Why the v1 design retires](#why-the-v1-design-retires).
- **Server-side counterpart**: `waveflow-server` `docs/rfcs/RFC-003-waveflow-sync-v2.md` (accepted 2026-08-09) — **a different document with the same number**, see [the naming trap](#the-rfc-003-naming-trap).
- **Implementation**: `crate::remote` behind the `sync_v2` Cargo feature.

---

## The situation this RFC answers

The desktop's synchronization layer talks to a server protocol that no longer
exists. All six routes it consumes have zero occurrences in the server's current
source, and its sign-in flow depends on a web front-end that was removed. The
server is now authoritative over an ordered journal; the desktop was written
against a peer-to-peer model where clients arbitrated concurrent writes among
themselves.

This is not an adaptation. It is a replacement of the protocol, and — more
consequentially — a change in **what synchronization means for the user**.

## Decision 1 — the remote catalogue is a separate source, never merged

The single most important consequence, and the one that reshapes the UI:

> Synchronized state describes the **server's** playlists, favourites, ratings,
> history, queue and shares. Those reference the **server's** tracks. A server
> track has no local counterpart, and this protocol never invents one.

So the incoming projection cannot be written into `playlist`, `liked_track` or
`track.rating`. Doing so would either fabricate local tracks for rows that only
exist on the server, or silently drop every entry — the first corrupts the local
library, the second makes sync look broken. The projection therefore lands in
its **own tables** (`remote_*`) and is reconstructible: dropping it and
re-fetching a snapshot is always a valid recovery.

It was also, at first, presented as a distinct _place_ — its own sidebar
section, its own views. That reading has since been dropped: the tables stay
separate because the entities are, but the navigation does not have to repeat
the split, and one library with the source as a filter is what the sections
below describe. Never merged still holds; never merged is not the same as
shown apart.

Matching a local file to a server track is **out of scope** and needs its own
RFC. When it comes, the only automatic link allowed is an exact, unique
content-hash match; a MusicBrainz identifier is a suggestion the user confirms;
matching by title/artist/duration is explicitly forbidden.

_Since accepted:_ that layer was built directly, without a separate RFC — it is
`remote::reconciliation` and the `remote_track_link` table, and it holds to
every constraint the paragraph above sets. The RFC this paragraph anticipated
never covered matching;
[RFC-006](RFC-006-deduplicating-the-two-catalogues.md) is the deduplication
layer built on top of those proofs and adds no second way of matching. The
normative rules for matching remain the three sentences above.

**What this costs.** Local playlists no longer travel between machines. That
capability existed in the v1 design and is genuinely lost. It cannot be
recovered without the matching layer above, because a local playlist is a list
of local files and nothing in the protocol can name those on another install.

## Decision 2 — two seams, so sync stays a capability

The desktop must be able to connect to any server speaking the Subsonic
protocol, not only to WaveFlow. That requirement drives the shape: one
mandatory interface for what every server does, one optional interface for what
only WaveFlow offers.

```text
   MusicServer (mandatory)              SyncProvider (optional)
   catalogue, search, playback,         snapshot, changes, ack, socket
   user-data per capability
          │                                      │
   ┌──────┴────────┐                             │
SubsonicSource   WaveflowSource ─────────────────┘
  /rest/*          /api/v2/*  (native end to end)
```

Between WaveFlow Desktop and WaveFlow Server we go through `/api/v2`
**always** — catalogue and playback included, not just synchronization. Routing
our own traffic through the compatibility façade would forfeit three things we
already have: mutation idempotency (only the v2 routes read the operation-id
header), full-text search (the façade still filters in memory), and native
pagination with typed projections.

`WaveflowSource` is therefore an independent implementation, not a
`SubsonicSource` with sync bolted on.

**Detection.** A Subsonic `ping` against WaveFlow answers `type="waveflow"`.
That field — not the extension list — decides whether `SyncProvider` is
available.

> **Verified trap.** `getOpenSubsonicExtensions` returns an _empty_ container
> today. A client that probed capabilities that way would conclude the server
> offers nothing, while it in fact offers the entire v2 API.
>
> _Since 2.0.0:_ the list is no longer empty — it names four extensions, to a
> signed-in caller only — and `type` remains the discriminant
> ([RFC-007](RFC-007-provider-plugin-world.md#measured-against-two-servers)).

_Since amended:_ the `SubsonicSource` half of this diagram will not be built in
the core. [RFC-007](RFC-007-provider-plugin-world.md) (Draft) moves third-party
servers to plugins of a new `waveflow:provider/v1` world; `WaveflowSource` and
everything above about our own server stand.

## Decision 3 — remote identity is polymorphic

```rust
enum RemoteIdentity {
    Waveflow { account_id: Uuid, device_id: Uuid, cursor: i64 },
    Subsonic { username: String },
}
```

A third-party server has no account UUID, no device notion and no cursor.
Putting those three fields in a shared struct would make them optional
everywhere and spread `unwrap` over cases that cannot occur.

_Since amended:_ the `Subsonic` variant is never written — sign-in refuses such a
server before any binding exists — and
[RFC-007](RFC-007-provider-plugin-world.md) (Draft) gives a third-party server
its own per-profile connection instead, so the variant goes when that is built.

One desktop profile binds to one server account. A profile stays the local unit
of identity and session; a library is a content resource, so an account exposing
several libraries selects one (`active_library_id`) rather than spawning
artificial profiles.

## Decision 4 — remote identifiers are opaque strings

WaveFlow serializes its UUIDs, which makes its two surfaces interchangeable
without a translation table. Other servers emit textual identifiers of another
shape. So: never parse a remote identifier into a `Uuid`, index on the composite
key `(profile_id, remote_id)` — two servers can legitimately emit the same
string — and keep the catalogue cache separate from synchronized state, since
one is reconstructible and the other is not.

## Decision 5 — Authorization Code + PKCE on loopback

The desktop is a public client. It opens `<server>/authorize` in the system
browser with `client_id`, `redirect_uri`, `code_challenge` (S256), `state` and
`device_name`; the consent screen posts them back with the browser session
attached and follows the redirect the server computes. The loopback listener
then exchanges `code` + `code_verifier` at `/api/v2/oauth/token`.

_Since amended:_ the response also carries `iss`, the origin of the server that
issued it, from a server that announces it, and the desktop checks the issuer of
the authorization response (RFC 9207) before it reads the code. The address is
settled first, following the server's redirects, never from `https` to `http`:
see [the invariant](../architecture/invariants.md#a-sign-in-response-names-its-issuer).

The loopback listener and the random generator already exist for another
provider; only the protocol changes.

Three details, all measured against a live server rather than inferred:

> **A code is spent on first presentation**, whatever the outcome. Redeeming
> with a wrong verifier burns it — presenting the _correct_ verifier afterwards
> still answers 401. Retrying a code is not a recovery path; the flow restarts
> from the beginning.

> **The redirect URI is compared as a string at redemption.** Shape validation
> ignores the port, as RFC 8252 §7.3 asks, but the token endpoint compares the
> grant's URI with the presented one byte for byte — changing only the port
> answers 401. Binding the loopback listener _first_ and building the URI once
> from the port obtained makes the two identical by construction.

> **The refresh token rotates and the device survives it.** A refresh returns a
> new refresh token, the old one answers 401, and `device_id` is echoed back
> unchanged. So a rotation never invalidates queued mutations, and the
> device-adoption branch in the client is defensive, not routine.

Worth recording as an observation rather than a decision: `/oauth/authorize`
authenticates with a **Bearer header**, not a browser cookie, so the consent
step is technically reachable without a browser at all. We still go through the
browser — it is what keeps the account password out of the desktop process —
but that is a deliberate choice, not a constraint the server imposes.

A third-party server authenticates by username/password, token/salt or API key
instead. That is a second authentication shape to carry, not a degraded first.

## Decision 6 — playback carries a Bearer header

`GET /api/v2/tracks/{id}/stream` with `Authorization: Bearer`, accepting
`format`, `bitrate` and `offset_ms`, answering 206/416 on ranges. Sealed tickets
exist for consumers that cannot set a header — a browser `<audio src>` — which
is not our case. `MusicServer` therefore exposes a stream URL _and the header to
attach_, never a hard-coded route.

## Decision 7 — the queue holds replayable business mutations

Offline writing stays. What changes is the payload: no longer generic ops but
typed, replayable REST calls, each carrying a stable `operation_id`.

```rust
enum Mutation {
    SetFavorite { operation_id: Uuid, entity: RemoteEntity, id: String, starred: bool },
    SetRating   { operation_id: Uuid, entity: RemoteEntity, id: String, rating: u8 },
    UpdatePlaylist { operation_id: Uuid, playlist_id: String, /* … */ },
}
```

Three server properties constrain this queue, and ignoring them fails in
perfectly ordinary situations:

- **A queued entry is immutable.** The server stores a canonical fingerprint of
  the action, target and normalized payload. Reusing an `operation_id` with a
  different fingerprint is _rejected as a conflict_, not treated as a replay. So
  if the user corrects a gesture before the queue drains — renaming an
  already-queued playlist — we emit a second mutation with a **new**
  `operation_id`, or merge the two before enqueueing and regenerate the
  identifier. Mutating a pending entry in place breaks.

- **Replaying a share creation returns the same URL.** The share token is
  derived deterministically from the identifier, so share creation replays like
  any other mutation, with no special casing and no second URL.

- **The ACK is not a prerequisite.** It feeds observability and future
  retention, not read authorization. A failing ACK must never block
  synchronization.

**Permanent versus transient failure.** `422 validation_error` (malformed) and
`409 conflict` (an operation id replayed with a different payload) are both
permanent: a retry cannot change the outcome, so the entry is marked and
surfaced rather than spun on. The fixes differ — correct the request versus mint
a new operation id — which is why the server keeps them apart. Only 5xx, 429 and
transport errors are retried.

**`409` carries two opposite meanings, so branch on the code.** It is also the
status for `cursor_expired` on a read, and confusing the two is destructive in
both directions: an expired cursor treated as a conflict abandons a write that
would have succeeded, and a conflict treated as an expired cursor throws away a
healthy projection. The client therefore keeps the server's `code` as a
structured field and never decides from the status alone.

**Order is load-bearing.** Strict FIFO, and the first retryable failure ends the
pass so nothing overtakes what it depends on. A permanent failure is the
exception: it can never succeed, so that entry is marked and the drain moves on
rather than deadlocking every later change behind it.

**Creating something the server has not named yet.** A playlist created offline
has no server identifier, so it gets a local placeholder — `local:<uuid>` —
which the projection uses as a real key, making it visible and editable
immediately. When the creation lands, the placeholder is resolved in three
places: the projection row, its ordered tracks, and any mutation still queued
behind it.

Two consequences that are easy to get wrong:

- The row is **copied, re-pointed, then dropped**, never renamed in place. A
  primary key cannot be updated out from under the rows referencing it —
  renaming first orphans the tracks, re-pointing first names a parent that does
  not exist. Either order violates the foreign key.
- A snapshot **must not delete a placeholder playlist**. The server has never
  heard of it, so its snapshot cannot be evidence that it was deleted; wiping it
  would destroy a playlist the user made offline while its creation sat queued.
  It is spared by `GLOB 'local:*'`, case-sensitive like `is_placeholder` —
  `LIKE` folds case and also spared a server's `LOCAL:…`.
- The `local:` namespace is **this device's**, and nothing stops a server from
  naming something inside it. A playlist or share it names there is kept out of
  the projection (skipped in a snapshot, its change ignored, a creation answered
  with one marked permanent): taken for a placeholder, it would outlive every
  snapshot, have its edits refused as "never created" — or overwrite the
  offline playlist that really holds that name.

Rewriting those queued payloads is the single exception to entry immutability,
and it is sound for a specific reason: FIFO guarantees an entry behind an
unlanded creation has never been presented to the server, so no fingerprint
exists for it to conflict with.

**Emptying a field is its own verb.** An update coalesces, so an absent field
and an explicit null are indistinguishable — "leave it" and "empty it" would
otherwise be the same request. Clearing is expressed by naming the field:
`clear: ["comment"]` on a playlist, `["description", "expires_at"]` on a share.
Two consequences the client is built around:

- **An unrecognized name is refused, not ignored.** Asking to clear `expiresAt`
  answers `422` rather than reporting success while nothing moved. That makes
  those field names load-bearing, so they are spelled in exactly one place
  instead of inline at each call site.
- **The clear belongs to the operation fingerprint.** Setting an expiry and
  removing it are two distinct mutations and cannot share a replay identifier —
  which the queue satisfies for free, since every enqueue draws a fresh one.

**A share's URL has exactly one moment.** The journal never carries it, and it
cannot be derived locally — the token is keyed on a server-side instance secret.
So the creation response is the only time this device can learn the link, and a
share created on another device stays link-less here permanently. Capturing it
at creation is not an optimisation; it is the only chance.

## Decision 8 — v2 landed beside v1, then replaced it

The v1 surface (~12 400 lines across `sync/`, `commands/sync.rs`,
`server_client.rs`, `commands/share.rs`) sat behind the `sync_v1` feature,
which was **not in `default`** — already absent from shipped binaries, with
`sync_stub.rs` keeping the ~70 CRUD emit call sites compiling.

v2 landed as a new tree, `crate::remote`, behind a new `sync_v2` feature (also
off by default), built _beside_ v1 rather than on top so v1 stayed available as
the only recovery path while the snapshot bootstrap was unproven.

**Cutover (2026-08-15).** Once the bootstrap was validated end-to-end against a
live server — identify, PKCE sign-in, snapshot pull, optimistic create + drain,
and offline replay all confirmed by hand — the v1 tree was deleted: `sync/`,
`commands/{sync,server_auth,share}.rs`, `server_client.rs`, and the `sync_v1`
feature itself are gone, along with the `lamport`, `hlc`, `digest/` and
`backfill/` machinery. Two things survive the delete:

- the ~70 emit call sites are **untouched** — `mod sync` is now permanently
  `sync_stub.rs`, whose no-ops keep them compiling; local-entity CRUD is no
  longer synchronized, which is correct under v2;
- `save_share_image` — a generic PNG sink used by Wrapped and the Now-Playing
  card, mis-filed in the old `commands/share.rs` — moved to
  `commands/share_image.rs` and is no longer feature-gated (it had been silently
  absent from shipped builds while it rode the `sync_v1` gate).

The migrations that added the HLC columns stay — they are immutable once merged;
the columns are now unused but harmless.

## Decision 9 — remote playback is a parallel in-memory queue, not the local one

A remote playlist plays natively — start it and its tracks auto-advance, and
next / previous from the PlayerBar, the media keys, the tray and MPD drive it —
but its queue does **not** live in the local `queue_item` table.

`queue_item` rows are library row ids, joined to `track` / `album` / `artist` /
`artwork` to build [`QueueTrack`](../../src-tauri/crates/app/src/queue/mod.rs), which
the local player, MPD and the PlayerBar payload all consume. A projected remote
track has no such row (Decision 1 keeps the projection out of local tables), so
teaching `QueueTrack` about id-less entries would ripple through every one of
those consumers. Instead the remote queue is a **parallel structure** —
[`remote_playback.rs`](../../src-tauri/crates/app/src/remote_playback.rs), an
ordered list of server track ids plus display metadata, held in memory like the
radio session and rebuilt from the projection each time a playlist starts. No
migration, no change to the local queue path.

Each track streams over the same single-URL path Web Radio uses
(`LoadUrlAndPlay`, negative sentinel id) via a **sealed stream ticket** — the
desktop mints `POST /api/v2/tracks/{id}/stream-ticket`, prepends its **own**
trusted `base_url` to the deliberately-relative URL the server returns (rejecting
any absolute or protocol-relative value, which would redirect playback to an
unauthenticated host), and hands the result to the engine. This is the ticket
consumer Decision 6 anticipated: the cpal HTTP source cannot attach a Bearer
header to the audio stream, so the credential rides inside the URL instead.

**Transcoding is asked for on that URL, or nowhere.** The stream route has
always accepted `format` (`raw` / `mp3` / `opus`) and `bitrate` (32-512); the
desktop simply never sent them, so every remote track arrived as the original
file and the setting to change that did not exist. It does now, per profile and
**off by default** — transcoding trades fidelity for bandwidth, which is not a
trade to opt someone into silently, and it is **remote-only**: a local file is
already on the machine, so re-encoding it would cost quality and buy nothing.
Because the parameters belong to the _request_ and not to the ticket, the
preference resolves at that one seam and the rest of the playback path is
untouched — it receives a URL either way.

The interesting decision is what to do about a `429`, which the server returns
when the transcode concurrency ceiling is reached. It cannot be handled where it
arrives: the refusal lands when the **decoder** opens the URL, on the audio
thread, where there is no sensible thing to retry with and no layer that knows
what a fallback would even be. So it is not handled — it is _avoided_. The
desktop reads `GET /api/v2/transcode/status` first (`available`, `active`,
`global_limit`, `per_user_limit`, all announced for exactly this purpose) and
falls back to the original bytes before asking, rather than discovering the
refusal after. A saturated server therefore costs the user bandwidth instead of
a track that will not play, and a server built without FFmpeg says so in
Settings instead of leaving the preference to look broken. The pre-check is not
a reservation — two clients can pass it at once and one still be refused — but
the residual case is a rare failure rather than the common one.

The seams that make advance work:

- a **finite** stream reaching EOF carries a negative id (radio is infinite and
  never reaches EOF on its own), which the decoder routes to a new
  `AnalyticsMsg::RemoteTrackEnded`; analytics advances the remote queue on it,
  but **only when one is active** — a dropped radio connection lands here too and
  is ignored;
- `player_next` / `player_previous` and `player_actions` check the session first
  and hand off to `remote::playback::advance`;
- the session is cleared at a single choke point — `emit_track_changed`, which
  every local-track start funnels through — plus `player_play_url` for radio, so
  a stale remote queue can never hijack the next advance.

The orchestration (fill from projection, mint ticket, dispatch) lives in the
`sync_v2`-gated `remote::playback`; the state and its clear/probe live in the
always-compiled `remote_playback` so the control seams stay feature-clean.

**UI.** The remote source is managed from the main UI, not Settings. It began
as a "Remote source" section at the bottom of the sidebar, headed by the server
host and listing its playlists; that section is gone — its rows sit in the one
playlist list, tagged, alongside the local ones. Its playlists, albums and
artists no longer have views of their own either: the three twins are absorbed,
each into the local view of the same thing.

A server **artist** has none either. The absorption is smaller than the
album's because the two sides already agreed on the hard part: the _descriptive_
metadata the server carries for an artist is a name, a portrait and a list of
albums, and nothing beyond that — no biography, no fan count, no background —
which is exactly what a _local_ artist carries too. (It carries an identifier
as well, of course; that is what the page is fetched by.) Both have always filled the rest from the same by-name
enrichment; the only difference is the key. A local artist resolves a cached
Deezer id through its own row, which is also what a curated override hangs off;
a server artist has no row and goes by name. Its play buttons are hidden rather
than disabled: the payload lists albums and no tracks, so there is nothing at
that level to play and the discography below is the way in.

A server **album** no longer has a view of its own: `AlbumDetailView` takes
either identifier and renders both. The twin it replaced was poorer by
construction — no ratings, no motion cover, no selection, no context menu — not
because a server album cannot have those but because every feature landed on
the local side and nothing updated the copy. One view stops that: what a server
album cannot have is now absent for a stated reason rather than by omission.
Shuffle is a mode of the local queue and the remote one has none; both cover
pickers write into the local library and there is no local album row to write
to; the lightbox opens the original file and there is no file. The like column
is absent rather than inert, on the same reading as the track list — an empty
heart that does nothing says "not liked", which is a different claim. Track edits
are queued one by one: add as an `UpdatePlaylist` carrying `add` (its hits
come from a live `/api/v2/search`, cached into `remote_track` so titles render at
once), in parts when the list is too long for the 16 KiB the server reads of a
request; removal and reorder as a `RemovePlaylistEntry` and a `MovePlaylistEntry`,
which name the track with its position so that the server refuses them when
another device changed the list first
([why](../features/playlists.md#also-create-on-the-server)). `RemoteServerCard` in Settings is connection-only —
identify, sign in, sync, sign out, forget. `CreatePlaylistModal` offers an "also
create on the server" checkbox when one is connected: the server's playlist is
made from the local one once that holds its tracks, and takes every track whose
link is confirmed ([how](../features/playlists.md#also-create-on-the-server)).
All of it self-hides when
`sync_v2` is off — the frontend probes `remote_get_status`, since TypeScript
cannot see a Cargo feature.

It is **localized across all seventeen locales**, under a self-contained
`remote.*` namespace. This paragraph said the opposite until now: the surface
was deliberately left untranslated "until the feature ships", which was true
while `sync_v2` was off by default and no released build could reach it. It went
into the default feature set on 2026-08-17 and the surface was translated the
same day; the sentence outlived both by nine days, and a comment repeating it
sat above the sidebar's server section shipping hardcoded English the whole
time. A claim that a surface needs no translation is only ever true of a
surface nobody can reach, which makes it worth re-reading every time the reason
it cannot be reached changes.

A server **playlist** was the last of the three, and the only one where the
twin was the _richer_ view. It had an inline rename, a remove button on every
row and an add-tracks panel backed by a live catalogue search — three
affordances the local playlist has no equivalent for, because a local playlist
renames through a modal that also sets a colour, an icon and a cover, and adds
and removes through the track context menu. So the absorption carried them over
rather than levelling them off: `PlaylistView` takes either identifier, and
those three are remote-only the same way shuffle, M3U export and the edit modal
are local-only. What a server playlist genuinely cannot have stays absent for a
stated reason — shuffle is a mode of the local queue, an M3U is a list of file
paths, and the selection, the context menu and the ratings are all keyed by
rowid. The sort menu drops `added_at` and `filename` rather than showing them
inert: a server track carries neither field.

The one place the two sides do not merely differ in what they offer but in what
they _write_ is the drag handle. Locally a playlist entry is named by its
track's rowid — a track is in a playlist zero or one times — so a move travels
as (track, destination). The server keys entries by position and may hold the
same track twice, so there is no id to name one by and the move travels as
(from, to). The table resolves a drag to a pair of indices either way, which is
what lets one implementation drive both writes; the branch is a single call
site. Dragging works at all because the projection hands each row a distinct
negative sentinel id at load time, per position rather than per track, and the
rows are moved rather than re-projected — so the handle survives an optimistic
reorder even on a playlist holding one track twice.

**A remote stream is cached on disk, and it is filled by playback itself.**
Until now the audio was re-fetched in full on every play — the projection
caches metadata and the cover cache caches covers, but the bytes that actually
cost bandwidth were not kept. They are now, under
`profile_remote_stream_dir`, keyed by `(track id, format, bitrate)`: the triple
that determines the bytes, and deliberately not the URL, which carries a
single-use ticket and differs on every play.

The cache is **not** a downloader. Nothing extra is fetched and nothing is
delayed: every block the decoder reads is written at its **absolute offset**
into a sparse working file, so the first play sounds exactly as it did and the
second reads from disk. Writing by offset rather than by append is what makes
this survive symphonia, which seeks while probing and again on a scrub — an
append-only tee would have to give up at the first seek, which for most formats
arrives within the first few kilobytes.

An entry is published only when the covered ranges merge into one span over the
whole body, by a single atomic rename out of `.part`. A partial file is worse
than an absent one: it decodes for a while and then stops, which reads as a
broken track rather than as a cold cache. A body whose length the server did
not declare is never cached, because completeness could not be decided. On a
hit the track loads through the existing `LoadRemoteFileAndPlay` path with a
freshly-minted ticket as its `fallback_url` — a small JSON round-trip, not the
body the cache just saved, which buys back the decoder's repair path so a
cached file that will not decode falls back to the server once instead of
failing that track forever. Offline, the ticket is simply not minted and the
cached file plays alone, which is the point of having it.

**A track can be kept**, which is a different thing from being cached. The
cache is filled without asking and evicted without asking; a download is
chosen, lands in a managed folder the scanner never sees, and disappears only
when its owner says so. It is deliberately **not** a local library track: no
`track` row is created for it, so `remote_track_link` cannot describe it either
— that table keys on `local_track_id REFERENCES track(id)` — and a download is
recorded as what it is, a _remote_ track that happens to be on this disk.

Downloads are always the **original** bytes, whatever the transcode preference
says. That preference exists to spend less bandwidth on a stream heard once;
baking a lossy re-encode into a file someone chose to keep would make a
bandwidth decision permanent, and silently. The file is hashed while it is
written, in the same pass that copies it, which is what makes the plan's "free"
reconciliation proof real. The server's own `full_hash` — not the library's
`file_hash`, which covers a file the server has never seen — is known **the
moment the write completes**, with no re-read and without needing a `track`
row to exist: it is stored on `remote_track_download` there and then. What
waits for a `track` row is only the _link_, which is a different object and a
later step. It is also checked against the catalogue's own digest before the
file is published, so a truncated or substituted body never becomes a proof.

**And a track can be brought in, which is a third thing again.** A download is
kept for offline playback and stays a _remote_ track. An **import** copies the
same bytes into a folder the user already scans, where the scanner indexes them
and a `track` row exists: the file becomes theirs — playable offline, editable,
counted in every local view — and the server's track is _linked_ to it rather
than shadowed by it. The two are separate features rather than one with a flag
because they answer different questions: "keep this for the plane" versus "this
belongs in my library".

This is where the free proof is finally spent. The digest falls out of the
write exactly as it does for a download, and the exact link is written from it
with no re-read of anything — which is why lot 4 came before this one.
Everything that can refuse an import is decided **before the first byte**: an
extension the local scanner cannot index (copying it would leave a file in the
user's own folder that never becomes a track, clutter with no way back), a
track already linked, or bytes this library already holds. That last one is a
byte-size prefilter followed by a full hash of the few candidates that share
the size; finding one means the user already owns these bytes, so the link is
written **instead of** a second copy. That is what a reconciliation pass would
have concluded anyway, at the price of reading the whole library.

The working file carries no audio extension and sits in the destination
directory itself. Both halves are structural rather than remembered: the same
directory makes the publishing rename a rename and not a cross-device copy with
a window where a truncated file exists, and no audio extension makes a
half-written file unindexable _by construction_, since the scanner filters on
extension. The server settled the identical question in the same two clauses
for files arriving the other way (server RFC-008, decision 6).

Files are named from tags here — `Artist/Album/NN - Title.ext`, each component
sanitised — which is the opposite of what the server does with a file it
receives, and deliberately so. The server names by digest because a retag would
leave its path lying; this file lands once in someone's own library, where a
path they recognise is the entire point, and nothing here will retag it.

**And the library pushes as well as pulls.** A library that can take from the
server and never give to it keeps two collections drifting apart on purpose,
which is what the fourth direction closes: the tracks the server does not have
are offered to it, over the routes its own RFC-008 defines.

The digest goes before the bytes, because that is the only moment a refusal is
cheap — a `present`, a closed library, an unsupported container or an exhausted
quota costs one question there and a whole transfer anywhere later. But **most
of the deduplication never reaches the server at all**: the catalogue mirror
already holds every server track's `full_hash`, so a local file whose digest is
in that table is answered with a _link_, written offline, with no request. The
server's RFC expects exactly this and sizes its negotiation route for the
leftovers rather than for the volume.

Deciding what is missing means reading the library, once: `full_hash` covers
whole files while `track.file_hash` is a head-and-tail digest, and no amount of
cleverness makes the two comparable. That cost is accepted — it is the same one
reconciliation pays — but it is paid **once** and kept, in `local_full_hash`,
valid only while `(file_size, file_modified)` still match the `track` row. The
one case that pair cannot catch is a rewrite that preserves both, so the app's
own tag writer drops the entry explicitly rather than leaving a digest that
would be offered to a server as an identity it no longer describes.

**One session at a time, deliberately.** The negotiation route takes a batch and
this does not use it: a batch does not merely ask questions, every `accepted`
verdict opens a session and reserves that file's size against the library's
quota. Two hundred offers would open two hundred sessions, all but one idle,
holding quota nothing is spending — and would meet a per-account ceiling whose
value this client cannot know. With the deduplication already done offline, the
batch buys nothing.

**A closed library ends the sweep.** Most refusals are about one file, or can
be — a format, a size, what is left of a quota — so the sweep goes on to the
next track. `library_closed` is the library's own setting, and the server's
default: it is the same answer for every track, so the first one stops the
sweep and the tracks never offered are counted apart (`unasked`). The card then
says that nothing went, why, and where the setting is on the server; that
report outlives a new survey, until the next upload or a profile switch. What
was refused is counted apart from what went, on the card and in the status bar,
and written to the log by reason with the local track ids, never a path or an
address.

**An uploaded track enters the mirror at once.** The feed never tells this
device of its own uploads, so nothing but a new walk of the catalogue would
write their `remote_track` rows, and until then a playlist naming them could
not be copied, with nothing on screen to say why. The upload therefore reads
each track back once it is committed, or found present, and writes the row
itself, while the profile is still bound to the same account. If that read
fails the upload still stands: the card counts those tracks (`unlisted`) and
says to copy the catalogue again. A walk running meanwhile does not take such a
row for a vanished one, even though its listing misses it.

**A second local copy is not a missing track.** `remote_track_link` holds one
local track per server track, so of two local files with the same bytes only
one is linked. The other is on the server and has nothing to send: the survey
counts it as a copy (`duplicates`), not among the linked ones, and finds it
again each time.

Resumption rests on reading the session state rather than deducing it. A chunk
whose acknowledgement was lost is the ordinary shape of a home connection
dropping, so the server answers a re-sent chunk idempotently and says where it
actually is. Asking is what makes a resumed upload unable to skip a fragment and
discover it at the final digest. Nothing about a quality ceiling is implemented:
original bytes go up, unmodified — a re-encode would be permanent on a server
that does not replace files, and its digest would no longer match the local
one, which is to say the exact link would be spent to save bandwidth.

Playback prefers, in order: a reconciled local file, a download, a cached
stream, the network.

**And the direction that never existed now does.** Server-to-local has always
resolved — `preferred_local_playback` plays the local file when there is one —
but local-to-server did not, so a library track whose file had been moved or
deleted simply failed with `file not found`. When such a track carries a
_confirmed_ link, it now plays from the server instead. Only confirmed: a stale
link is a guess, and guessing which recording to substitute is worse than
saying the file is missing.

Making that work required separating two questions the decoder had been
answering with one variable. It decided "finite file or endless radio?" from
the **global remote-session state**, which is right for the remote queue and
wrong for anyone else: a library track falling back has no session, and would
have been opened with ICY — forward-only, and parsing metadata blocks out of a
FLAC. Whether a body is finite is a property of the stream, so it now travels
on the command; whether a remote session is running stays what it always was,
and still drives the metadata the bar shows.

**The queue panel** switches to a dedicated `RemoteQueueView` while a remote
session plays (keyed on `isRemoteTrack`), reading `remote_get_play_queue` (an
in-memory snapshot) and jumping with `remote_queue_jump` — the local
`player_get_queue` / jump / reorder path acts on the library queue and would be
wrong here. **The seekbar** is bounded and scrubbable: the decoder stamps the current
entry's duration onto the radio-metadata event so the bar fills to a real total,
and `HttpMediaSource::open_seekable` reads `Content-Length` + `Accept-Ranges` to
advertise `is_seekable()`, so a drag drives `format.seek`, which reissues a
ranged GET. Radio stays forward-only (opened with ICY, never seekable).

Nothing is deferred: the remote source is managed end to end like a local one.

## Local schema

Per-profile, since the binding is per-profile:

| Table                                       | Role                                                                                 |
| ------------------------------------------- | ------------------------------------------------------------------------------------ |
| `remote_binding`                            | server flavour, `account_id`, `device_id`, cursor, `active_library_id`               |
| `remote_playlist` + `remote_playlist_track` | projected playlists, ordered                                                         |
| `remote_favorite`                           | `(entity_type, entity_id)`                                                           |
| `remote_rating`                             | `(entity_type, entity_id, rating)`                                                   |
| `remote_history`                            | scrobbles, append-only                                                               |
| `remote_queue`                              | single row, the server's saved queue                                                 |
| `remote_share`                              | non-secret share fields; **never** token from the journal                            |
| `remote_track`                              | cached song metadata, derived and droppable                                          |
| `remote_album`                              | the server's albums, from the catalogue walk                                         |
| `remote_artist`                             | the server's artists, walked for the one thing grouping cannot derive: their picture |
| `remote_library`                            | the libraries this account can see, and when each was last swept                     |
| `remote_mutation`                           | outbound queue, typed, keyed by `operation_id`                                       |

`remote_track` exists because the two feeds are asymmetric: a snapshot
returns playlists and the queue with **whole song objects**, while a change
event carries a playlist upsert as bare `track_ids`. Without the cache, a
playlist edited after the bootstrap would arrive as identifiers with nothing to
render. Missing identifiers are fetched from `GET /api/v2/tracks/{id}` after a
pass — opportunistically, since ordering and identity are already stored and a
failed fetch costs a placeholder row rather than a wrong one.

### The catalogue mirror

The projection above describes **user data**, and user data only ever names the
tracks the account touched. A server track nothing points at is invisible
locally, which is why the remote source could show playlists and nothing else:
there was no "all the server's albums" to show.

Browsing both sources from one library needs the catalogue **in SQL**. Merging a
local table with a paginated HTTP endpoint cannot be sorted, filtered or
virtualised as one list, because the ordering of page 3 depends on rows the
server has not sent yet. So
[`remote::mirror`](../../src-tauri/crates/app/src/remote/mirror.rs) walks the
catalogue once into the same tables, and every listing afterwards is a query.

The walk goes **album by album**. `GET /api/v2/libraries/{id}/tracks` enumerates
everything but answers with `TrackRecord` — no `album_id`, no track or disc
number, no year — so grouping an album or ordering a disc would be guesswork.
`GET /api/v2/albums/{id}` answers with full `SongItem`s, the same shape the
snapshot uses, so the walk reuses `cache_song` verbatim and produces rows
indistinguishable from projected ones. The library sweep still runs, for the two
things the album walk cannot see: a track belonging to no album, and a track the
server has since deleted.

Three properties worth keeping:

- **`in_catalogue` decides what a purge may take.** A row that a playlist, the
  queue, a favourite, a rating, the history or a share still references survives
  the purge and merely stops counting as catalogue. Deleting it would leave the
  playlist unable to render its own titles.
- **`AlbumItem.song_count` is what makes the walk incremental.** An album whose
  mirrored count already matches is skipped without being fetched, so a second
  walk over an unchanged library costs one request per page instead of one per
  album.
- **The mirror reports no date until every library has been swept.** A partial
  mirror showing a timestamp reads as "up to date", which is the one thing it is
  not.

A side effect worth naming: `SongItem` carries `full_hash`, and `cache_song`
already stores it. Mirroring the catalogue therefore lands the server's content
fingerprint for **every** track it has — precisely the input the matching layer
described below needs, obtained without asking for it.

### The change feed covers what the walk structurally cannot see

`AlbumItem::song_count` is what makes the walk cheap, and it is also a blind
spot with a precise shape. A track added or removed moves that count, so the
walk notices. A **correction** does not. Somebody retitles a track through
`PATCH /tracks/{id}`, the album's count is unchanged, the album is skipped, and
the mirror goes on showing the old title until something unrelated forces a
re-fetch.

`GET /api/v2/libraries/{id}/events` is what sees those, so
[`remote::events`](../../src-tauri/crates/app/src/remote/events.rs) is not a
faster sweep — it reports a class of change the sweep was never able to.

It runs **before** the walk, not after: what it produces is a set of
invalidations — an album whose `mirrored_at` it cleared, a library whose cursor
the server refused — and the walk is what acts on them. Reading it afterwards
would leave every one of them for the next walk.

Three things are load-bearing:

- **A track upsert carries `full_hash`, and that is the point.** Nothing else
  tells a client that a file was retagged _outside_ the API: the track keeps its
  identifier while its bytes move, so an `exact_full_hash` link built on the old
  bytes stays `confirmed` while being wrong. Reading the feed is what marks it
  `stale`. This is the consumer RFC-006 said the desktop was missing.
- **A refused cursor is not an error.** The server purges old events behind a
  watermark and refuses a cursor below it, rather than handing back the
  surviving tail — which would look like a successful catch-up while silently
  skipping the gap. The answer is to make the walk re-read what was missed, so
  the failure mode is "no faster than before", never "wrong". Two details
  decide whether that actually happens: the walk decides freshness **per
  album** (`remote_album.mirrored_at` against `song_count`), so invalidating
  the _library's_ sweep date changes nothing — and the missed events are
  corrections, which leave `song_count` alone, so the walk would skip exactly
  the albums that needed re-reading. And because the server exposes **no
  watermark**, there is no cursor to adopt after the re-walk: a feed merely
  forgotten gets asked from zero next pass, refused again, and invalidates the
  mirror again, paying for a full re-walk forever. It is marked unreachable
  instead, and emptying the mirror is what clears the mark.
- **The refusal arrives as `conflict`, not `cursor_expired`.** The sync journal
  answers the second code for the same situation; this feed maps its refusal
  through `ServiceError::Conflict` and answers the first. A reader watching for
  `cursor_expired` here would never match, and would retry a permanent refusal
  forever. `RemoteFailure` keeps the code structured rather than folded into the
  message for exactly this reason.

Our own writes come back through the feed and are skipped on `origin_device_id`.
The drain has already applied them from the patch's reply, which is the better
source — it is the state the server settled on, not a notification that it
changed. Skipping them also stops an upload arriving as a track this device has
just discovered; the upload reads its own track back instead.

The cursor advances only behind an event that landed, and is never lowered. A
fetch failing mid-page leaves the rest for the next pass rather than skipping
it: the cursor is the only record of what was read, so a gap in it is a gap
nothing can detect afterwards.

### A server track's Canvas rides a ticket, like its audio

A Canvas is a short looping clip the now-playing view paints behind the cover.
Locally it is a file on disk; on the server it is a blob behind a Bearer-only
endpoint, and a `<video src>` cannot send a header. So it takes the answer the
audio path already takes:
[`remote::canvas`](../../src-tauri/crates/app/src/remote/canvas.rs) mints a
ticket at `POST /tracks/{id}/canvas-ticket` and hands the webview the
`/api/v2/canvas-stream/{ticket}` URL, which authorises itself.

Three things carry over from the stream path, and one is new.

**The URL is built from our base, never the server's.** The reply is a relative
path; anything absolute or protocol-relative is refused rather than followed.
An absolute URL from the server would point the webview at a host the user
never authenticated against — and unlike a fetch, a `<video>` element loads it
without a murmur.

**The ticket expires, so the answer is never cached durably.** It describes a
permission valid now, not a property of the track. This falls out for free:
`useTrackCanvas` keys its cache on the local track id, and a remote track plays
under a **negative sentinel minted per playback**, so the same track played
twice mints two tickets rather than reusing a stale one.

**A track with no Canvas is not an error.** Most have none and the server says
so with a 404, which resolves to `None` and falls through to the plugin rung of
the backdrop precedence.

**What is new: the identifier had to be made to travel.** Nothing downstream
could name a playing remote track _to the server_ — the negative sentinel is
meaningful only inside this process. So `RemoteStreamMeta` carries the server
id out of the queue entry under the same lock as the duration and the artwork
hash, `player:radio-metadata` carries it to the frontend, and the projected
`Track` carries `remote_id` (absent meaning local, as everywhere else in the
unified library). It is the same route `artwork_hash` took, and for the same
reason.

In the backdrop precedence a server Canvas takes the rung the manual local clip
holds: somebody put it on that library deliberately. The picker is unaffected —
it already required a non-negative track id, so a server track was never
offered a "replace this clip" it could not honour.

### Cover art is cached on disk, not inlined

The artwork endpoint is Bearer-only, so a bare `<img src>` to it answers 401.
The first answer to that was to fetch the bytes and hand the webview a `data:`
URL — correct, and wrong twice over for a grid: the base64 sits in the
renderer's memory, and nothing survives a restart, so every launch
re-downloads every cover scrolled past.

[`remote::artwork`](../../src-tauri/crates/app/src/remote/artwork.rs) caches
them under `profiles/<id>/remote-artwork/` and answers with a **path**, which
the asset protocol serves exactly like a scanned local cover — so
[`resolveArtwork`](../../src/lib/tauri/artwork.ts) needs no special case and
the renderer holds a string rather than a blob.

The listings do not carry that path, though: they carry the **hash**, and
[`RemoteArtwork`](../../src/components/common/RemoteArtwork.tsx) is what turns
one into a rendered cover. Resolving server-side would mean one round trip per
row before a page could be answered, on a list that is virtualised precisely so
most rows are never looked at. The component resolves on mount instead, shares
one in-flight resolution per profile-and-hash, caches what comes back, and
falls back to a neutral tile — which is also the only place that can notice a
cached path has since been evicted and ask for it again.

Two properties hold it together:

- **Only hash-addressed covers are cached.** The same server route also accepts
  a track, album or artist identifier and resolves that entity's _current_
  cover, which a rescan can move; the server marks only the hash form immutable
  and keeps the aliases revalidatable. Caching an alias forever would freeze a
  replaced cover, so anything that is not plain hexadecimal is refused. The
  check reads as a path-traversal guard, and it is one — it is also what keeps
  the cache honest.
- **Eviction is by modification time, and a hit touches the file.** The cover of
  an album played weekly keeps its place while a one-off browse ages out.
  Dropping a file costs one download, never a wrong picture.

### One library, two sources, never merged

With the catalogue mirrored, `list_library_albums` returns both halves as one
sorted list, tagged by `source`. The source becomes a **filter inside** the
list rather than a section beside it — which is the whole difference between a
unified library and two tabs, and it changes nothing about Decision 1: an album
held both locally and on the server appears **twice**, tagged twice. Unifying
the navigation is not deduplicating the catalogue; that is reserved for its own
RFC — now written, as
[RFC-006](RFC-006-deduplicating-the-two-catalogues.md).

Two things the query has to get right, and both are about the halves being
comparable rather than merely concatenated:

- **The sort keys are comparable on both sides.** The two halves do not
  spell them the same way:
  - the local half sorts on `album.canonical_title` /
    `artist.canonical_name`, the scanner's `canonical_name`: lowercased,
    punctuation dropped, **accents kept**;
  - the remote half sorts on `remote_album.sort_title` / `sort_artist`,
    which the mirror computes with `normalize_name`: lowercased, punctuation
    dropped, **accents folded**, `&` spelled "and".

  Sorting the remote half on its raw display name instead put "Björk" and
  "bjork" in two different places and split one artist in half down the
  middle of the list. The unified query projects each half's key under one
  alias and orders it with `COLLATE NAME`, `FOLD` with a leading article optionally set aside (see
  [library.md](../features/library.md)), which sets case and accents aside
  first, so a local key that kept its accents sorts next to a remote one
  that folded them (case and the original characters only break the tie
  between them). `COLLATE NOCASE`, which the listings used
  before, is ASCII-only and could not. A row mirrored before the sort
  columns existed has them `NULL`, and `COALESCE` supplies its display title
  and artist until a mirror walk fills them in.

- **A local library filter excludes the remote half.** The picker chooses among
  _local_ libraries, and a server album belongs to none of them; leaving the
  remote rows visible while the user has narrowed to one library reads as the
  filter having failed.

A server album keeps none of the local gestures — no playlist, no cover picker,
no context menu — because none of them can accept it, and it opens the remote
detail view rather than the local one. The artists, tracks and playlists tabs
work the same way, on the same filter.

The sidebar merges them too, and for the same reason it stopped having a
section of its own: a "Remote source" heading beside the playlist list _was_
the redundancy this lot was aimed at. Server playlists now sit in the one
playlist list with a chip, and the filter deliberately does not reach there —
the sidebar is navigation, not a filtered view, so narrowing a tab must not
empty half of it.

That section also carried hardcoded English. It was written when `sync_v2` was
off by default and unreachable in a release, and the comment saying so outlived
the feature flag flip that made it reachable — which is its own argument for not
keeping a second surface that only one of the two halves passes through.

Playlists are the one tab whose halves are merged **in the browser**. The grid
already sorted there — locale-aware, with `Intl.Collator` — so there is no SQL
ordering to unify and a compound select would buy nothing. Two of its sort keys
exist on the local half only: the server's summary carries no modification time,
and manual order is the sidebar's, which a server playlist is not in. Those rows
file last and settle among themselves by name, on the same reading as the
unratable tracks — absent is not smallest.

The tracks tab adds one consequence worth stating plainly: **playing a row
queues the run of rows from its own source.** Decision 9 keeps the remote queue
parallel to the local one — they are two structures, and a mixed list cannot
produce a mixed queue. So clicking a local track queues the local rows and
clicking a server track queues the server ones. The chip on every row is what
makes that legible, and narrowing the source filter is how a user gets one
continuous queue.

A server track also carries none of the local user data: no rating, no like, no
playlist membership, no tag editing. Those are absent rather than inert — five
hollow stars that do nothing read as "unrated", which is a different claim from
"cannot be rated here". Only tracks the catalogue walk mirrored are listed: one
cached because a playlist referenced it is not part of the browsable catalogue
and would appear with no album and no way to reach it.

Artists need one thing albums did not: the walk mirrors them into
`remote_artist` rather than deriving them by grouping on `artist_id`. Grouping
would produce the names and the counts perfectly well; what it cannot produce
is the **picture**, which lives on the server's artist row. A grid built that
way would show letters where the local half shows photographs — which is the
defect issue #350 was about, arriving by another route. Their counts, on the
other hand, _are_ derived from the albums and tracks already mirrored: a stored
count is a second truth that goes stale the moment an album is walked.

Tokens keep using `auth_credential` under the existing `waveflow_server`
provider, which already carries a refresh token and an expiry.

## Target sequence

```text
LOGIN ──▶ account_id + device_id
   │
BOOTSTRAP ──▶ GET /sync/snapshot ──▶ atomic replace ──▶ cursor ──▶ ACK
   │
SYNC ──▶ GET /sync/changes?after=cursor ──▶ apply ──▶ cursor ──▶ ACK
   │
WS {"cursor": N} ──▶ if N > local cursor ──▶ GET /sync/changes?after=cursor
```

Upstream: optimistic local write, enqueue, then the business endpoint with
`X-WaveFlow-Operation-Id` and `X-WaveFlow-Device-Id`. The server applies or
recognizes the replay; the change comes back through `/changes`.

Unknown entity types, actions and payload fields are ignored. A client that
cannot apply a **known** event drops its projection and re-fetches a snapshot.

### An absent key means unchanged, not null

The single rule the apply path is built around, because getting it wrong loses
user data silently. Journal payloads are not uniform — measured against a live
server:

```text
cursor=1  playlist/upsert   payload keys = [id, name, track_ids]
cursor=2  playlist/upsert   payload keys = [comment, id, name, public, track_ids]
```

The first is a creation, the second an update. A share update likewise omits
`track_ids`, because updating a share cannot change them. So an apply that
decoded the payload into a struct of `Option` fields and wrote all of them
would blank a playlist's comment every time a create-shaped event is replayed,
and empty a share on every description edit.

Each field is therefore written only when its key is **present**; a key present
and null is a genuine clear. The projection's tests replay the server's own
captured journal and assert it converges on the server's own snapshot — the two
feeds have to agree, or the result would depend on which one happened to run.

### The one endpoint where an absent key means the opposite

`PATCH /api/v2/tracks/{id}` inverts the rule above, and the inversion is
deliberate on the server's side rather than an oversight: its body is the
**complete set of corrections the track should carry afterwards**. A field left
out is not a field left alone — it is a correction _withdrawn_, and the track
falls back to whatever its file's tag says.

That shape is right for a tag editor, which submits a whole form and needs
"clear this" to be expressible without a magic null. It is wrong for everything
else in the queue, so `Mutation::UpdateTrackMetadata` is the one mutation with
no `clear_*` flags, and callers may never send a diff. Sending only the fields
that changed — which is what the _local_ tag editor does — would silently drop
every correction it failed to mention.

Two consequences, both invisible until they bite:

- **The desktop sends only the six fields its editor shows.** The server also
  stores `sort_title`, `comment` and `musicbrainz_recording_id`; under wholesale
  semantics, sending a field we cannot show the user is indistinguishable from
  clearing it. That is sound **only while this application is the sole writer of
  `track_override`** — which it is today, the server's own web client sending no
  such patch. The day a second writer appears this quietly erases their
  corrections, and the fix is a server route returning the _raw_ overrides.
  `GET /tracks/{id}` cannot stand in for it: it answers the merged values, in
  which a correction is indistinguishable from what the file said.
- **The reply is the only place the underlying tag can be learnt.** Withdrawing
  a correction hands back a value this device has never seen — it only ever saw
  the correction that was masking it. So the drain writes the patch's reply into
  the mirror through `projection::apply_track_metadata`, which writes its columns
  flat instead of coalescing them the way `cache_song` does. Coalescing would go
  on showing the year the user just deleted, with no later pass able to put it
  right.

## Why the v1 design retires

Every mechanism below exists because v1 accepted concurrent writes arbitrated
client-side. The v2 journal is strictly ordered and server-authoritative;
keeping them would carry complexity the protocol no longer asks for.

- **Logical clocks** (`lamport`, `hlc`) — the journal cursor is the global order.
- **Digest reconciliation** — a snapshot the client swaps in atomically replaces
  fingerprint comparison.
- **Last-writer-wins backfill** — a conflict is no longer arbitrated locally: a
  reused operation identifier with a different fingerprint is rejected, and a
  client that cannot apply a known event takes a fresh snapshot.
- **Compaction and `410 Gone`** — replaced, not dropped. The v2.0 journal is
  append-only, so no cursor is too old _yet_: a cursor beyond the last event
  returns an empty page rather than an error. But the contract for when
  compaction lands is now defined — `/sync/changes` answers `409` with
  `code: "cursor_expired"` for a cursor below the oldest retained event — and
  the client implements the recovery against it. Two triggers therefore lead to
  the same place: a known event that fails to apply, and an expired cursor.
  Both discard the projection and take a fresh snapshot.

## The RFC-003 naming trap

The desktop's own [RFC-003](RFC-003-sync-architecture.md) (hybrid logical
clocks, Draft, 2026-06-12) has nothing to do with the server's RFC-003 (sync v2,
Accepted, 2026-08-09). Comments in `sync_stub.rs` (the module `mod sync`
resolves to after the RFC-005 cutover) point at the **desktop** one.
Any instruction mentioning "RFC-003" must name the repository, or it will be
read as the wrong document. This RFC exists partly to end that ambiguity: on the
desktop side, the accepted design is **RFC-005**.

## A note for whoever designs the matching layer

Still out of scope, but one constraint is now known and worth recording before
someone plans around an assumption that does not hold.

The server publishes `full_hash` on its tracks: BLAKE3, non-keyed, hexadecimal,
over the **whole file**, pinned as part of its contract. The projection captures
it — unread — because it arrives free with every snapshot, and the alternative
is re-downloading the catalogue on the day matching is designed.

**It is not comparable to the local `track.file_hash`.** The names invite the
assumption and the assumption is wrong. `scanner::extract::hash_file` computes

```text
blake3( file_length_le_bytes || head_1MiB || tail_1MiB )
```

for anything above 2 MiB, and `blake3(length || whole_content)` below it. The
length prefix alone means it can never equal a plain full-file digest, at any
size. That partial form is deliberate: full hashing was the scanner's dominant
cost, reading roughly 9 GB to scan 900 tracks.

The comparable local value is `scanner::extract::hash_file_full` — a plain
whole-file BLAKE3 in hex, therefore directly equal to `full_hash` on identical
bytes. It exists today only to confirm duplicates before a destructive delete,
and is stored nowhere.

So matching on content means reading local files in full, which is exactly the
cost the scan avoids. A cheap pre-filter exists: both sides already expose
`size`, so only the handful of candidates that agree on length ever need to be
read. That turns "hash the whole library" into "hash the few files that could
possibly match".

The scope rule is unchanged: automatic linking on a **unique** exact match only,
a MusicBrainz identifier as a suggestion the user confirms, and never a fuzzy
match on title, artist or duration. Note also what the fingerprint is — the
file, not the decoded audio — so two copies of the same recording with different
tags will not meet.

## Scrobbles and the queue wait on remote playback

Their mutations, commands and projection writes all exist, and nothing
drives them from the player — deliberately.

The local queue holds file paths and local row ids, and the scrobbler joins the
local `track` table. Those identifiers mean nothing to the server, which
validates them: every such mutation would come back `404`, be marked
permanently failed, and accumulate in the queue as garbage the user would then
have to be told about. Wiring them today would not be an incomplete feature, it
would be a defect.

The dependency is remote playback (§Decision 6 defines the transport; nothing
implements it). Until then the commands are the surface for a caller that
already holds genuine remote identifiers.

## Out of scope

- Matching local files to server tracks (own RFC; the note above is input to it,
  not a design).
- Full third-party Subsonic implementation: the seam is defined here and
  `WaveflowSource` implements it; the other branch is its own slice.
- Retention and compaction of the server journal.
