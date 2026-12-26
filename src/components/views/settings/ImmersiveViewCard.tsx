import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  Columns2,
  Expand,
  ListMusic,
  PanelRightClose,
  Tv,
  type LucideIcon,
} from "lucide-react";
import {
  IMMERSIVE_PREF_KEYS,
  IMMERSIVE_PREFS_EVENT,
  useImmersivePrefs,
} from "../../../hooks/useImmersivePrefs";
import { useProfile } from "../../../hooks/useProfile";
import { setProfileSetting } from "../../../lib/tauri/profile";
import { ToggleSwitch } from "../../common/ToggleSwitch";

/** The writable toggles (excludes the derived `loaded` flag). */
type ImmersiveToggleKey = keyof typeof IMMERSIVE_PREF_KEYS;

/**
 * Settings → Appearance card for the immersive view (issue #328). Five
 * independent per-profile toggles:
 *  - merged lyrics column (vs the legacy single-view-with-toggle), ON by
 *    default so the lyrics column is shown to everyone
 *  - hide that column for a track without lyrics (#794), OFF
 *  - the play queue in a column of its own beside the lyrics (discussion
 *    #1268), OFF; the view's own Queue button writes it too
 *  - native OS fullscreen on open (vs an in-window overlay), OFF so the
 *    view keeps to its window
 *  - theater mode, OFF; the view's own Theater button writes it too
 *
 * The defaults are in the settings registry. Writes flow through
 * `setProfileSetting` then a single
 * `waveflow:immersive-prefs-changed` event so every mounted consumer
 * (the hook in `ImmersiveView`) re-reads in one go.
 */
export function ImmersiveViewCard() {
  const { t } = useTranslation();
  const prefs = useImmersivePrefs();
  const profileId = useProfile().activeProfile?.id ?? null;
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const writeBool = useCallback(
    async (prop: ImmersiveToggleKey, value: boolean) => {
      const key = IMMERSIVE_PREF_KEYS[prop];
      setBusyKey(key);
      try {
        await setProfileSetting(
          key,
          value ? "true" : "false",
          "bool",
          profileId,
        );
        window.dispatchEvent(new CustomEvent(IMMERSIVE_PREFS_EVENT));
      } catch (err) {
        console.error(`[ImmersiveViewCard] set ${key} failed`, err);
      } finally {
        setBusyKey(null);
      }
    },
    [profileId],
  );

  const rows: Array<{
    prop: ImmersiveToggleKey;
    icon: LucideIcon;
    title: string;
    subtitle: string;
  }> = [
    {
      prop: "mergedLyrics",
      icon: Columns2,
      title: t("settings.immersiveView.mergedLyrics.title"),
      subtitle: t("settings.immersiveView.mergedLyrics.subtitle"),
    },
    {
      prop: "hideEmptyLyrics",
      icon: PanelRightClose,
      title: t("settings.immersiveView.hideEmptyLyrics.title"),
      subtitle: t("settings.immersiveView.hideEmptyLyrics.subtitle"),
    },
    {
      prop: "queueColumn",
      icon: ListMusic,
      title: t("settings.immersiveView.queueColumn.title"),
      subtitle: t("settings.immersiveView.queueColumn.subtitle"),
    },
    {
      prop: "useNativeFullscreen",
      icon: Expand,
      title: t("settings.immersiveView.nativeFullscreen.title"),
      subtitle: t("settings.immersiveView.nativeFullscreen.subtitle"),
    },
    {
      prop: "theaterMode",
      icon: Tv,
      title: t("settings.immersiveView.theaterMode.title"),
      subtitle: t("settings.immersiveView.theaterMode.subtitle"),
    },
  ];

  return (
    <section
      aria-label={t("settings.immersiveView.title")}
      className="px-4 py-3"
    >
      <div className="text-sm font-medium text-zinc-900 dark:text-white mb-2">
        {t("settings.immersiveView.title")}
      </div>
      <div className="space-y-1">
        {rows.map(({ prop, icon: Icon, title, subtitle }) => {
          const key = IMMERSIVE_PREF_KEYS[prop];
          return (
            <div
              key={prop}
              className="flex items-center justify-between gap-3 py-1"
            >
              <span className="flex items-start gap-4 min-w-0">
                <Icon
                  size={16}
                  className="settings-row-icon"
                  aria-hidden="true"
                />
                <span className="min-w-0">
                  <span className="block text-sm text-zinc-900 dark:text-white">
                    {title}
                  </span>
                  <span className="block text-xs mt-0.5 settings-description">
                    {subtitle}
                  </span>
                </span>
              </span>
              <ToggleSwitch
                enabled={prefs.loaded ? prefs[prop] : null}
                onToggle={() => void writeBool(prop, !prefs[prop])}
                label={title}
                disabled={busyKey === key}
              />
            </div>
          );
        })}
      </div>
    </section>
  );
}
