import {
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
} from "react";
import { listen } from "@tauri-apps/api/event";
import { useTranslation } from "react-i18next";
import {
  AlertTriangle,
  Download,
  Plus,
  Save,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import {
  eqProfileName,
  identicalParametricEq,
  playerDeleteEqProfile,
  playerEqResponse,
  playerReadEqFile,
  playerSaveEqProfile,
  playerWriteEqFile,
  sameParametricEq,
  type Bounds,
  type EqFilter,
  type EqFilterKind,
  type EqImport,
  type EqProfile,
  type EqResponse,
  type ParametricEq,
  type ParametricLimits,
} from "../../../lib/tauri/eq";
import { pickFile, pickSaveFile } from "../../../lib/tauri/dialog";
import type { KeptOutcome } from "../../../lib/keptSettings";
import { SETTINGS } from "../../../lib/settingsRegistry";
import { backendErrorText } from "../../../lib/backendError";
import { useProfile } from "../../../hooks/useProfile";
import { ToggleSwitch } from "./ToggleSwitch";

const KINDS: readonly EqFilterKind[] = ["low_shelf", "peaking", "high_shelf"];

/** The width of a shelf with no bump, and a bell of about an octave. */
const DEFAULT_Q = 0.7;

/** What Reset goes back to, the preamp included: one left at -8 dB would
 *  play quieter for no filter. */
const UNTOUCHED = SETTINGS["audio.eq_parametric"].defaultValue;

/** Where a filter is added: the first of these that no other is at, so
 *  that no handle hides another. */
const FIRST_HZ = [1000, 200, 4000, 80, 10_000];

const BUTTON =
  "inline-flex items-center gap-1.5 text-xs px-3 py-1.5 rounded-full border border-zinc-200 dark:border-zinc-700 text-zinc-600 dark:text-zinc-300 hover:border-zinc-300 dark:hover:border-zinc-600 transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 disabled:opacity-50 disabled:cursor-not-allowed";

const LABEL = "text-xs uppercase tracking-widest text-zinc-500";

/** What the last action did, over the filters it did it to. */
type Notice =
  | { kind: "import"; report: EqImport; before: ParametricEq }
  | { kind: "replaced"; name: string; before: ParametricEq }
  | { kind: "cleared"; before: ParametricEq }
  | { kind: "deleted"; profile: EqProfile }
  // `deleted` when it is what could not be put back: Undo is still there.
  | { kind: "error"; text: string; deleted?: EqProfile };

interface ParametricEqEditorProps {
  setting: ParametricEq;
  profiles: readonly EqProfile[];
  limits: ParametricLimits;
  onChange: (next: ParametricEq) => Promise<KeptOutcome>;
}

/**
 * The advanced equalizer: its response, drawn, over the list of its
 * filters. Everything the curve does by dragging is also a field, so the
 * keyboard reaches all of it.
 *
 * The curve comes from the backend, which designs the very filters the
 * decoder runs: there is no second copy of the maths here to disagree with
 * what is heard.
 */
export function ParametricEqEditor({
  setting,
  profiles,
  limits,
  onChange,
}: ParametricEqEditorProps) {
  const { t } = useTranslation();
  const profileId = useProfile().activeProfile?.id ?? null;
  const response = useResponse(setting);
  const [notice, setNotice] = useState<Notice | null>(null);
  // The filter pointed at, on the curve or in the list.
  const [active, setActive] = useState<number | null>(null);
  const [naming, setNaming] = useState<string | null>(null);
  // What the user would call the filters: the last file's name.
  const [suggestedName, setSuggestedName] = useState("");
  const { preamp, filters } = setting;

  // Several events can come before the next render (a drag, a held key):
  // each starts from what the one before it left.
  const latest = useRef(setting);
  useEffect(() => {
    latest.current = setting;
  }, [setting]);
  const fail = useCallback(
    (err: unknown, deleted?: EqProfile) => {
      console.error("[ParametricEqEditor]", err);
      setNotice({
        kind: "error",
        text: backendErrorText(err, t, t("settings.equalizer.advanced.failed")),
        deleted,
      });
    },
    [t],
  );
  // A change that could not be saved is not in force: what announced it
  // gives way to the failure.
  const commit = useCallback(
    (next: ParametricEq) => {
      latest.current = next;
      void onChange(next).then((outcome) => {
        if (!outcome.saved) fail(outcome.error);
      });
    },
    [onChange, fail],
  );

  const updateFilter = useCallback(
    (index: number, patch: Partial<EqFilter>) => {
      const held = latest.current;
      commit({
        ...held,
        filters: held.filters.map((f, i) =>
          i === index ? { ...f, ...patch } : f,
        ),
      });
    },
    [commit],
  );
  const updatePreamp = (patch: Partial<ParametricEq["preamp"]>) =>
    commit({
      ...latest.current,
      preamp: { ...latest.current.preamp, ...patch },
    });

  const addFilter = () => {
    const held = latest.current;
    if (held.filters.length >= limits.filters) return;
    setActive(held.filters.length);
    commit({
      ...held,
      filters: [
        ...held.filters,
        {
          enabled: true,
          kind: "peaking",
          freq_hz:
            FIRST_HZ.find((hz) =>
              held.filters.every((f) => f.freq_hz !== hz),
            ) ?? FIRST_HZ[0],
          gain_db: 0,
          q: DEFAULT_Q,
        },
      ],
    });
  };
  const removeFilter = (index: number) => {
    const held = latest.current;
    setActive(null);
    commit({ ...held, filters: held.filters.filter((_, i) => i !== index) });
  };

  const importFile = async () => {
    try {
      const path = await pickFile(
        ["txt"],
        t("settings.equalizer.advanced.import"),
      );
      if (!path) return;
      const report = await playerReadEqFile(path);
      setNotice({ kind: "import", report, before: latest.current });
      setSuggestedName(report.name ?? "");
      commit(report.setting);
    } catch (err) {
      fail(err);
    }
  };
  const exportFile = async () => {
    try {
      const path = await pickSaveFile(
        "waveflow-equalizer.txt",
        ["txt"],
        t("settings.equalizer.advanced.export"),
      );
      if (path) await playerWriteEqFile(path, latest.current);
    } catch (err) {
      fail(err);
    }
  };

  // As it will be kept, so that the button says what the save will do.
  const name = eqProfileName(naming ?? "");
  const nameTaken = profiles.some((p) => p.name === name);
  const saveProfile = async () => {
    if (!name) return;
    try {
      await playerSaveEqProfile(name, latest.current, nameTaken, profileId);
      setNaming(null);
    } catch (err) {
      fail(err);
    }
  };
  const deleteProfile = async (profile: EqProfile) => {
    try {
      await playerDeleteEqProfile(profile.name, profileId);
      setNotice({ kind: "deleted", profile });
    } catch (err) {
      fail(err);
    }
  };

  const undo = async () => {
    if (!notice) return;
    setNotice(null);
    if ("before" in notice) {
      commit(notice.before);
      return;
    }
    const deleted = notice.kind === "deleted" ? notice.profile : notice.deleted;
    if (!deleted) return;
    try {
      // Its name may be another setting's by now, which stays.
      await playerSaveEqProfile(
        deleted.name,
        deleted.setting,
        false,
        profileId,
      );
    } catch (err) {
      fail(err, deleted);
    }
  };

  const full = profiles.length >= limits.profiles;
  const over = response && !preamp.auto ? response.over_db : 0;

  return (
    <div className="flex flex-col gap-4" data-parametric-eq>
      <div className="flex flex-wrap items-center gap-2">
        <button
          type="button"
          className={BUTTON}
          onClick={() => void importFile()}
        >
          <Upload size={14} aria-hidden="true" />
          {t("settings.equalizer.advanced.import")}
        </button>
        <button
          type="button"
          className={BUTTON}
          disabled={filters.length === 0}
          onClick={() => void exportFile()}
        >
          <Download size={14} aria-hidden="true" />
          {t("settings.equalizer.advanced.export")}
        </button>
        <button
          type="button"
          className={BUTTON}
          disabled={sameParametricEq(setting, UNTOUCHED)}
          aria-expanded={naming !== null}
          onClick={() => setNaming(naming === null ? suggestedName : null)}
        >
          <Save size={14} aria-hidden="true" />
          {t("settings.equalizer.advanced.saveProfile")}
        </button>
        <button
          type="button"
          className={`${BUTTON} ms-auto`}
          disabled={identicalParametricEq(setting, UNTOUCHED)}
          onClick={() => {
            setNotice({ kind: "cleared", before: latest.current });
            commit(UNTOUCHED);
          }}
        >
          {t("settings.equalizer.reset")}
        </button>
      </div>

      {naming !== null && (
        <form
          className="flex flex-wrap items-center gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            void saveProfile();
          }}
        >
          <input
            autoFocus
            type="text"
            value={naming}
            maxLength={60}
            placeholder={t("settings.equalizer.advanced.profileName")}
            aria-label={t("settings.equalizer.advanced.profileName")}
            onChange={(event) => setNaming(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.stopPropagation();
                setNaming(null);
              }
            }}
            className="min-w-0 flex-1 basis-48 rounded-lg border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800 px-3 py-1.5 text-sm text-zinc-800 dark:text-zinc-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
          />
          <button
            type="submit"
            className={BUTTON}
            disabled={!name || (full && !nameTaken)}
          >
            {nameTaken
              ? t("settings.equalizer.advanced.replaceProfile")
              : t("common.save")}
          </button>
          <button
            type="button"
            className={BUTTON}
            onClick={() => setNaming(null)}
          >
            {t("common.cancel")}
          </button>
          {full && !nameTaken && (
            <p className="basis-full text-xs text-amber-600 dark:text-amber-400">
              {t("settings.equalizer.advanced.profilesFull", {
                max: limits.profiles,
              })}
            </p>
          )}
        </form>
      )}

      {profiles.length > 0 && (
        <ul
          className="flex flex-wrap items-center gap-2"
          aria-label={t("settings.equalizer.advanced.profiles")}
        >
          {profiles.map((profile) => {
            const chosen = sameParametricEq(profile.setting, setting);
            return (
              <li
                key={profile.name}
                className={`flex max-w-full items-center rounded-full border text-xs ${
                  chosen
                    ? "border-emerald-500 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                    : "border-zinc-200 dark:border-zinc-700 text-zinc-600 dark:text-zinc-300"
                }`}
              >
                <button
                  type="button"
                  aria-pressed={chosen}
                  onClick={() => {
                    if (chosen) return;
                    setNotice({
                      kind: "replaced",
                      name: profile.name,
                      before: latest.current,
                    });
                    setSuggestedName(profile.name);
                    commit(profile.setting);
                  }}
                  className="min-w-0 max-w-60 truncate rounded-s-full py-1.5 ps-3 pe-1 focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
                >
                  {profile.name}
                </button>
                <button
                  type="button"
                  aria-label={t("settings.equalizer.advanced.deleteProfile", {
                    name: profile.name,
                  })}
                  title={t("settings.equalizer.advanced.deleteProfile", {
                    name: profile.name,
                  })}
                  onClick={() => void deleteProfile(profile)}
                  className="rounded-e-full py-1.5 ps-1 pe-2 opacity-60 hover:opacity-100 focus:outline-none focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-emerald-500"
                >
                  <X size={12} aria-hidden="true" />
                </button>
              </li>
            );
          })}
        </ul>
      )}

      {notice && (
        <NoticeBox
          notice={notice}
          onUndo={() => void undo()}
          onDismiss={() => setNotice(null)}
        />
      )}

      <ResponsePlot
        filters={filters}
        response={response}
        preampDb={preamp.auto ? null : preamp.db}
        limits={limits}
        active={active}
        onActive={setActive}
        onMove={updateFilter}
      />

      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <span className={LABEL}>{t("settings.equalizer.advanced.preamp")}</span>
        <div
          role="radiogroup"
          aria-label={t("settings.equalizer.advanced.preamp")}
          className="flex rounded-lg border border-zinc-200 dark:border-zinc-700 p-0.5"
        >
          {[true, false].map((auto) => (
            <label
              key={String(auto)}
              className={`cursor-pointer rounded-md px-3 py-1 text-xs transition-colors focus-within:ring-2 focus-within:ring-emerald-500 ${
                preamp.auto === auto
                  ? "bg-emerald-500 text-white"
                  : "text-zinc-600 dark:text-zinc-300"
              }`}
            >
              <input
                type="radio"
                name="eq-preamp"
                className="sr-only"
                checked={preamp.auto === auto}
                onChange={() => updatePreamp({ auto })}
              />
              {t(
                auto
                  ? "settings.equalizer.advanced.preampAuto"
                  : "settings.equalizer.advanced.preampManual",
              )}
            </label>
          ))}
        </div>
        {preamp.auto ? (
          <span
            dir="ltr"
            className="text-sm tabular-nums text-zinc-600 dark:text-zinc-300"
          >
            {response ? `${signed(response.preamp_db, 1)} dB` : "…"}
          </span>
        ) : (
          <span className="flex w-28">
            <NumberField
              label={t("settings.equalizer.advanced.preamp")}
              unit="dB"
              value={preamp.db}
              bounds={limits.preamp_db}
              decimals={1}
              step={() => 0.1}
              onCommit={(db) => updatePreamp({ db })}
            />
          </span>
        )}
        <p className="basis-full text-xs settings-description">
          {t(
            preamp.auto
              ? "settings.equalizer.advanced.preampAutoHint"
              : "settings.equalizer.advanced.preampManualHint",
          )}
        </p>
        {over > 0 && response && (
          <div
            role="status"
            className="flex basis-full flex-wrap items-center gap-2 text-xs text-amber-700 dark:text-amber-400"
          >
            <AlertTriangle size={14} className="shrink-0" aria-hidden="true" />
            <span className="min-w-0 flex-1 basis-64">
              {t("settings.equalizer.advanced.clipping", {
                over: Math.max(over, 0.1).toFixed(1),
              })}
            </span>
          </div>
        )}
      </div>

      <div className="flex flex-col gap-2">
        <div className="flex items-center justify-between gap-3">
          <span className={LABEL}>
            {t("settings.equalizer.advanced.filters")}{" "}
            <span dir="ltr" className="tabular-nums">
              {filters.length} / {limits.filters}
            </span>
          </span>
          <button
            type="button"
            className={BUTTON}
            disabled={filters.length >= limits.filters}
            onClick={addFilter}
          >
            <Plus size={14} aria-hidden="true" />
            {t("settings.equalizer.advanced.addFilter")}
          </button>
        </div>
        {filters.length === 0 ? (
          <p className="rounded-xl border border-dashed border-zinc-200 dark:border-zinc-700 px-4 py-5 text-center text-sm settings-description max-w-none!">
            {t("settings.equalizer.advanced.empty")}
          </p>
        ) : (
          <ul className="flex flex-col gap-1.5">
            {filters.map((filter, index) => (
              <FilterRow
                // A filter has no name but its place.
                key={index}
                index={index}
                filter={filter}
                limits={limits}
                active={active === index}
                onActive={setActive}
                onChange={updateFilter}
                onRemove={removeFilter}
              />
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}

/**
 * What `setting` does, asked of the backend one question at a time: a drag
 * asks about where it is, not about each place it went through.
 */
function useResponse(setting: ParametricEq): EqResponse | null {
  const [response, setResponse] = useState<EqResponse | null>(null);
  const wanted = useRef<ParametricEq | null>(null);
  const asking = useRef(false);
  const mounted = useRef(false);
  const ask = useCallback((setting: ParametricEq) => {
    wanted.current = setting;
    if (asking.current) return;
    asking.current = true;
    void (async () => {
      while (wanted.current && mounted.current) {
        const asked = wanted.current;
        wanted.current = null;
        try {
          const answer = await playerEqResponse(asked);
          if (mounted.current) setResponse(answer);
        } catch (err) {
          console.error("[ParametricEqEditor] response failed", err);
        }
      }
      asking.current = false;
    })();
  }, []);

  const latest = useRef(setting);
  // The filters are designed for the rate of the output, which another
  // device or a track at another rate can change: every output opened is
  // announced, once its rate is known.
  useEffect(() => {
    mounted.current = true;
    const listening = listen("player:audio-mode-changed", () => {
      if (mounted.current) ask(latest.current);
    });
    // Deaf until now: an output opened since the first answer was missed.
    listening.then(
      () => {
        if (mounted.current) ask(latest.current);
      },
      (err) => console.error("[ParametricEqEditor] listen failed", err),
    );
    return () => {
      mounted.current = false;
      void listening.then(
        (stop) => stop(),
        () => {},
      );
    };
  }, [ask]);

  useEffect(() => {
    latest.current = setting;
    ask(setting);
  }, [setting, ask]);
  return response;
}

const SKIP_REASONS = {
  unsupported: "settings.equalizer.advanced.skip.unsupported",
  scoped: "settings.equalizer.advanced.skip.scoped",
  out_of_range: "settings.equalizer.advanced.skip.outOfRange",
  too_many: "settings.equalizer.advanced.skip.tooMany",
  unreadable: "settings.equalizer.advanced.skip.unreadable",
  unknown_unit: "settings.equalizer.advanced.skip.unknownUnit",
  partial_preamp: "settings.equalizer.advanced.skip.partialPreamp",
} as const;

function NoticeBox({
  notice,
  onUndo,
  onDismiss,
}: {
  notice: Notice;
  onUndo: () => void;
  onDismiss: () => void;
}) {
  const { t } = useTranslation();
  const report = notice.kind === "import" ? notice.report : null;
  const text = (() => {
    switch (notice.kind) {
      case "import":
        return t("settings.equalizer.advanced.imported", {
          filters: notice.report.setting.filters.length,
        });
      case "replaced":
        return t("settings.equalizer.advanced.replaced", {
          name: notice.name,
        });
      case "cleared":
        return t("settings.equalizer.advanced.cleared");
      case "deleted":
        return t("settings.equalizer.advanced.deleted", {
          name: notice.profile.name,
        });
      case "error":
        return notice.text;
    }
  })();
  return (
    <div
      role={notice.kind === "error" ? "alert" : "status"}
      className="rounded-xl bg-zinc-50 dark:bg-zinc-900/40 px-4 py-3 text-sm text-zinc-700 dark:text-zinc-200"
    >
      <div className="flex flex-wrap items-center gap-2">
        <span className="min-w-0 flex-1 basis-40 wrap-anywhere">{text}</span>
        {(notice.kind !== "error" || notice.deleted) && (
          <button type="button" className={BUTTON} onClick={onUndo}>
            {t("settings.equalizer.advanced.undo")}
          </button>
        )}
        <button
          type="button"
          aria-label={t("common.close")}
          onClick={onDismiss}
          className="rounded-full p-1 text-zinc-500 hover:text-zinc-800 dark:hover:text-white focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
        >
          <X size={14} aria-hidden="true" />
        </button>
      </div>
      {report && report.skipped_count > 0 && (
        <>
          <p className="mt-2 text-xs text-amber-700 dark:text-amber-400">
            {t("settings.equalizer.advanced.skipped", {
              lines: report.skipped_count,
            })}
          </p>
          <ul className="mt-1 flex flex-col gap-1 text-xs text-zinc-500 dark:text-zinc-400">
            {report.skipped.map((line) => (
              <li key={line.number} className="wrap-anywhere">
                <span className="tabular-nums">{line.number}.</span>{" "}
                <bdi className="font-mono" dir="ltr">
                  {line.text}
                </bdi>{" "}
                ({t(SKIP_REASONS[line.reason])})
              </li>
            ))}
            {report.skipped_count > report.skipped.length && <li>…</li>}
          </ul>
        </>
      )}
    </div>
  );
}

interface FilterRowProps {
  index: number;
  filter: EqFilter;
  limits: ParametricLimits;
  active: boolean;
  onActive: (index: number | null) => void;
  onChange: (index: number, patch: Partial<EqFilter>) => void;
  onRemove: (index: number) => void;
}

function FilterRow({
  index,
  filter,
  limits,
  active,
  onActive,
  onChange,
  onRemove,
}: FilterRowProps) {
  const { t } = useTranslation();
  const name = t("settings.equalizer.advanced.filter", { n: index + 1 });
  return (
    <li
      aria-label={name}
      onFocus={() => onActive(index)}
      onPointerEnter={() => onActive(index)}
      className={`flex flex-wrap items-center gap-2 rounded-xl border px-3 py-2 transition-colors ${
        active
          ? "border-emerald-500/60 bg-emerald-500/5"
          : "border-zinc-200 dark:border-zinc-800"
      }`}
    >
      <div className="flex min-w-0 flex-1 basis-52 items-center gap-2">
        <span
          className={`size-5 shrink-0 rounded-full text-center text-xs font-semibold leading-5 tabular-nums transition-colors ${
            active
              ? "bg-emerald-500 text-white"
              : "text-zinc-500 dark:text-zinc-400"
          }`}
        >
          {index + 1}
        </span>
        <ToggleSwitch
          enabled={filter.enabled}
          onToggle={() => onChange(index, { enabled: !filter.enabled })}
          label={name}
        />
        <select
          value={filter.kind}
          aria-label={t("settings.equalizer.advanced.type")}
          onChange={(event) =>
            onChange(index, { kind: event.target.value as EqFilterKind })
          }
          className="min-w-0 flex-1 rounded-lg border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800 px-2 py-1.5 text-sm text-zinc-800 dark:text-zinc-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
        >
          {KINDS.map((kind) => (
            <option key={kind} value={kind}>
              {t(`settings.equalizer.advanced.kind.${kind}`)}
            </option>
          ))}
        </select>
      </div>
      <div className="flex flex-1 basis-72 items-center gap-2">
        <NumberField
          label={t("settings.equalizer.advanced.frequency")}
          unit="Hz"
          value={filter.freq_hz}
          bounds={limits.freq_hz}
          decimals={1}
          step={freqStep}
          thousands
          onCommit={(freq_hz) => onChange(index, { freq_hz })}
        />
        <NumberField
          label={t("settings.equalizer.advanced.gain")}
          unit="dB"
          value={filter.gain_db}
          bounds={limits.gain_db}
          decimals={2}
          step={() => 0.1}
          onCommit={(gain_db) => onChange(index, { gain_db })}
        />
        <NumberField
          label={t("settings.equalizer.advanced.q")}
          unit="Q"
          value={filter.q}
          bounds={limits.q}
          decimals={3}
          step={(q) => (q < 1 ? 0.01 : 0.1)}
          onCommit={(q) => onChange(index, { q })}
        />
        <button
          type="button"
          aria-label={t("settings.equalizer.advanced.removeFilter", {
            n: index + 1,
          })}
          title={t("settings.equalizer.advanced.removeFilter", {
            n: index + 1,
          })}
          onClick={() => onRemove(index)}
          className="shrink-0 rounded-lg p-1.5 text-zinc-400 hover:text-red-500 focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
        >
          <Trash2 size={16} aria-hidden="true" />
        </button>
      </div>
    </li>
  );
}

/** About a semitone at most, on a round number. */
function freqStep(hz: number): number {
  if (hz < 100) return 1;
  return hz < 1000 ? 10 : 100;
}

function round(value: number, decimals: number): number {
  const scale = 10 ** decimals;
  return Math.round(value * scale) / scale;
}

function clamp(value: number, [low, high]: Bounds): number {
  return Math.min(high, Math.max(low, value));
}

function signed(value: number, decimals: number): string {
  const shown = round(value, decimals);
  return `${shown > 0 ? "+" : ""}${shown === 0 ? "0" : shown.toFixed(decimals)}`;
}

/** What was typed, a comma accepted for the decimals; `null` for what is
 *  not a number. With `thousands`, three digits after the only separator
 *  are thousands, as the import reads them: `1,000` is no 1 Hz. */
function typedNumber(text: string, thousands: boolean): number | null {
  const plain = text.trim().replace("−", "-").replace(",", ".");
  if (!/^[+-]?(\d+\.?\d*|\.\d+)$/.test(plain)) return null;
  const grouped = thousands && /^[+-]?\d+\.\d{3}$/.test(plain);
  return Number(plain) * (grouped ? 1000 : 1);
}

/**
 * A number typed, or stepped with the arrow keys (ten steps at a time with
 * Page Up and Page Down). What is typed counts on Enter or on leaving the
 * field; Escape, or something that is not a number, puts the value back.
 */
function NumberField({
  label,
  unit,
  value,
  bounds,
  decimals,
  step,
  thousands = false,
  onCommit,
}: {
  label: string;
  unit: string;
  value: number;
  bounds: Bounds;
  decimals: number;
  /** One step from the value given. */
  step: (value: number) => number;
  /** Its values run into the thousands, and are typed so. */
  thousands?: boolean;
  onCommit: (value: number) => void;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const id = useId();
  const shown = String(round(value, decimals));

  const take = (typed: number) => {
    const next = round(clamp(typed, bounds), decimals);
    if (next !== value) onCommit(next);
  };
  const settle = () => {
    // Only what was typed: leaving a field untouched must not round a
    // value a file gave with more decimals.
    if (draft === null) return;
    setDraft(null);
    const typed = typedNumber(draft, thousands);
    if (typed !== null && draft !== shown) take(typed);
  };
  const move = (steps: number) => {
    const from =
      (draft === null ? null : typedNumber(draft, thousands)) ?? value;
    setDraft(null);
    take(from + steps * step(from));
  };

  return (
    <label
      htmlFor={id}
      title={label}
      dir="ltr"
      className="flex min-w-0 flex-1 basis-20 items-center gap-1 rounded-lg border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-800 px-2 py-1.5 text-sm focus-within:ring-2 focus-within:ring-emerald-500"
    >
      <input
        id={id}
        type="text"
        inputMode="decimal"
        role="spinbutton"
        aria-label={`${label} (${unit})`}
        aria-valuenow={round(value, decimals)}
        aria-valuemin={bounds[0]}
        aria-valuemax={bounds[1]}
        value={draft ?? shown}
        onChange={(event) => setDraft(event.target.value)}
        onBlur={settle}
        onKeyDown={(event) => {
          const steps = {
            ArrowUp: 1,
            ArrowDown: -1,
            PageUp: 10,
            PageDown: -10,
          }[event.key];
          if (steps !== undefined) {
            event.preventDefault();
            move(steps);
          } else if (event.key === "Enter") {
            settle();
          } else if (event.key === "Escape" && draft !== null) {
            event.stopPropagation();
            setDraft(null);
          }
        }}
        className="w-full min-w-0 bg-transparent! shadow-none! text-end tabular-nums text-zinc-800 dark:text-zinc-100 outline-none"
      />
      <span
        aria-hidden="true"
        className="shrink-0 text-xs text-zinc-400 dark:text-zinc-500"
      >
        {unit}
      </span>
    </label>
  );
}

// ─── The curve ──────────────────────────────────────────────────────

// The six bands' plot, whose place this one takes.
const VB_W = 700;
const VB_H = 320;
const PAD = { top: 20, bottom: 34, left: 48, right: 20 };
const PLOT_W = VB_W - PAD.left - PAD.right;
const PLOT_H = VB_H - PAD.top - PAD.bottom;
const LOW_HZ = 20;
const HIGH_HZ = 20_000;
const HZ_LINES = [
  20, 50, 100, 200, 500, 1000, 2000, 5000, 10_000, 20_000,
] as const;
/** Half heights of the plot, in dB: the smallest that holds everything. */
const RANGES = [12, 18, 24, 30, 42, 60] as const;

function xOf(hz: number): number {
  const at = Math.log(hz / LOW_HZ) / Math.log(HIGH_HZ / LOW_HZ);
  return PAD.left + clamp(at, [0, 1]) * PLOT_W;
}

function hzOf(x: number): number {
  const at = clamp((x - PAD.left) / PLOT_W, [0, 1]);
  return LOW_HZ * (HIGH_HZ / LOW_HZ) ** at;
}

function formatHz(hz: number): string {
  return hz >= 1000 ? `${hz / 1000}k` : String(hz);
}

/** The response of the filters, each with a handle at its frequency and its
 *  gain. A chart: it reads left to right in every language. */
function ResponsePlot({
  filters,
  response,
  preampDb,
  limits,
  active,
  onActive,
  onMove,
}: {
  filters: readonly EqFilter[];
  response: EqResponse | null;
  /** The preamp set by hand, `null` for the automatic one. */
  preampDb: number | null;
  limits: ParametricLimits;
  active: number | null;
  onActive: (index: number | null) => void;
  onMove: (index: number, patch: Partial<EqFilter>) => void;
}) {
  const { t } = useTranslation();
  const svgRef = useRef<SVGSVGElement>(null);
  // The scale a drag started on is kept until it ends: it would otherwise
  // slide under the pointer.
  const [drag, setDrag] = useState<{ index: number; range: number } | null>(
    null,
  );
  const highest = Math.max(
    ...filters.filter((f) => f.enabled).map((f) => Math.abs(f.gain_db)),
    ...(response?.points.map(([, db]) => Math.abs(db)) ?? []),
    0,
  );
  const range =
    drag?.range ??
    RANGES.find((r) => r >= highest - 0.05) ??
    RANGES[RANGES.length - 1];
  const yOf = (db: number) =>
    PAD.top + ((range - clamp(db, [-range, range])) / (2 * range)) * PLOT_H;
  const zeroY = yOf(0);

  const move = (event: ReactPointerEvent) => {
    const svg = svgRef.current;
    const matrix = svg?.getScreenCTM();
    if (!drag || !svg || !matrix) return;
    const at = new DOMPoint(event.clientX, event.clientY).matrixTransform(
      matrix.inverse(),
    );
    const db = range - ((at.y - PAD.top) / PLOT_H) * 2 * range;
    const hz = hzOf(at.x);
    onMove(drag.index, {
      freq_hz: clamp(round(hz, hz < 100 ? 1 : 0), limits.freq_hz),
      gain_db: clamp(round(clamp(db, [-range, range]), 1), limits.gain_db),
    });
  };

  const line = (response?.points ?? [])
    .map(
      ([hz, db], i) =>
        `${i === 0 ? "M" : "L"}${xOf(hz).toFixed(1)} ${yOf(db).toFixed(1)}`,
    )
    .join(" ");
  // Over this line, a full-scale signal comes out over full scale.
  const ceiling =
    preampDb !== null && -preampDb < range && -preampDb > -range
      ? yOf(-preampDb)
      : null;

  return (
    <div dir="ltr" className="rounded-xl bg-zinc-50 dark:bg-zinc-900/40 p-3">
      <svg
        ref={svgRef}
        viewBox={`0 0 ${VB_W} ${VB_H}`}
        className="block h-auto w-full text-emerald-500"
        role="img"
        aria-label={t("settings.equalizer.advanced.curve")}
      >
        {[range, range / 2, 0, -range / 2, -range].map((db) => (
          <g key={db} className="text-zinc-300 dark:text-zinc-700">
            <line
              x1={PAD.left}
              x2={PAD.left + PLOT_W}
              y1={yOf(db)}
              y2={yOf(db)}
              stroke="currentColor"
              strokeOpacity={db === 0 ? 1 : 0.5}
            />
            <text
              x={PAD.left - 8}
              y={yOf(db) + 4}
              fontSize={12}
              textAnchor="end"
              fill="currentColor"
              className="select-none text-zinc-500 dark:text-zinc-400"
            >
              {db > 0 ? `+${db}` : db}
            </text>
          </g>
        ))}
        {HZ_LINES.map((hz) => (
          <g key={hz} className="text-zinc-300 dark:text-zinc-700">
            <line
              x1={xOf(hz)}
              x2={xOf(hz)}
              y1={PAD.top}
              y2={PAD.top + PLOT_H}
              stroke="currentColor"
              strokeOpacity={0.5}
            />
            <text
              x={xOf(hz)}
              y={VB_H - 12}
              fontSize={12}
              textAnchor="middle"
              fill="currentColor"
              className="select-none text-zinc-500 dark:text-zinc-400"
            >
              {formatHz(hz)}
            </text>
          </g>
        ))}
        {line && (
          <>
            <path
              d={`${line} L${xOf(HIGH_HZ)} ${zeroY} L${xOf(LOW_HZ)} ${zeroY} Z`}
              fill="currentColor"
              fillOpacity={0.15}
            />
            <path
              d={line}
              fill="none"
              stroke="currentColor"
              strokeWidth={2.5}
              strokeLinejoin="round"
            />
          </>
        )}
        {ceiling !== null && (
          <line
            x1={PAD.left}
            x2={PAD.left + PLOT_W}
            y1={ceiling}
            y2={ceiling}
            stroke="currentColor"
            strokeWidth={1.5}
            strokeDasharray="6 5"
            className="text-amber-500"
          >
            <title>{t("settings.equalizer.advanced.fullScale")}</title>
          </line>
        )}
        {filters.map((filter, index) => (
          <g
            key={index}
            transform={`translate(${xOf(filter.freq_hz)} ${yOf(filter.gain_db)})`}
            opacity={filter.enabled ? 1 : 0.45}
            className="cursor-grab touch-none active:cursor-grabbing"
            onPointerEnter={() => drag === null && onActive(index)}
            onPointerDown={(event) => {
              if (event.button !== 0) return;
              event.preventDefault();
              event.currentTarget.setPointerCapture(event.pointerId);
              onActive(index);
              setDrag({ index, range });
            }}
            onPointerMove={move}
            onPointerUp={() => setDrag(null)}
            onPointerCancel={() => setDrag(null)}
          >
            {/* A target of a finger's size around the handle. */}
            <circle r={18} fill="transparent" />
            <circle
              r={11}
              fill={active === index ? "currentColor" : "white"}
              stroke="currentColor"
              strokeWidth={2.5}
            />
            <text
              y={4}
              fontSize={11}
              fontWeight={700}
              textAnchor="middle"
              fill={active === index ? "white" : "#27272a"}
              className="select-none"
            >
              {index + 1}
            </text>
          </g>
        ))}
      </svg>
    </div>
  );
}
