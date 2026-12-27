import { useEffect } from "react";

import { usePlayer } from "../../../hooks/usePlayer";
import { ExtraOutputsPanel } from "../../player/ExtraOutputsPanel";

/**
 * Settings → Audio → Audio output: the simultaneous audio outputs, the
 * same panel as the player bar's device menu, with what there is to know
 * about them underneath.
 */
export function ExtraOutputsCard() {
  const { refreshOutputDevices } = usePlayer();
  // The device menu reads the devices again each time it opens; so does
  // this page, for a device plugged in since.
  useEffect(() => {
    void refreshOutputDevices();
  }, [refreshOutputDevices]);

  return (
    <div
      id="settings-card-extraOutputs"
      tabIndex={-1}
      className="settings-block scroll-mt-6 text-zinc-800 focus-visible:outline-emerald-500 dark:text-zinc-200"
    >
      <ExtraOutputsPanel settings />
    </div>
  );
}
