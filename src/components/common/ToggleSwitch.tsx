interface ToggleSwitchProps {
  /** `null` while the setting is not known: neither on nor off, and
   *  inert, so the default never passes for the user's choice. */
  enabled: boolean | null;
  onToggle: () => void;
  label: string;
  /** Greyed out and inert, e.g. a lock for a window that is not open. */
  disabled?: boolean;
}

/**
 * Plain switch — emerald when on, grey when off, an empty track while the
 * setting it shows has not been read.
 *
 * `shrink-0` because a flex item shrinks past an explicit width: every
 * row here is a flex line whose other half is a label, so a long enough
 * subtitle squeezed the switch narrower than the ones above and below
 * it. The width is the control's size, not a suggestion.
 */
export function ToggleSwitch({
  enabled,
  onToggle,
  label,
  disabled = false,
}: ToggleSwitchProps) {
  return (
    <button
      type="button"
      onClick={onToggle}
      role="switch"
      aria-checked={enabled ?? false}
      aria-busy={enabled === null || undefined}
      aria-label={label}
      disabled={disabled || enabled === null}
      className={`relative w-12 h-7 shrink-0 rounded-full transition-colors disabled:opacity-40 disabled:cursor-not-allowed focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 focus-visible:ring-offset-2 dark:focus-visible:ring-offset-zinc-900 ${
        enabled ? "bg-emerald-500" : "bg-zinc-300 dark:bg-zinc-600"
      }`}
    >
      {enabled !== null && (
        <div
          className={`absolute top-0.5 w-6 h-6 rounded-full bg-white shadow-sm transition-transform ${
            enabled ? "start-[calc(100%-1.625rem)]" : "start-0.5"
          }`}
        />
      )}
    </button>
  );
}
