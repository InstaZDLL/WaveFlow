import { useProfileBooleanSetting } from "./useProfileSetting";
import { SETTINGS } from "../lib/settingsRegistry";

const KEY = "ui.detail_rating_column";

/** Broadcast after a successful write so every mounted consumer (the
 *  Settings card, the album page, the playlist page) re-reads in one go. */
export const DETAIL_RATING_COLUMN_EVENT = "waveflow:detail-rating-column";

const DEFAULT_ENABLED = SETTINGS[KEY].defaultValue;

export interface DetailRatingColumn {
  enabled: boolean;
  /** `false` until the active profile's choice is known. */
  ready: boolean;
  setEnabled: (next: boolean) => Promise<void>;
}

/**
 * Per-profile preference: a Rating column in the track lists of the album
 * and playlist pages (issue #1201), with the same in-place stars as the
 * library's Tracks tab. Default OFF: those lists stay as they were until
 * someone asks for it.
 *
 * Concurrency, profile isolation and rollback all live in
 * [`useProfileSetting`](./useProfileSetting.ts).
 */
export function useDetailRatingColumn(): DetailRatingColumn {
  const { value, ready, setValue } = useProfileBooleanSetting({
    key: KEY,
    defaultValue: DEFAULT_ENABLED,
    event: DETAIL_RATING_COLUMN_EVENT,
    label: "useDetailRatingColumn",
  });
  return { enabled: value, ready, setEnabled: setValue };
}
