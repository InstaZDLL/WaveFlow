import { useTranslation } from "react-i18next";
import { Star } from "lucide-react";
import { useDetailRatingColumn } from "../../../hooks/useDetailRatingColumn";
import { ToggleSwitch } from "../../common/ToggleSwitch";

/**
 * Settings → Appearance row adding a Rating column to the album and
 * playlist track lists (issue #1201), with the Tracks tab's in-place
 * stars. Default OFF.
 */
export function DetailRatingColumnCard() {
  const { t } = useTranslation();
  const { enabled, ready, setEnabled } = useDetailRatingColumn();

  return (
    <section
      aria-label={t("settings.detailRatingColumn.title")}
      className="px-4 py-3"
    >
      <div className="flex items-center justify-between gap-3">
        <span className="flex items-start gap-4 min-w-0">
          <Star size={16} className="settings-row-icon" aria-hidden="true" />
          <span className="min-w-0">
            <span className="block text-sm font-medium text-zinc-900 dark:text-white">
              {t("settings.detailRatingColumn.title")}
            </span>
            <span className="block text-xs mt-0.5 settings-description">
              {t("settings.detailRatingColumn.subtitle")}
            </span>
          </span>
        </span>
        <ToggleSwitch
          enabled={ready ? enabled : null}
          onToggle={() => {
            void setEnabled(!enabled);
          }}
          label={t("settings.detailRatingColumn.title")}
        />
      </div>
    </section>
  );
}
