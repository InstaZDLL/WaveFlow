import { useEffect, useState } from "react";
import { getReleaseWebviewInTray } from "../lib/tauri/preferences";
import { SETTING_WRITTEN_EVENT } from "../lib/settingWrites";
import { SETTINGS } from "../lib/settingsRegistry";

/**
 * `app.release_webview_in_tray`, as the backend holds it: read at mount and
 * again after every settings write this window makes (the switch, the
 * Settings reset), so a view mounted while a write was under way ends on the
 * value written. `null` until the first read answers; the registry's
 * default when it fails.
 */
export function useReleaseWebviewInTray(): boolean | null {
  const [enabled, setEnabled] = useState<boolean | null>(null);

  useEffect(() => {
    let disposed = false;
    // Counted per read so an older answer landing late is dropped.
    let latest = 0;
    const read = () => {
      const ticket = ++latest;
      getReleaseWebviewInTray()
        .then((value) => {
          if (!disposed && ticket === latest) setEnabled(value);
        })
        .catch((err) => {
          console.error("[Settings] load release_webview_in_tray", err);
          // The default rather than nothing: a failed read must not leave
          // the switch waiting for good.
          if (!disposed && ticket === latest) {
            setEnabled(SETTINGS["app.release_webview_in_tray"].defaultValue);
          }
        });
    };
    read();
    window.addEventListener(SETTING_WRITTEN_EVENT, read);
    return () => {
      disposed = true;
      window.removeEventListener(SETTING_WRITTEN_EVENT, read);
    };
  }, []);

  return enabled;
}
