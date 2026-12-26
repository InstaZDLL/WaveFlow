import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Timer } from "lucide-react";

import {
  MAX_MIN_TRACK_DURATION_S,
  useMinTrackDuration,
} from "../../../hooks/useMinTrackDuration";
import { ToggleSwitch } from "../../common/ToggleSwitch";

/** The two lengths offered as buttons, in seconds; the first is what turning
 *  the switch on starts from. */
const PRESETS_S = [30, 60] as const;

/**
 * Settings → Library → Scanning: keep files under a length out of the library
 * (ringtones, sound effects). One row, `library.min_track_duration_s`, 0 for
 * off, read by the scan whatever starts it. New files only: a track already in
 * the library stays, and the subtitle says so.
 */
export function ShortTracksCard() {
  const { t, i18n } = useTranslation();
  const { value: seconds, ready, setValue } = useMinTrackDuration();
  // What the switch goes back to when it is turned off then on again here.
  const [lastSeconds, setLastSeconds] = useState<number>(PRESETS_S[0]);
  const on = seconds > 0;

  const choose = (next: number) => {
    setLastSeconds(next);
    void setValue(next);
  };
  const toggle = () => {
    if (on) {
      setLastSeconds(seconds);
      void setValue(0);
    } else {
      void setValue(lastSeconds);
    }
  };
  // Uncontrolled while it is typed in, and not remounted (`key`) when the
  // length changes: the Enter that changes it would lose the focus.
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (inputRef.current) inputRef.current.value = String(seconds);
  }, [seconds]);
  // Empty or nonsense puts back what was shown.
  const commit = (input: HTMLInputElement) => {
    const next = Number(input.value);
    if (
      !Number.isSafeInteger(next) ||
      next < 1 ||
      next > MAX_MIN_TRACK_DURATION_S
    ) {
      input.value = String(seconds);
    } else if (next !== seconds) {
      choose(next);
    }
  };

  const inSeconds = new Intl.NumberFormat(i18n.language, {
    style: "unit",
    unit: "second",
    unitDisplay: "short",
  });

  return (
    <div className="settings-block" data-short-tracks>
      <div className="flex items-center justify-between gap-4">
        <div className="flex min-w-0 items-center space-x-4">
          <Timer
            size={16}
            className="settings-row-icon shrink-0"
            aria-hidden="true"
          />
          <div className="min-w-0">
            <div className="text-sm font-medium text-zinc-900 dark:text-white">
              {t("settings.shortTracks.title")}
            </div>
            <div className="text-xs settings-description">
              {t("settings.shortTracks.subtitle")}
            </div>
          </div>
        </div>
        <ToggleSwitch
          enabled={ready ? on : null}
          onToggle={toggle}
          label={t("settings.shortTracks.title")}
        />
      </div>
      {on && (
        <div
          role="group"
          aria-label={t("settings.shortTracks.minimum")}
          className="mt-3 ms-12 flex flex-wrap items-center gap-2 text-sm text-zinc-700 dark:text-zinc-200"
        >
          <span className="me-2 font-medium text-zinc-900 dark:text-white">
            {t("settings.shortTracks.minimum")}
          </span>
          {PRESETS_S.map((preset) => (
            <button
              key={preset}
              type="button"
              aria-pressed={seconds === preset}
              onClick={() => choose(preset)}
              className={`rounded-lg px-3 py-1 transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 ${
                seconds === preset
                  ? "bg-emerald-500/15 font-medium text-emerald-700 dark:text-emerald-300"
                  : "bg-zinc-100 text-zinc-700 hover:bg-zinc-200 dark:bg-zinc-800 dark:text-zinc-200 dark:hover:bg-zinc-700"
              }`}
            >
              {inSeconds.format(preset)}
            </button>
          ))}
          <label className="flex items-center gap-2">
            <input
              ref={inputRef}
              type="number"
              min={1}
              max={MAX_MIN_TRACK_DURATION_S}
              step={1}
              defaultValue={seconds}
              aria-label={t("settings.shortTracks.minimum")}
              onBlur={(event) => commit(event.target)}
              onKeyDown={(event) => {
                if (event.key === "Enter") commit(event.currentTarget);
              }}
              className="w-20 rounded-lg bg-zinc-100 px-2 py-1 text-zinc-900 dark:bg-zinc-800 dark:text-white"
            />
            <span aria-hidden="true">
              {inSeconds.formatToParts(1).find((part) => part.type === "unit")
                ?.value ?? "s"}
            </span>
          </label>
        </div>
      )}
    </div>
  );
}
