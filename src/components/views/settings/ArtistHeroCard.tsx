import { useTranslation } from "react-i18next";
import { PanelTop } from "lucide-react";
import { useArtistHero } from "../../../hooks/useArtistHero";
import { ToggleSwitch } from "../../common/ToggleSwitch";

/**
 * Settings → Appearance row toggling the full-bleed hero backdrop behind
 * the artist detail header (issue #482). Default ON — turning it off
 * restores the flat header with just the circular photo.
 */
export function ArtistHeroCard() {
  const { t } = useTranslation();
  const { enabled, resolved, setEnabled } = useArtistHero();

  return (
    <section aria-label={t("settings.artistHero.title")} className="px-4 py-3">
      <div className="flex items-center justify-between gap-3">
        <span className="flex items-start gap-4 min-w-0">
          <PanelTop
            size={16}
            className="settings-row-icon"
            aria-hidden="true"
          />
          <span className="min-w-0">
            <span className="block text-sm font-medium text-zinc-900 dark:text-white">
              {t("settings.artistHero.title")}
            </span>
            <span className="block text-xs mt-0.5 settings-description">
              {t("settings.artistHero.subtitle")}
            </span>
          </span>
        </span>
        <ToggleSwitch
          enabled={resolved ? enabled : null}
          onToggle={() => {
            void setEnabled(!enabled);
          }}
          label={t("settings.artistHero.title")}
        />
      </div>
    </section>
  );
}
