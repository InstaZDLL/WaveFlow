import { useMemo } from "react";
import { useProfileRows, type ProfileRowsOptions } from "./useProfileRows";
import { SETTINGS, type SettingKey } from "../lib/settingsRegistry";

/**
 * What clicking the small cover thumbnail on the left side of the
 * player bar does. Mirrors common patterns from Spotify (opens the
 * Now Playing right panel) and Apple Music (opens immersive full
 * screen). `none` opts out entirely for users who keep clicking it
 * by accident.
 */
export type CoverAction = "none" | "now_playing" | "immersive";

/**
 * Resolved per-button visibility for the player bar plus the
 * cover-click behaviour. Backed by `profile_setting` rows so the
 * choice is per-listener (a kid's profile may want a calmer bar).
 *
 * Defaults are picked to match the pre-customization behaviour so
 * existing users see zero change after the upgrade. "Add to playlist"
 * came later, and is shown.
 */
export interface PlayerBarLayout {
  showAddToPlaylist: boolean;
  showLyrics: boolean;
  showQueue: boolean;
  showDevice: boolean;
  showMiniPlayer: boolean;
  showImmersive: boolean;
  showEqPreset: boolean;
  showSleepTimer: boolean;
  showAbLoop: boolean;
  showAudioQualityFooter: boolean;
  coverAction: CoverAction;
}

type BoolKey = Exclude<keyof PlayerBarLayout, "coverAction">;

/**
 * Setting keys. Names re-use the existing `ui.show_*` pattern
 * established for sleep-timer / A-B loop pins so legacy code (and
 * any in-flight migrations) keeps working. The cover action lives
 * under its own non-`show_` key because it isn't a boolean.
 */
export const PLAYER_BAR_LAYOUT_KEYS = {
  showAddToPlaylist: "ui.show_add_to_playlist",
  showLyrics: "ui.show_lyrics",
  showQueue: "ui.show_queue",
  showDevice: "ui.show_device",
  showMiniPlayer: "ui.show_mini_player",
  showImmersive: "ui.show_immersive",
  showEqPreset: "ui.show_eq_preset",
  showSleepTimer: "ui.show_sleep_timer",
  showAbLoop: "ui.show_ab_loop",
  showAudioQualityFooter: "ui.show_audio_quality_footer",
} as const satisfies Record<BoolKey, SettingKey>;

export const COVER_ACTION_KEY = "ui.cover_action";

// From the settings registry, which holds every default once.
const DEFAULTS: PlayerBarLayout = {
  ...(Object.fromEntries(
    Object.entries(PLAYER_BAR_LAYOUT_KEYS).map(([prop, key]) => [
      prop,
      SETTINGS[key].defaultValue,
    ]),
  ) as Record<BoolKey, boolean>),
  coverAction: SETTINGS[COVER_ACTION_KEY].defaultValue,
};

/**
 * Unified window event the Settings panel dispatches after any
 * write. Replaces the three feature-specific events used previously
 * (`waveflow:sleep-timer-visibility`, etc.) by re-fetching the full
 * payload. The legacy events are still observed below so any other
 * code that dispatches them keeps triggering a refresh.
 */
export const PLAYER_BAR_LAYOUT_EVENT = "waveflow:playerbar-layout-changed";

function parseBool(raw: string | null, fallback: boolean): boolean {
  if (raw == null) return fallback;
  return raw === "1" || raw === "true";
}

function parseCoverAction(raw: string | null): CoverAction {
  if (raw === "none" || raw === "now_playing" || raw === "immersive") {
    return raw;
  }
  return DEFAULTS.coverAction;
}

const ROWS: ProfileRowsOptions = {
  keys: [...Object.values(PLAYER_BAR_LAYOUT_KEYS), COVER_ACTION_KEY],
  events: [
    PLAYER_BAR_LAYOUT_EVENT,
    "waveflow:sleep-timer-visibility",
    "waveflow:ab-loop-visibility",
    "waveflow:audio-quality-footer-visibility",
  ],
  label: "usePlayerBarLayout",
};

/**
 * React hook returning the resolved player-bar layout for the
 * active profile. Re-reads on the unified
 * `waveflow:playerbar-layout-changed` event and on the legacy
 * per-feature events so old Settings code that still dispatches
 * them isn't silently ignored.
 *
 * Failures are swallowed (with a console error) so a backend hiccup
 * never blanks the player bar — the previous value stays in state.
 */
export function usePlayerBarLayout(): PlayerBarLayout {
  return usePlayerBarLayoutState().layout;
}

/** With `ready`, false until the layout is known: the Settings card shows
 *  no choice before that, where the bar shows the defaults. */
export function usePlayerBarLayoutState(): {
  layout: PlayerBarLayout;
  ready: boolean;
} {
  const { rows, ready } = useProfileRows(ROWS);
  return useMemo(() => {
    const layout: PlayerBarLayout = {
      ...DEFAULTS,
      coverAction: parseCoverAction(rows[COVER_ACTION_KEY] ?? null),
    };
    for (const [prop, key] of Object.entries(PLAYER_BAR_LAYOUT_KEYS) as Array<
      [BoolKey, string]
    >) {
      layout[prop] = parseBool(rows[key] ?? null, DEFAULTS[prop]);
    }
    return { layout, ready };
  }, [rows, ready]);
}
