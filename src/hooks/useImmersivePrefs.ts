import { useMemo } from "react";
import { useProfileRows, type ProfileRowsOptions } from "./useProfileRows";
import { SETTINGS, type SettingKey } from "../lib/settingsRegistry";

/**
 * Per-profile preferences for the immersive view (issue #328).
 *
 * - `mergedLyrics` — show the lyrics as a side column next to the
 *   now-playing cover/transport so the user can switch tracks while
 *   reading. OFF falls back to the single view with a lyrics toggle. (The merged layout also collapses
 *   to single-column automatically on narrow windows regardless of this
 *   flag — see `ImmersiveView`.)
 * - `useNativeFullscreen` — drive the OS window into real fullscreen
 *   (`setFullscreen(true)`) on open, restoring the prior window state on
 *   close. OFF keeps the in-window overlay so multi-monitor users can
 *   still see the rest of their desktop.
 * - `hideEmptyLyrics` — in the merged layout, close the lyrics column
 *   for a track that has none, so the now-playing side takes the room
 *   (#794). OFF by default: some prefer a layout that does not change
 *   from one track to the next.
 * - `theaterMode` — the view as a display to read from across the room
 *   (larger, full screen, the tracklist beside the cover, the controls
 *   hidden while idle, the screen kept on). Toggled from the view itself
 *   too, and remembered, so a TV setup opens straight into it.
 * - `queueColumn` — in the merged layout, the play queue in a column of
 *   its own while the lyrics stay in theirs, when the window has room for
 *   the three (discussion #1268). OFF by default; toggled from the view
 *   too, and remembered.
 *
 * Lives in `profile_setting` (not `app_setting`) to sit next to the
 * sibling appearance prefs — player-bar layout, cover action,
 * fullscreen-lyrics centering, Wrapped banner — which are all
 * per-profile and read through the same generic wrapper.
 */
export interface ImmersivePrefs {
  mergedLyrics: boolean;
  useNativeFullscreen: boolean;
  hideEmptyLyrics: boolean;
  theaterMode: boolean;
  queueColumn: boolean;
  /** False until the prefs are known. Consumers that take an
   *  OS-level action on a pref (native fullscreen) MUST wait for this —
   *  acting on the optimistic defaults would briefly flash a user who
   *  disabled the pref into fullscreen before the real value lands. */
  loaded: boolean;
}

const DEFAULTS: ImmersivePrefs = {
  // `mergedLyrics` ON: the lyrics column is shown to everyone rather than
  // left for the few who find the setting; the classic single view is one
  // switch away in Settings. `useNativeFullscreen` stays opt-in so the
  // view keeps to its window and a second monitor stays usable.
  mergedLyrics: SETTINGS["immersive.merged_lyrics"].defaultValue,
  useNativeFullscreen: SETTINGS["immersive.use_native_fullscreen"].defaultValue,
  hideEmptyLyrics: SETTINGS["immersive.hide_empty_lyrics"].defaultValue,
  theaterMode: SETTINGS["immersive.theater_mode"].defaultValue,
  queueColumn: SETTINGS["immersive.queue_column"].defaultValue,
  loaded: false,
};

type StoredPrefs = Omit<ImmersivePrefs, "loaded">;

export const IMMERSIVE_PREF_KEYS = {
  mergedLyrics: "immersive.merged_lyrics",
  useNativeFullscreen: "immersive.use_native_fullscreen",
  hideEmptyLyrics: "immersive.hide_empty_lyrics",
  theaterMode: "immersive.theater_mode",
  queueColumn: "immersive.queue_column",
} as const satisfies Record<keyof StoredPrefs, SettingKey>;

/** Window event the Settings card dispatches after a write so every
 *  mounted consumer re-reads in one go. */
export const IMMERSIVE_PREFS_EVENT = "waveflow:immersive-prefs-changed";

function parseBool(raw: string | null, fallback: boolean): boolean {
  if (raw == null) return fallback;
  return raw === "1" || raw === "true";
}

const ROWS: ProfileRowsOptions = {
  keys: Object.values(IMMERSIVE_PREF_KEYS),
  events: [IMMERSIVE_PREFS_EVENT],
  label: "useImmersivePrefs",
};

/**
 * React hook returning the resolved immersive prefs for the active
 * profile. Re-reads on `waveflow:immersive-prefs-changed` AND when the
 * active profile changes (the prefs are per-profile, so a switch must
 * re-read against the new pool). Until a profile's prefs are known they
 * are the defaults with `loaded` false, never the previous profile's.
 * Read failures are swallowed (console error) so a backend hiccup keeps
 * the last good value instead of forcing defaults mid-session.
 */
export function useImmersivePrefs(): ImmersivePrefs {
  const { rows, ready } = useProfileRows(ROWS);
  return useMemo(() => {
    const prefs: ImmersivePrefs = { ...DEFAULTS, loaded: ready };
    for (const [prop, key] of Object.entries(IMMERSIVE_PREF_KEYS) as Array<
      [keyof StoredPrefs, string]
    >) {
      prefs[prop] = parseBool(rows[key] ?? null, DEFAULTS[prop]);
    }
    return prefs;
  }, [rows, ready]);
}
