import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Lock } from "lucide-react";

import {
  playerGetExclusiveOutputState,
  playerSetExclusiveOutput,
} from "../../../lib/tauri/player";
import { useKeptSetting } from "../../../hooks/useKeptSetting";
import { EXCLUSIVE_OUTPUT } from "../../../lib/settingSources";
import { SettingsChoiceCards } from "./SettingsChoiceCards";
import { OutputPathPreview } from "./settingsPreviews";

/**
 * Exclusive output card — the audiophile path where the app owns the
 * device instead of sharing it with the system mixer.
 *
 * Shown on every desktop platform, because every one of them now has a
 * backend: WASAPI Exclusive on Windows, a raw ALSA `hw:` device on
 * Linux, hog mode on macOS. The card used to sniff the user agent to
 * hide itself where the toggle did nothing.
 *
 * Two cards, shared and exclusive, each drawing the path the sound takes
 * (through the system mixer beside the other applications, or straight
 * to the device). Choosing one calls the backend, which:
 *   1. Persists the preference in `profile_setting`.
 *   2. Re-opens the audio output stream in exclusive event-driven mode.
 *   3. Falls back to cpal shared mode if exclusive init fails.
 *
 * The cards show the **preference**, and a note says when it did not
 * engage. The switch they replace used to show only what engaged, so
 * after a refusal it read "off" while exclusive stayed requested — every
 * rebuild tried the device again, and switching it "on" changed nothing,
 * the preference being on already. While it is engaged, a second note says the system volume no
 * longer applies: the device plays at its own hardware level, which is
 * wherever the sound server last left it and can be close to silent.
 *
 * The state is kept outside the card (`EXCLUSIVE_OUTPUT`), which hears
 * every rebuild of the output, the engine's own included: opening an
 * exclusive device takes a moment, and leaving the page meanwhile must not
 * bring back the mode that is being left.
 */
export function ExclusiveModeCard() {
  const { t } = useTranslation();
  const { value: state, pending, change } = useKeptSetting(EXCLUSIVE_OUTPUT);
  const [error, setError] = useState<string | null>(null);

  const choose = async (exclusive: boolean) => {
    setError(null);
    const outcome = await change({
      apply: (held) => ({ ...held, requested: exclusive }),
      write: async () => {
        await playerSetExclusiveOutput(exclusive);
        // Whether it engaged is only known once the output has been
        // rebuilt, and the note below says so when it did not. A refused
        // write reads it again too: the old stream may be gone (issue #405).
        return playerGetExclusiveOutputState();
      },
    });
    if (!outcome.saved) setError(String(outcome.error));
  };

  return (
    <div className="settings-block">
      <div className="flex items-center space-x-4 min-w-0">
        <Lock size={16} className="settings-row-icon" aria-hidden="true" />
        <div className="min-w-0">
          <p
            id="settings-output-mode-label"
            className="text-sm font-medium text-zinc-800 dark:text-zinc-200"
          >
            {t("settings.outputMode.title")}
          </p>
          <p className="text-xs mt-0.5 settings-description">
            {t("settings.outputMode.subtitle")}
          </p>
        </div>
      </div>
      <div className="mt-4">
        <SettingsChoiceCards
          labelledBy="settings-output-mode-label"
          minWidth={13}
          disabled={state === null}
          busy={pending}
          value={
            state === null ? null : state.requested ? "exclusive" : "shared"
          }
          onChange={(mode) => void choose(mode === "exclusive")}
          choices={[
            {
              value: "shared",
              label: t("settings.outputMode.shared.label"),
              hint: t("settings.outputMode.shared.hint"),
              preview: <OutputPathPreview exclusive={false} />,
            },
            {
              value: "exclusive",
              label: t("settings.exclusive.title"),
              hint: t("settings.exclusive.subtitle"),
              preview: <OutputPathPreview exclusive />,
            },
          ]}
        />
      </div>
      {error ? (
        <p className="text-xs text-amber-600 dark:text-amber-400 mt-3">
          {error}
        </p>
      ) : pending ? null : state?.requested && !state.engaged ? (
        <p className="text-xs text-amber-600 dark:text-amber-400 mt-3">
          {t(
            state.refusal === "busy"
              ? "settings.exclusive.fallbackBusy"
              : state.refusal === "not-allowed"
                ? "settings.exclusive.fallbackNotAllowed"
                : state.refusal === "format"
                  ? "settings.exclusive.fallbackFormat"
                  : "settings.exclusive.fallback",
          )}
        </p>
      ) : state?.engaged ? (
        <p className="text-xs settings-description mt-3">
          {t("settings.exclusive.hardwareVolume")}
        </p>
      ) : null}
    </div>
  );
}
