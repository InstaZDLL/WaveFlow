import { SETTINGS } from "../lib/settingsRegistry";
import type { PlaybackPreference } from "../lib/tauri/remoteServer";
import { useProfileSetting, type ProfileSetting } from "./useProfileSetting";

export const REMOTE_PLAYBACK_PREFERENCE_KEY = "remote.playback_preference";

/** Broadcast so every mounted consumer re-reads after a write. */
export const REMOTE_PLAYBACK_PREFERENCE_EVENT =
  "waveflow:remote-playback-preference";

const DEFAULT_PREFERENCE: PlaybackPreference =
  SETTINGS[REMOTE_PLAYBACK_PREFERENCE_KEY].defaultValue;

/** Same rule as the backend, which reads this row when it creates a link:
 *  anything unrecognised plays the local file. */
export function parsePlaybackPreference(raw: string | null): PlaybackPreference {
  return raw === "server_first" ? "server_first" : DEFAULT_PREFERENCE;
}

/**
 * Where a local/server link created from now on plays from. The backend
 * reads the row itself when "Find matches", a confirmed pair or an import
 * writes a link; a link that exists keeps its own preference until the
 * card's "Apply to all links" or its own row changes it.
 */
export function useRemotePlaybackPreference(): ProfileSetting<PlaybackPreference> {
  return useProfileSetting<PlaybackPreference>({
    key: REMOTE_PLAYBACK_PREFERENCE_KEY,
    defaultValue: DEFAULT_PREFERENCE,
    parse: parsePlaybackPreference,
    serialize: (value) => value,
    valueType: "string",
    event: REMOTE_PLAYBACK_PREFERENCE_EVENT,
    label: "useRemotePlaybackPreference",
  });
}
