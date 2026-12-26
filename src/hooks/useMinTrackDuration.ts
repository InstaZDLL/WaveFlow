import { SETTINGS } from "../lib/settingsRegistry";
import { useProfileSetting, type ProfileSetting } from "./useProfileSetting";

/** Its own broadcast channel, as every preference has. */
export const MIN_TRACK_DURATION_EVENT = "waveflow:min-track-duration";

/** The longest minimum, in seconds; the scan clamps to the same. */
export const MAX_MIN_TRACK_DURATION_S = 3600;

/**
 * Whole seconds, 0 for "every file enters". Read the way the scan reads the
 * row (`commands/scan/short_files.rs`), so what Settings shows is what the
 * scan applies.
 */
export function parseMinTrackDuration(raw: string | null): number {
  const value = raw !== null && /^\+?\d+$/.test(raw.trim()) ? Number(raw) : 0;
  return Math.min(value, MAX_MIN_TRACK_DURATION_S);
}

/**
 * The length under which a new file does not enter the library, in seconds;
 * 0 when they all do. The backend reads it when a scan starts.
 */
export function useMinTrackDuration(): ProfileSetting<number> {
  return useProfileSetting<number>({
    key: "library.min_track_duration_s",
    defaultValue: SETTINGS["library.min_track_duration_s"].defaultValue,
    parse: parseMinTrackDuration,
    serialize: String,
    valueType: "int",
    event: MIN_TRACK_DURATION_EVENT,
    label: "useMinTrackDuration",
  });
}
