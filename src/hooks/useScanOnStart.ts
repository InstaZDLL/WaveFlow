import { useProfileBooleanSetting } from "./useProfileSetting";
import { SETTINGS } from "../lib/settingsRegistry";

/** Broadcast after the preference is written, by the switch or a reset. */
export const SCAN_ON_START_EVENT = "waveflow:scan-on-start-changed";

/**
 * Settings → "Scan on start": rescan the profile's folders at launch. The
 * backend reads the row once, at the end of its startup, so a change
 * applies from the next launch.
 */
export function useScanOnStart() {
  return useProfileBooleanSetting({
    key: "library.scan_on_start",
    defaultValue: SETTINGS["library.scan_on_start"].defaultValue,
    event: SCAN_ON_START_EVENT,
    label: "useScanOnStart",
  });
}
