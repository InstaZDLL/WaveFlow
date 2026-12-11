import { createContext, useContext, useSyncExternalStore } from "react";

import {
  getPlayerPosition,
  subscribePlayerPosition,
} from "./usePlayerPosition";

/**
 * The time the lyrics follow, when it is not the player's: a track's music
 * video plays the song on a timeline of its own (an intro, a scene, maybe a
 * few percent fast), and the lyrics shown beside it follow the song's moment
 * in the clip, `(clip − offset) × speed`, not the paused track's position.
 *
 * Everything here is in **song** milliseconds, so the lines, the words and
 * the interludes keep their own stamps and the whole lyrics stack reads the
 * clock as it reads the player's.
 */
export interface LyricsClock {
  /** Told of every change of {@link getPositionMs}. */
  subscribe(listener: () => void): () => void;
  /** The song's position as last reported: the same value until the next
   *  notification, so it can be a store snapshot. */
  getPositionMs(): number;
  /** The song's position now, read live, for a frame loop (the karaoke
   *  fill), which cannot wait for the next report. */
  estimate(): number;
  playing: boolean;
  /** Song milliseconds per elapsed millisecond. */
  speed: number;
}

/**
 * The clock the lyrics under it follow; `null`, the default, is the
 * player's. Provided by the immersive view while a music video plays beside
 * its lyrics, so the karaoke fill and the held notes deep in the column
 * follow the clip with the line tracking that the view reads itself.
 */
export const LyricsClockContext = createContext<LyricsClock | null>(null);

/** The clock in force: the context's, or none (the player's). */
export function useLyricsClock(): LyricsClock | null {
  return useContext(LyricsClockContext);
}

/**
 * The position the lyrics follow, in song milliseconds: `explicit`'s when
 * one is given (a component above its own provider, which has to name the
 * clock it reads), the context's otherwise, the player's without either.
 * Re-renders the caller on each report, as {@link usePlayerPosition} does.
 */
export function useLyricsPosition(explicit?: LyricsClock | null): number {
  const context = useLyricsClock();
  const clock = explicit === undefined ? context : explicit;
  return useSyncExternalStore(
    clock ? clock.subscribe : subscribePlayerPosition,
    clock ? clock.getPositionMs : getPlayerPosition,
  );
}
