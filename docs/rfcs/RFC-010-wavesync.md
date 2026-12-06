# RFC-010 — WaveSync: a shared queue between desktops, without a server

- **Status**: Accepted
- **Date**: 2026-11-25 (drafted), 2026-11-27 (decisions taken), 2026-11-29 (the model corrected: [one playback, the host's](#revision-of-2026-11-29--one-playback-the-hosts))
- **Authors**: @InstaZDLL
- **Depends on**: [RFC-008](RFC-008-phone-link.md) (the LAN listener, its TLS, its private-address filter and its advertiser, none of them built yet), [RFC-006](RFC-006-deduplicating-the-two-catalogues.md) (content proof is the only proof).
- **Builds on**: `DetachedSession` ([`remote_playback`](../../src-tauri/crates/app/src/remote_playback.rs)), the share reader ([`netlib::reader`](../../src-tauri/crates/app/src/netlib/reader.rs), [`netlib::cache`](../../src-tauri/crates/app/src/netlib/cache.rs)), [`player_actions`](../../src-tauri/crates/app/src/player_actions.rs), the load ordering of [#622](../architecture/invariants.md#every-load-command-carries-its-intent).
- **Implementation**: in progress, in the order of [the lots](#lots): lots 0 to 7 are built ([lot 7](#lot-7--resilience): the reconnection, the overlay option and the hand-over of hosting) ([`wavesync.md`](../features/wavesync.md) says what a build does). The product decisions were taken by the maintainer on 2026-11-27 and are listed in [Decisions taken](#decisions-taken).
- **Name**: **WaveSync**, a brand name kept as it is in all 17 locales, like WaveFlow. In the code the module is `wavesync` (`waveflow_core::wavesync`, the app's `wavesync/`), never `sync`, which names the server's sync v2 (`remote::`, `sync_v2`) and the removed v1 stub.

---

## The situation this RFC answers

Several people, each with WaveFlow and their own library, sit in the same house
and want to listen together: one queue, everyone adding to it from what they
own, everyone hearing what plays, including tracks they do not have. Today
nothing in the app can do it without a WaveFlow Server, and even a server only
plays what was uploaded to it.

Most of the pieces exist, under other names:

| Need                                             | What exists                                                                                                                                                                                                                                                                                                         |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A queue in memory of things that are not my rows | `DetachedSession<E>`: negative ids, no `play_event`, no statistics, no scrobble; takes over next / previous and the end of a track while active; undoes only its own install (`set` / `clear_if` / `restore_if`). Used by the remote queue, files played without importing them, podcast episodes.                  |
| Reading a file somewhere else, range by range    | `NetworkFs::read_at` → `RangeReader` (segments, a stall guard a newer load can release) → `ActiveStream::open_from_source`, with a working file filled by offset and published once whole (`netlib::cache` over `audio::stream_cache`). Built for WebDAV and SMB; nothing in the reader knows which protocol it is. |
| Serving a file with ranges                       | `dlna::http::parse_range` and `range_not_satisfiable`, shared by DLNA and `media_loopback`.                                                                                                                                                                                                                         |
| Being reachable on the LAN, opt-in               | DLNA (axum, SSDP on every interface, the address ranking of `lan_addrs`) and MPD; both bound to `0.0.0.0`, both without real authentication.                                                                                                                                                                        |
| Pairing, TLS, refusing public peers, mDNS        | Designed in RFC-008 Decisions 2–3, **not built**. This RFC needs the same listener and is a reason to build it once.                                                                                                                                                                                                |
| A control surface that is not the webview        | `player_actions`, which the tray, the media keys, the taskbar buttons and MPD already go through.                                                                                                                                                                                                                   |
| Proving two files are the same                   | `(size, full_hash)`, whole-file BLAKE3, through `remote::hashing` (gated on `sync_v2`; RFC-008 stage 1 lifts it out).                                                                                                                                                                                               |

Two things do **not** exist, and the plan has to account for them:

- **A detached session has no gapless and no crossfade.** The decoder's
  `PrefetchNext` is answered only for the library queue
  ([playback](../features/playback.md#crossfade)): "the prefetch is not answered
  for a remote track or a file played without importing it". A WaveSync queue built
  on `DetachedSession` would therefore have a gap at every track change, as the
  remote queue has today. [Lot 5](#lots) fixes it for every detached session at
  once.
- **A stream handed over as a `MediaSource` does not take the DSD path.**
  `open_from_source` goes through symphonia; DSD is a native pipeline over a
  file. Whether a locator opened through `NetworkOpener` reaches it is to be
  measured; until then a DSD track [cannot be shared](#decision-6--what-can-be-shared).

## Revision of 2026-11-29 — one playback, the host's

The maintainer's first test of lot 2 corrected the model. Lot 2 kept a
WaveSync queue beside each participant's own, fed only by _Add to WaveSync_,
and each participant played the entries it owned: the host's ordinary
gestures (play a track, an album, a playlist; add to the queue; play next)
did not reach the session, and nobody heard anybody else. That is not what a
session is for. From this revision:

- **During a session there is one playback, the host's, and everyone hears
  it.** The host's own play queue **is** the shared queue: its ordinary
  gestures feed it, and there is no separate WaveSync queue to add to. The
  host publishes its queue and its player as they are (`mirror`, an op that
  replaces the queue, its cursor and the anchor at once; a `transport` when
  only the playback moved forward).
- **What the host plays plays on the guests**: the host's file, streamed by
  the host over the session's connection ([Decision 3](#decision-3--the-audio-crosses-as-the-original-file-through-the-host)),
  placed on the host's position ([Decision 4](#decision-4--synchronisation-follow-the-host-within-half-a-second),
  level 1). What was the streaming half of lot 3 is therefore in the build the
  maintainer tests next.
- **A guest plays nothing of its own during the session.** Its player bar
  follows the host. Its controls (play, pause, seek, skip, from any surface)
  work only when the host turns on _Everyone controls the playback_, and they
  go through the host's player. Starting its own track, album, station or
  file is refused with a sentence. On leaving, the guest's own queue is as it
  was, and its own track is back where it stopped, for Play.
- **Guests still add their own tracks to the shared queue** (decision 6
  unchanged): those go into the host's play queue and the host streams them
  from their owner when their turn comes. That needs the host to play an
  entry it relays rather than a file of its own, and is [lot 4](#lots)
  ([the path it takes](#lot-4--a-guests-track-in-the-hosts-queue)).

Decisions 1, 2, 5, 7, 8, 9, 10 and 11 stand. Decision 3 stands with the host
as the owner of everything that plays until lot 4. The lots are renumbered
below.

## What WaveSync is not

**It is not a library merge.** A guest's tracks never become rows in anybody
else's library, and nothing a guest hears is written into the listener's music
folders. The bytes a listener's player reads are cached for the length of the
session, in the cache directory, and deleted when it ends.

**It is not copy protection.** A participant's machine receives the bytes of the
tracks that play, as any player receiving a stream does. The design keeps
everything else out of reach — the rest of the library, its paths, its
structure — and keeps the exposure to what was put in the queue, while it is
there. It does not, and could not, stop a participant from recording what their
own machine plays.

**It is not always on.** Nothing listens, advertises or browses until somebody
starts or looks for a session, and everything stops when it ends.

## Decision 1 — the network reach: the LAN, and a private overlay if the user has one

Three options were weighed.

| Option                           | What it needs                                                                                                                                                                                                                                                                                                                                                                                          | Cost (relative)                                     | What does not work                                                                                                    |
| -------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| **A. LAN only**                  | One TCP listener on the host, mDNS to find it, a code to join. Everything else in this RFC.                                                                                                                                                                                                                                                                                                            | 1 (the baseline: lots 0–6)                          | Two houses. A network with client isolation (some guest Wi-Fi, some hotels): nobody can reach anybody, and we say so. |
| **B. LAN + private overlay**     | A. plus: the address filter also accepts the shared-address range a mesh VPN hands out (`100.64.0.0/10`) and IPv6 ULA, and a join can be made from an invitation link holding an address instead of from discovery (multicast does not cross most overlays).                                                                                                                                           | ≈ 1.1 (a filter entry, a link format, a text field) | Users without such a VPN. We do not ship or operate one.                                                              |
| **C. Internet, by session code** | A rendezvous that maps a code to addresses (a server, which the brief rules out, or the user's WaveFlow Server if they have one); NAT traversal (STUN-style address discovery and UDP hole punching, so a datagram transport such as QUIC instead of TCP); a relay for the cases punching fails — symmetric NAT, carrier-grade NAT on mobile connections — and a relay is a server that carries audio. | ≈ 3–4, plus an operated service                     | Without a relay, a share of pairs that cannot connect at all, and nothing we can do from the app. With one, a server. |

**Decided: B.** A is the feature; B adds almost nothing and covers the person
who already links their machines privately. C contradicts the premise —
the moment a relay exists, it is a server that sees the audio — and costs more
than the rest of the feature together. If the maintainer wants listening across
the Internet later, the honest shape is a **server RFC**: WaveFlow Server as the
rendezvous and relay for its own users, reusing its accounts. Nothing in A or B
would have to change for it, because the protocol below does not care how the
connection was made ([decision 2](#decisions-taken)).

**How the filter recognises an overlay's addresses.** The private-address filter
of [Decision 5](#decision-5--admission-and-security) judges the peer's source
address before the TLS handshake:

| Range                                           | What it is                                                                     | Accepted                                                                                                                             |
| ----------------------------------------------- | ------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------ |
| `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16` | RFC 1918 private networks                                                      | always                                                                                                                               |
| `169.254.0.0/16`, `fe80::/10`                   | link-local                                                                     | always                                                                                                                               |
| `127.0.0.0/8`, `::1`                            | loopback (two sandboxes on one machine)                                        | always                                                                                                                               |
| `fc00::/7`                                      | IPv6 unique local addresses (RFC 4193)                                         | always; Tailscale's IPv6 prefix `fd7a:115c:a1e0::/48` lies inside it, so a tailnet's IPv6 addresses pass without a rule of their own |
| `100.64.0.0/10`                                 | the shared address space of RFC 6598, from which Tailscale assigns its devices | only with _Allow private VPN addresses_ on, and only while the host has an address of its own in that range                          |
| `::ffff:a.b.c.d`                                | an IPv4 peer reaching a dual-stack socket                                      | judged as the IPv4 address it carries                                                                                                |
| anything else                                   | public                                                                         | never                                                                                                                                |

`100.64.0.0/10` is not accepted by default because it is not only a VPN's:
carriers use the same block for carrier-grade NAT, so on a machine connected
through such a carrier it is the address space of the carrier's other
customers. The switch, in Settings → Integrations → Connectivity (there is no
WaveSync section) and off by default, says so, and the condition on the host's
own address keeps it from applying on most machines that are not on an
overlay. It tests for an address in the block, not for a VPN: a machine its
carrier gives such an address directly passes it too, hence the warning.
Rust's `Ipv4Addr::is_private` does not cover this block, and `is_shared` is not
stable, so the filter tests the ranges itself, with a unit test per row of this
table.

## Decision 2 — the host is the single writer, and its log is the order

**One participant hosts.** The host's machine holds the session: its
participants, its queue, and who may do what. Every other participant holds a
replica and changes nothing locally; a gesture on a guest is a **request** to
the host, and the change happens when the host broadcasts it.

**The replication is an ordered log, not a vector clock.** Each change the host
applies gets the next sequence number, and the host broadcasts
`{seq, op}`. A guest applies ops in order and remembers the last `seq` it
applied. The ops are few:

- `participant_joined` / `participant_left` / `participant_state_changed`
  (listening, buffering, not following, away);
- `entries_added {entries, position}` / `entry_removed` / `entry_moved`, a
  position being the end, next, or after an entry that has not played;
- `transport {cursor, anchor}` — what plays, from where, and whether it is
  playing ([Decision 4](#decision-4--synchronisation-follow-the-host-within-half-a-second));
  every entry before the cursor counts as played, and the oldest played
  entries beyond a hundred are dropped by every participant at the same op;
- `mirror {entries, cursor, anchor}` — the host's own play queue as it now
  stands (a window of it: a few entries played, what plays, what follows),
  sent whenever the host's queue changes or its playback goes back
  ([revision of 2026-11-29](#revision-of-2026-11-29--one-playback-the-hosts)).
  An entry keeps its id while its queue row stays, so a read in progress
  carries on through a reorder;
- `rights_changed`, `ended`.

The host applies each op it makes through the same function the guests apply
it with, so the two cannot disagree on what an op means. A replica that
receives op _n + 2_ after _n_ knows it missed one; one whose op does not apply
knows it diverged; either way it asks for a snapshot, which it checks (cursor in
bounds, the playing entry where the cursor says, no two entries or participants
under one id) before believing it.

A request carries a client id; the host answers it with the `seq` that applied
it or with a refusal (`not_allowed`, `entry_gone`, `queue_full`, …), so a guest's
button can say what happened. There are no concurrent writers, so there is
nothing to merge: RFC-005 dropped logical clocks for the server's sync for the
same reason, and a session that lives for an evening does not need them either.

**Reconnecting replays, or resets.** The host keeps the last few hundred ops in
memory. A guest that drops and comes back within the session presents its
participant token and its last `seq`; the host sends the ops after it, or, if
they have been trimmed, a snapshot (the whole state, which is small: a queue of
entries and a list of participants) and the `seq` it stands at.

**Nothing is persisted.** No table, no migration. A session exists in the
memory of the machines that take part. The only settings are preferences
(the name shown to others, the default rights of a new session), in
`profile_setting` through `useProfileSetting`, defaults in `settingsRegistry.ts`.

**When the host leaves, the session ends.** That is the only rule lot 3 ships:
the guests see _The session has ended_ and their own queue comes back as it
was. Every byte a guest did not own reached it through the host, so the current
track plays to its end only when the guest has all of it — its own file, or a
copy the session cache holds whole; otherwise playback stops at once, whoever
owned the track, rather than at an arbitrary point when the cached part runs
out. Handing the session to someone else is
possible — every guest holds the whole state, so the new host can resume from
its replica — but it changes who serves which bytes and who the others connect
to, and it is a lot of its own ([lot 7](#lots), [decision 5](#decisions-taken)).
A guest whose connection drops takes its entries' bytes with it: they stay in
the queue, marked _owner away_, are skipped when reached, and come back if the
owner reconnects within the session. A guest who leaves on purpose, or whom the
host removes, does not come back as the same participant, so its entries still
to play are removed with it; one already playing finishes from what the
listeners hold, as when the host leaves.

## Decision 3 — the audio crosses as the original file, through the host

**What crosses is the file, range by range.** The owner of an entry reads its
own file and sends the bytes asked for; the listener decodes them as it decodes
a track on a share. The original, not a transcode: a desktop on a LAN has the
bandwidth (CD-quality FLAC is about 1 Mbit/s, 24-bit/96 kHz stereo about 3, a
5.1 FLAC about 4), no encoder runs on anybody's machine, and the listener's own
ReplayGain, EQ and channel mix apply to the real thing. The owner sends the
track's ReplayGain values with the entry, so normalisation sounds the same
everywhere.

**Every connection goes to the host; the host relays.** Two topologies were
weighed:

|                                    | Star: the host relays                                                | Mesh: every owner serves                                      |
| ---------------------------------- | -------------------------------------------------------------------- | ------------------------------------------------------------- |
| Who opens a port                   | the host only                                                        | everyone who adds a track                                     |
| Firewall prompts, network profiles | one machine                                                          | every machine                                                 |
| Owner's upload for N listeners     | one read, shared by the host's cache                                 | N reads                                                       |
| Host's load                        | relays guest-owned bytes (≈ N × the bitrate; tens of Mbit/s at most) | serves its own tracks only                                    |
| Code                               | a ranged read over the guest's existing connection, plus the relay   | a listener per participant, addresses distributed by the host |

**Decided: the star.** Only the host listens, which keeps the opt-in to
one deliberate gesture on one machine, one Windows firewall prompt, one place
where a peer is admitted. Because the participants follow the same position
([Decision 4](#decision-4--synchronisation-follow-the-host-within-half-a-second)),
they ask for the same ranges at nearly the same time, and the relay's segment
cache answers most of them from one read of the owner's file.

**One connection per guest, both ways.** A guest opens one TLS WebSocket to the
host and keeps it for the session. Text frames carry the control messages above;
binary frames carry ranged reads, in both directions:

- `read {req, entry, offset, len}` — `len` at most 1 MiB, answered by
  `data {req, bytes}` or `fail {req, code}`;
- the host sends `read` to the owner of a guest-owned entry, and a guest sends
  `read` to the host for any entry it does not own.

On each side this is a `NetworkFs` whose `read_at` is that exchange (`stat`
returns the size the entry announced; `list` is refused). It plugs into
`RangeReader` and the cache exactly as WebDAV and SMB do, so the stall guard,
the segments and the "published once whole" rule are the ones already tested.
The relay on the host is the same reader, with its segments shared between the
guests asking.

**How the player opens it** was decided in lot 3 between two shapes; the
second was built:

1. a new load command carrying the entry, opened through `open_from_source`;
2. an in-memory locator handed to the `NetworkOpener` already installed for
   shares, through `LoadRemoteFileAndPlay`. Built as
   `wfnet://wavesync/<entry>-<size>.<ext>`, a share locator whose source is
   `wavesync`, played under `DetachedOrigin::File` (no history, no server);
   the share opener hands it to the session. This one reuses the path-based
   `SetNextTrack` when lot 5 opens the prefetch to detached sessions. Its risk is that the locator is a path the rest of the app may
   look at: `network_locator::is_locator` must answer `true` for it so nothing
   tries to open it as a file, and nothing may store it — a locator for a share
   is a library row, this one names something that disappears with the session.

**Preloading the next entry.** Each participant starts reading the next entry a
fixed lead before the current one ends (the decoder already asks at
`PrefetchNext`; AutoMix asks `AUTOMIX_PREFETCH_LEAD_MS` earlier), so the first
seconds are in the cache when the hand-off comes. Lot 3 ships the read-ahead
of what plays; that of the next entry, and the gapless or crossfade hand-off
itself, need the prefetch to be answered for a detached session, which is
lot 5.

**A track the listener already owns is played from the listener's own file.**
When an entry's `(size, full_hash)` matches exactly one of the listener's local
tracks — the rule of [RFC-006 Decision 1](RFC-006-deduplicating-the-two-catalogues.md#decision-1--metadata-may-refuse-an-identity-never-establish-one),
nothing matched by title — that file plays and nothing crosses. The owner
hashes the file once per entry added and announces the hash with the entry.
The listener looks up its local tracks of exactly that size, and hashes those
candidates on demand when the entry is added, through the same cache keyed by
`(file_size, file_modified)` that `remote::hashing` keeps, so a file is read
once until it changes. Candidates are few (an exact byte size rarely repeats),
but the work is bounded all the same: at most a handful per entry, in the
background. Until a match is proven — no candidate, a hash still being
computed, or a mismatch — the entry streams like any other. Lot 5.

**The session cache is deleted when the session ends**, and again at the next
launch if the app died first. It lives in the cache directory, never in a
library folder, and is bounded (a few GiB, the oldest entries evicted).

## Decision 4 — synchronisation: follow the host, within half a second

Three levels were weighed.

| Level                | What it promises                                                                                           | What it needs                                                                                                                                                                                                                                                                                                                                                       |
| -------------------- | ---------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0 — shared queue     | one queue; everyone plays it at their own pace                                                             | the log; each participant's own transport                                                                                                                                                                                                                                                                                                                           |
| 1 — follow the host  | the same entry at the same position, within about half a second; a late joiner starts where the others are | anchors from the host (`{entry, position_ms, at, playing}`, sent on every change and every few seconds), the host's clock estimated on each guest from the WebSocket's round trips (the median of a few, half the round trip as the delay), a seek when a guest drifts past a threshold (≈ 400 ms) and is not buffering                                             |
| 2 — tight, same room | close enough that two machines in one room do not echo (tens of milliseconds)                              | level 1, plus: each output's latency, which the app does not know for every backend (Bluetooth is the worst case and unknowable from here) and so a per-device offset the user sets by ear; drift corrected by a tiny speed change rather than a seek, through the stretcher that already exists; a scheduled start ("begin at host time T") instead of "begin now" |

**Decided: level 1 in lot 3, level 0 as a mode a participant can fall back to,
level 2 later and without a promise.** Level 1 is what "listening
together" means across the rooms of a house and is cheap once anchors exist —
RFC-008 already specified the same anchor shape for the phone. Level 2 is
measurable work with an uncertain end: if two machines in one room is a use case
the maintainer wants, it gets its own lot and its own measurements, and the
interface says nothing about echo until then ([decision 3](#decisions-taken)).

Rules that follow from level 1:

- **The host's playback is the reference.** The host's own transport moves the
  group; a guest pressing pause or seek either sends a request the host applies
  for everyone (if the session allows it) or leaves the group for local
  control: _You stopped following the group — Rejoin_
  ([decision 6](#decisions-taken)).
- **Speed is pinned to 1× while following**, as DoP pins it: a position that
  moves at another rate would be corrected every few seconds. The host is
  held the same way, since its anchor is the source's time, and the
  transposition is held at none ([the review of 2026-12-03](#review-of-2026-12-03)).
- **The transition is the host's.** A crossfade or AutoMix the host uses moves
  the boundary between tracks; a guest following the anchors gets that boundary
  from the next anchor and resynchronises after it. With lot 5, guests apply the
  host's crossfade length while following.
- **Nobody waits for a slow guest.** A guest whose bytes have not arrived shows
  _Waiting for the stream_ and joins at the position the group has reached.

## Decision 5 — admission and security

**Nothing listens until somebody hosts.** _Start a session_ opens the listener
on an ephemeral port, starts the mDNS advertisement and shows the code; _End
the session_ closes both. Joining opens no port at all — the guest only
connects out. Browsing for sessions runs only while the _Join_ dialog is open.
Unlike DLNA and MPD, the feature sits behind no switch in Settings
([decision 7](#decisions-taken)): hosting is already an explicit gesture with a
visible state, and nothing listens before it.

**The listener is RFC-008's**, built once for both:

- bound to every interface, refusing a source address that is not private
  (RFC 1918, link-local, loopback, IPv6 ULA and link-local; plus the overlay
  range of [Decision 1](#decision-1--the-network-reach-the-lan-and-a-private-overlay-if-the-user-has-one)
  when that option is on) before the TLS handshake; never asking a router for a
  port mapping;
- TLS with a self-signed certificate generated for the session, its SHA-256
  fingerprint published in the mDNS record and in the invitation link
  (`rustls` is already a dependency; `rcgen` would be new).

**Joining takes a code and, by default, the host's approval.**

1. The host's panel shows an 8-character code drawn from the capitals and
   digits of the alphabet [`generatePassword`](../../src/lib/password.ts) uses
   (32 symbols, no look-alikes), read case-insensitively since it is said
   aloud, and a _Copy invitation_
   link holding the address, the fingerprint and the code, for an overlay or a
   network where multicast does not pass.
2. A guest picks the session from the list mDNS gives (the session's name and
   the host's display name, nothing about the library) or pastes the link, and
   types the code.
3. The host sees _Alex wants to join_ and accepts or refuses
   ([decision 4](#decisions-taken) decides whether approval can be turned
   off). The code is a shared secret said aloud in a room; the approval is
   what makes it safe to say aloud.
4. The host mints a participant token — 32 random bytes — sends it once over
   the connection, keeps only its SHA-256, and compares in constant time on
   reconnection. It lives in memory and dies with the session.

**Wrong codes slow their sender down, they do not lock everyone out.** A
failed exchange makes its source address wait before the next attempt, the
wait doubling with each failure (1 s, 2 s, 4 s … capped at a few minutes), and
the host's panel shows _Someone is trying wrong codes_ with the count. Closing
admission after a fixed number of failures would let any machine on the LAN
keep it closed for everybody by failing on purpose. With eight characters from
32 symbols (2⁴⁰ codes) and a guess costing one online exchange
at a doubling delay, guessing the code is not a practical attack; the host can
also draw a new code at any time.

**The code is never sent; both sides prove they know it, the host first.** A
fingerprint learned from mDNS proves nothing: anybody on the LAN can announce a
session with a certificate of their own, and a guest that typed the code into
it would hand the code to that impostor, or let it sit between the guest and
the real host and relay. So the code is not presented, it is used as the
password of a password-authenticated key exchange (SPAKE2; the `spake2` crate
would be new) bound to the TLS connection it runs in, through the connection's
exporter (RFC 5705). Each side ends with a confirmation only a holder of the
code can compute for _that_ TLS session, and the host sends its own first:

- an impostor that does not know the code cannot produce the host's
  confirmation, and the guest closes the connection having revealed nothing it
  could test guesses against offline;
- a relay in the middle runs two TLS sessions, so neither confirmation matches
  on the other side, and both ends close;
- a wrong code fails the exchange and counts against its sender's address.

A fingerprint from mDNS is therefore only an address hint, and one from an
invitation link is pinned before the exchange as an extra check. Only after the
exchange does the host show the admission request.

**Someone who knows the code can still pose as the host.** The code proves that
both ends were told it, not which machine is the host; a person in the room who
heard it could announce a session of their own under the same name. That is
accepted as an insider's prank, with two cheap checks against it: once in, a
guest sees the participant list, which an impostor's session would not match;
and both the host's panel and the guest's join screen show the host
certificate's fingerprint as four groups of four characters (its first 64 bits,
`3F9A 77C2 0B1E D4A8`), for whoever wants to compare them.

**Only what is in the queue is readable.** An entry has an opaque id
(`wse_` and 128 random bits) minted by the owner when it is added; the owner
maps it to a track **in memory** and answers a `read` only for an entry the
session's cursor has not passed: the one playing and those after it. An entry
the cursor has passed stays listed as played but is no longer readable, and
removing an entry revokes it at once — the playing one included, which removing
skips for everyone. The next `read` of a revoked entry fails, and nothing else — no other track, no browse, no search,
no path — is reachable through the connection. Before answering, the owner
checks again that the path is a local file (not a [locator](../architecture/invariants.md#a-stored-track-path-may-be-a-locator-not-a-file))
and that its size and modification time are still the ones it was hashed at.
A file rewritten since — a tag edit, a replaced file — no longer is the entry
that was announced, even at the same size: the owner refuses the read with
`entry_changed`, and the host removes the entry for everyone, so no listener
ever mixes the old bytes it cached with new ones, nor plays a local copy proven
against a hash the owner's file no longer has.

**What an entry tells the others**: title, credits, album, duration, codec,
sample rate, channels, size, ReplayGain values, and a cover reduced to a small
JPEG. Never a path, a folder, a track id or a file name.

**The file crosses whole, its tags included.** What the owner sends is the
original bytes, so whatever is embedded in them travels too: the full-size
cover, embedded lyrics, comments, identifiers, an encoder's or a ripper's
notes. The listener's player shows only what the entry announced, but the bytes
are on the listener's machine for the length of the session. Stripping the tags
would mean serving a rewritten file whose offsets no longer match the
original's, and every ranged read translated between the two; that is not
done. The add dialog says it in one line (_The whole file is shared, including
what its tags contain_), and the owner decides what to add knowing it.

**Rights.** The host can remove any entry, reorder, skip, and remove a
participant; a guest can add, and remove what they added. Whether guests may
skip or control the transport is a setting of the session, off by default
([decision 6](#decisions-taken)).

**Nothing secret reaches the log** ([invariant](../architecture/invariants.md#no-secret-reaches-the-log)).
The code, the tokens and the invitation link are never logged, and neither is a
participant's display name or a track's title: a line names a participant by a
short id and an entry by its `wse_` id. Errors cross to the interface as
`AppError::shown` with a `ShownKind`
([invariant](../architecture/invariants.md#an-error-shown-to-the-user-carries-a-kind)).

**The webview's CSP does not change.** Everything crosses in the backend: the
webview `invoke`s commands and receives `wavesync:*` events, and a cover is handed
to it as a `data:` URL or a file in the cache read through the asset protocol,
both already allowed. No `connect-src`, no `media-src` source is added
([invariant](../architecture/invariants.md#the-webview-runs-under-a-content-security-policy)).

**Offline mode stops it.** The [invariant](../architecture/invariants.md#process-wide-offline-mode)
is that every outbound path checks `offline::is_offline()`, and a guest's
connection and reads are outbound. DLNA and MPD do not consult it because they
only answer; a session also connects out. So with offline mode on, _Start_ and
_Join_ are disabled with the reason, and turning it on during a session ends it
([decision 8](#decisions-taken)).

**Platforms.**

- **Windows.** The first _Start a session_ makes the firewall ask, as DLNA and
  MPD do. On a network Windows classes as _Public_, the default answer blocks
  inbound connections and guests time out with no error on the host's side,
  which cannot see a connection the firewall dropped. So the host's panel shows
  the hint (_Nobody can join? Check that this network is private_) whenever the
  session has had no guest for a minute.
- **Linux, Flatpak.** `--share=network` is already granted for DLNA and MPD and
  covers a TCP listener and multicast. The mDNS advertiser is the app's own
  (a pure-Rust responder on UDP 5353 with address reuse, as SSDP coexists with
  other UPnP services), not Avahi over D-Bus, so no `--system-talk-name` is
  added to the manifest. Measured in lot 0 on Fedora with Avahi running: both
  answer on UDP 5353, `avahi-browse` lists the advertisement on IPv4 and
  IPv6, and a guest of this build finds it and joins (`lan_probe`).
- **macOS.** `NSLocalNetworkUsageDescription` already exists for DLNA and MPD
  and gets a sentence for sessions in lot 2, when the app itself starts
  advertising. The responder sends and receives multicast on its own sockets
  rather than through the system's Bonjour API, which is what
  `NSBonjourServices` declares service types for; the prompt is checked on the
  Mac with the app in lot 2, since a process started over SSH does not stand
  for the app in the system's privacy settings.

## Decision 6 — what can be shared

| Source                                  | In a session                                                                                                                                                                                                                                                                                             |
| --------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A library track on a local disk         | **Yes.** The case the feature is for.                                                                                                                                                                                                                                                                    |
| Multichannel (5.1, 7.1)                 | **Yes.** The original crosses; each listener folds it to their own speakers through `ChannelLayout`, as for a local file.                                                                                                                                                                                |
| Hi-res PCM                              | **Yes**, at its bitrate.                                                                                                                                                                                                                                                                                 |
| DSD (`.dsf`, `.dff`)                    | **Not at first.** A stream opened as a `MediaSource` does not reach the DSD pipeline today, and DSD256 is ≈ 23 Mbit/s per listener. Refused with a reason when added; revisited after measuring in lot 3.                                                                                                |
| A track on a network share (`wfnet://`) | **Not at first.** It would cross twice (share → owner → host → listener) and the owner's reader would serve two consumers. Possible later; refused with a reason.                                                                                                                                        |
| A WaveFlow Server track                 | **No.** Its bytes are the server's, under the owner's account and its tickets; serving them to people the server does not know is not the owner's to decide.                                                                                                                                             |
| A file played without importing it      | **No.** Only library tracks can be added; such a file can be imported first.                                                                                                                                                                                                                             |
| Web Radio                               | **No.** Endless, with no file to read by range. Each participant can tune the same station themselves.                                                                                                                                                                                                   |
| Podcast episodes                        | **No.** An episode is not a track ([RFC-009 Decision 2](RFC-009-podcasts.md#decision-2--an-episode-is-not-a-track)), and its address must never leave the machine ([invariant](../architecture/invariants.md#a-podcast-address-reaches-no-log-and-no-archive)).                                          |
| Lyrics, Canvas, music videos            | **Not carried separately.** A listener's own lyrics providers look the track up by its metadata as for any track they play; a sidecar `.lrc`, a Canvas or a music video does not cross. Lyrics embedded in the file's tags do, with the rest of the file ([above](#decision-5--admission-and-security)). |

**History, statistics, scrobbling.** A guest-owned track plays under a negative
id in a detached session and leaves no trace, like a remote or an external
file. The owner's own tracks, heard in the session, count in the owner's
history and statistics and are scrobbled by the owner, who listened to their
own track; nothing anybody else owns ever does, on anybody's machine
([decision 9](#decisions-taken)).

**Caps.** At most 8 participants and 500 entries in the queue, and one file at
most 2 GiB, so the host's upload and every cache stay bounded. A refusal names
the cap.

## Decision 7 — the interface

Built in the skin's layout (`skin.layout`, never a skin id), checked in Fluid
and in a classic skin.

- **Entry point.** _WaveSync…_ in the player bar's "⋯" overflow menu, as
  the [invariant](../architecture/invariants.md#adding-a-new-player-bar-action)
  asks for a new player-bar action, opening a dialog with two choices: _Start_
  (session name, default rights, approval on) and _Join_ (the sessions mDNS
  finds, a field for the code, _Paste an invitation_). Both dialogs use
  `useModalA11y`.
- **The WaveSync panel.** A right panel, a flex sibling mutually exclusive with
  the queue, lyrics and now-playing panels through `PlayerContext`, as they are
  with each other. It shows:
  - the participants, each with initials and a colour, the host marked, and a
    state: _listening_, _waiting for the stream_, _not following_, _away_;
  - the queue, each entry with who added it and its state: _playing_, _ready_,
    _loading_, _owner away — will be skipped_, _cannot be shared_ (and why);
  - the code and _Copy invitation_ for the host, and the admission requests;
  - _Leave_ (_End the session_ for the host).
- **Adding.** _Add to WaveSync_ in the context menu of a track, an album,
  a playlist and a selection, next to _Add to queue_, present only during a
  session. _Add to queue_ keeps meaning the user's own queue.
- **The user's own queue is parked, not lost.** Joining or starting installs the
  group's detached session; leaving restores what the user had, as a stopped
  queue at its old position. Starting a library track by hand during a session
  asks first: _Leave the group's playback?_ — the participant stays in the
  session and can _Rejoin_.
- **Non-frontend surfaces** — media keys, tray, taskbar buttons, MPD — act
  through `player_actions`, which turns next / previous / pause into the same
  requests the panel's buttons send **only while this participant follows the
  group**; a participant who has stopped following keeps local control of what
  they play, from every surface
  ([invariant](../architecture/invariants.md#non-frontend-control-surfaces-go-through-player_actions)).
- **Copy** in all 17 locales, French first.

## Decision 8 — ordering of the loads

A WaveSync-driven load is a load like any other
([invariant](../architecture/invariants.md#every-load-command-carries-its-intent)):
the intent is claimed when the `transport` op (or the user's gesture) arrives,
before the entry is resolved, its cache looked up or its first range read; the
dispatch is claimed under `lock_publish` before the cursor moves; and the session
is installed through `DetachedSession::set`, undone through `clear_if` /
`restore_if` if the load is superseded or fails. A user's pick on a guest during
a session therefore wins over a `transport` op that arrives while it is being
prepared, by the same rule that orders any two local gestures. An output
rebuild puts back the WaveSync entry from `last_load`, as for every detached origin.

## Lot 4 — a guest's track in the host's queue

A guest adds to the shared queue with its ordinary gestures: _Add to queue_
and _Play next_, on a track, a selection, an album or a playlist. There is no
menu entry of its own. What follows is how the track gets played.

**Where it lives: beside the host's queue, not in it.** The host's play queue
is its `queue_item` table, whose rows name tracks of the host's library. A
guest's track is not one, and making room for it there would take a
migration and a placeholder row that every other reader of the queue would
then have to recognise. So the host keeps the guests' tracks in memory, each
placed after a row of its queue (`after_row`), and the mirror publishes the
queue with them in their place. _Add to queue_ places a track after the last
row; _Play next_, right after what plays (after the guest's track that plays,
if one does). A track whose row disappears (the host removed it, replaced the
queue with an album, or jumped past it) plays next: a guest's contribution is
never lost to a gesture of the host's.

**The turns.** The end of a track, _Next_ and _Previous_ (from any surface:
the player bar, the media keys, MPD, a guest's control the session allows) ask
first whether a guest's track comes now. While one plays, the library cursor
stays on the row it follows, so the library moves on from there afterwards.
The decoder is never offered the row after it for a gapless start: a guest's
track starts after the track before it ends.

**The bytes go from their owner to the host, and from the host to the
others**, over the connections the session already has (the ranged-read
frames of [Decision 3](#decision-3--the-audio-crosses-as-the-original-file-through-the-host)
run both ways: the host asks the owner, the owner answers). The host's player
reads the track like any other WaveSync entry, through the same locator,
which the host routes to the owner's connection. The other guests read it
from the host as they read the host's own tracks, and the host relays each
range to the owner, within the same budget of reads in flight. The owner
plays its own file and reads nothing over the network. Nothing is copied to
disk on the host or the other guests: there is no session cache to delete.

**Rights**: decision 6 unchanged. A guest takes out its own tracks, the host
any guest's; the host's own rows are removed from its queue as ever.

**When the owner goes.** A guest whose connection drops is _away_: its tracks
stay, marked, and are skipped when their turn comes. A guest who leaves, or
whom the host removes, takes along the tracks it had still to play, since
nobody can read them any more; one already playing finishes from what the
host holds, and the queue moves on if its bytes stop coming
([decision 13](#decisions-taken)). Keeping them listed and skipped would show
tracks nobody can play; fetching them whole from a guest about to leave would
fail whenever the connection drops first.

**History** stays the owner's ([decision 9](#decisions-taken)):
a guest's track plays on the host and on the other guests as a file played
without importing it, which writes no history and scrobbles nothing. The
owner's own history of it is not written in lot 4 either.

The protocol is version 3: a guest of lot 3 does not answer the host's reads.

## Lot 5 — a guest's change of track

Measured on two instances on one PC, by CDP: the silence read from the
audio each player outputs (its spectrum frames), and the moment each
player's clock restarts on the new track, on one wall clock. _Silence of the
guest's own_ is what the guest has and the host has not; _start_ is where in
the new track the guest's clock begins; _lag_ is the guest's restart minus
the host's.

| Change (host's setting)                           | Before (lot 4 build)                                              | After (lot 5)                                                                                |
| ------------------------------------------------- | ----------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| Track ends on its own, gapless                    | **920–970 ms** of the guest's own silence, starts 12–142 ms in    | 0–250 ms (within what the content varies), starts at 0, lag −27 to +17 ms                    |
| Track ends on its own, 5 s crossfade              | **3.5–4.5 s** of the guest's own silence, then a jump to 4.1 s in | 0–2 ms, the guest fades too (starts at 3.9 s, as the host), lag −9 to +25 ms                 |
| Next                                              | ~800 ms on both (both reload), alike                              | unchanged, alike on both (lag −14 ms)                                                        |
| Into, between and out of a guest's track, gapless | the host itself reloads: ~2–4 s of silence on both                | the host changes without a reload, the guest with it: 0–120 ms of its own, lag −25 to +41 ms |
| The same, 5 s crossfade                           | the host reloads, no fade: 2–4 s of silence on both               | both fade: 0–41 ms of the guest's own, lag −2 to +42 ms                                      |

**The approach: the next entry is prepared before the one playing ends**,
the way the decoder already prepares a library track. Sending the next
entry's bytes ahead of time on its own was the other option, and is not
needed: on the LAN the stream opens in tens of milliseconds, and what took
the time was waiting for the host's anchor to move before even starting.

- **On a guest**, the decoder's request for the next track
  (`PrefetchNext`, half a second before the end, or before the fade) is
  answered with the entry the host's player goes to next, which the host
  names (with shuffle or repeat it is not always the one after in the
  queue; the one after when the host has not named it yet), read from the
  host like any entry, or from its own file when it is one of
  its tracks (`wavesync::next`). The decoder then starts it the moment the
  track ends, or fades into it, on its own clock, which is the host's within
  the drift line. A change of the queue before the end sends the new next
  entry; none clears it.
- **On the host**, the same request is answered by the session when a
  guest's track comes next, or the row after a guest's track does
  (`guests::host_prepare_next`), so that the host goes into and out of a
  guest's track without a gap or with its fade, as between its own rows.
  The hand-off is settled when the decoder reports it: the session's for a
  guest's track, the library queue's for a row.
- **While one side has changed and the other not yet** (they change within
  tens of milliseconds of each other, but the anchor takes a moment to
  arrive), the guest is left alone: the entry it plays is the one before or
  after the anchor's, and the end of the earlier one is within the
  crossfade plus 2.5 s.
- **The guest makes the host's change, not its own.** For the length of the
  session its player takes the host's transition: the gapless switch, the
  crossfade length, smart crossfade, AutoMix, and for each change what the
  host's player prepared for it (the length worked out from the tempos, the
  same-album flag, AutoMix's fade on the outgoing track's beats). The host
  publishes them (`transition_changed`, protocol version 4), and a guest's
  own settings come back when it leaves. AutoMix plays on a guest from the
  host's plan, since a guest's copy has no analysis row
  ([decision 14](#decisions-taken)).

**Covers** are not in lot 5: they are [lot 6](#lot-6--covers).

## Lot 6 — covers

A guest shows the cover of the entry playing wherever its player shows one
for a library track: the player bar, the immersive view, the mini-player,
the system's media card, and the WaveSync panel's queue for every entry. So
does the host for a guest's track it plays.

- **The owner names a cover and sends a rendition of it, never its file.**
  An entry carries `cover`, a key of 1 to 64 lowercase hex digits (the
  library's artwork hash, cut to 32), when its track has artwork; entries of
  one owner that share a key share a picture (an album's tracks). A listener
  asks for it with a `cover` frame (`04 | req | entry`, protocol version 5),
  answered by one data frame or a failure (`no cover` is new). The owner
  decodes its own artwork file (at most 32 MiB, 12 000 pixels a side) and
  sends a JPEG at most 600 pixels a side and 512 KiB; renditions are made one
  at a time and the last 24 kept in memory. Covers asked for are counted
  per connection, apart from the ranged reads (3 at once); with none free
  the answer is that the owner cannot answer now. (First counted against the
  reads' own cap, which let covers starve playback: see the review of the
  pull request below.)
- **The host relays a guest's cover** as it relays its reads: through the
  owner's connection, the bytes passed on as they came.
- **A listener takes nothing it did not make.** What arrives is hostile
  input: refused past 512 KiB or when it is not a JPEG, decoded under limits
  (2 048 pixels a side, 64 MiB of memory: a header announcing 60 000 × 60 000
  is refused before any pixel is read), then encoded again at most 600
  pixels a side. Only that second JPEG is written, under its own hash.
- **Where it is kept.** In a folder of the session's own under the cache root
  (`wavesync_covers/<session>`): never a music folder, never the library's
  artwork, no row anywhere. The folder is emptied when a session starts and
  removed when it ends; a cover is written under the session's lock, so one
  that comes after the end writes nothing. The webview reads each file through the asset
  protocol, which is given that one file (`allow_file`); the content security
  policy does not change. The system's media card gets the same file
  (through the local artwork server on Windows).
- **Which covers are asked for**: those of the entries around the one
  playing (3 before, 40 after) that this machine does not own, three at a
  time, at most 400 a session. One the owner could not send now is asked for
  again after 3 s; one it has none of, after 5 minutes. A track without a
  cover shows the usual placeholder.
- **When it shows.** A loaded entry carries its cover if it is already here;
  one that comes later is shown at once (`player:artwork-changed`, which
  changes the cover and nothing else). An entry the decoder went on to by
  itself (lot 5) is announced with its title, artists and cover, which it
  was not before this lot: the player bar kept the previous title.

## Lot 7 — resilience

Built: reconnection, the overlay option, and _Hand over hosting_ as the
maintainer decided it on 2026-12-04 (option A: the old host leaves).

- **The drop is noticed by silence too.** A socket closed is a drop at once;
  a Wi-Fi gone closes nothing, so a guest that hears nothing from the host
  for 10 s (the host answers a ping every 2 s), and a host that hears nothing
  from a guest for 20 s, take the connection for lost. On the host the guest
  is then _away_ (`connection_lost`), as before.
- **The guest comes back with what it was given** (`Host::resume`): a new
  connection to the same certificate, pinned by fingerprint with no code
  exchange (`client::reconnect`, a connection the listener admits as
  `Unverified`), whose first message is `resume` with the participant
  number, the token and the replica's `seq`. The host checks the token
  against the SHA-256 it kept, in constant time, and refuses a guest no
  longer in the session (left, removed). A session that ended no longer
  listens, so its guests find nobody and end as _connection lost_ once
  their time is over. It
  answers `resumed` (new in protocol version 6), then the ops after that
  `seq` or a snapshot when the log no longer holds them or they would not
  fit one frame, and only then tells
  everyone the guest is listening again (`reconnected`), so the guest
  applies its catch-up before the broadcast that follows it. The guest's
  older connection, if the host still holds one, is cut, and its entries are
  read through the new one: the host's port to it, suspended while it was
  away so that a read of its track already playing waits for it, is joined
  to the new connection.
- **Where the guest looks**: the address it joined at, then the host's
  other addresses the join knew (an invitation's `alt`, the advertisement's),
  then every address the session's mDNS record carrying the same fingerprint
  gives, one after the other, the one just tried last; then again after 1 s, doubling up to
  10 s, for 5 minutes in all, after which the session is lost. Offline, or
  once the session ended, it looks no more.
- **A guest removed while away** is told so when it comes back with its own
  token (the host keeps the hashes of those no longer in the session until
  it ends), and its session ends as _removed_; a token nobody was given is
  refused without saying whether that participant exists.
- **Meanwhile the guest keeps playing what it has.** Its read port is
  suspended rather than closed: a read waits for the new connection within
  its usual 15 s (one deadline for every try) and is asked again on it, so a
  drop shorter than what the read-ahead holds is not heard. A request is refused with
  `wavesync_reconnecting`, and the panel says the connection is being
  restored.
- **The overlay option** of [Decision 1](#decision-1--the-network-reach-the-lan-and-a-private-overlay-if-the-user-has-one):
  the profile setting `wavesync.allow_private_vpn`, off by default, read
  when a session starts or is joined and when the join dialog looks; the
  filter's rule (`100.64.0.0/10` only while this machine has an address
  there) was built in lot 0 and is now given the setting instead of `false`.
  The invitation link names the host's best address and up to three others
  (`alt=`), which the guest tries in turn past one that does not answer,
  not in time (a LAN address seen from another network is dropped, not
  refused), or as another machine (another certificate, no TLS), never past
  a refusal or a code not taken: multicast does not cross most overlays, so
  there the link is the way in.
- **Nothing of it is stored or logged**: the tokens are kept as hashes in
  the host's memory and dropped with the session;
  the link, the token and the addresses never reach the log.

### Hand over hosting

The question was who serves which bytes once the host is gone. The answer
taken: **the old host leaves, as it would on purpose.** The new host serves
its own tracks and relays the others' as any host does; the old host's
tracks still to come are removed with it, and the one playing ends on what
each listener already received.

- **Two steps, so a refusal changes nothing.** The host offers
  (`hand_over_offer`, one at a time, to a guest present, numbered: the
  answers and the withdrawal name the offer, and one naming an offer that
  ended is ignored); the guest has 30 s to answer. Accepting, it opens its
  own listener first (a certificate of its own, a new code; advertised only
  once it hosts, so discovery never shows it before) and answers where
  (`hand_over_ready`: fingerprint, port, up to four addresses). Declining
  (`hand_over_declined`), no answer, or the guest away or gone: the offer
  lapses (`hand_over_withdrawn` to the guest), the host stays, and its panel
  says the guest could not take over.
- **The hand-over is ops, like the rest.** `Host::hand_over` writes
  `host_changed` (the guest becomes the host, the host a guest), then the
  old host's departure as `Host::depart` writes it (its entries still to
  come removed except the one playing, then `participant_left`), and from
  then the old `Host` refuses everything: `end()` writes nothing, since the
  session goes on elsewhere. A replica applies `host_changed` like any op;
  naming the host or a stranger is refused.
- **The new host starts from its replica** (`Host::take_over`): same `seq`,
  an empty log (a guest whose `seq` it does not hold gets a snapshot), and a
  next participant number at least the old host's, so a number is never
  given twice. The old host hands it that number, the approval switch, the
  SHA-256 of every token it kept and the entry ids it saw that are no longer
  in the queue (`Host::revoked`; a session with more than 16 384 is not handed over, rather than lose one), so a revoked id stays
  revoked (`hand_over_to`), and tells the other
  guests where the new host listens (`handed_over`); those not let in yet
  are refused as _session ended_.
- **The others come back by the reconnection path**, re-pinned to the new
  fingerprint: `resume` with their token and `seq`. They are away on the
  new host until then. Their follower drops the old host's clock samples:
  an anchor's `at_ms` is in its host's clock. So the new host, before it
  lets anyone back, writes one `transport` anchoring what its own player
  does on its own clock (`Host::restart_clock`; its cursor moves to the
  entry its player went on to, nothing plays when it holds none of the
  queue): the old anchor read on the new clock would put the playback back
  where it was taken.
- **The new host's queue is the session's**: its own entries still to come
  become its library queue (replacing its own), the others' are placed
  among them, and the entry its player holds plays on as the first of them
  (from the bytes it has: the read-ahead holds a whole file under 512 MiB).
- **Protocol version 7**: the six messages above and the `host_changed` op.

What it does not do: a guest away at the hand-over does not find the new
host (the advertisement carries no session identity it could recognise
without exposing one); the history of entries already played is not
carried over.

## Review of 2026-12-03

A review of the branch found five defects, all real, fixed together.

- **Every way into a guest's own playback is refused.** The refusal sat in
  the commands of the player; an episode (local or the server's), a
  server's playlist or tracks, a jump in those queues and the files the
  system opens WaveFlow with reached the engine and replaced the host's
  track until the follower loaded it again. The refusal is now in the
  functions those surfaces share, so a new command over them inherits it.
- **What waits for a peer is bounded.** A read or a cover gives its slot of
  the read caps back once it is read, before the socket has written it, so
  the caps did not bound what waited for a peer that asks and never reads:
  each answer of up to a megabyte went into an unbounded channel. A
  connection's channel now counts the bytes waiting; past 16 MiB, or a
  message not written within 30 s, the peer is cut off, a guest becoming
  _away_ as with a dropped connection. Both sides use it, since a guest also
  serves its tracks and covers.
- **The next entry is named by its row.** The host found the entry its
  decoder goes to next by its track among the entries after the one playing:
  with repeat-one that found nothing, or the same track further on, and a
  guest then went on to the entry after. The library queue now hands over
  the queue position with the track (`queue::peek_next_at`), and the host
  names the entry at that position. A transition that names no entry now
  means the host goes to nothing the session shows (a guest prepares
  nothing); one not published yet means the host has not settled it (a
  guest takes the entry after its own).
- **A session plays at 1× and untransposed, everywhere.** A guest's own
  speed went on playing in the session, so its position left the host's
  every few seconds and the follower put it back, again and again. The
  engine now holds the speed at 1× and the transposition at none from the
  moment a guest follows or a host starts, and gives the user's back when
  the session ends; the "⋯" menu disables both, and a change from elsewhere
  is refused with a sentence. The host is held too: its anchor is the
  source's own time, and a host at another speed would drift its guests the
  same way. Not taken: publishing the host's speed with its anchor, which
  would need every guest's stretcher to follow it and a protocol change.
  A DoP track, which pins 1× of its own, used to put back at its end the
  speed it had found, past the session's hold, so a host that started a
  session during one played the next track at its own speed; it now puts
  back the speed due when it ends.
- **A refused Play leaves no spinner.** From a stopped player, Play showed
  the loading state before asking; a refusal (a guest's control the host
  turned down) left it there, since no engine event came to clear it. The
  bar now goes back to the state the engine last reported.

## Review of the pull request (2026-12-04)

- **Covers no longer take the room of playback reads.** Three covers in
  flight, the read-ahead and a seek's read made five reads against a cap of
  four, and the refused read failed the track. Covers now have their own
  count per connection, on the host and on a guest, and a read refused for
  want of room is asked again for up to 3 s before it fails.
- **Connections not let in are bounded.** The listener's handshake slot ends
  with the code exchange; after it, a connection now has 10 s to send its
  `join`, and a session holds at most 4 connections not let in yet (still to
  send it, or awaiting approval). A fifth is told the session is full.
- **Leaving stops what the decoder went on to.** Right after a gapless or
  faded change the decoder plays the entry it was handed while the follower
  still names the one before; leaving now stops any track the session handed
  the decoder, not only the one it loaded.
- **A late tick does not put the host's transition back.** The follower
  applied the host's way of changing tracks off the session's lock, so a tick
  on its way when the session ended set it again after `stop` released it.
  It is now applied under the lock and for that session only, like the
  speed's hold. The next entry handed after the lock is keyed to the entry
  playing, so a late one finds nothing to follow.
- **Every seek of a guest goes to the host.** MPD's `seek`, `seekid` and
  `seekcur` and the system media card's position called the engine directly
  and moved only the guest, which the follower then put back; they now go
  through `player_actions::seek`, as the player's own seek does.
- **A file changed to the same size is not served.** The served file's
  modification time is kept with its size when it is announced, and a read
  of a file whose time changed is refused as `changed`.
- **Not changed: the code exchange's curve arithmetic.** The advisory on
  `curve25519-dalek` 4.1.3 concerns its AVX-512 backend, which that version
  compiles only under a nightly compiler; every build of WaveFlow uses the
  pinned stable one (`rust-toolchain.toml`, CI, releases, the Flatpak's
  stable SDK extension), which uses the AVX2 backend the advisory names
  unaffected. The fixed `curve25519-dalek` 5.1 is reachable only through a
  pre-release of `spake2`.

## Lots

Each lot ships on its own branch, is tested before the next starts, and does not
change what an earlier lot decided. Machines: this PC (Windows), the Fedora
laptop and the Mac. Rust tests of the app crate run on the Fedora through the
test script, since that crate's test binary does not start on Windows. Two
participants on one machine are two sandboxes with two identifiers and two
ports, which the address filter allows on loopback.

| Lot | Content                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Testable on two machines                                                                                                                                                                                                                                                                                                             |
| --- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 0   | **The shared LAN listener** (RFC-008 stage 2's foundation, built once), as `waveflow_core::lan` behind the core's `lan` feature, so its tests run on Windows too: TLS 1.3 with a generated certificate, the private-address filter, the mDNS advertiser and browser, token minting and hashing, the code exchange (SPAKE2 bound to the TLS exporter, host confirming first) with its per-address wait, and the `lan_probe` example that runs it between two machines without the app.              | Rust tests (filter, tokens, certificate). PC ↔ Fedora: the Fedora's browser finds the PC's advertisement and completes a TLS handshake against the pinned fingerprint, with Avahi running; a scripted impostor announcing the same session never receives a guest's confirmation. Mac: the local-network prompt and the mDNS browse. |
| 1   | **The protocol, pure**: `waveflow_core::wavesync` — the ops, the log and its replay, the snapshot, the rights, the request/answer pairs, the ranged-read frames. No network, no UI.                                                                                                                                                                                                                                                                                                                | Rust tests only: replay from any `seq`, snapshot after trimming, refusals by right, entry revocation.                                                                                                                                                                                                                                |
| 2   | **Sessions** (built): start / join / approve / leave, the panel, offline mode, caps, refusals by source. Its separate queue, fed by _Add to WaveSync_, was replaced by lot 3 ([revision of 2026-11-29](#revision-of-2026-11-29--one-playback-the-hosts)).                                                                                                                                                                                                                                          | Two sandboxes on the PC, then PC ↔ Fedora: wrong codes from one address are slowed down and announced on the host; removal, refusal, offline mode, a new code.                                                                                                                                                                       |
| 3   | **The host's playback, heard by everyone** (built): the host's play queue mirrored as the session's (`mirror` / `transport`), the host serving its files by range over the session's connection, the guest streaming them with a read-ahead and following the host's anchor (level 1), the guest's own playback stepping aside and coming back when it leaves, the guests' controls through the host behind _Everyone controls the playback_.                                                      | Two sandboxes on the PC, by CDP: the host starts a track and the guest plays the same entry with its position advancing within the drift line; the host adds to its queue and the guest's panel shows it; the guest's own Play on a track is refused; a pause and a seek on the host move the guest. Then PC ↔ Fedora by hand.       |
| 4   | **Guests' tracks in the shared queue** (built): a guest's _Add to queue_ and _Play next_ go into the host's play queue as entries the host reads from their owner and relays ([the path](#lot-4--a-guests-track-in-the-hosts-queue)), _owner away_, removal by the owner or the host. No session cache: nothing is written to disk.                                                                                                                                                                | PC ↔ Fedora: a track only the Fedora owns, added by the Fedora, plays on both, seek included; pull the Fedora's cable and the entry turns _owner away_; end the session and the cache directory is empty.                                                                                                                            |
| 5   | **A guest's change of track** (built): the next entry prepared on each guest before the one playing ends, the host going into and out of a guest's track the same way, the host's transition (gapless, crossfade, smart crossfade, AutoMix) published and taken by the guests ([the approach](#lot-5--a-guests-change-of-track)). Moved to a later lot: gapless for the other detached sessions (remote queue, external files) and playing a listener's own identical file by `(size, full_hash)`. | Two sandboxes on the PC, by CDP, the guest's silence measured before and after at each kind of change ([the measures](#lot-5--a-guests-change-of-track)); then PC ↔ Fedora by ear: a gapless album, the host's crossfade, a guest's tracks in and out.                                                                               |
| 6   | **Covers** (built): an entry names its cover, its owner sends a small rendition on the session's connection, the host relays a guest's, each listener checks and re-encodes it and keeps it for the session in a folder of its own; the player bar, the immersive view, the mini-player, the media card and the panel show it ([the path](#lot-6--covers)).                                                                                                                                        | Three sandboxes on the PC, by CDP with screenshots, in Fluid and in Studio: the host's cover and another guest's on a guest's player bar and panel; a track without a cover shows the placeholder.                                                                                                                                   |
| 7   | **Resilience**: reconnection by `seq` after a dropped Wi-Fi, an explicit _Hand over hosting_ before leaving, the overlay option of Decision 1 with invitation links.                                                                                                                                                                                                                                                                                                                               | PC ↔ Fedora: the Fedora's Wi-Fi off and on, it resumes without rejoining; the PC hands hosting to the Fedora and playback continues. Over a private overlay if the maintainer has one.                                                                                                                                               |
| 8   | _(only if wanted)_ **Level 2**: scheduled starts, per-device latency offset, drift corrected by speed.                                                                                                                                                                                                                                                                                                                                                                                             | PC and Fedora in one room, by ear and by a microphone recording of both.                                                                                                                                                                                                                                                             |

Lots 0 and 1 have no user-visible effect and can run in parallel. Lot 2 was
the first one the maintainer tested by hand; lot 3 is the first where the
guests hear the host.

## Out of scope

- **Listening across the Internet without the user's own private network**
  ([Decision 1](#decision-1--the-network-reach-the-lan-and-a-private-overlay-if-the-user-has-one));
  a server RFC if it is ever wanted.
- **The Android app** as a participant. The protocol lives in the core so that
  it can join later; RFC-008's listener is the same, so a phone that can pair
  could also join. Not designed here.
- **A browser joining by link.** The webview-free design would need an HTTP
  front of its own; a separate card.
- **Persistent sessions** (a weekly session that remembers who was in it).
- **Video, Canvas, lyrics and covers in high resolution** crossing.
- **Voting** on what plays next.

## Decisions taken

Taken by the maintainer on 2026-11-27. Each follows this draft's
recommendation except the name.

1. **Name**: **WaveSync**, kept as it is in every locale; module `wavesync`.
2. **Reach**: the LAN and a private overlay (option B of [Decision 1](#decision-1--the-network-reach-the-lan-and-a-private-overlay-if-the-user-has-one)),
   with the address rules of its table. Listening across the Internet without
   such an overlay would be a server RFC.
3. **Synchronisation**: follow the host (level 1); level 0 as a participant's
   fallback; level 2 later, unpromised.
4. **Admission**: the code and the host's approval; approval is on by default
   and can be turned off per session.
5. **When the host leaves**: the session ends; an explicit _Hand over hosting_
   comes in lot 7 (built: the old host leaves, decided 2026-12-04). No
   automatic hand-over.
6. **Guests' rights**: add, and remove what they added; a per-session switch
   _Everyone controls playback_, off by default, for skip, pause and seek;
   reordering and removing others' entries stay the host's.
7. **Access**: the _WaveSync…_ entry is always present in the "⋯" menu; no
   switch in Settings turns the feature on.
8. **Offline mode** stops WaveSync.
9. **History, statistics and scrobbles**: only for the track's owner, on the
   owner's machine.
10. **Formats**: original files only; DSD and tracks on network shares refused
    at first.
11. **The LAN listener is built once**, in lot 0, for RFC-008 and this RFC.
12. **One playback, the host's** (2026-11-29, after the first test of lot 2):
    the host's play queue is the session's, fed by its ordinary gestures;
    everyone hears what the host plays, streamed by the host and placed on its
    position; a guest plays nothing of its own during a session, and its
    controls go through the host behind the switch of decision 6; a guest gets
    back its own queue and track when it leaves. Guests' own tracks in the
    queue come in lot 4. [The revision](#revision-of-2026-11-29--one-playback-the-hosts)
    says what changed.
13. **A guest who leaves takes its tracks along** (2026-12-03, after lot 4):
    when a guest leaves the session, or the host removes it, the tracks it
    added and that have not played yet leave the queue with it; one already
    playing finishes. A guest whose connection drops keeps its tracks in the
    queue, marked _away_ and skipped until it is back.
14. **A guest changes tracks as the host does** (2026-12-03, after lot 5):
    during the host's crossfade or AutoMix, a guest makes the same change at
    the same moment: the same fade, the same length, on the same beats. Its
    own crossfade settings are set aside for the length of the session and
    come back when it leaves. Not taken: each guest keeping its own settings
    (its tracks would change at another moment, then be put back on the
    host's position by a seek), or guests always changing without a fade
    (they would skip what the host fades through).
