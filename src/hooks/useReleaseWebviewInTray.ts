import { useEffect, useState } from "react";
import { getReleaseWebviewInTray } from "../lib/tauri/preferences";
import { SETTING_WRITTEN_EVENT } from "../lib/settingWrites";
import { useKeptState, type KeptMemory } from "./useKeptSetting";

const RELEASE_IN_TRAY: KeptMemory<boolean | null> = {
  name: "release webview in tray",
  scope: "app",
  initial: null,
};

/** How long a failed read waits before it is made again. */
const RETRY_MS = 5_000;

/**
 * `app.release_webview_in_tray`, as the backend holds it, and how many reads
 * of it have failed: read at mount and again after every settings write this
 * window makes (the switch, the Settings reset), so a view mounted while a
 * write was under way ends on the value written.
 *
 * `value` is `null` until a read answers, then kept while the window lives. A failed read keeps the last value
 * known rather than taking a default: the backend still holds its own, and
 * reading "off" for it would make the page forget what it keeps for a
 * rebuilt window while the backend can still let it go. It is made again a
 * little later, until one answers. `failures` counts them, for a caller
 * waiting on a read that will not come.
 */
export function useReleaseWebviewInTrayState(): {
  value: boolean | null;
  failures: number;
} {
  const [value, setValue] = useKeptState(RELEASE_IN_TRAY);
  const [failures, setFailures] = useState(0);

  useEffect(() => {
    let disposed = false;
    // Counted per read so an older answer landing late is dropped.
    let latest = 0;
    let retry: number | undefined;
    const read = () => {
      const ticket = ++latest;
      window.clearTimeout(retry);
      retry = undefined;
      getReleaseWebviewInTray()
        .then((answer) => {
          if (!disposed && ticket === latest) setValue(answer);
        })
        .catch((err) => {
          console.error("[Settings] load release_webview_in_tray", err);
          if (disposed || ticket !== latest) return;
          setFailures((n) => n + 1);
          retry = window.setTimeout(read, RETRY_MS);
        });
    };
    read();
    window.addEventListener(SETTING_WRITTEN_EVENT, read);
    return () => {
      disposed = true;
      window.clearTimeout(retry);
      window.removeEventListener(SETTING_WRITTEN_EVENT, read);
    };
  }, [setValue]);

  return { value, failures };
}

/**
 * [`useReleaseWebviewInTrayState`]'s value alone: `null` until a read
 * answers, then the last value the backend gave.
 */
export function useReleaseWebviewInTray(): boolean | null {
  return useReleaseWebviewInTrayState().value;
}
