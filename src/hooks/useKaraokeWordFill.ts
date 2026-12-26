import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useReducer,
  useRef,
} from "react";
import { usePlaybackClock } from "./usePlaybackClock";
import { usePrefersReducedMotion } from "./usePrefersReducedMotion";
import type { LyricsWord } from "../lib/tauri/lyrics";

/** CSS custom property the fill layer's `clip-path` reads. */
const FILL_VAR = "--kw-fill";

/**
 * Drives the progressive sweep across the active karaoke word (issue
 * #491) — a continuous fill rather than the per-word step the column
 * used before.
 *
 * Two problems this solves, both invisible in a naive implementation:
 *
 * 1. **The position only arrives at 4 Hz.** The decoder throttles
 *    `player:position` to one event per 250 ms
 *    ([`POSITION_EMIT_INTERVAL`](../../src-tauri/crates/app/src/audio/decoder/mod.rs)),
 *    so painting straight from `positionMs` would advance the fill in
 *    250 ms steps — worse than the old discrete highlight, not better.
 *    Every frame extrapolates from the last event instead
 *    ({@link usePlaybackClock}), scaled by `playbackSpeed` so the sweep
 *    still tracks at 0.5× or 2×.
 * 2. **A frame-rate React update would re-render the world.**
 *    `useTrackLyrics` is shared by the immersive column and the side
 *    panel, and the column renders every line — so `setState` per frame
 *    would re-render both trees ~60 times a second. Nothing here touches
 *    React state: the loop writes a CSS variable straight onto the one
 *    element it owns, and the browser handles the rest.
 *
 * Returns a ref callback to attach to the active word's element **only**.
 * Attaching it to a word means "this one is being sung"; React detaches
 * it as the active word moves on, which restarts the loop against the
 * new bounds.
 *
 * Falls back to no fill (the caller keeps its discrete styling) when
 * motion is reduced, when the word has no usable duration, or when
 * playback is paused mid-word.
 */
export function useKaraokeWordFill(word: LyricsWord | null | undefined) {
  const { estimate, positionMs, isPlaying, playbackSpeed } = usePlaybackClock();
  const reduceMotion = usePrefersReducedMotion();

  const elRef = useRef<HTMLElement | null>(null);
  // The element the effect below last ran for, and the word it was running.
  const filledRef = useRef<{
    el: HTMLElement | null;
    start: number;
    end: number;
  } | null>(null);
  const [remounts, elementReplaced] = useReducer((n: number) => n + 1, 0);

  const start = word?.timeMs ?? -1;
  // `fillEndMs` first: an estimated last word stays active until the line
  // hands over but finishes its fill earlier (see `LyricsWord`).
  const end = word?.fillEndMs ?? word?.endMs ?? -1;
  // A word needs a real, forward-going, *finite* span to sweep across.
  // `endMs` is normally filled in by `fillLineAndWordEnds`, but the last
  // word of the last line can stay -1, a sloppy source can stamp two
  // words at the same millisecond, and `LyricsWord`'s contract allows
  // `+∞` for a final word — which passes `end > start` while making every
  // ratio 0, so the word would never light up at all.
  const hasSpan =
    Number.isFinite(start) && Number.isFinite(end) && start >= 0 && end > start;

  useEffect(() => {
    const el = elRef.current;
    filledRef.current = { el, start, end };
    if (!el) return;
    if (reduceMotion || !hasSpan) {
      // Leave the variable unset so the fill layer stays collapsed and
      // the caller's discrete styling shows through unchanged.
      el.style.removeProperty(FILL_VAR);
      return;
    }

    let raf = 0;
    const paint = () => {
      // Paused, the estimate holds where it is instead of drifting to the
      // end of the word.
      const estimated = estimate();
      const ratio = (estimated - start) / (end - start);
      const clamped = ratio <= 0 ? 0 : ratio >= 1 ? 1 : ratio;
      el.style.setProperty(FILL_VAR, `${(clamped * 100).toFixed(2)}%`);
      // Stop at a full word: there is nothing left to move, and a long
      // word would otherwise hold a frame callback for its whole tail.
      // Safe because `positionMs` is a dependency of this effect — a seek
      // backwards inside the same word re-runs it and repaints from the
      // new anchor, which is what stopping here used to break.
      if (isPlaying && clamped < 1) raf = requestAnimationFrame(paint);
    };
    paint();

    return () => {
      if (raf) cancelAnimationFrame(raf);
      // Hand the element back in a neutral state — it may be reused for
      // a different word before React drops it.
      el.style.removeProperty(FILL_VAR);
    };
    // `positionMs` is a dependency on purpose. It only changes at 4 Hz, so
    // re-running this is cheap, and it's what repaints after a seek while
    // *paused* — no loop is running then, and the clock's anchor is a
    // ref, which by itself repaints nothing.
  }, [
    start,
    end,
    hasSpan,
    isPlaying,
    playbackSpeed,
    reduceMotion,
    positionMs,
    estimate,
    remounts,
  ]);

  // The same word in another element (the desktop lyrics turning line
  // wrapping on or off): nothing the effect above depends on has changed, and
  // paused, nothing will, so the new element would stay unfilled. Looked at
  // after a render of the component that owns the words, never per frame, and
  // it renders again in that one case: a word handing over to the next
  // changes `start`, which is enough.
  useLayoutEffect(() => {
    const el = elRef.current;
    const filled = filledRef.current;
    if (!el || !filled || filled.el === el) return;
    if (filled.start !== start || filled.end !== end) return;
    filledRef.current = { el, start, end };
    elementReplaced();
  });

  // The sweep starts at the word's start edge, the right one in a
  // right-to-left line (`app.css` reads `data-kw-dir`). Not `:dir(rtl)`
  // in the stylesheet: the build lowers it to `:lang()` for older
  // engines, which follows the interface's language rather than the
  // line's text. Read after every render of the component that owns the
  // words, not only as the element attaches: lyrics fetched again can
  // put another script in the same line under the same word element,
  // which React keeps. Reading the computed direction is a style read,
  // no layout, and the attribute is only written when it changes.
  useLayoutEffect(() => {
    const el = elRef.current;
    if (!el) return;
    const dir = getComputedStyle(el).direction;
    if (el.dataset.kwDir !== dir) el.dataset.kwDir = dir;
  });

  return useCallback((el: HTMLElement | null) => {
    elRef.current = el;
  }, []);
}
