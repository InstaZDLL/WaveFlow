import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { MemoryStick } from "lucide-react";

import { ToggleSwitch } from "./ToggleSwitch";
import { SETTINGS } from "../../../lib/settingsRegistry";
import {
  getReleaseWebviewInTray,
  setReleaseWebviewInTray,
} from "../../../lib/tauri/preferences";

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
  const [enabled, setEnabled] = useState<boolean>(
    SETTINGS["app.release_webview_in_tray"].defaultValue,
  );
  // The switch moves once the choice is saved, so a second click before
  // then would flip from the same value; it waits instead.
  const [saving, setSaving] = useState(false);
  // Off until the stored value is read, so a click cannot save before a
  // late read puts the old value back on the switch.
  const [loaded, setLoaded] = useState(false);

  useEffect(() => {
    let cancelled = false;
    getReleaseWebviewInTray()
      .then((v) => {
        if (!cancelled) setEnabled(v);
      })
      .catch((err) =>
        console.error("[Settings] load release_webview_in_tray", err),
      )
      .finally(() => {
        if (!cancelled) setLoaded(true);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const toggle = useCallback(() => {
    if (saving || !loaded) return;
    const next = !enabled;
    setSaving(true);
    setReleaseWebviewInTray(next)
      .then(() => setEnabled(next))
      .catch((err) =>
        console.error("[Settings] set release_webview_in_tray failed", err),
      )
      .finally(() => setSaving(false));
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
