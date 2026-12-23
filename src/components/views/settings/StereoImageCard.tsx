import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { MoveHorizontal, RotateCcw, SlidersHorizontal } from "lucide-react";

import { useKeptSetting } from "../../../hooks/useKeptSetting";
import { audioChange, AUDIO_SETTINGS } from "../../../lib/settingSources";
import { SETTINGS } from "../../../lib/settingsRegistry";
import { BALANCE_LIMIT, STEREO_WIDTH_MAX } from "../../../lib/tauri/player";

const NEUTRAL_BALANCE = SETTINGS["audio.balance"].defaultValue;
const NEUTRAL_WIDTH = SETTINGS["audio.stereo_width"].defaultValue;

/**
 * Settings → Audio → Stereo image: the left / right balance and the stereo
 * width, two sliders with a button each that puts them back on their
 * neutral value (a double-click on the slider does the same).
 *
 * The engine saves a value before it applies it, and refuses it if the
 * save fails; what it holds is then read back instead of keeping the
 * slider where the user left it. The page can be left mid-drag: the
 * change is kept, and saved, outside the card (`AUDIO_SETTINGS`).
 */
export function StereoImageCard() {
  const { t } = useTranslation();
  const { value: audio, change } = useKeptSetting(AUDIO_SETTINGS);
  const balance = audio?.balance ?? null;
  const width = audio?.stereo_width ?? null;

  const balanceText =
    balance === null
      ? ""
      : balance === 0
        ? t("settings.stereoImage.balance.center")
        : t(
            balance < 0
              ? "settings.stereoImage.balance.left"
              : "settings.stereoImage.balance.right",
            { value: Math.abs(balance) },
          );
  const widthText =
    width === null
      ? ""
      : width === 0
        ? t("settings.stereoImage.width.mono")
        : t("settings.stereoImage.width.value", { value: width });

  return (
    <>
      <StereoSlider
        id="stereo-balance"
        icon={
          <SlidersHorizontal
            size={16}
            className="settings-row-icon"
            aria-hidden="true"
          />
        }
        title={t("settings.stereoImage.balance.title")}
        subtitle={t("settings.stereoImage.balance.subtitle")}
        min={-BALANCE_LIMIT}
        max={BALANCE_LIMIT}
        value={balance}
        neutral={NEUTRAL_BALANCE}
        valueText={balanceText}
        resetLabel={t("settings.stereoImage.balance.reset")}
        onChange={(v, immediate) =>
          void change(audioChange.balance(v, immediate))
        }
      />
      <StereoSlider
        id="stereo-width"
        icon={
          <MoveHorizontal
            size={16}
            className="settings-row-icon"
            aria-hidden="true"
          />
        }
        title={t("settings.stereoImage.width.title")}
        subtitle={t("settings.stereoImage.width.subtitle")}
        min={0}
        max={STEREO_WIDTH_MAX}
        value={width}
        neutral={NEUTRAL_WIDTH}
        valueText={widthText}
        resetLabel={t("settings.stereoImage.width.reset")}
        onChange={(v, immediate) =>
          void change(audioChange.stereoWidth(v, immediate))
        }
      />
    </>
  );
}

interface StereoSliderProps {
  id: string;
  icon: ReactNode;
  title: string;
  subtitle: string;
  min: number;
  max: number;
  /** `null` until it is known. */
  value: number | null;
  neutral: number;
  valueText: string;
  resetLabel: string;
  onChange: (value: number, immediate: boolean) => void;
}

function StereoSlider({
  id,
  icon,
  title,
  subtitle,
  min,
  max,
  value,
  neutral,
  valueText,
  resetLabel,
  onChange,
}: StereoSliderProps) {
  const atNeutral = value === null || value === neutral;
  return (
    <div className="settings-block">
      <div className="flex items-center justify-between gap-4">
        <div className="flex items-center space-x-4 min-w-0">
          <span className="flex shrink-0">{icon}</span>
          <div className="min-w-0">
            <label
              htmlFor={id}
              className="text-sm font-medium text-zinc-900 dark:text-white"
            >
              {title}
            </label>
            <div className="text-xs settings-description">{subtitle}</div>
          </div>
        </div>
        <div className="flex items-center gap-2 shrink-0">
          <input
            id={id}
            type="range"
            // An audio slider, like the volume: left to right in every
            // language. The balance's ends are the left and right speakers;
            // the width shares the slider. Label and value follow the page.
            dir="ltr"
            min={min}
            max={max}
            step={1}
            value={value ?? neutral}
            disabled={value === null}
            aria-valuetext={valueText}
            onChange={(e) => onChange(Number(e.target.value), false)}
            onDoubleClick={() => onChange(neutral, true)}
            className="w-36 h-1.5 rounded-full appearance-none bg-zinc-200 dark:bg-zinc-700 accent-emerald-500 cursor-pointer disabled:opacity-40 disabled:cursor-default"
          />
          <span
            className="text-sm font-medium text-zinc-500 w-16 text-end tabular-nums"
            aria-hidden="true"
          >
            {valueText}
          </span>
          <button
            type="button"
            onClick={() => {
              onChange(neutral, true);
              // The button disables itself; keep the focus on the row.
              document.getElementById(id)?.focus();
            }}
            disabled={atNeutral}
            aria-label={resetLabel}
            title={resetLabel}
            className="p-1.5 rounded-lg text-zinc-400 hover:text-zinc-700 hover:bg-zinc-100 dark:hover:text-zinc-200 dark:hover:bg-zinc-800 disabled:opacity-30 disabled:pointer-events-none focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
          >
            <RotateCcw size={14} aria-hidden="true" />
          </button>
        </div>
      </div>
    </div>
  );
}
