import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";
import { MemoryStick } from "lucide-react";

import { ToggleSwitch } from "./ToggleSwitch";
import { SETTINGS } from "../../../lib/settingsRegistry";
import { setReleaseWebviewInTray } from "../../../lib/tauri/preferences";
import { useReleaseWebviewInTray } from "../../../hooks/useReleaseWebviewInTray";

/**
 * "Free memory in the background": close-to-tray lets the main window's
 * webview go instead of hiding it, and the window is built again on the way
 * back (`main_window.rs`). Only meaningful while close-to-tray is on, so it
 * is disabled when that is off.
 */
export function ReleaseWebviewInTrayRow({
  minimizeToTray,
}: {
  minimizeToTray: boolean;
}) {
  const { t } = useTranslation();
  // The backend's value, read again after every write this window makes:
  // a row mounted while a write was under way still ends on the value
  // written. `null` until read, and the switch waits for it.
  const stored = useReleaseWebviewInTray();
  const loaded = stored !== null;
  const enabled =
    stored ?? SETTINGS["app.release_webview_in_tray"].defaultValue;
  // The value asked for, until the backend reads it back: a second click
  // before then would flip from the old value, so it waits instead.
  const [pending, setPending] = useState<boolean | null>(null);
  if (pending !== null && stored === pending) setPending(null);
  const saving = pending !== null;

  const toggle = useCallback(() => {
    if (saving || !loaded) return;
    const next = !enabled;
    setPending(next);
    setReleaseWebviewInTray(next).catch((err) => {
      console.error("[Settings] set release_webview_in_tray failed", err);
      setPending(null);
    });
  }, [enabled, loaded, saving]);

  return (
    <div className="settings-row flex items-center justify-between">
      <div className="flex items-center space-x-4">
        <MemoryStick
          size={16}
          className="settings-row-icon"
          aria-hidden="true"
        />
        <div>
          <div className="text-sm font-medium text-zinc-900 dark:text-white">
            {t("settings.releaseWebviewInTray.title")}
          </div>
          <div className="text-xs settings-description">
            {t("settings.releaseWebviewInTray.subtitle")}
          </div>
        </div>
      </div>
      <ToggleSwitch
        enabled={enabled}
        onToggle={toggle}
        disabled={!minimizeToTray || !loaded}
        label={t("settings.releaseWebviewInTray.title")}
      />
    </div>
  );
}
