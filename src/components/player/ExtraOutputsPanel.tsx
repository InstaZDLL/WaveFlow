import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { Check, RadioTower } from "lucide-react";

import { useKeptSetting } from "../../hooks/useKeptSetting";
import { usePlayer } from "../../hooks/usePlayer";
import { useProfile } from "../../hooks/useProfile";
import {
  EXTRA_OUTPUTS,
  extraOutputsChange,
  extraOutputsOffNow,
} from "../../lib/settingSources";
import type { ExtraOutput, ExtraOutputState } from "../../lib/tauri/player";
import type { Translator } from "../../lib/translator";
import { ToggleSwitch } from "../common/ToggleSwitch";

/** What a selected device is doing, in words. Nothing while it plays
 *  nowhere because the switch is off: its tick already says it is chosen. */
const STATE_KEY: Record<ExtraOutputState, string | null> = {
  off: null,
  starting: "extraOutputs.state.starting",
  playing: "extraOutputs.state.playing",
  missing: "extraOutputs.state.missing",
  same_as_main: "extraOutputs.state.sameAsMain",
};

interface Row {
  id: string;
  name: string;
  output: ExtraOutput | undefined;
}

/**
 * The simultaneous audio outputs: the switch, then every other device
 * with a tick, and for a ticked one its own volume and delay.
 *
 * Shared by the player bar's device menu and the Settings card, so the
 * two cannot disagree. The devices are the output picker's own list; a
 * selected device that is not connected stays listed, so it can be
 * deselected, and one that is not selected and not connected is not shown
 * (its volume and delay are kept for when it comes back).
 *
 * `settings` is for the Settings card: the row's icon and spacing of the
 * rows around it, and what there is to know underneath.
 */
export function ExtraOutputsPanel({
  settings = false,
}: {
  settings?: boolean;
}) {
  const { t } = useTranslation();
  const { outputDevices } = usePlayer();
  const { value: snapshot, change } = useKeptSetting(EXTRA_OUTPUTS);
  const profileId = useProfile().activeProfile?.id ?? null;

  const rows = useMemo<Row[]>(() => {
    const outputs = snapshot?.outputs ?? [];
    const chosen = new Map(outputs.map((output) => [output.id, output]));
    const rows: Row[] = [];
    for (const device of outputDevices) {
      if (!device.is_present) continue;
      const output = chosen.get(device.id);
      // The main output is not offered beside itself; one that was
      // selected before it became the main output stays, to be deselected.
      if (device.is_active && !output?.selected) continue;
      rows.push({ id: device.id, name: device.name, output });
    }
    for (const output of outputs) {
      if (output.selected && !rows.some((row) => row.id === output.id)) {
        rows.push({ id: output.id, name: output.name || output.id, output });
      }
    }
    return rows;
  }, [outputDevices, snapshot]);

  const title = t("extraOutputs.title");
  const selected = rows.filter((row) => row.output?.selected).length;
  const full = snapshot != null && selected >= snapshot.max_outputs;
  // Turning them off is always possible. Turning them on needs a device
  // to play on, and nothing in the way.
  const switchLocked =
    snapshot != null &&
    !snapshot.enabled &&
    (!snapshot.supported || snapshot.blocked != null || selected === 0);

  return (
    <div className="extra-outputs">
      <div className="flex items-center justify-between gap-4">
        <div
          className={`flex items-center min-w-0 ${settings ? "space-x-4" : "space-x-3"}`}
        >
          <RadioTower
            size={16}
            className={settings ? "settings-row-icon" : "shrink-0 opacity-70"}
            aria-hidden="true"
          />
          <div className="min-w-0">
            <p className="text-sm font-medium">{title}</p>
            <p
              className={`text-xs ${settings ? "settings-description" : "opacity-70"}`}
            >
              {t("extraOutputs.subtitle")}
            </p>
          </div>
        </div>
        <ToggleSwitch
          enabled={snapshot?.enabled ?? null}
          disabled={switchLocked}
          onToggle={() => {
            if (!snapshot) return;
            // Off goes to the engine at once, whatever else is being saved.
            if (snapshot.enabled) extraOutputsOffNow(profileId);
            void change(extraOutputsChange.enabled(!snapshot.enabled));
          }}
          label={title}
        />
      </div>

      {snapshot && !snapshot.supported ? (
        <p className="mt-2 text-xs opacity-70">
          {t("extraOutputs.unsupported")}
        </p>
      ) : (
        <>
          {snapshot?.blocked && (
            <p className="mt-2 text-xs text-amber-600 dark:text-amber-400">
              {t(
                snapshot.blocked === "dop"
                  ? "extraOutputs.blocked.dop"
                  : "extraOutputs.blocked.exclusive",
              )}
            </p>
          )}
          <ul className="mt-2 flex flex-col">
            {rows.map((row) => (
              <OutputRow
                key={row.id}
                row={row}
                live={snapshot?.enabled === true && snapshot.blocked == null}
                locked={
                  snapshot == null || (full && row.output?.selected !== true)
                }
                lockedTitle={
                  full
                    ? t("extraOutputs.limit", {
                        count: snapshot?.max_outputs ?? 0,
                      })
                    : undefined
                }
                maxDelayMs={snapshot?.max_delay_ms ?? 0}
                t={t}
                onSelect={(selected) =>
                  void change(extraOutputsChange.select(row, selected))
                }
                onAdjust={(next) =>
                  void change(extraOutputsChange.adjust(row, next))
                }
              />
            ))}
          </ul>
          {snapshot && rows.length === 0 && (
            <p className="mt-1 text-xs opacity-70">
              {t("extraOutputs.noDevice")}
            </p>
          )}
        </>
      )}

      {settings && (
        <ul className="mt-3 space-y-1 text-xs settings-description list-disc ps-5">
          <li>{t("extraOutputs.help.launch")}</li>
          <li>{t("extraOutputs.help.volume")}</li>
          <li>{t("extraOutputs.help.delay")}</li>
          <li>{t("extraOutputs.help.clips")}</li>
        </ul>
      )}
    </div>
  );
}

interface OutputRowProps {
  row: Row;
  /** The outputs are on and nothing blocks them: a state is worth saying. */
  live: boolean;
  locked: boolean;
  lockedTitle: string | undefined;
  maxDelayMs: number;
  t: Translator;
  onSelect: (selected: boolean) => void;
  onAdjust: (change: { volume?: number; delayMs?: number }) => void;
}

function OutputRow({
  row,
  live,
  locked,
  lockedTitle,
  maxDelayMs,
  t,
  onSelect,
  onAdjust,
}: OutputRowProps) {
  const output = row.output;
  const selected = output?.selected === true;
  const stateKey = selected && live && output ? STATE_KEY[output.state] : null;
  const trouble =
    output?.state === "missing" || output?.state === "same_as_main";
  const volume = output?.volume ?? 100;
  const delay = output?.delay_ms ?? 0;

  return (
    <li className="py-1.5">
      <button
        type="button"
        role="checkbox"
        aria-checked={selected}
        disabled={locked}
        title={locked ? lockedTitle : undefined}
        onClick={() => onSelect(!selected)}
        className="w-full flex items-center gap-3 text-start text-sm rounded-md disabled:opacity-50 disabled:cursor-not-allowed focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
      >
        <span
          aria-hidden="true"
          className={`flex items-center justify-center w-4 h-4 shrink-0 rounded border ${
            selected
              ? "bg-emerald-500 border-emerald-500 text-white"
              : "border-zinc-400 dark:border-zinc-500"
          }`}
        >
          {selected && <Check size={12} strokeWidth={3} />}
        </span>
        <span className="flex flex-col min-w-0 flex-1">
          <span className="truncate">{row.name}</span>
          {stateKey && (
            <span
              className={`text-[11px] ${
                trouble ? "text-amber-600 dark:text-amber-400" : "opacity-70"
              }`}
            >
              {t(stateKey)}
            </span>
          )}
        </span>
      </button>
      {selected && (
        <div className="mt-1.5 ps-7 flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs">
          <label className="flex items-center gap-2 min-w-0">
            <span className="opacity-70">{t("extraOutputs.volume")}</span>
            <input
              type="range"
              // An audio slider, like the volume: left to right in every
              // language.
              dir="ltr"
              min={0}
              max={100}
              step={1}
              value={volume}
              aria-valuetext={`${volume} %`}
              onChange={(e) => onAdjust({ volume: Number(e.target.value) })}
              className="w-28 h-1.5 rounded-full appearance-none bg-zinc-200 dark:bg-zinc-700 accent-emerald-500 cursor-pointer"
            />
            <span className="w-10 text-end tabular-nums" aria-hidden="true">
              {volume} %
            </span>
          </label>
          <label className="flex items-center gap-2">
            <span className="opacity-70">{t("extraOutputs.delay")}</span>
            <input
              type="number"
              // A number field stays left to right.
              dir="ltr"
              inputMode="numeric"
              min={0}
              max={maxDelayMs}
              step={5}
              value={delay}
              onChange={(e) => {
                const asked = Math.round(Number(e.target.value));
                if (!Number.isFinite(asked)) return;
                onAdjust({
                  delayMs: Math.min(Math.max(asked, 0), maxDelayMs),
                });
              }}
              className="w-16 px-1.5 py-0.5 rounded border bg-transparent text-end tabular-nums border-zinc-300 dark:border-zinc-600 focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
            />
            <span className="opacity-70" aria-hidden="true">
              ms
            </span>
          </label>
        </div>
      )}
    </li>
  );
}
