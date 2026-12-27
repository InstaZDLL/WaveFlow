import { useTranslation } from "react-i18next";
import { RadioTower, X } from "lucide-react";

import { useKeptSetting } from "../../hooks/useKeptSetting";
import { useProfile } from "../../hooks/useProfile";
import {
  EXTRA_OUTPUTS,
  extraOutputsChange,
  extraOutputsOffNow,
} from "../../lib/settingSources";

/**
 * The player bar's marker for the simultaneous audio outputs: there for
 * as long as they are on, so that nobody sends music to another device
 * (a voice chat's input, say) without seeing it. It names the devices,
 * and one click turns them all off.
 *
 * Shown while they are on even when none of them plays yet (a device that
 * is away, an exclusive track): they start again by themselves, which is
 * exactly what must not go unseen. It is fainter then. A click turns the
 * switch off on screen at once, and the marker stays for as long as a
 * device still reads as playing, which is until the engine has answered.
 * With none playing yet (devices still starting, or away) it goes with the
 * click: nothing was reaching them.
 *
 * The click reaches the engine at once, whatever else is being saved
 * (`extraOutputsOffNow`).
 */
export function ExtraOutputsIndicator() {
  const { t } = useTranslation();
  const { value: snapshot, change } = useKeptSetting(EXTRA_OUTPUTS);
  const profileId = useProfile().activeProfile?.id ?? null;
  if (!snapshot) return null;
  const playing = snapshot.outputs.filter(
    (output) => output.state === "playing",
  );
  if (!snapshot.enabled && playing.length === 0) return null;

  const selected = snapshot.outputs.filter((output) => output.selected);
  const named = (playing.length > 0 ? playing : selected)
    .map((output) => output.name || output.id)
    .join(", ");
  const status = t(
    playing.length > 0
      ? "extraOutputs.indicator.playing"
      : "extraOutputs.indicator.waiting",
    { names: named },
  );
  const label = `${status} — ${t("extraOutputs.indicator.turnOff")}`;
  const first = (playing[0] ?? selected[0])?.name ?? "";
  const more = (playing.length > 0 ? playing : selected).length - 1;

  return (
    <button
      type="button"
      onClick={() => {
        extraOutputsOffNow(profileId);
        void change(extraOutputsChange.enabled(false));
      }}
      aria-label={label}
      title={label}
      data-extra-outputs={playing.length > 0 ? "playing" : "waiting"}
      className={`extra-outputs-indicator flex items-center gap-1.5 h-8 px-2 rounded-lg border text-xs font-medium transition-colors shrink-0 max-w-48 ${
        playing.length > 0
          ? "border-amber-500 bg-amber-500/15 text-amber-600 dark:text-amber-400 hover:bg-amber-500/25"
          : "border-amber-500/50 text-amber-600/80 dark:text-amber-400/80 hover:bg-amber-500/10"
      }`}
    >
      <RadioTower size={16} className="shrink-0" aria-hidden="true" />
      {/* The name where there is room for it; the count everywhere. */}
      <span className="hidden xl:inline truncate">{first}</span>
      {more > 0 && (
        <span className="hidden xl:inline tabular-nums shrink-0">+{more}</span>
      )}
      <span className="xl:hidden tabular-nums shrink-0">
        {playing.length > 0 ? playing.length : selected.length}
      </span>
      <X size={12} className="shrink-0 opacity-70" aria-hidden="true" />
    </button>
  );
}
