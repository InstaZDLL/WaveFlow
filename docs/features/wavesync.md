# WaveSync

Several WaveFlow apps on one network listen together, without a server: one
hosts, the others join, and everybody hears what the host plays. The design
and its decisions are [RFC-010](../rfcs/RFC-010-wavesync.md); this page says
what is built.

**Lot 3 (this build): one playback, the host's.** The host's own play queue
is the session's queue, and its ordinary gestures feed it. The guests hear
the host's tracks, streamed by the host and placed on its position; their own
playback steps aside for the length of the session. The guests' own tracks in
the shared queue are lot 4 ([the revision](../rfcs/RFC-010-wavesync.md#revision-of-2026-11-29--one-playback-the-hosts)
says why the model changed after lot 2).

## Where it lives

| Part                                         | What it does                                                                                                                                                                                                                                            |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `waveflow_core::wavesync`                    | The protocol, pure: the host as the only writer (`Host`, `Host::mirror`), the replica each guest holds (`Replica`), the ops and their log, the snapshot, the rights, the control messages and the ranged-read frames, the clock.                        |
| `waveflow_core::lan` (feature `lan`)         | The LAN listener shared with RFC-008's phone link: the address filter, TLS with a certificate made on the machine, the code exchange, the tokens, mDNS.                                                                                                 |
| `crates/app/src/wavesync/`                   | The app's half: hosting (`host.rs`), the host's queue mirrored (`mirror.rs`), joining (`guest.rs`), following the host (`follow.rs`), the host's file read by range (`stream.rs`), the transport during a session (`control.rs`), the view (`view.rs`). |
| `commands/wavesync.rs`                       | Thin commands; the view is also pushed as `wavesync:changed` after every change, and a guest's refused control as `wavesync:notice`.                                                                                                                    |
| `src/components/wavesync/`, `useWaveSync.ts` | The dialog, the panel, the notice; one subscription shared by every component.                                                                                                                                                                          |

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
  (`wavesync://192.168.1.20:43399/?fp=<fingerprint>&code=<CODE>`), which the
  host's panel copies. Only an IP literal: a host name would be a DNS lookup
  nobody asked for. A host advertises every address it has, a VPN's and a
  virtual adapter's included; discovery keeps the one on the subnet of the
  guest's best interface, in the order DLNA ranks interfaces (measured: a
  host with a Hyper-V adapter at `10.0.2.1` and its Ethernet at
  `192.168.50.21` is joined at the latter). The guest types the code shown on
  the host's screen, read without case, dashes and spaces ignored.

Joining runs [the exchange](../architecture/crates.md): the code is never
sent, the host proves it first, a wrong code makes that address wait a
doubling delay, and the host's panel counts wrong codes. Then the host
approves (or turns away) the request, unless approval is off; the guest's
panel says it is waiting until then.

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
  15 s, and every read fails at once when the session ends. The host serves
  only an entry the cursor has not passed, from the file it announced (same
  size, or `changed`), off the session's lock.
- **What it plays as.** A file played without importing it (negative id,
  `DetachedOrigin::File`): no history, no statistics and no scrobble on the
  guest (decision 9), and its end advances nothing; the host's next anchor
  does. The player bar shows the title and the credits the host sent; no
  cover crosses yet.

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
  taskbar buttons or MPD, become requests to the host, which carries them
  out with its own player only when _Everyone controls the playback_ is on
  (the host's panel; off by default, decision 6). Otherwise the host refuses
  and the guest's notice says so.
- **Starting its own playback is refused** with a sentence: a track, an
  album or a playlist, a jump in its queue, a station, a file.
- **Adding to its own queue is refused** (_Add to queue_, _Play next_):
  a guest's tracks in the shared queue are lot 4, and the notice says it
  comes in a later version.

When it leaves (or the session ends), the host's track stops and the player
bar shows the guest's own current track again; Play resumes it where it
stopped.

## The panel

- **Host:** the code in large type, _Draw a new code_ (the old one opens
  nothing from then on, even an exchange already under way), the certificate
  in four groups for whoever wants to compare, _Copy invitation_, the switch
  _Everyone controls the playback_, the requests to join, the wrong codes
  tried, and, after a minute with nobody in, the firewall hint (_Nobody can
  join? Check that this network is set as private and that WaveFlow is
  allowed through the firewall_).
- **Guest:** _You are hearing the host's playback_, and who controls it.
- **Participants:** names, the host marked, _away_ for a guest whose
  connection dropped; the host can remove a guest.
- **Queue:** the host's play queue as the session shows it, what plays
  marked, a play button on each entry for the host (its own queue row) and,
  with the switch on, for the guests. Virtualized, in the panel's own
  scroll, like the queue panel.
- **Leave** / **End the session**.

When a session ends, the panel says why: ended, left, ended by the host,
connection lost, removed, not let in, offline mode, another profile, or out
of step with the host.

## Rules that hold

- **Offline mode ends a session** and refuses starting, joining and
  discovery (decision 8): `set_offline_mode` calls
  `wavesync::offline_changed`.
- **A profile switch ends it** before the pool changes
  (`switch_profile`, `deactivate_profile`).
- **Loads are ordered like any other** (decision 8 of the RFC): a guest's
  load claims its intent, then the dispatch under `lock_publish`, and clears
  the other detached queues there.
- **Nothing secret reaches the log**: lines name a participant by its number
  and never print the code, a token, an invitation, a name, a title or a
  path.
- **No CSP change**: everything crosses in the backend; the webview invokes
  commands and listens to `wavesync:changed` and `wavesync:notice`.
- **The protocol is version 2**: lot 3 added the `mirror` op, so a build of
  lot 2 is refused as _another version of WaveSync_.
- **Windows** asks, the first time a session is started, whether WaveFlow may
  accept connections. Closing that prompt without allowing leaves an inbound
  _Block_ rule for the executable (measured in lot 2: a guest on another
  machine then times out, and the host sees nothing), as does a network
  classed _Public_; hence the hint after a minute with nobody in. Two
  instances on one machine are not affected: the loopback is not filtered.
  **macOS**: `NSLocalNetworkUsageDescription` names WaveSync. **Flatpak**:
  `--share=network` is enough; the mDNS responder is the app's own.

## Not in this build

- **The guests' own tracks in the shared queue**, relayed by the host from
  their owner, with _owner away_ and the history for the owner (lot 4).
- **Gapless and crossfade on the guests, and the read-ahead of the next
  entry** (lot 5): at each track change a guest opens the next track when
  the host's anchor moves to it, which is a short gap.
- **Covers** on the guest's player bar.
- **The guest's own views of the queue** (the queue panel, Home's _Up next_)
  still show its own queue during a session; the WaveSync panel shows the
  host's.
- **Reconnection** with the token, hand-over of hosting and the private-VPN
  switch (lot 6). A guest whose connection drops is _away_ and has to join
  again.
- **A guest's Stop** stops its own player only; the host's next anchor
  starts it again.
