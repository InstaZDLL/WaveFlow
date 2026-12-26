import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
} from "react";
import { useTranslation } from "react-i18next";
import { SlidersHorizontal, Check, ChevronDown } from "lucide-react";
import {
  playerGetEq,
  playerOnEq,
  playerSetEqEnabled,
  playerSetEqPreset,
  playerSetParametricEq,
  sameParametricEq,
  type EqSnapshot,
} from "../../lib/tauri/eq";
import { openView } from "../../lib/discovery";
import { useProfile } from "../../hooks/useProfile";

/**
 * Compact preset picker for the player bar (and the "⋯" overflow
 * menu via [`EqPresetPanel`] below). Wraps the same backend
 * commands as [`EqualizerCard`](../views/settings/EqualizerCard.tsx)
 * but skips the draggable curve — users who want the full editor
 * still open Settings → Lecture.
 *
 * Layout: icon button → popover with a bypass toggle row at top and
 * a scrollable list of presets (20 built-ins) underneath. The same
 * `EqPresetPanel` body is rendered inline by the overflow menu when
 * the user hasn't pinned the EQ button to the bar.
 *
 * While the advanced equalizer plays, the six-band presets would change
 * nothing that is heard: the list is that of the settings the user named
 * there, and with none, a way to its page.
 */
export function EqPresetButton() {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const popoverRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);

  // Position the popover above the trigger — the player bar lives at
  // the bottom of the viewport so a downward-opening popover would
  // clip below the screen. Flush with its end edge, which is the left
  // one in a right-to-left language.
  const popoverStyle: CSSProperties = {
    bottom: "calc(100% + 8px)",
    insetInlineEnd: 0,
  };

  // Outside-click + Escape to dismiss. Trigger excluded so the user
  // can click it again to close without immediately re-opening.
  useEffect(() => {
    if (!open) return;
    const handleClick = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popoverRef.current?.contains(target)) return;
      if (triggerRef.current?.contains(target)) return;
      setOpen(false);
    };
    const handleKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", handleClick);
    document.addEventListener("keydown", handleKey);
    return () => {
      document.removeEventListener("mousedown", handleClick);
      document.removeEventListener("keydown", handleKey);
    };
  }, [open]);

  return (
    <div className="relative">
      <button
        ref={triggerRef}
        type="button"
        onClick={() => setOpen((v) => !v)}
        data-tour="eqPreset"
        aria-label={t("playerBar.eqPreset")}
        title={t("playerBar.eqPreset")}
        aria-expanded={open}
        className={`p-1.5 rounded-lg transition-colors ${
          open
            ? "text-emerald-500 bg-emerald-500/10"
            : "text-zinc-400 hover:text-zinc-800 dark:hover:text-white"
        }`}
      >
        <SlidersHorizontal size={20} />
      </button>
      {open && (
        <div
          ref={popoverRef}
          role="dialog"
          aria-label={t("playerBar.eqPreset")}
          style={popoverStyle}
          className="absolute z-50 w-56 rounded-xl border border-zinc-200 dark:border-zinc-800 bg-white dark:bg-zinc-900 shadow-xl overflow-hidden"
        >
          <EqPresetPanel onPick={() => setOpen(false)} />
        </div>
      )}
    </div>
  );
}

interface EqPresetPanelProps {
  /** Called after the user picks a preset. The popover variant uses
   *  it to close itself; the inline-in-menu variant in
   *  `MoreActionsMenu` uses it to dismiss the parent menu. */
  onPick?: () => void;
  /** When `true`, render a collapsed "current preset" button instead
   *  of the full scrollable list. The list expands inline on click.
   *  Used by the overflow menu to keep the popover compact on
   *  smaller (1080p) displays. */
  collapsible?: boolean;
}

/**
 * Bare panel content — bypass toggle row + preset list. Shared
 * between the popover variant (`EqPresetButton` above) and the
 * inline-in-menu variant (rendered by `MoreActionsMenu` when the EQ
 * pin is OFF). Hydrates EQ state lazily on mount so closing then
 * re-opening always reflects the latest backend snapshot (e.g. user
 * changed preset from the full EqualizerCard in Settings).
 *
 * Pass `collapsible` to hide the 20-row preset list behind a
 * dropdown trigger that shows the current preset name. The list
 * stays inline (no nested popover) so the parent menu's max-height +
 * scroll keeps governing the layout.
 */
export function EqPresetPanel(props: EqPresetPanelProps) {
  const profileId = useProfile().activeProfile?.id ?? null;
  // Another profile starts from nothing: a setting of the one left, still
  // listed, would be written into this one.
  return <ProfilePanel key={profileId} profileId={profileId} {...props} />;
}

function ProfilePanel({
  profileId,
  onPick,
  collapsible = false,
}: EqPresetPanelProps & { profileId: number | null }) {
  const { t } = useTranslation();
  const [enabled, setEnabled] = useState(false);
  const [eq, setEq] = useState<EqSnapshot | null>(null);
  // Only relevant when `collapsible` is true. The list stays hidden
  // until the user clicks the current-preset row to expand it.
  const [listExpanded, setListExpanded] = useState(false);

  // Mount-time hydrate + live `player:eq` subscription so the popup
  // stays in lockstep with the Settings EQ card (and the next time the
  // popup re-opens, the toggle reflects whatever the user did in
  // Settings while it was closed). See #166.
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    playerGetEq()
      .then((snap) => {
        if (cancelled) return;
        setEnabled(snap.enabled);
        setEq(snap);
      })
      .catch((err) => console.error("[EqPresetPanel] hydrate failed", err));
    playerOnEq((snap) => {
      if (cancelled) return;
      setEnabled(snap.enabled);
      setEq(snap);
    })
      .then((un) => {
        if (cancelled) {
          un();
          return;
        }
        unlisten = un;
      })
      .catch((err) => console.error("[EqPresetPanel] listen failed", err));
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  const advanced = eq?.advanced ?? false;

  // One list for both equalizers: what can be picked, and whether it is
  // what plays. Active-preset detection mirrors EqualizerCard (exact-gain
  // match within 0.01 dB). A user who nudged the full editor falls back to
  // `custom` and no row is highlighted.
  const choices = useMemo(() => {
    if (!eq) return [];
    if (eq.advanced) {
      return eq.profiles.map(({ name, setting }) => ({
        key: name,
        label: name,
        active: sameParametricEq(setting, eq.parametric),
        shown: { ...eq, parametric: setting },
        write: () => playerSetParametricEq(setting, profileId),
      }));
    }
    return eq.presets.map(({ key, gains }) => ({
      key,
      label: t(`settings.equalizer.preset.${key}`, { defaultValue: key }),
      active: gains.every((g, i) => Math.abs((eq.bands_db[i] ?? 0) - g) < 0.01),
      shown: { ...eq, bands_db: gains },
      write: () => playerSetEqPreset(key),
    }));
  }, [eq, profileId, t]);
  type Choice = (typeof choices)[number];

  const handleToggle = useCallback(() => {
    const next = !enabled;
    setEnabled(next);
    playerSetEqEnabled(next).catch((err) => {
      console.error("[EqPresetPanel] toggle failed", err);
      setEnabled(!next);
    });
  }, [enabled]);

  const handlePick = useCallback(
    (choice: Choice) => {
      setEq(choice.shown);
      choice.write().catch((err) => {
        console.error("[EqPresetPanel] preset failed", err);
        // What is shown again is what still plays.
        playerGetEq().then(setEq, () => {});
      });
      // In compact mode the user picked from the expanded list — fold
      // it back up so the menu returns to its tight default layout.
      if (collapsible) setListExpanded(false);
      onPick?.();
    },
    [onPick, collapsible],
  );

  const activePresetLabel =
    choices.find((choice) => choice.active)?.label ??
    (advanced
      ? t("settings.equalizer.advanced.title")
      : t("settings.equalizer.preset.custom", { defaultValue: "Custom" }));

  const bypassRow = (
    <div className="flex items-center justify-between px-3 py-2 border-b border-zinc-100 dark:border-zinc-800">
      <span className="text-xs font-medium text-zinc-700 dark:text-zinc-200">
        {t("playerBar.eq.bypass")}
      </span>
      <button
        type="button"
        role="switch"
        aria-checked={enabled}
        aria-label={t("playerBar.eq.bypass")}
        onClick={handleToggle}
        className={`relative h-5 w-9 rounded-full transition-colors ${
          enabled ? "bg-emerald-500" : "bg-zinc-300 dark:bg-zinc-700"
        }`}
      >
        {/* Anchor the thumb with an inset (not `translate-x:`) so the OFF
            and ON positions are symmetric around the track edges — see
            #166 where `translate-x-0.5` left the thumb visually drifted
            in the OFF state on Windows. Mirrors the Settings
            ToggleSwitch pattern. The inset is the inline start, so the
            switch mirrors in a right-to-left language. */}
        <span
          className={`absolute top-0.5 h-4 w-4 rounded-full bg-white shadow transition-all ${
            enabled ? "start-[calc(100%-1.125rem)]" : "start-0.5"
          }`}
        />
      </button>
    </div>
  );

  const presetList = (
    <ul className="max-h-64 overflow-y-auto py-1" role="listbox">
      {choices.map((choice) => (
        <li key={choice.key}>
          <button
            type="button"
            role="option"
            aria-selected={choice.active}
            onClick={() => handlePick(choice)}
            className={`w-full flex items-center justify-between px-3 py-1.5 text-sm text-start transition-colors ${
              choice.active
                ? "text-emerald-600 dark:text-emerald-400 bg-emerald-500/5"
                : "text-zinc-700 dark:text-zinc-200 hover:bg-zinc-100 dark:hover:bg-zinc-800"
            }`}
          >
            <span className="truncate">{choice.label}</span>
            {choice.active && <Check size={14} aria-hidden="true" />}
          </button>
        </li>
      ))}
    </ul>
  );

  if (advanced && choices.length === 0) {
    return (
      <>
        {bypassRow}
        <button
          type="button"
          onClick={() => {
            onPick?.();
            openView({
              view: "settings",
              settingsCategory: "playback",
              settingsGroup: "equalizer",
            });
          }}
          className="w-full px-3 py-2 text-start text-sm text-zinc-700 dark:text-zinc-200 hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors"
        >
          <span className="block">
            {t("settings.equalizer.advanced.title")}
          </span>
          <span className="mt-0.5 block text-xs text-zinc-500 dark:text-zinc-400">
            {t("settings.equalizer.advanced.openSettings")}
          </span>
        </button>
      </>
    );
  }

  if (!collapsible) {
    return (
      <>
        {bypassRow}
        {presetList}
      </>
    );
  }

  return (
    <>
      {bypassRow}
      <button
        type="button"
        aria-haspopup="listbox"
        aria-expanded={listExpanded}
        onClick={() => setListExpanded((v) => !v)}
        className="w-full flex items-center justify-between gap-2 px-3 py-2 text-sm text-start text-zinc-700 dark:text-zinc-200 hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors"
      >
        <span className="truncate">{activePresetLabel}</span>
        <ChevronDown
          size={14}
          aria-hidden="true"
          className={`shrink-0 transition-transform ${listExpanded ? "rotate-180" : ""}`}
        />
      </button>
      {listExpanded && (
        <div className="border-t border-zinc-100 dark:border-zinc-800">
          {presetList}
        </div>
      )}
    </>
  );
}
