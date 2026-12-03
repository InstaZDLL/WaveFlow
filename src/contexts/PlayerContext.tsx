import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  PlayerContext,
  type PlaybackAlert,
  type PlaybackState,
  type RepeatMode,
  type ShuffleMode,
} from "../hooks/usePlayer";
import { useProfile } from "../hooks/useProfile";
import { SETTINGS } from "../lib/settingsRegistry";
import { getTrack, type Track } from "../lib/tauri/track";
import { queuePayloadToTrack } from "../lib/queueTrack";
import {
  playerCycleRepeat,
  MAX_PITCH_SEMITONES,
  PITCH_RESET_EVENT,
  playerGetKeepPitch,
  playerGetPitchSemitones,
  playerGetSpeed,
  playerGetState,
  playerListOutputDevices,
  playerNext,
  playerPause,
  playerPlayTracks,
  playerPrevious,
  playerResume,
  playerResumeLast,
  playerSeek,
  playerSetKeepPitch,
  playerSetPitchSemitones,
  playerSetSpeed,
  playerSetVolume,
  playerToggleShuffle,
  playerSetShuffleMode,
  SHUFFLE_MODES,
  getCurrentRadioMetadata,
  fetchRadioArtwork,
  type OutputDevice,
  type PlayerErrorPayload,
  type PlayerNoticePayload,
  type OutputMode,
  type PlayerPositionPayload,
  type PlayerStatePayload,
  type QueueSource,
  type QueueTrackPayload,
  type RadioMetadata,
} from "../lib/tauri/player";
import type { PluginFavorite } from "../lib/tauri/plugins";
import { enrichArtistDeezer } from "../lib/tauri/detail";
import { remoteArtwork } from "../lib/tauri/remoteServer";
import { setPlayerPosition } from "../hooks/usePlayerPosition";
import { startSpectrumFeed } from "../lib/spectrumFeed";
import { noteDiscovery } from "../lib/discovery";
import {
  isRadioTrack,
  isRemoteTrack,
  isStreamTrack,
  isPodcastTrack,
} from "../lib/playerSources";

/**
 * Build the stable station identity (favorite shape, id `url:<stream>`)
 * from a radio-metadata snapshot. `null` when the payload carries no
 * `station_url` (shouldn't happen for a live stream, but keeps the
 * favorite star honest). The station fields are deliberately separate
 * from the now-playing song so the star saves the station, not the
 * current track.
 */
function radioStationFromMetadata(m: RadioMetadata): PluginFavorite | null {
  if (!m.station_url) return null;
  return {
    id: `url:${m.station_url}`,
    title: m.station_name ?? "Live Radio",
    // `PluginFavorite.artist` is non-null (radio-browser always ships a
    // country / "Internet Radio"); fall back to empty when absent.
    artist: m.station_artist ?? "",
    album: null,
    artworkUrl: m.station_artwork,
  };
}

function radioMetadataToTrack(payload: RadioMetadata): Track {
  return {
    id: payload.track_id,
    library_id: 0,
    title: payload.title ?? "Live Radio",
    album_id: null,
    album_title: null,
    artist_id: null,
    artist_name: payload.artist,
    artist_ids: null,
    // 0 = open-ended scrubber (live radio). A remote-queue track carries
    // its real length, so the bar draws a bounded — if non-seekable —
    // timeline; the PlayerBar special-cases duration_ms === 0 for the live
    // case (DLNA / radio).
    duration_ms: payload.duration_ms ?? 0,
    track_number: null,
    disc_number: null,
    year: null,
    bitrate: null,
    sample_rate: null,
    channels: null,
    bit_depth: null,
    // The `codec` doubles as the discriminator the transport controls and
    // the pipeline popover read: "Web Radio" gates next / previous off and
    // labels the source, "Remote server" keeps them on (a remote queue does
    // advance) and labels it as such. See `isRadioTrack` / `isRemoteTrack`.
    // A file played without importing it has no sentinel codec: it is told
    // apart by its `file_path` instead (`isFileTrack`). A podcast episode is
    // `"Podcast"`, which `isPodcastTrack` reads.
    codec: payload.is_podcast
      ? "Podcast"
      : payload.is_file
        ? null
        : payload.is_remote
          ? "Remote server"
          : "Web Radio",
    musical_key: null,
    file_path: payload.file_path ?? "",
    file_size: 0,
    added_at: 0,
    artwork_path: payload.artwork_url,
    artwork_path_1x: null,
    artwork_path_2x: null,
    rating: null,
    // Absent for radio, which has no server track — and absent is what
    // "local" reads as everywhere this field appears.
    ...(payload.remote_track_id ? { remote_id: payload.remote_track_id } : {}),
    ...(payload.podcast_episode_id != null
      ? { podcast_episode_id: payload.podcast_episode_id }
      : {}),
    ...(payload.podcast_server_episode_id != null
      ? { podcast_server_episode_id: payload.podcast_server_episode_id }
      : {}),
  };
}

/**
 * Provides the audio player state + actions to the whole React tree.
 *
 * The provider:
 * 1. fetches an initial snapshot from the backend at mount,
 * 2. listens for four Tauri events (`player:position`, `player:state`,
 *    `player:track-ended`, `player:error`) and reflects them in local
 *    React state,
 * 3. wraps `invoke()` calls behind convenient actions,
 * 4. debounces volume slider changes into the backend at 60 ms so a
 *    fast drag doesn't flood the command channel.
 */
export function PlayerProvider({ children }: { children: ReactNode }) {
  const { activeProfile } = useProfile();

  // Queue, NowPlaying, and Lyrics share the same right-edge slot (w-80),
  // so we model "which is open" as a single value rather than three
  // booleans — that guarantees mutual exclusion by construction.
  const [activeRightPanel, setActiveRightPanel] = useState<
    "queue" | "nowPlaying" | "lyrics" | "transcript" | "wavesync" | null
  >(null);
  const isQueueOpen = activeRightPanel === "queue";
  const isNowPlayingOpen = activeRightPanel === "nowPlaying";
  const isLyricsOpen = activeRightPanel === "lyrics";
  const [isDeviceMenuOpen, setIsDeviceMenuOpen] = useState(false);

  // Immersive view (issue #328). The now-playing + lyrics overlays
  // merged into a single two-column view, so this is one boolean
  // instead of the old mutually-exclusive enum. `immersiveInitialTab`
  // remembers which entry point opened it — used only by the narrow-
  // window single-column fallback to pick which column shows first;
  // at desktop widths both columns render side by side.
  const [immersiveOpen, setImmersiveOpen] = useState(false);
  const [immersiveStartsInTheater, setImmersiveStartsInTheater] =
    useState(false);
  const [immersiveInitialTab, setImmersiveInitialTab] = useState<
    "nowPlaying" | "lyrics"
  >("nowPlaying");

  // Cached output device list. Populated at boot + after every device
  // switch so the menu opens instantly with the up-to-date list — the
  // alternative (fetch-on-open) makes the first click feel laggy
  // even with the fast ALSA-hint enumeration we now use on Linux.
  const [outputDevices, setOutputDevices] = useState<OutputDevice[]>([]);

  // Backend-synced state
  const [playbackState, setPlaybackState] = useState<PlaybackState>("idle");
  const [currentTrack, setCurrentTrack] = useState<Track | null>(null);
  const playingEpisodeId = isPodcastTrack(currentTrack)
    ? (currentTrack?.podcast_episode_id ?? null)
    : null;
  // The episode whose transcript was asked for, and the one in the player then.
  // Another episode in the player ends the request for good, so the panel follows it
  // and does not go back when that one comes round again. The player leaving episodes
  // altogether leaves what someone was reading.
  const [transcriptRequest, setTranscriptRequest] = useState<{
    episodeId: number;
    whilePlaying: number | null;
  } | null>(null);
  if (
    transcriptRequest &&
    transcriptRequest.whilePlaying !== playingEpisodeId
  ) {
    setTranscriptRequest(
      playingEpisodeId == null
        ? { episodeId: transcriptRequest.episodeId, whilePlaying: null }
        : null,
    );
  }
  // A bound server's episode has no transcript, so a panel that was following the
  // player has nothing to show for it. One opened on a local episode by name stays.
  if (
    activeRightPanel === "transcript" &&
    transcriptRequest == null &&
    currentTrack?.podcast_server_episode_id != null
  ) {
    setActiveRightPanel(null);
  }
  // Stable Web Radio station identity, separate from the now-playing
  // song (which the ICY de-interleaver overwrites). Set from
  // `player:radio-metadata`, hydrated on mount, cleared when a library
  // track plays or playback goes idle.
  const [currentRadioStation, setCurrentRadioStation] =
    useState<PluginFavorite | null>(null);
  const [durationMs, setDurationMs] = useState(0);

  // Volume: local + debounced backend push
  const [volume, setVolumeState] = useState(80);
  const previousVolumeRef = useRef(80);
  const volumeDebounceRef = useRef<number | null>(null);
  // Timestamp of the last volume change made *in this window*. While the
  // user is working the slider here, `player:volume-changed` echoes of
  // our own (debounced, so possibly stale) pushes must not yank it back
  // — see the listener below.
  const lastLocalVolumeWriteRef = useRef(0);

  // Shuffle / repeat — local for checkpoint 11, backend-wired in CP12
  const [isShuffled, setIsShuffled] = useState(false);
  const [shuffleMode, setShuffleMode] = useState<ShuffleMode>("off");
  const [repeatMode, setRepeatMode] = useState<RepeatMode>("off");

  // Playback speed (0.5×–2×). Pushed to backend immediately — no
  // debounce because the user picks discrete values from a menu and
  // each rebuild costs ~one rubato chunk of audio (negligible).
  const [playbackSpeed, setPlaybackSpeedState] = useState(1.0);
  const speedEventsRef = useRef(0);
  // What goes with it, on the same terms. Read from the backend with the
  // speed, on every profile the app enters.
  const [keepPitch, setKeepPitchState] = useState(
    SETTINGS["audio.keep_pitch"].defaultValue,
  );
  const [pitchSemitones, setPitchSemitonesState] = useState(
    SETTINGS["audio.pitch_semitones"].defaultValue,
  );
  // One for each: bumped by every decision on it, and by every read of a
  // profile's values. An answer from before the latest one is dropped, whether
  // a read or the rollback of a refused write.
  const keepPitchRevision = useRef(0);
  const semitonesRevision = useRef(0);

  // Live output-device sample rate (Hz) and channel count, as
  // reported by the engine snapshot. Used by the AudioQualityFooter
  // resampling arrow and by other UI bits that want to surface the
  // bit-perfect vs. resampled distinction. Refreshed on profile load
  // and on every `player:track-changed` because WASAPI exclusive
  // mode can re-open the device at the new track's native rate.
  const [deviceSampleRate, setDeviceSampleRate] = useState<number | null>(null);
  // What the output really engaged as (#597). Read from the engine
  // rather than derived here: exclusive can fall back to shared on its
  // own, and only the engine knows the difference between "shared" and
  // "shared because this device refused".
  const [outputMode, setOutputMode] = useState<OutputMode>("shared");
  // The last thing playback had to say for itself (#597). One slot, not
  // a queue: the newest message is the one that describes the situation,
  // and stacking them would nag.
  const [playbackAlert, setPlaybackAlert] = useState<PlaybackAlert | null>(
    null,
  );
  const alertSeqRef = useRef(0);
  const dismissPlaybackAlert = useCallback(() => setPlaybackAlert(null), []);
  const [deviceChannels, setDeviceChannels] = useState<number | null>(null);
  // Monotonic token for in-flight `playerGetState` refreshes triggered
  // by `player:track-changed`. If the user fires three skips in a row,
  // three snapshot fetches race; without the token an older snapshot
  // resolving second would overwrite the newer one and stick a stale
  // device rate into the UI until the next track change.
  const deviceRefreshTokenRef = useRef(0);
  // Bumped by every `player:options-changed`: a snapshot read before one
  // landed carries the modes that event replaced, and leaves them alone.
  const optionsEventsRef = useRef(0);

  // Suppress incoming position events while the user drags the
  // progress bar, so the thumb doesn't fight the mouse.
  const isSeekingRef = useRef(false);

  // Token guarding the async Deezer artwork fetch for the now-playing
  // radio song. Each new ICY title (or a fresh hydration) bumps it so a
  // slow fetch that resolves after the song already changed is dropped.
  const radioArtworkTokenRef = useRef(0);
  // The library-refresh listener below is mounted once and has to read
  // the track playing *now*, not the one captured when it subscribed.
  const currentTrackRef = useRef<Track | null>(null);
  // Generation counter for that refresh, the same shape as
  // `radioArtworkTokenRef`: two rescans in quick succession put two
  // reads of the same row in flight, and the older one must not be the
  // one that lands.
  const trackRefreshTokenRef = useRef(0);
  // Generation counter for `playTracks`: a failure of an older pick must
  // not put back the bar a newer pick has since taken over.
  const playRequestRef = useRef(0);
  // Counts `player:state` events, so a snapshot read while one arrived does
  // not put back the state it replaced.
  const stateEventsRef = useRef(0);
  // Counts the events that name what plays (`player:track-changed`,
  // `player:radio-metadata`): one received during a play request is newer
  // than the label that request would put back.
  const trackEventsRef = useRef(0);
  // Counts the position writes that are newer than a snapshot can be: a
  // `player:position` tick and a seek made here.
  const positionWritesRef = useRef(0);
  // The last playback state the engine itself reported — a `player:state`
  // event or a snapshot, never a state put up in advance here. What
  // `playTracks` falls back on when a refused play cannot read the engine's
  // own: an optimistic `loading` would stay up with no event to clear it.
  const confirmedStateRef = useRef<PlaybackState>("idle");

  // Keep that ref in step with the state it mirrors.
  useEffect(() => {
    currentTrackRef.current = currentTrack;
  }, [currentTrack]);

  // Re-read the playing track when the library changes underneath it.
  //
  // `currentTrack` is otherwise only ever assigned from
  // `player:track-changed`, so every library edit to the track that is
  // playing left this copy stale — invisibly for a title, glaringly for
  // `split_artist`, which repoints `track.primary_artist` and then
  // deletes the artist row it used to point at. The Now Playing panel's
  // enrichment is keyed on `currentTrack.artist_id`, so it went on
  // asking about an id that no longer existed and rendered "no
  // biography available" until the window was reloaded — and a release
  // build has no reload (issue #713).
  //
  // This also delivers what `edit.rs` has claimed since it was written:
  // that emitting `player:queue-changed` makes the player bar show the
  // new title / artist / album at once. Nothing refreshed
  // `currentTrack`, so it did not.
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let cancelled = false;
    const refresh = () => {
      const playing = currentTrackRef.current;
      // Radio and remote-queue tracks carry a negative sentinel id and
      // have no library row to re-read.
      if (!playing || isStreamTrack(playing)) return;
      const token = ++trackRefreshTokenRef.current;
      getTrack(playing.id)
        .then((fresh) => {
          // No row means the track left the library while it plays.
          // Keeping the copy we have is the honest answer: it is still
          // what the engine is decoding.
          if (!fresh) return;
          // A later refresh already answered, or a profile switch made
          // this id mean a different track.
          if (token !== trackRefreshTokenRef.current) return;
          // Object identity, not just the id: a `player:track-changed`
          // landing in between carries engine-side fields fresher than
          // this row, and must not be rolled back by it.
          setCurrentTrack((prev) => (prev === playing ? fresh : prev));
        })
        .catch((err) => {
          console.error("[PlayerContext] current-track refresh failed", err);
        });
    };
    void (async () => {
      try {
        const off = await listen("library:rescanned", refresh);
        if (cancelled) {
          off();
        } else {
          unlisten = off;
        }
      } catch (err) {
        console.error("[PlayerContext] listen library:rescanned failed", err);
      }
    })();
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  // Resolve album art for a now-playing radio song (ICY gives only the
  // "Artist - Title" text) and swap it into `currentTrack` once it
  // lands. The station favicon shows until the cover resolves; this is a
  // no-op when title/artist are missing or the fetch fails / returns
  // nothing. The `isRadioTrack` guard means a library track that started
  // playing in the meantime is never clobbered with a stale radio cover,
  // and the token guard drops a fetch superseded by a newer ICY title.
  const fetchRadioArtworkInto = useCallback(
    (title: string | null, artist: string | null) => {
      if (!title || !artist) return;
      const token = ++radioArtworkTokenRef.current;
      void (async () => {
        try {
          const url = await fetchRadioArtwork(artist, title);
          if (!url || token !== radioArtworkTokenRef.current) return;
          setCurrentTrack((prev) =>
            prev && isRadioTrack(prev)
              ? {
                  ...prev,
                  artwork_path: url,
                  artwork_path_1x: null,
                  artwork_path_2x: null,
                }
              : prev,
          );
        } catch (err) {
          console.error("[PlayerContext] fetch radio artwork failed", err);
        }
      })();
    },
    [],
  );

  // Same shape for a remote-queue track: its cover lives behind a
  // Bearer-only endpoint, so the backend caches the cover on disk and answers
  // with a path — which is what `artwork_path` already means everywhere else,
  // so `resolveArtwork` needs no special case downstream. Reuses the radio
  // token so a stale fetch from either source can't win.
  const fetchRemoteArtworkInto = useCallback((hash: string | null) => {
    if (!hash) return;
    const token = ++radioArtworkTokenRef.current;
    void (async () => {
      try {
        const path = await remoteArtwork(hash);
        if (!path || token !== radioArtworkTokenRef.current) return;
        setCurrentTrack((prev) =>
          prev && isRemoteTrack(prev)
            ? {
                ...prev,
                artwork_path: path,
                artwork_path_1x: null,
                artwork_path_2x: null,
              }
            : prev,
        );
      } catch (err) {
        console.error("[PlayerContext] fetch remote artwork failed", err);
      }
    })();
  }, []);

  const isPlaying = playbackState === "playing";

  // --- initial snapshot (re-runs on profile switch) ---
  useEffect(() => {
    // Reset all playback state immediately so stale data from the
    // previous profile doesn't linger during the async fetch.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setPlaybackState("idle");
    setKeepPitchState(SETTINGS["audio.keep_pitch"].defaultValue);
    setPitchSemitonesState(SETTINGS["audio.pitch_semitones"].defaultValue);
    setCurrentTrack(null);
    setCurrentRadioStation(null);
    setPlayerPosition(0);
    setDurationMs(0);
    // Close the immersive view on profile switch — otherwise `immersiveOpen`
    // would linger true through the `currentTrack` null window and reopen
    // the view once the new profile's first track lands.
    setImmersiveOpen(false);
    // An episode's id means something else in the next profile, and what the panel
    // holds is the last one's. Closed for the same reason the view above is.
    setTranscriptRequest(null);
    setActiveRightPanel((panel) => (panel === "transcript" ? null : panel));

    let cancelled = false;
    (async () => {
      // Taken before any of the reads: what the user decides while they are out
      // is newer than what they answer.
      const keepRead = ++keepPitchRevision.current;
      const semitonesRead = ++semitonesRevision.current;
      const optionsRead = optionsEventsRef.current;
      try {
        const snap = await playerGetState();
        if (cancelled) return;
        confirmedStateRef.current = snap.state;
        setPlaybackState(snap.state);
        setPlayerPosition(snap.position_ms);
        // Volume arrives as 0..1 from the snapshot; UI uses 0..100.
        setVolumeState(Math.round(snap.volume * 100));
        previousVolumeRef.current = Math.round(snap.volume * 100);
        // Unless a change was announced while the snapshot was on its way:
        // the event carries the newer modes.
        if (optionsRead === optionsEventsRef.current) {
          setIsShuffled(snap.shuffle);
          setShuffleMode(snap.shuffle_mode);
          setRepeatMode(snap.repeat_mode);
        }
        // Device-side audio fields are unset (0) before the first
        // stream opens; null'ing them out keeps the type honest so
        // downstream UI can skip the "0 kHz" display.
        setDeviceSampleRate(snap.sample_rate > 0 ? snap.sample_rate : null);
        setDeviceChannels(snap.channels > 0 ? snap.channels : null);
        setOutputMode(snap.output_mode);
        if (snap.current_track) {
          setCurrentTrack(queuePayloadToTrack(snap.current_track));
          setDurationMs(snap.current_track.duration_ms);
        } else if (snap.state !== "idle") {
          // No library row but something's playing → a Web Radio
          // session. `player_get_state` can't carry it, so hydrate from
          // the dedicated snapshot. Critical for the mini-player webview
          // mounting mid-stream (it would otherwise show nothing until
          // the next ICY title change, minutes away).
          try {
            const radio = await getCurrentRadioMetadata();
            if (!cancelled && radio) {
              setCurrentTrack(radioMetadataToTrack(radio));
              // A remote-queue track is not a favouritable station — its
              // URL is an expiring ticket, not a stable stream.
              setCurrentRadioStation(
                radio.is_remote || radio.is_file || radio.is_podcast
                  ? null
                  : radioStationFromMetadata(radio),
              );
              setDurationMs(radio.duration_ms ?? 0);
              // Upgrade the placeholder to the real cover: the remote hash
              // for a remote track, a Deezer lookup for a radio song.
              // A file brings its own cover, read from it, and an episode its
              // channel's, already in the cache.
              if (radio.is_remote) {
                fetchRemoteArtworkInto(radio.artwork_hash);
              } else if (!radio.is_file && !radio.is_podcast) {
                fetchRadioArtworkInto(radio.title, radio.artist);
              }
            }
          } catch (err) {
            console.error("[PlayerContext] hydrate radio failed", err);
          }
        }
        // Hydrate playback speed in parallel — separate command
        // because it's not part of the main snapshot (the field
        // would force the audio settings cards to know about it
        // too, and they don't).
        try {
          // An episode changing the speed while this is on its way has the
          // newer answer: `player:speed-changed` counts itself here.
          const speedEvents = speedEventsRef.current;
          const speed = await playerGetSpeed();
          if (!cancelled && speedEvents === speedEventsRef.current) {
            setPlaybackSpeedState(speed);
          }
        } catch (err) {
          console.error("[PlayerContext] hydrate playback speed failed", err);
        }
        // Apart from the speed, so a failure here leaves what was read of it.
        try {
          const [keep, semitones] = await Promise.all([
            playerGetKeepPitch(),
            playerGetPitchSemitones(),
          ]);
          if (!cancelled && keepPitchRevision.current === keepRead) {
            setKeepPitchState(keep);
          }
          if (!cancelled && semitonesRevision.current === semitonesRead) {
            setPitchSemitonesState(semitones);
          }
        } catch (err) {
          console.error("[PlayerContext] hydrate pitch failed", err);
        }
      } catch (err) {
        console.error("[PlayerContext] initial snapshot failed", err);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [activeProfile, fetchRadioArtworkInto, fetchRemoteArtworkInto]);

  // --- Tauri event listeners ---
  useEffect(() => {
    const unlisten: UnlistenFn[] = [];
    let cancelled = false;

    // The spectrum's queue fills from the start, so a visualizer opened
    // mid-track has the frames that are due right away.
    startSpectrumFeed();

    (async () => {
      try {
        unlisten.push(
          await listen<PlayerPositionPayload>("player:position", (e) => {
            positionWritesRef.current += 1;
            if (!isSeekingRef.current) {
              setPlayerPosition(e.payload.ms);
            }
          }),
        );
        unlisten.push(
          await listen<PlayerStatePayload>("player:state", (e) => {
            stateEventsRef.current += 1;
            confirmedStateRef.current = e.payload.state;
            setPlaybackState(e.payload.state);
            if (e.payload.state === "ended") {
              // Keep currentTrack in view so the PlayerBar still
              // shows metadata until auto-advance swaps it.
            }
            if (e.payload.state === "idle") {
              // Playback stopped — drop the radio station so the
              // PlayerBar star doesn't linger on a dead session.
              setCurrentRadioStation(null);
            }
          }),
        );
        unlisten.push(
          // Repeat / shuffle changed outside the frontend (an MPD client,
          // the OS media controls' buttons) —
          // the in-app buttons update optimistically, so this only fires for
          // external surfaces.
          await listen<{
            repeatMode: RepeatMode;
            shuffle: boolean;
            shuffleMode: ShuffleMode;
          }>("player:options-changed", (e) => {
            optionsEventsRef.current += 1;
            setRepeatMode(e.payload.repeatMode);
            setIsShuffled(e.payload.shuffle);
            setShuffleMode(e.payload.shuffleMode);
          }),
        );
        unlisten.push(
          // Volume changed anywhere — the other window's slider, the
          // mini-player, an external surface. One engine, one volume, so
          // every window has to follow.
          //
          // Our own pushes echo back here too, and they're debounced:
          // during a drag an echo can carry a value the user has already
          // moved past. So the window that just touched the slider keeps
          // authority for a moment and ignores what comes back.
          await listen<{ volume: number }>("player:volume-changed", (e) => {
            if (Date.now() - lastLocalVolumeWriteRef.current < 500) return;
            const next = Math.max(
              0,
              Math.min(100, Math.round(e.payload.volume * 100)),
            );
            setVolumeState(next);
            if (next > 0) previousVolumeRef.current = next;
          }),
        );
        unlisten.push(
          await listen<QueueTrackPayload>("player:track-changed", (e) => {
            trackEventsRef.current += 1;
            // Backend just selected a new track (via play_tracks,
            // next, previous, resume_last, or the analytics task's
            // auto-advance). Reflect it in the PlayerBar
            // immediately — we can't wait for the first position
            // event because it carries no metadata.
            setCurrentTrack(queuePayloadToTrack(e.payload));
            // A library track is now playing → no longer a radio
            // session, so the favorite-station star disappears.
            setCurrentRadioStation(null);
            setDurationMs(e.payload.duration_ms);
            setPlayerPosition(0);
            // Refresh the device-side fields from the engine: WASAPI
            // exclusive mode may have reopened the stream at the new
            // track's native rate, and we want the AudioQualityFooter
            // resampling arrow to reflect that without polling. Token-
            // guarded so a slow earlier snapshot can't overwrite a
            // faster later one when the user rage-clicks `next`.
            const reqToken = ++deviceRefreshTokenRef.current;
            void (async () => {
              try {
                const snap = await playerGetState();
                if (reqToken !== deviceRefreshTokenRef.current) return;
                setDeviceSampleRate(
                  snap.sample_rate > 0 ? snap.sample_rate : null,
                );
                setDeviceChannels(snap.channels > 0 ? snap.channels : null);
                setOutputMode(snap.output_mode);
              } catch (err) {
                console.error(
                  "[PlayerContext] refresh device rate failed",
                  err,
                );
              }
            })();
          }),
        );
        unlisten.push(
          await listen<RadioMetadata>("player:radio-metadata", (e) => {
            trackEventsRef.current += 1;
            // Web Radio (LoadUrlAndPlay) emits this in lieu of
            // `player:track-changed` — no library row to look up,
            // metadata rides on the event payload directly. The
            // now-playing song drives `currentTrack`; the stable
            // station identity drives the favorite-station star.
            setCurrentTrack(radioMetadataToTrack(e.payload));
            // Remote-queue tracks aren't favouritable stations (expiring
            // ticket URL, not a stable stream) — leave the station null.
            setCurrentRadioStation(
              e.payload.is_remote || e.payload.is_file || e.payload.is_podcast
                ? null
                : radioStationFromMetadata(e.payload),
            );
            setDurationMs(e.payload.duration_ms ?? 0);
            setPlayerPosition(0);
            // A remote track has a real cover behind a Bearer endpoint;
            // radio only carries the station favicon, so fetch the song's
            // album cover from Deezer instead. Either swaps in async.
            // A file brings its own cover, read from it, and an episode its
            // channel's, already in the cache: no request from here.
            if (e.payload.is_remote) {
              fetchRemoteArtworkInto(e.payload.artwork_hash);
            } else if (!e.payload.is_file && !e.payload.is_podcast) {
              fetchRadioArtworkInto(e.payload.title, e.payload.artist);
            }
          }),
        );
        unlisten.push(
          // The cover of a track without a library row came after it started
          // (a WaveSync entry's, sent by its owner): the same track, its
          // position untouched.
          await listen<{ track_id: number; artwork_url: string | null }>(
            "player:artwork-changed",
            (e) => {
              setCurrentTrack((prev) =>
                prev && prev.id === e.payload.track_id
                  ? {
                      ...prev,
                      artwork_path: e.payload.artwork_url,
                      artwork_path_1x: null,
                      artwork_path_2x: null,
                    }
                  : prev,
              );
            },
          ),
        );
        unlisten.push(
          // An episode took its channel's speed, or gave the user's back. A
          // slider moved by hand gets no such echo.
          await listen<{ speed: number }>("player:speed-changed", (e) => {
            speedEventsRef.current += 1;
            setPlaybackSpeedState(e.payload.speed);
          }),
        );
        unlisten.push(
          // The engine rebuilds the output on its own — a device flap, a
          // device that refuses exclusive, the DoP re-open a DSD track
          // forces — and each of those can change what actually engaged
          // without anyone touching a setting. Same token as the
          // track-change refresh, so the two cannot land out of order.
          await listen("player:audio-mode-changed", () => {
            const reqToken = ++deviceRefreshTokenRef.current;
            void (async () => {
              try {
                const snap = await playerGetState();
                if (reqToken !== deviceRefreshTokenRef.current) return;
                setDeviceSampleRate(
                  snap.sample_rate > 0 ? snap.sample_rate : null,
                );
                setDeviceChannels(snap.channels > 0 ? snap.channels : null);
                setOutputMode(snap.output_mode);
              } catch (err) {
                console.error(
                  "[PlayerContext] refresh output mode failed",
                  err,
                );
              }
            })();
          }),
        );
        unlisten.push(
          await listen<PlayerErrorPayload>("player:error", (e) => {
            // Kept: the message is technical, and this is where a bug
            // report goes looking for it. What the user sees is the
            // translated sentence the toast builds from `kind` (#597).
            console.error("[player:error]", e.payload.message);
            setPlaybackAlert({
              id: ++alertSeqRef.current,
              severity: "error",
              kind: e.payload.kind ?? "unknown",
              detail: e.payload.message,
            });
          }),
        );
        unlisten.push(
          await listen<PlayerNoticePayload>("player:notice", (e) => {
            // Not a failure: playback works, it is just not what was
            // asked for. The engine only sends these on a transition, so
            // a DAC that refuses exclusive says so once, not per track.
            setPlaybackAlert({
              id: ++alertSeqRef.current,
              severity: "info",
              kind: e.payload.kind,
            });
          }),
        );
      } catch (err) {
        console.error("[PlayerContext] listen setup failed", err);
      }
      if (cancelled) unlisten.forEach((u) => u());
    })();

    return () => {
      cancelled = true;
      unlisten.forEach((u) => u());
    };
  }, [fetchRadioArtworkInto, fetchRemoteArtworkInto]);

  // --- Volume debounce ---
  const setVolume = useCallback((value: number) => {
    const clamped = Math.max(0, Math.min(100, Math.round(value)));
    setVolumeState(clamped);
    lastLocalVolumeWriteRef.current = Date.now();
    if (clamped > 0) previousVolumeRef.current = clamped;

    if (volumeDebounceRef.current != null) {
      window.clearTimeout(volumeDebounceRef.current);
    }
    volumeDebounceRef.current = window.setTimeout(() => {
      playerSetVolume(clamped / 100).catch((err) =>
        console.error("[PlayerContext] set volume failed", err),
      );
      volumeDebounceRef.current = null;
    }, 60);
  }, []);

  const activeProfileId = activeProfile?.id;
  const setPlaybackSpeed = useCallback(
    (value: number) => {
      const clamped = Math.max(0.5, Math.min(2.0, value));
      setPlaybackSpeedState(clamped);
      // Saved into the profile it was chosen in, or refused (#996).
      playerSetSpeed(clamped, activeProfileId ?? null).catch((err) => {
        console.error("[PlayerContext] set speed failed", err);
        // The backend saves before it applies, so a refused speed never
        // reached the engine: show the one it still plays at.
        playerGetSpeed()
          .then(setPlaybackSpeedState)
          .catch(() => {});
      });
    },
    [activeProfileId],
  );

  // One write at a time, so two quick clicks on the stepper reach the backend
  // in the order they were made, and the last one is what stays saved.
  const pitchWrites = useRef<Promise<unknown>>(Promise.resolve());

  const setKeepPitch = useCallback(
    (enabled: boolean) => {
      const revision = ++keepPitchRevision.current;
      setKeepPitchState(enabled);
      pitchWrites.current = pitchWrites.current
        .then(() => playerSetKeepPitch(enabled, activeProfileId ?? null))
        .catch(async (err) => {
          console.error("[PlayerContext] set keep pitch failed", err);
          // Saved before applied: a refused value never reached the engine.
          const held = await playerGetKeepPitch().catch(() => null);
          if (held !== null && keepPitchRevision.current === revision) {
            setKeepPitchState(held);
          }
        });
    },
    [activeProfileId],
  );

  const setPitchSemitones = useCallback(
    (value: number) => {
      const clamped = Math.max(
        -MAX_PITCH_SEMITONES,
        Math.min(MAX_PITCH_SEMITONES, Math.round(value)),
      );
      const revision = ++semitonesRevision.current;
      setPitchSemitonesState(clamped);
      pitchWrites.current = pitchWrites.current
        .then(() => playerSetPitchSemitones(clamped, activeProfileId ?? null))
        .catch(async (err) => {
          console.error("[PlayerContext] set pitch semitones failed", err);
          const held = await playerGetPitchSemitones().catch(() => null);
          if (held !== null && semitonesRevision.current === revision) {
            setPitchSemitonesState(held);
          }
        });
    },
    [activeProfileId],
  );

  // The Settings reset writes through its own accessors. It is the one other
  // writer, and it only ever writes the defaults.
  useEffect(() => {
    const onReset = (event: Event) => {
      const key = (event as CustomEvent<string>).detail;
      if (key === "audio.keep_pitch") {
        keepPitchRevision.current += 1;
        setKeepPitchState(SETTINGS["audio.keep_pitch"].defaultValue);
      } else if (key === "audio.pitch_semitones") {
        semitonesRevision.current += 1;
        setPitchSemitonesState(SETTINGS["audio.pitch_semitones"].defaultValue);
      }
    };
    window.addEventListener(PITCH_RESET_EVENT, onReset);
    return () => window.removeEventListener(PITCH_RESET_EVENT, onReset);
  }, []);

  const toggleMute = useCallback(() => {
    lastLocalVolumeWriteRef.current = Date.now();
    setVolumeState((current) => {
      const next = current > 0 ? 0 : previousVolumeRef.current || 50;
      if (current > 0) previousVolumeRef.current = current;
      // Mute is immediate — no debounce.
      playerSetVolume(next / 100).catch((err) =>
        console.error("[PlayerContext] toggle mute failed", err),
      );
      return next;
    });
  }, []);

  // --- Tear down pending debounce on unmount ---
  useEffect(() => {
    return () => {
      if (volumeDebounceRef.current != null) {
        window.clearTimeout(volumeDebounceRef.current);
      }
    };
  }, []);

  // --- Backend actions ---
  const playTracks = useCallback(
    async (
      tracks: Track[],
      startIndex: number,
      source: { type: QueueSource; id: number | null },
    ) => {
      if (
        tracks.length === 0 ||
        startIndex < 0 ||
        startIndex >= tracks.length
      ) {
        return;
      }
      const chosen = tracks[startIndex];
      const request = ++playRequestRef.current;
      const trackEvents = trackEventsRef.current;
      const shown = currentTrackRef.current;
      // Optimistic UI: show the clicked track + duration immediately
      // so the PlayerBar doesn't lag the invoke round-trip. The ref is
      // moved with it rather than after the render, so a refusal that
      // comes back first still finds its own label there.
      setCurrentTrack(chosen);
      currentTrackRef.current = chosen;
      setDurationMs(chosen.duration_ms);
      setPlayerPosition(0);
      setPlaybackState("loading");

      try {
        await playerPlayTracks(
          source.type,
          source.id,
          tracks.map((t) => t.id),
          startIndex,
        );
      } catch (err) {
        console.error("[PlayerContext] play tracks failed", err);
        // A track that will not open is no longer a refusal: the decoder
        // reports it through `player:error` (#1065). What still lands here
        // was refused before anything reached the decoder, so whatever
        // played before the click plays on — and the bar has to say so
        // rather than keep the label it put up in advance. Unless a newer
        // pick, or an event, has already replaced that label.
        if (
          request !== playRequestRef.current ||
          trackEvents !== trackEventsRef.current ||
          currentTrackRef.current !== chosen
        ) {
          return;
        }
        setCurrentTrack(shown);
        setDurationMs(shown?.duration_ms ?? 0);
        setPlaybackAlert({
          id: ++alertSeqRef.current,
          severity: "error",
          kind: "unknown",
          detail: String(err),
        });
        // The engine's own word, unless it has spoken since this read began.
        // The position likewise, on its own: the track that plays on still
        // ticks, and a tick, a seek or a new track is newer than the read.
        const stateEvents = stateEventsRef.current;
        const positionWrites = positionWritesRef.current;
        const trackEventsNow = trackEventsRef.current;
        const current = () =>
          request === playRequestRef.current &&
          stateEvents === stateEventsRef.current;
        try {
          const snap = await playerGetState();
          if (!current()) return;
          confirmedStateRef.current = snap.state;
          setPlaybackState(snap.state);
          if (
            positionWrites === positionWritesRef.current &&
            trackEventsNow === trackEventsRef.current
          ) {
            setPlayerPosition(snap.position_ms);
          }
        } catch (snapErr) {
          console.error("[PlayerContext] resync after play failed", snapErr);
          // Refused before the decoder, so what played still plays: the
          // state the engine last reported — a pause received during the
          // request included — not `idle`, and not a `loading` put up in
          // advance, which no event would ever clear.
          if (current()) setPlaybackState(confirmedStateRef.current);
        }
      }
    },
    [],
  );

  const togglePlayback = useCallback(async () => {
    try {
      if (playbackState === "playing") {
        await playerPause();
      } else if (playbackState === "paused") {
        await playerResume();
      } else if (currentTrack != null) {
        // Idle / ended with a restored current track: load it at the
        // persisted position and start playing.
        setPlaybackState("loading");
        await playerResumeLast();
      }
    } catch (err) {
      console.error("[PlayerContext] toggle playback failed", err);
      // Refused before the decoder (a WaveSync guest's control the host
      // turned down, a track that cannot resume): nothing changed there, so
      // the bar shows the state the engine last reported, not the `loading`
      // put up in advance, which no event would ever clear. A WaveSync
      // refusal is said by its notice.
      setPlaybackState(confirmedStateRef.current);
    }
  }, [playbackState, currentTrack]);

  const next = useCallback(async () => {
    try {
      await playerNext();
    } catch (err) {
      console.error("[PlayerContext] next failed", err);
    }
  }, []);

  const previous = useCallback(async () => {
    try {
      await playerPrevious();
    } catch (err) {
      console.error("[PlayerContext] previous failed", err);
    }
  }, []);

  const seek = useCallback(async (ms: number) => {
    // Optimistic: update the UI position immediately; the backend
    // will also emit player:position after the seek lands.
    positionWritesRef.current += 1;
    setPlayerPosition(ms);
    try {
      await playerSeek(ms);
    } catch (err) {
      console.error("[PlayerContext] seek failed", err);
    }
  }, []);

  const setSeeking = useCallback((value: boolean) => {
    isSeekingRef.current = value;
  }, []);

  // --- Shuffle / repeat (backend-wired) ---
  //
  // Two ways in, because "shuffle" is asked for in two different
  // senses. The Shuffle button on an album, an artist or a playlist
  // means *turn it on* and says nothing about grouping, so it toggles
  // and the backend keeps whichever grouping was last picked. The
  // player control selects among the three.
  const toggleShuffle = useCallback(async () => {
    // Optimistic UI flip; on backend error we rollback.
    setIsShuffled((prev) => !prev);
    try {
      // The mode, not a boolean: turning shuffle on restores whichever
      // grouping was last picked, which the optimistic flip above
      // could not have known.
      const next = await playerToggleShuffle();
      setShuffleMode(next);
      setIsShuffled(next !== "off");
    } catch (err) {
      console.error("[PlayerContext] toggle shuffle failed", err);
      setIsShuffled((prev) => !prev);
    }
  }, []);

  const cycleShuffleMode = useCallback(async () => {
    const previous = shuffleMode;
    const next =
      SHUFFLE_MODES[
        (SHUFFLE_MODES.indexOf(previous) + 1) % SHUFFLE_MODES.length
      ];
    setShuffleMode(next);
    setIsShuffled(next !== "off");
    try {
      const settled = await playerSetShuffleMode(next);
      setShuffleMode(settled);
      setIsShuffled(settled !== "off");
    } catch (err) {
      console.error("[PlayerContext] set shuffle mode failed", err);
      setShuffleMode(previous);
      setIsShuffled(previous !== "off");
    }
  }, [shuffleMode]);

  const cycleRepeatMode = useCallback(async () => {
    const nextMode: RepeatMode =
      repeatMode === "off" ? "all" : repeatMode === "all" ? "one" : "off";
    setRepeatMode(nextMode);
    try {
      const confirmed = await playerCycleRepeat();
      setRepeatMode(confirmed);
    } catch (err) {
      console.error("[PlayerContext] cycle repeat failed", err);
      setRepeatMode(repeatMode); // rollback
    }
  }, [repeatMode]);

  const toggleQueue = useCallback(() => {
    setActiveRightPanel((p) => (p === "queue" ? null : "queue"));
  }, []);
  const toggleNowPlaying = useCallback(() => {
    setActiveRightPanel((p) => (p === "nowPlaying" ? null : "nowPlaying"));
  }, []);
  const toggleLyrics = useCallback(() => {
    setActiveRightPanel((p) => (p === "lyrics" ? null : "lyrics"));
  }, []);
  // For a shell that shows the three as tabs (the Fluid skin's panel):
  // a tab opens its panel whatever is up, and the shell's close button
  // closes whichever it is.
  const openRightPanel = useCallback(
    (panel: "queue" | "nowPlaying" | "lyrics" | "transcript" | "wavesync") =>
      setActiveRightPanel(panel),
    [],
  );
  const closeRightPanel = useCallback(() => setActiveRightPanel(null), []);
  const openTranscript = useCallback(
    (episodeId: number) => {
      setTranscriptRequest({ episodeId, whilePlaying: playingEpisodeId });
      setActiveRightPanel("transcript");
    },
    [playingEpisodeId],
  );
  const transcriptEpisodeId = transcriptRequest?.episodeId ?? playingEpisodeId;
  const toggleDeviceMenu = useCallback(
    () => setIsDeviceMenuOpen((p) => !p),
    [],
  );

  // Open the immersive view, remembering which entry point triggered
  // it (cover thumbnail / now-playing button vs the lyrics button). The
  // merged two-column ImmersiveView is self-contained — it fetches its
  // own lyrics via `useTrackLyrics` — so opening it no longer needs to
  // force the right-edge LyricsPanel open the way the old karaoke
  // overlay did.
  const openImmersive = useCallback((tab: "nowPlaying" | "lyrics") => {
    setImmersiveInitialTab(tab);
    setImmersiveStartsInTheater(false);
    setImmersiveOpen(true);
    noteDiscovery("immersive");
  }, []);
  // Theater mode for this visit, leaving the stored setting as it was: the
  // "What's new" panel shows it, and a next opening of the view is not
  // fullscreen because of a try. The view's Tv button still writes it.
  const openTheater = useCallback(() => {
    setImmersiveInitialTab("nowPlaying");
    setImmersiveStartsInTheater(true);
    setImmersiveOpen(true);
    noteDiscovery("immersive");
  }, []);
  const closeImmersive = useCallback(() => {
    setImmersiveOpen(false);
  }, []);
  // Back-compat aliases — callsites (PlayerBar cover action, LyricsPanel
  // maximize button) keep their existing names; both now open/close the
  // one merged immersive view.
  const openFullscreenNowPlaying = useCallback(
    () => openImmersive("nowPlaying"),
    [openImmersive],
  );
  const openFullscreenLyrics = useCallback(
    () => openImmersive("lyrics"),
    [openImmersive],
  );
  const closeFullscreenNowPlaying = closeImmersive;
  const closeFullscreenLyrics = closeImmersive;

  const refreshOutputDevices = useCallback(async () => {
    try {
      const list = await playerListOutputDevices();
      setOutputDevices(list);
    } catch (err) {
      console.error("[PlayerContext] refresh output devices failed", err);
    }
  }, []);

  // Background-prime the Deezer/Last.fm cache for the current artist.
  // This used to live in NowPlayingPanel, but that only fired when the
  // panel was open — closing it meant the artist grid in LibraryView
  // never got a picture for tracks the user actually played. Calling
  // it here is cheap (the backend cache hit short-circuits the network
  // path within ~10 ms when the row is fresh).
  useEffect(() => {
    const artistId = currentTrack?.artist_id;
    if (artistId == null) return;
    enrichArtistDeezer(artistId).catch(() => {});
  }, [currentTrack?.artist_id]);

  // Pre-fetch the device list at mount. Re-runs on profile switch
  // because `current_output_device` is per-profile (the persisted
  // pick lives in `profile_setting`), so the active row in the
  // cached list could change when the user swaps profiles.
  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect
    void refreshOutputDevices();
  }, [activeProfile, refreshOutputDevices]);

  return (
    <PlayerContext.Provider
      value={{
        activeRightPanel,
        isQueueOpen,
        toggleQueue,
        isNowPlayingOpen,
        toggleNowPlaying,
        isLyricsOpen,
        toggleLyrics,
        openRightPanel,
        closeRightPanel,
        transcriptEpisodeId,
        openTranscript,
        isDeviceMenuOpen,
        toggleDeviceMenu,
        immersiveOpen,
        immersiveInitialTab,
        immersiveStartsInTheater,
        openImmersive,
        openTheater,
        closeImmersive,
        openFullscreenNowPlaying,
        closeFullscreenNowPlaying,
        openFullscreenLyrics,
        closeFullscreenLyrics,
        outputDevices,
        refreshOutputDevices,
        playbackState,
        isPlaying,
        currentTrack,
        currentRadioStation,
        durationMs,
        volume,
        setVolume,
        toggleMute,
        playbackSpeed,
        setPlaybackSpeed,
        keepPitch,
        setKeepPitch,
        pitchSemitones,
        setPitchSemitones,
        deviceSampleRate,
        deviceChannels,
        outputMode,
        playbackAlert,
        dismissPlaybackAlert,
        isShuffled,
        toggleShuffle,
        shuffleMode,
        cycleShuffleMode,
        repeatMode,
        cycleRepeatMode,
        playTracks,
        togglePlayback,
        next,
        previous,
        seek,
        setSeeking,
      }}
    >
      {children}
    </PlayerContext.Provider>
  );
}
