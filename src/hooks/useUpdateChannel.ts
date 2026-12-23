import { useCallback } from "react";
import { UPDATE_CHANNEL } from "../lib/settingSources";
import { setUpdateChannel, type UpdateChannel } from "../lib/tauri/updater";
import { useKeptSetting } from "./useKeptSetting";

export interface UpdateChannelState {
  /** `null` until it has been read. */
  channel: UpdateChannel | null;
  setChannel: (next: UpdateChannel) => Promise<void>;
}

/**
 * Hook backing the Settings → Diagnostics "beta channel" toggle. The
 * channel is an app-wide preference (`app_setting['updater.channel']`).
 */
export function useUpdateChannel(): UpdateChannelState {
  const { value: channel, change } = useKeptSetting(UPDATE_CHANNEL);
  const setChannel = useCallback(
    async (next: UpdateChannel) => {
      // Already in the desired state — idempotent success, nothing to persist.
      if (next === channel) return;
      const outcome = await change({
        apply: () => next,
        write: setUpdateChannel,
      });
      // Thrown so callers can skip post-success effects (e.g. the Settings
      // card's updater re-check) when the write didn't land.
      if (!outcome.saved) throw outcome.error;
    },
    [channel, change],
  );
  return { channel, setChannel };
}
