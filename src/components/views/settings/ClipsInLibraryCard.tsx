import { useTranslation } from "react-i18next";
import { FolderHeart } from "lucide-react";

import { useKeptToggle } from "../../../hooks/useKeptSetting";
import { CLIPS_IN_LIBRARY } from "../../../lib/settingSources";
import { ToggleSwitch } from "../../common/ToggleSwitch";

/**
 * Settings → Storage and backups → Folders and caches: keep the Canvas
 * clips and animated covers you set **by hand** next to the music, in a
 * reserved folder inside the library, rather than in the app's data
 * directory (issue #695).
 *
 * Only the hand-set ones. What a plugin fetched stays in the LRU caches
 * above — an eviction pass deleting files out of somebody's music folder
 * is not a behaviour worth having.
 *
 * Nothing moves when the switch flips: clips are looked up in both places,
 * so the old ones keep playing where they are and the next ones land in
 * the new place. That is why there is no progress bar here and no
 * half-moved state to recover from.
 */
export function ClipsInLibraryCard() {
  const { t } = useTranslation();
  const { on, toggle } = useKeptToggle(CLIPS_IN_LIBRARY);

  return (
    <div className="settings-row flex items-center justify-between">
      <div className="flex items-center space-x-4">
        <FolderHeart
          size={16}
          className="settings-row-icon"
          aria-hidden="true"
        />
        <div>
          <div className="text-sm font-medium text-zinc-900 dark:text-white">
            {t("settings.clipsInLibrary.title")}
          </div>
          <div className="text-xs settings-description">
            {t("settings.clipsInLibrary.subtitle")}
          </div>
        </div>
      </div>
      <ToggleSwitch
        enabled={on}
        onToggle={() => void toggle()}
        label={t("settings.clipsInLibrary.title")}
      />
    </div>
  );
}
