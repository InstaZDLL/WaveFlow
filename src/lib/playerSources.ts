import type { Track } from "./tauri/track";

/**
 * Discriminate a Web Radio session from a library track and from the
 * remote queue. Centralised here so the contract stays in one place — every
 * UI surface that needs to gate behaviour on "is this a live radio
 * stream" (PlayerBar cover icon, PlaybackControls disabling
 * Previous/Next/Shuffle/Repeat, future Now Playing surfaces) imports
 * from here instead of pattern-matching display fields ad-hoc.
 *
 * The contract uses BOTH invariants together so a single drift
 * elsewhere can't break the check:
 *
 * - `id < 0` is the backend sentinel for non-library tracks. It is
 *   assigned by `commands::player::next_radio_track_id` (a negative
 *   monotonic counter) for radio AND for remote-queue tracks, so
 *   `id < 0` alone can't tell those two apart.
 *
 * - `codec === "Web Radio"` is the discriminator. Hardcoded by
 *   `radioMetadataToTrack` in `PlayerContext.tsx`; the equivalent
 *   field for a remote track is `"Remote server"`, and for local
 *   tracks it's `null` or a real codec name (`"FLAC"`, `"MP3"`).
 *
 * If either invariant ever changes, update this helper — every caller
 * picks up the new check automatically.
 */
export function isRadioTrack(track: Track | null): boolean {
  if (track === null) return false;
  return track.id < 0 && track.codec === "Web Radio";
}

/**
 * A track from the remote play queue (RFC-005). Shares the negative-id
 * URL-stream path with radio but is one entry of a queue that advances, so
 * it must NOT inherit radio's Previous/Next disabling — those drive the
 * remote queue in the backend. Same two-invariant contract as
 * {@link isRadioTrack}; the `codec` sentinel is `"Remote server"`, set by
 * `radioMetadataToTrack` from the event's `is_remote` flag.
 *
 * Shuffle stays off for it (the remote queue has no shuffle yet); Previous
 * / Next / Repeat are on.
 */
export function isRemoteTrack(track: Track | null): boolean {
  if (track === null) return false;
  return track.id < 0 && track.codec === "Remote server";
}

/**
 * A file the user opened without importing it. It plays under the same
 * negative sentinel id, and is the one such source with a `file_path`
 * (`radioMetadataToTrack` leaves it empty for radio and remote tracks).
 * Like a remote track it is one entry of a queue that advances: Previous /
 * Next / Repeat stay on, Shuffle off.
 */
export function isFileTrack(track: Track | null): boolean {
  if (track === null) return false;
  return track.id < 0 && track.file_path !== "";
}

/**
 * A podcast episode. It plays under the same negative sentinel id, with
 * `"Podcast"` as its `codec`, set by `radioMetadataToTrack` from the event's
 * `is_podcast` flag. One entry of a queue that advances: Previous / Next stay
 * on, Shuffle off, and its timeline is bounded and seekable.
 */
export function isPodcastTrack(track: Track | null): boolean {
  if (track === null) return false;
  return track.id < 0 && track.codec === "Podcast";
}

/**
 * The episode the player holds. A stopped player still names what it played last,
 * but no longer holds it, so that one answers like any other row.
 */
export function episodeInPlayer(
  track: Track | null,
  playbackState: string,
): number | null {
  if (!isPodcastTrack(track)) return null;
  if (playbackState === "idle" || playbackState === "ended") return null;
  return track?.podcast_episode_id ?? null;
}

/** The bound server's episode the player holds, under the same rule. */
export function serverEpisodeInPlayer(
  track: Track | null,
  playbackState: string,
): string | null {
  if (!isPodcastTrack(track)) return null;
  if (playbackState === "idle" || playbackState === "ended") return null;
  return track?.podcast_server_episode_id ?? null;
}

/** An episode of this profile. Chapters and a transcript are for these alone: a bound
 *  server's has neither, so nothing should offer them for it. */
export function isLocalPodcastTrack(track: Track | null): boolean {
  return isPodcastTrack(track) && track?.podcast_episode_id != null;
}

/**
 * Which queue in memory `track` belongs to ({@link DETACHED_QUEUES}), or `null`
 * when it is not one's: a library track, or radio, which has no queue.
 */
export function detachedQueueOf(
  track: Track | null,
): "remote" | "file" | "podcast" | null {
  if (isRemoteTrack(track)) return "remote";
  if (isFileTrack(track)) return "file";
  if (isPodcastTrack(track)) return "podcast";
  return null;
}

/**
 * Any track with no library row — radio, a remote-queue track, a file
 * played without importing it, a podcast episode. Surfaces that gate a library affordance
 * (♥ like, artist slideshow, "go to album", start radio) on
 * `!isRadioTrack` should use this instead, or they light those up where
 * they would fail. The transport controls are the deliberate exception:
 * remote tracks and files advance, so they check the kinds apart.
 */
export function isStreamTrack(track: Track | null): boolean {
  return (
    isRadioTrack(track) ||
    isRemoteTrack(track) ||
    isFileTrack(track) ||
    isPodcastTrack(track)
  );
}

/**
 * Why `track` cannot go in a playlist of the library, or `null` when it can:
 * a playlist holds rows of `track`, which none of these has.
 */
export function playlistRefusal(
  track: Track,
): "radio" | "podcast" | "file" | "server" | null {
  if (isRadioTrack(track)) return "radio";
  if (isPodcastTrack(track)) return "podcast";
  if (isFileTrack(track)) return "file";
  if (isRemoteTrack(track)) return "server";
  return null;
}
