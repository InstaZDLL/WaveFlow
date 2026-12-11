import { useCallback, useEffect, useMemo, useState } from "react";

import {
  clipPositionNow,
  clipState,
  isClipOfTrack,
  seekClip,
  subscribeClip,
  useClipState,
} from "../lib/clipPlayer";
import { isStreamTrack } from "../lib/playerSources";
import { alignTrackClip, cancelClipAlignment } from "../lib/tauri/clip";
import type { Track } from "../lib/tauri/track";
import type { LyricsClock } from "./useLyricsClock";

/**
 * A clip whose length is within this much of the track's is taken as the
 * album version, its time as the song's. Measured on six clips of a library
 * (#1073 follow-up): the two within a second and a half of their track
 * played the song 37 ms late and 73 ms early, under a lyric line's grain;
 * the four others ran 5 to 63 seconds longer, an intro or a scene ahead of the
 * song.
 */
export const SAME_LENGTH_MS = 1500;

/** How the lyrics of the playing track follow its open music video. */
export type ClipLyricsSync =
  /** No clip of this track is open: the lyrics follow the player. */
  | { status: "none" }
  /** The clip's length is not known yet, or the alignment is running. */
  | { status: "pending" }
  /** The song plays at `(clip − offsetMs) × speed` in the clip. */
  | { status: "synced"; offsetMs: number; speed: number }
  /** No mapping can be trusted: the lyrics are shown, not followed. */
  | { status: "unsynced" };

const NONE: ClipLyricsSync = { status: "none" };
const PENDING: ClipLyricsSync = { status: "pending" };
const UNSYNCED: ClipLyricsSync = { status: "unsynced" };
const SAME_TIME: ClipLyricsSync = { status: "synced", offsetMs: 0, speed: 1 };

/**
 * Whether, and how, the lyrics of `track` follow the music video open over
 * it (the immersive view, where the clip plays in the cover's place beside
 * the lyrics):
 *
 * - the **same length** as the track (within {@link SAME_LENGTH_MS}): the
 *   clip's time is the song's, as it always was;
 * - **another length**, for a local clip of a library track: the backend
 *   matches the two sounds (`align_track_clip`) and answers an offset and a
 *   speed, with whether to trust them;
 * - a clip on a share or from a server, or a track that is not a library
 *   file, is not aligned — reading the whole file to match it would mean
 *   downloading it — and a clip of another length there is not followed.
 *
 * Returns that answer, the {@link LyricsClock} the lyrics follow when it is
 * a mapping, and a seek that puts the clip at a moment of the song (a lyric
 * line picked), the track itself waiting paused under the clip.
 */
export function useClipLyricsSync(track: Track | null): {
  sync: ClipLyricsSync;
  clock: LyricsClock | null;
  seekToSong: (songMs: number) => void;
} {
  const { clip, durationMs, paused } = useClipState();
  const ofTrack = clip !== null && isClipOfTrack(clip, track);
  const session = ofTrack ? clip.session : null;
  const trackMs = track?.duration_ms ?? 0;
  const localPath =
    ofTrack && clip.source.kind === "local" ? clip.source.localPath : null;
  const alignable =
    localPath !== null && track !== null && !isStreamTrack(track);

  // What is known without asking the backend.
  let known: ClipLyricsSync | null;
  if (session === null) known = NONE;
  else if (durationMs <= 0) known = PENDING;
  else if (trackMs > 0 && Math.abs(durationMs - trackMs) <= SAME_LENGTH_MS)
    known = SAME_TIME;
  else if (!alignable) known = UNSYNCED;
  else known = null;
  const ask = known === null && session !== null;
  const trackId = clip?.trackId ?? null;

  const [answer, setAnswer] = useState<{
    session: number;
    sync: ClipLyricsSync;
  } | null>(null);
  useEffect(() => {
    if (!ask || session === null || trackId === null || localPath === null)
      return;
    let active = true;
    alignTrackClip(trackId, localPath)
      .then((found) => {
        if (!active) return;
        setAnswer({
          session,
          sync:
            found?.confident === true &&
            Number.isFinite(found.offsetMs) &&
            Number.isFinite(found.speed) &&
            found.speed > 0
              ? {
                  status: "synced",
                  offsetMs: found.offsetMs,
                  speed: found.speed,
                }
              : UNSYNCED,
        });
      })
      .catch((err) => {
        console.error("[useClipLyricsSync] clip alignment failed", err);
        if (active) setAnswer({ session, sync: UNSYNCED });
      });
    return () => {
      active = false;
      // The clip closed or changed before the answer: the decode for it is
      // stopped. Nothing happens to an alignment already finished.
      void cancelClipAlignment().catch(() => undefined);
    };
  }, [ask, session, trackId, localPath]);

  const sync = known ?? (answer?.session === session ? answer.sync : PENDING);

  const offsetMs = sync.status === "synced" ? sync.offsetMs : null;
  const speed = sync.status === "synced" ? sync.speed : null;
  const clock = useMemo<LyricsClock | null>(() => {
    if (offsetMs === null || speed === null) return null;
    const toSong = (clipMs: number) => (clipMs - offsetMs) * speed;
    return {
      subscribe: subscribeClip,
      getPositionMs: () => toSong(clipState().positionMs),
      estimate: () => toSong(clipPositionNow()),
      playing: !paused,
      speed,
    };
  }, [offsetMs, speed, paused]);

  const seekToSong = useCallback(
    (songMs: number) => {
      if (offsetMs === null || speed === null) return;
      seekClip(Math.max(0, songMs / speed + offsetMs));
    },
    [offsetMs, speed],
  );

  return { sync, clock, seekToSong };
}
