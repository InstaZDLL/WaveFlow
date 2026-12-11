import { useSyncExternalStore } from "react";

import { useReducedEffects } from "./useEffectsLevel";

/**
 * Reactive `prefers-reduced-motion` read. Surfaces that autoplay motion
 * (the Canvas loop, issue #442) gate on this so a user who asked the OS to
 * reduce motion never gets an unsolicited looping video — they see the
 * static cover instead.
 */
const QUERY = "(prefers-reduced-motion: reduce)";

function subscribe(cb: () => void): () => void {
  if (typeof window === "undefined" || !window.matchMedia) return () => {};
  const mql = window.matchMedia(QUERY);
  mql.addEventListener("change", cb);
  return () => mql.removeEventListener("change", cb);
}

function getSnapshot(): boolean {
  if (typeof window === "undefined" || !window.matchMedia) return false;
  return window.matchMedia(QUERY).matches;
}

export function usePrefersReducedMotion(): boolean {
  return useSyncExternalStore(subscribe, getSnapshot, () => false);
}

/**
 * Whether the motion that follows playback — the lyrics scrolling to the
 * sung line, their lines gliding and words rising, a transcript following
 * the episode — should jump rather than glide: the system asks for less
 * motion, or the app draws reduced effects (`lib/effects.ts`), which stops
 * the animations that never stop. A lyrics column moves at every line for
 * the whole song, and without a GPU each of those glides costs the frames
 * it repaints.
 */
export function useReducedFollowMotion(): boolean {
  const prefersReduced = usePrefersReducedMotion();
  const reducedEffects = useReducedEffects();
  return prefersReduced || reducedEffects;
}
