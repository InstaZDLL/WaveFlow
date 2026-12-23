import { useProfileBooleanSetting } from "./useProfileSetting";
import { SETTINGS } from "../lib/settingsRegistry";

const KEY = "lyrics.fullscreen_sync_centered";

/**
 * Window event broadcast after a successful write so any other
 * mounted consumer (the Settings card + the FullscreenLyrics view
 * itself) re-reads from the same profile_setting in one go.
 */
export const FULLSCREEN_LYRICS_CENTERING_EVENT =
  "waveflow:fullscreen-lyrics-centering";

const DEFAULT_CENTERED = SETTINGS[KEY].defaultValue;

export interface FullscreenLyricsCentering {
  centered: boolean;
  /** `false` until the active profile's choice is known. */
  ready: boolean;
  setCentered: (next: boolean) => Promise<void>;
}

/**
 * Per-profile preference for centering the *synced* lyrics view in
 * the fullscreen overlay (#168). The plain (un-synced) lyrics are
 * already centered — flipping this aligns the synced view to match.
 *
 * Default OFF so existing users see no change unless they opt in via
 * Settings → Appearance.
 */
export function useFullscreenLyricsCentering(): FullscreenLyricsCentering {
  const { value, ready, setValue } = useProfileBooleanSetting({
    key: KEY,
    defaultValue: DEFAULT_CENTERED,
    event: FULLSCREEN_LYRICS_CENTERING_EVENT,
    label: "useFullscreenLyricsCentering",
  });
  return { centered: value, ready, setCentered: setValue };
}
