import { useEffect, useMemo, useState } from "react";
import { keptProfileRow } from "../lib/profileRows";
import { readProfileRow } from "../lib/tauri/profile";
import { useProfile } from "./useProfile";

/** The stored strings by key, `null` for a row that is not set. */
export type ProfileRows = Record<string, string | null>;

export interface ProfileRowsOptions {
  keys: readonly string[];
  /** Window events after which the rows are read again. */
  events: readonly string[];
  /** Prefix for console diagnostics. */
  label: string;
}

interface Held {
  profileId: number | null;
  rows: ProfileRows;
  ready: boolean;
}

const NONE: ProfileRows = {};

/** What the rows last held in this window; known only if all of them are. */
function startingFrom(keys: readonly string[], profileId: number | null): Held {
  const rows: ProfileRows = {};
  for (const key of keys) {
    const kept = keptProfileRow(profileId, key);
    if (!kept) return { profileId, rows: NONE, ready: false };
    rows[key] = kept.raw;
  }
  return { profileId, rows, ready: true };
}

/**
 * Several `profile_setting` rows read together, for a panel whose switches
 * are one row each. Read-only, unlike
 * [`useProfileSetting`](./useProfileSetting.ts), and with the same start:
 * a mount shows what the rows last held and reads them again behind that,
 * `ready` stays false while nothing is known of them, and the render that
 * follows a profile switch already leaves the previous profile's values.
 *
 * A read that fails keeps what was shown and still ends the wait. `options`
 * must be declared at module level.
 */
export function useProfileRows(options: ProfileRowsOptions): {
  rows: ProfileRows;
  ready: boolean;
} {
  const { keys, events, label } = options;
  const activeProfileId = useProfile().activeProfile?.id ?? null;
  const [state, setState] = useState<Held>(() =>
    startingFrom(keys, activeProfileId),
  );
  let held = state;
  if (state.profileId !== activeProfileId) {
    held = startingFrom(keys, activeProfileId);
    setState(held);
  }

  useEffect(() => {
    let cancelled = false;
    // A write and a mount can overlap: only the newest read is shown.
    let latest = 0;
    const refresh = async () => {
      const ticket = ++latest;
      let rows: ProfileRows | null = null;
      try {
        rows = Object.fromEntries(
          await Promise.all(
            keys.map(
              async (key) =>
                [key, await readProfileRow(key, activeProfileId)] as const,
            ),
          ),
        );
      } catch (err) {
        console.error(`[${label}] read failed`, err);
      }
      if (cancelled || ticket !== latest) return;
      // Failed: what is known of the rows, less a write refused since.
      const known = startingFrom(keys, activeProfileId);
      setState((prev) => ({
        profileId: activeProfileId,
        rows: rows ?? (known.ready ? known.rows : prev.rows),
        ready: true,
      }));
    };
    void refresh();
    for (const event of events) window.addEventListener(event, refresh);
    return () => {
      cancelled = true;
      for (const event of events) window.removeEventListener(event, refresh);
    };
  }, [keys, events, label, activeProfileId]);

  const { rows, ready } = held;
  return useMemo(() => ({ rows, ready }), [rows, ready]);
}
