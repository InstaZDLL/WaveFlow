# WaveSync

Several WaveFlow apps on one network listen together, without a server: one
hosts, the others join, and everybody hears what the host plays. The design
and its decisions are [RFC-010](../rfcs/RFC-010-wavesync.md); this page says
what is built.

**Lots 3 to 6 (this build): one playback, the host's, fed by everyone.**
The host's own play queue is the session's queue, and everyone's ordinary
gestures feed it: the host's as ever, a guest's _Add to queue_ and _Play
next_ too. Everyone hears what the host plays, streamed and placed on the
host's position, and the change from one track to the next sounds on a
guest as it does on the host, with its cover; a guest's own playback steps aside for the
length of the session ([the revision](../rfcs/RFC-010-wavesync.md#revision-of-2026-11-29--one-playback-the-hosts)
says why the model changed after lot 2).

## Where it lives

| Part                                         | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `waveflow_core::wavesync`                    | The protocol, pure: the host as the only writer (`Host`, `Host::mirror`), the replica each guest holds (`Replica`), the ops and their log, the snapshot, the rights, the control messages and the ranged-read frames, the covers' renditions and their checks (`cover`), the clock.                                                                                                                                                                                                                                                                                                                     |
| `waveflow_core::lan` (feature `lan`)         | The LAN listener shared with RFC-008's phone link: the address filter, TLS with a certificate made on the machine, the code exchange, the tokens, mDNS.                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `crates/app/src/wavesync/`                   | The app's half: hosting (`host.rs`), the host's queue mirrored (`mirror.rs`), joining (`guest.rs`), following the host (`follow.rs`), the host's file read by range (`stream.rs`), the guests' tracks in the host's queue (`guests.rs`, `entries.rs`), a guest's next entry and the host's transition (`next.rs`), the entries' covers (`covers.rs`), handing the session to a guest (`handover.rs`) and what plays told to the player bar and the media card (`announce.rs`), the transport during a session (`control.rs`), what waits for a connection's socket (`outbox.rs`), the view (`view.rs`). |
| `commands/wavesync.rs`                       | Thin commands; the view is also pushed as `wavesync:changed` after every change, and a guest's refused control as `wavesync:notice`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `src/components/wavesync/`, `useWaveSync.ts` | The dialog, the panel, the notice; one subscription shared by every component.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |

## Starting and joining

The entry is always in the player bar's **⋯** menu (_WaveSync: listen
together…_). With no session it opens the dialog; with one it opens the
**WaveSync** panel, a right panel like the queue (a fourth tab in the Fluid
skin's side panel while a session runs).

- **Start a session.** A session name, the name the others see, and _Ask me
  before letting someone in_ (on by default). Starting makes a certificate,
  opens the listener on a port the system picks, on every IPv4 interface and
  IPv6 where the system has it, draws a code, and advertises the session over
  mDNS as `_wavesync._tcp` (TXT: protocol, certificate fingerprint, session
  name, host name; nothing about the library). Nothing listens before this,
  and everything stops when the session ends.
- **Join a session.** The dialog lists the sessions mDNS finds for 2.5 s
  (_Look again_ repeats it), or takes an address with its port
  (`192.168.1.20:43399`) or an invitation link
  (`wavesync://192.168.1.20:43399/?fp=<fingerprint>&code=<CODE>&alt=<address:port>`),
  which the host's panel copies. The link names the host's best address
  first and up to three others (`alt=`, a VPN's among them when the switch
  below lets it in), which the guest tries in turn when the first is not
  the host's answer: nothing answers there, or not in 20 s (a LAN address
  seen from another network is dropped, not refused), or another machine
  does (another certificate, no TLS); never after the host refused or did
  not take the code, nor once offline mode is on (the join then says so).
  When none answers, the first failure that says more than silence is the
  one shown. Multicast does not cross most overlays, so over one the link is
  the way in. Only IP literals: a host name would be a DNS lookup nobody
  asked for. A host advertises every address it has, a VPN's and a
  virtual adapter's included; discovery keeps the one on the subnet of the
  guest's best interface, in the order DLNA ranks interfaces (measured: a
  host with a Hyper-V adapter at `10.0.2.1` and its Ethernet at
  `192.168.50.21` is joined at the latter). The guest types the code shown on
  the host's screen, read without case, dashes and spaces ignored.

Joining runs [the exchange](../architecture/crates.md): the code is never
sent, the host proves it first, a wrong code makes that address wait a
doubling delay, and the host's panel counts wrong codes. Then the host
approves (or turns away) the request, unless approval is off; the guest's
panel says it is waiting until then. A connection that proved the code has
10 s to say who it is, and a session holds at most 4 connections not let in
yet (those still to say it and those awaiting approval): a fifth is told the
session is full. The listener's own cap ends with the code, so this one is
what bounds the sockets and the approval panel someone who knows the code
can take.

### Private VPN addresses

_WaveSync: allow private VPN addresses_ (Settings → Integrations →
Connectivity, off by default, `wavesync.allow_private_vpn` in
`profile_setting`) lets the address filter accept `100.64.0.0/10`, the
range a mesh VPN such as Tailscale hands out, but only while this machine
has an address of its own in that range (`PeerFilter::for_this_machine`,
which tests for an address in the block, not for a VPN): the same block is a
mobile carrier's NAT, the address space of its other
customers, and the switch says so. It is read when a session starts or is
joined, and when the join dialog looks for sessions: a change applies to
the next session. A host with it on also names its VPN address in the
invitation link; one with it off leaves that address out.

## When the connection drops

A guest's connection can drop without a word (a Wi-Fi gone, a laptop
asleep): the host answers a ping every 2 s, so a guest that hears nothing
for 10 s takes the connection for lost, and a host that hears nothing from
a guest for 20 s does the same. On the host the guest is then _away_: its
entries stay in the queue marked _owner away_ and are skipped when reached.

The guest comes back by itself, with no code and no approval:

- **It presents what it was given.** The 32-byte token of its `welcome`,
  its participant number and the `seq` its replica stands at, in a
  `resume` on a new connection to the same certificate (`client::reconnect`,
  pinned by fingerprint, no code exchange). The host compares the token's
  SHA-256 in constant time; a guest that left or was removed while away is
  refused and its session ends with that reason (the host keeps the hashes
  of guests no longer in the session for that, until it ends). A token
  nobody was given is refused without saying whether the participant
  exists. A session the host ended meanwhile no longer listens: the guest
  finds nobody and, once its time to come back is over, ends as
  _connection lost_.
- **The host replays, or resets.** It answers `resumed`, then the ops after
  that `seq`, or a snapshot when they are no longer in its log (it keeps the
  last 512) or would not fit one frame, then tells everyone the guest is
  listening again: its entries play again, and the host reads them through
  the new connection. Any older connection of the same guest is cut first.
  While the guest is away, the host's port to it is kept, suspended: a read
  of its track already playing waits for it (within the read's 15 s), and
  the same port, joined to the new connection, answers it; nothing else is
  asked of a guest away (its covers wait for it to come back).
- **Where it looks.** The address it joined at first, then the host's other
  addresses the join knew (an invitation's `alt`, which is all there is over
  a VPN that multicast does not cross); when none answers, it looks again
  over mDNS for a session with the same fingerprint
  (the host's address may have changed with the network) and tries each
  address it advertises in turn, the one that just failed last. It tries
  again after 1 s, then twice as long each time up to 10 s, for 5 minutes in
  all; then the session is lost (_connection lost_). It does not look while
  offline.
- **What plays meanwhile.** The guest's panel says it is reconnecting and
  that what was already received goes on playing. A read of the host's file
  waits for the new connection (within its usual 15 s, however many tries)
  instead of failing the track, and a request (a control, an addition) is refused with a sentence
  (`wavesync_reconnecting`). Once back, the follower takes the host's anchor
  again, as after a seek.

Nothing of this is stored: the tokens live in the host's memory, a hash
each, and die with the session; neither they, nor the link, nor an address
reach the log.

## Handing the session over

The host can hand the session to a guest and leave, instead of ending it
for everyone. The old host leaves as it would on purpose; the new one goes
on from its replica.

- **Offered, then accepted.** The host's _Hand hosting to X_ on a guest's
  line asks once more (_Hand the session to X? You will leave it._), then
  offers it (`hand_over_offer`). One offer at a time, to a guest that is
  not away, each with its number, which every answer and withdrawal names:
  an answer to an offer that ended is ignored. The guest's panel asks _X
  asks you to host the session_, with Accept and Decline, for 30 s.
- **Accepted, the guest gets ready first.** It opens a listener of its own,
  as a host starting a session does (a certificate made for it, a new code;
  advertised over mDNS only once it hosts the session), and tells the host
  where it listens
  (`hand_over_ready`: the fingerprint, the port, at most four private
  addresses). Offline, or with no address a guest could reach, it declines.
- **The host hands it over and leaves.** It sends everyone the session's
  last ops (`host_changed`: the guest becomes the host and the host a
  guest; then the old host's departure: its tracks still to come removed,
  then `participant_left`), hands the new host the next participant number,
  the approval switch, the hashes of the tokens it kept and the entry ids
  no longer in the queue, which are never taken again (`hand_over_to`),
  tells every other guest where the new host listens
  (`handed_over`) and refuses those not let in yet. Its own session ends
  (_You handed the session over and left it_); its player and its queue
  stay as they were, now its own again.
- **The new host goes on from its replica** (`Host::take_over`): the same
  `seq`, so the others' catch-up is the ops after theirs. It refuses more
  revoked ids than a host sends (16,384), rather than keep a part of them,
  and never gives a participant number twice, nor past the last one. Its play queue
  becomes the session's: its own tracks still to come are written as its
  library queue (what was there is replaced), the other guests' tracks are
  placed among them as on any host (the others coming back wait until
  this is done), and the track its player holds goes on
  as the first of them, from what it has already received (a whole file
  when it is under 512 MiB). Before any guest is let back in, it anchors
  what its player does on its own clock (`Host::restart_clock`, one
  `transport` op that each guest finds first in what it missed): the
  anchor the old host left counts on the old host's clock, and read on the
  new one it would put everyone back where it was taken. A player that
  holds nothing of the queue anchors nothing playing until the mirror's
  first look.
- **The other guests come back** as after a dropped connection: pinned to
  the new certificate, at the addresses `handed_over` gave, with their own
  token and their `seq` (`resume`). Until then they are _away_ on the new
  host and their tracks are skipped. Their follower forgets the old host's
  clock samples.
- **Declined, unanswered for 30 s, or the guest gone** (away, left, its
  connection lost) before it was ready: nothing changes, and the host's
  panel says _X could not take over the session_ until it is dismissed. An
  answer that comes after the offer was withdrawn is told so
  (`wavesync_hand_over_ended`), and the listener it opened is closed.

## One playback, the host's

### The host's queue is the session's

A task per hosted session (`mirror.rs`) reads the host's play queue and its
player and hands them to `Host::mirror`, which sends the difference as one op:
`mirror` (the queue, its cursor and the anchor at once) when the queue
changed or the playback went back, `transport` when only the playback moved
forward, nothing otherwise. So the host does nothing special: playing a
track, an album or a playlist, _Add to queue_, _Play next_, a reorder, a
skip, a seek or a pause all reach the guests.

- The queue is read again on `player:queue-changed` and
  `player:track-changed`, when the track under the player changes, and every
  3 s anyway. The session shows a window of it: the 10 tracks played last,
  what plays, and the 490 that follow (500 in all, the protocol's cap): a longer queue shows its first 490 upcoming tracks.
- The player is read from the engine's atomics four times a second. A new
  anchor goes out when the track or the play / pause state changes, or when
  the position the guests predict from the last anchor is more than 250 ms
  off (a seek, a stall, the drift of two clocks). Loading counts as playing,
  so the guests open the track while the host does.
- An entry is one queue row and keeps its id while the row stays, so a read
  in progress carries on through a reorder.
- What plays on the host but is not under its queue's cursor (a radio
  station, a podcast episode, a file opened from the system) plays nothing
  for the guests.

### The guests hear it

A guest follows the host (`follow.rs`, level 1 of RFC-010 decision 4):

- **The clock.** A ping every 2 s; the host's clock is estimated from the
  fastest half of the last 12 round trips (`clock::estimate_offset`).
- **The decision.** Five times a second, `clock::follow` compares the
  guest's player with the anchor read on the host's clock: load the host's
  track at the host's position, seek (past 400 ms of drift), pause, resume,
  stop, or leave it alone. After a load or a seek the player is left 1.5 s
  to settle; a load that did not start is tried again after 3 s.
- **The bytes.** The track is the host's file, read by range over the
  session's connection (binary frames, at most 1 MiB each), through the
  locator `wfnet://wavesync/<entry>-<size>.<ext>`: the share opener
  (`netlib::media::open`) hands that source to `wavesync::stream`. A
  read-ahead pulls the file in 512 KiB blocks while a second reader serves
  the seeks; a file past 512 MiB is read by range only. A read waits at most
  15 s; when a command replaces what plays, one that has waited a second
  is let go at once and one still in time as soon as it has (`release_stalled_reads`,
  beside a share's), the session's port staying open. The read-ahead's
  transfer let go, it falls back to the second reader, whose read is let go
  in turn once it stalls, until the owner answers again; and every read fails
  at once when the session ends. The host serves only an entry the cursor
  has not passed, from the file it announced (same size and same
  modification time, or `changed`: a tag edit that keeps the size is
  another file, which the mirror then lists as a new entry once it has
  described it again). A file is known by its size and its modification
  time only: one rewritten with both kept is taken for the same file.
  Served off the session's lock. An owner allows 4 reads of
  a guest's at once (16 in all); past them the read is refused and asked
  again for up to 3 s (not once a command let the reads go), and covers are counted apart (3 at once), so they
  never take the room playback reads need.
- **What it plays as.** A file played without importing it (negative id,
  `DetachedOrigin::File`): no history, no statistics and no scrobble on the
  guest (decision 9), and its end advances nothing; the host's next anchor
  does. The player bar shows the title and the credits the host sent, and
  the entry's cover once it has come ([Covers](#covers)). An entry's text
  is cut to fit one text frame with the whole queue: the credits are kept
  in order while they fit, and a first credit longer than all their room is
  cut to it rather than dropped.

A track on a network share, or in DSD, is listed in the panel with _Not
streamed to the others yet_, and the guests hear nothing while it plays
(decision 10).

### A guest plays nothing of its own

When the host lets a guest in, the guest's resume point is written, its own
playback stops, and any detached queue it had (a server's queue, files,
episodes) is cleared. Its library queue is not touched. Then, until it
leaves:

- **Its controls go through the host** (`control.rs`). Play, pause, seek,
  next and previous, from the player bar, the media keys, the tray, the
  taskbar buttons, the system's media card (its position too) or MPD (its
  `seek`, `seekid` and `seekcur` too, all through `player_actions::seek`),
  become requests to the host, which carries them
  out with its own player only when _Everyone controls the playback_ is on
  (the host's panel; off by default, decision 6). Otherwise the host refuses
  and the guest's notice says so.
- **Starting its own playback is refused** with a sentence: a track, an
  album or a playlist, a jump in its queue, a station, a file, an episode,
  a server's playlist or tracks, the files the system opens WaveFlow with.
  The refusal is in the functions those surfaces share
  (`external_playback`, `podcast::playback`, `podcast::server`,
  `remote::playback`), not in each command, so that no way in skips it.
- **Adding feeds the shared queue** (_Add to queue_, _Play next_, on a
  track, a selection, an album or a playlist): see below. Its own queue is
  not touched.

When it leaves (or the session ends), the host's track stops and the player
bar shows the guest's own current track again; Play resumes it where it
stopped.

### A guest's tracks in the shared queue

The path and its reasons are in [RFC-010](../rfcs/RFC-010-wavesync.md#lot-4--a-guests-track-in-the-hosts-queue).

- **Adding.** On a guest, _Add to queue_ and _Play next_ build entries from
  the library rows (as lot 2 did: a track on a network share, DSD, over
  2 GiB or whose file is gone is skipped, and the notice counts it) and ask
  the host for them. The host admits them (`Host::admit_entries`: cleaned,
  refused by source, their ids never taken before) and places them after a
  row of its queue (`guests.rs`): the last row for _Add to queue_, the row
  that plays for _Play next_ (after the guest's track that plays, if one
  does). The notice says how many went in.
- **Placed, not stored.** The guests' tracks live in the host's memory, not
  in its `queue_item` table (whose rows are library tracks). The mirror
  publishes the queue with them in their place, each with its owner. A
  track whose row goes away (the host removed it, started an album, jumped
  past it) plays next.
- **Their turn.** The end of a track, Next and Previous, from any surface,
  ask `wavesync::host_turn` first. While a guest's track plays, the library
  cursor stays on the row it follows; when it ends, the library moves on
  from there. The decoder is not offered the following row for a gapless
  start while a guest's track comes next (`next_is_a_guests`, read by
  `audio::next_track`). A guest's track whose bytes stop coming (its owner
  gone) is left after 4 s and the queue moves on.
- **The bytes.** The host's player reads a guest's track through the same
  locator as any entry, routed to its owner's connection: the host sends
  the owner ranged-read frames, the owner answers from its file (at most 8
  reads at once, the file it announced or `changed`). The other guests read
  it from the host, which relays each range to the owner within the same
  budget of reads in flight. The owner plays its own file. Nothing is
  written to disk anywhere.
- **Played as.** On the host and the other guests, a guest's track plays as
  a file played without importing it: no history, no statistics, no
  scrobble. The owner's own history of it is not written yet either.
- **Taking out.** The trash button: a guest's on its own tracks, the host's
  on any guest's (its own rows go through its queue, as ever). Taking out
  the one that plays moves everyone on. A track taken out, by anyone, is
  no longer served by its owner; one only outside the part of the queue
  the session shows still is, up to the most the host can hold.
- **When its owner goes.** Dropped connection: its tracks stay, marked
  _owner away_, and are skipped. Left, or removed by the host: its tracks
  still to play go with it. Either way the one already playing goes on from
  what the host holds: to its end when the file was read whole, and for a
  file past 512 MiB, read by range, up to the first part not received, the
  queue moving on from there (RFC-010 decision 13).

### The change of track

The approach and the measures are in [RFC-010](../rfcs/RFC-010-wavesync.md#lot-5--a-guests-change-of-track).

- **On a guest, the next entry is ready before the one playing ends.** When
  the decoder asks for its next track (half a second before the end, or
  before the fade), `wavesync::guest_prepare_next` hands it the entry the host's player goes to next (the host names it: with
  shuffle or repeat it is not always the one after in the queue): read from the host like any
  entry, or from its own file when it is one of its tracks. A change of the
  queue meanwhile hands the new one. The decoder then starts it the moment
  the track ends, or fades into it, as it does for a library track, and the
  follower takes it as the entry it plays (every id it was handed for that
  change counts: the decoder may keep an earlier one than the last sent).
- **On the host, a guest's track is prepared the same way**
  (`guests::host_prepare_next`): the guest's track that comes next, or the
  row after a guest's track, is handed to the decoder before the end, and
  the hand-off is settled when the decoder reports it. So the host goes
  into and out of a guest's track as between its own rows.
- **No reload in the middle of a change.** While one side has changed and
  the other not yet, the follower leaves the guest alone: the entry it plays
  is the one before or after the anchor's, and the end of the earlier one is
  within the crossfade plus 2.5 s. After a change its own decoder made, it
  does not seek for 4 s, while the host's clock restarts and its anchor
  settles.
- **The next entry is named by its row, not its track.** The host knows its
  next entry by the queue position the library queue handed its decoder
  (`queue::peek_next_at`), so with repeat-one it is the entry playing, and a
  track that is twice in the queue is the right one of the two. When the
  host goes to nothing the session shows (the end of its queue, a row past
  the part shown), it says so, and a guest prepares nothing and follows the
  change when it comes. Only while the host has not settled it does a guest
  take the entry after its own.
- **The host's transition.** The host publishes how its player changes
  tracks (`transition_changed`): gapless, the crossfade length, smart
  crossfade, AutoMix, and for the coming change the length worked out from
  the tempos, the same-album flag and AutoMix's fade. A guest's player takes
  them for the length of the session (its own come back when it leaves), and
  hands them to its decoder with the next entry; AutoMix plays on a guest
  from the host's plan ([decision 14](../rfcs/RFC-010-wavesync.md#decisions-taken)).

### Covers

The design is in [RFC-010](../rfcs/RFC-010-wavesync.md#lot-6--covers).

- **Where.** On a guest, the entry playing shows its cover where a library
  track does: the player bar, the immersive view, the mini-player and the
  system's media card. Every entry of the panel's queue shows its own. The
  host shows a guest's cover the same way for a guest's track it plays.
- **How it crosses.** An entry names its cover (`cover`, a key of the
  owner's); a listener asks for it on the session's connection (a `cover`
  frame) and the owner answers with a JPEG it made from its artwork, at
  most 600 pixels a side and 512 KiB. The host passes a guest's on.
- **What a listener keeps.** Only a JPEG it decoded under limits (2 048
  pixels a side, 64 MiB) and encoded again itself, in
  `<cache>/wavesync_covers/<session>/`: never a music folder or the library's
  artwork, no row in the database. The folder goes with the session. The
  webview reads each file through the asset protocol, allowed one file at a
  time; the CSP does not change.
- **Which, and when.** The covers of the entries around the one playing (3
  before, 40 after) that are not this machine's own, three at a time. One
  that comes after its entry started is shown at once
  (`player:artwork-changed`, kept for the announcement if it arrives
  first), and on the media card only while the card still shows that very
  announcement (each one is numbered), never on the track after it. It is
  shown for the entry the session last loaded, before the decoder has
  opened it too; one that came while the load was sent, before the card
  named the track, is shown once the card does. A track without a cover
  shows the usual placeholder.
- **A change without a gap now says what plays**: the title, the artists
  and the cover of the entry the decoder went on to by itself are announced
  to the player bar and the media card.

## The panel

- **Host:** the code in large type, _Draw a new code_ (the old one opens
  nothing from then on, even an exchange already under way), the certificate
  in four groups for whoever wants to compare, _Copy invitation_, the switch
  _Everyone controls the playback_, the requests to join, the wrong codes
  tried, and, after a minute with nobody in, the firewall hint (_Nobody can
  join? Check that this network is set as private and that WaveFlow is
  allowed through the firewall_).
- **Guest:** _You are hearing the host's playback_, and who controls it.
- **Guest, while it reconnects:** _Connection to the host lost:
  reconnecting…_, with what was already received still playing.
- **Guest, when the host offers the session:** _X asks you to host the
  session_, Accept / Decline; once accepted, _Getting this device ready to
  host…_.
- **Participants:** names, the host marked, _away_ for a guest whose
  connection dropped until it comes back; the host can remove a guest, or
  hand it the session (asked once more, then _Waiting for an answer…_ on
  its line; _X could not take over the session_ when it did not).
- **Queue:** the host's play queue as the session shows it, what plays
  marked, who added a guest's track, _owner away_, a play button on each
  entry for the host and, with the switch on, for the guests, and a trash
  button on a guest's tracks for their owner and the host. Virtualized, in the panel's own
  scroll, like the queue panel.
- **Leave** / **End the session**.

When a session ends, the panel says why: ended, left, ended by the host,
connection lost, removed, not let in, offline mode, another profile, out
of step with the host, or handed over.

## Rules that hold

- **Offline mode ends a session** and refuses starting, joining and
  discovery (decision 8): `set_offline_mode` calls
  `wavesync::offline_changed`.
- **A profile switch ends it** before the pool changes
  (`switch_profile`, `deactivate_profile`), and a start or a join waits out a
  switch under way before it reads the session's generation; one that finds
  no profile active then (the profile was closed meanwhile) is refused.
- **Loads are ordered like any other** (decision 8 of the RFC): a guest's
  load claims its intent, then the dispatch under `lock_publish`, and clears
  the other detached queues there. Joining and leaving each claim a fresh
  one: a load of this machine's own still on its way when the session takes
  the player, or one of the session's when it ends, is dropped by the
  decoder. A jump to an entry of the shared queue finds its row again under
  `lock_publish` and checks it still holds that track.
- **Nothing secret reaches the log**: lines name a participant by its number
  and never print the code, a token, an invitation, a name, a title or a
  path.
- **No CSP change**: everything crosses in the backend; the webview invokes
  commands and listens to `wavesync:changed` and `wavesync:notice`, and
  reads a cover through the asset protocol, which is given that one file.
- **A session plays at 1× and untransposed**, on the host as on the guests:
  the anchor's clock is the source's own time, and a player at another
  speed would drift from it and be put back again and again. The engine
  holds the speed and the transposition for the length of the session
  (`SharedPlayback::hold_session_time`), the user's settings are left as
  they are and come back when it ends; the speed slider and the
  transposition are disabled in the "⋯" menu, and a change from elsewhere is
  refused with a sentence (`wavesync_time_held`). A DoP track, which pins 1×
  of its own, gives back at its end the speed due then
  (`SharedPlayback::unpin_dop_speed`), not the one it found: a session
  begun during the track keeps 1× after it.
- **What waits for a peer is bounded**: a read or a cover gives its slot
  back once it is read, before the socket has written it, so a connection's
  channel counts the bytes waiting (`outbox`). Past 16 MiB, or a message not
  written within 30 s, the peer is cut off: a guest is then _away_, as with
  a dropped connection, and on a guest the session is lost. The same holds
  on both sides, since a guest also serves its tracks and covers.
- **A peer's image is hostile input**: its length and format are checked,
  it is decoded under limits, and only this machine's own encoding of it is
  written or shown.
- **The protocol is version 7**: lot 3 added the `mirror` op, lot 4 the
  host's reads of a guest's tracks, lot 5 the host's transition, lot 6
  the covers, lot 7 the host's `resumed` answer to a guest coming back and
  then the hand-over's messages and its `host_changed` op, so a build of an earlier lot is refused as _another version of WaveSync_.
- **Windows** asks, the first time a session is started, whether WaveFlow may
  accept connections. Closing that prompt without allowing leaves an inbound
  _Block_ rule for the executable (measured in lot 2: a guest on another
  machine then times out, and the host sees nothing), as does a network
  classed _Public_; hence the hint after a minute with nobody in. Two
  instances on one machine are not affected: the loopback is not filtered.
  **macOS**: `NSLocalNetworkUsageDescription` names WaveSync. **Flatpak**:
  `--share=network` is enough; the mDNS responder is the app's own.

## Not in this build

- **The owner's history** of its own track played in a session.
- **The host's Play with an empty queue** does not start a guest's track:
  the guests' tracks then wait at the start of the queue, and the host's
  Next plays them.
- **Next and Previous** reload the track, on the host as on a guest; a
  guest's reload starts a moment after the host's.
- **The guest's own views of the queue** (the queue panel, Home's _Up next_)
  still show its own queue during a session; the WaveSync panel shows the
  host's.
- **After a hand-over**: a guest that was away when the session was handed
  over does not find it (it looks for the old host, which is gone, and its
  session ends as _connection lost_); the new host's own queue is replaced
  by the session's; the entries already played are not kept; and when the
  new host's player did not hold the track playing, the others' tracks
  placed first wait after the new host's first track. The old host's track
  playing goes on only on the listeners that hold it.
- **A guest's Leave while it reconnects** ends its session at once, but the
  host never hears it: the guest stays _away_, with its entries marked
  _owner away_, until the session ends or the host removes it.
- **A guest's Stop** stops its own player only; the host's next anchor
  starts it again.
