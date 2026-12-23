import { useCallback, useEffect, useMemo, useSyncExternalStore } from "react";
import {
  askKept,
  changeKept,
  keptSnapshot,
  putKept,
  readKept,
  subscribeKept,
  type KeptChange,
  type KeptOutcome,
  type KeptSource,
} from "../lib/keptSettings";
import { useProfile } from "./useProfile";

export interface KeptSetting<T> {
  /** `null` until it has been read once in this session. */
  value: T | null;
  /** A change is still on its way to the backend. */
  pending: boolean;
  /** Why the last read failed; the value stays what it was. */
  error: unknown;
  change: (change: KeptChange<T>) => Promise<KeptOutcome>;
  /** Put in what a command just answered. */
  put: (value: T) => void;
  reread: () => Promise<void>;
}

/**
 * A setting kept by [`keptSettings`](../lib/keptSettings.ts), which holds
 * the guarantees: shown from the first frame once known, read again at
 * every mount, never another profile's. `source` must be declared at
 * module level.
 */
export function useKeptSetting<T>(source: KeptSource<T>): KeptSetting<T> {
  const activeProfileId = useProfile().activeProfile?.id ?? null;
  const profileId = source.scope === "app" ? null : activeProfileId;

  const subscribe = useCallback(
    (listener: () => void) => subscribeKept(source, profileId, listener),
    [source, profileId],
  );
  const { value, pending, error } = useSyncExternalStore(subscribe, () =>
    keptSnapshot(source, profileId),
  );

  useEffect(() => {
    void readKept(source, profileId);
  }, [source, profileId]);

  const actions = useMemo(
    () => ({
      change: (change: KeptChange<T>) => changeKept(source, profileId, change),
      put: (next: T) => putKept(source, profileId, next),
      reread: () => readKept(source, profileId),
    }),
    [source, profileId],
  );
  return { value, pending, error, ...actions };
}

/** An on/off setting: its source, and the command that saves it. */
export interface KeptToggle {
  source: KeptSource<boolean>;
  write: (on: boolean, profileId: number | null) => Promise<unknown>;
}

/** `on` is `null` until the setting has been read; `toggle` does nothing
 *  before that. */
export function useKeptToggle({ source, write }: KeptToggle): {
  on: boolean | null;
  toggle: () => Promise<KeptOutcome>;
} {
  const { value: on, change } = useKeptSetting(source);
  const toggle = useCallback(() => {
    const next = !on;
    return change({
      apply: () => next,
      write: async (value, profileId) => {
        await write(value, profileId);
      },
    });
  }, [on, change, write]);
  return { on, toggle };
}

/** What `useKeptState` keeps: its name, whose it is, and where it starts. */
export interface KeptMemory<T> extends Pick<KeptSource<T>, "name" | "scope"> {
  initial: T;
}

/**
 * `useState` for what a card reads by itself (a server's status, the size
 * of a cache): the card opens again on what it last showed instead of on
 * nothing, and reads behind it. The setter belongs to the profile of the
 * render it came from, so an answer that lands after a switch never shows
 * under the next profile. `memory` must be declared at module level.
 *
 * The third value is for a read of something the card also changes. The
 * controls are usable from the first frame, so the read of the mount can
 * answer after a change: call it as the read is sent, and what it returns
 * with the answer, which is dropped if it is out of date.
 */
export function useKeptState<T>(
  memory: KeptMemory<T>,
): [T, (next: T | ((previous: T) => T)) => void, () => (answer: T) => boolean] {
  const activeProfileId = useProfile().activeProfile?.id ?? null;
  const profileId = memory.scope === "app" ? null : activeProfileId;
  const subscribe = useCallback(
    (listener: () => void) => subscribeKept(memory, profileId, listener),
    [memory, profileId],
  );
  const { value } = useSyncExternalStore(subscribe, () =>
    keptSnapshot<T>(memory, profileId),
  );
  const set = useCallback(
    (next: T | ((previous: T) => T)) => {
      const previous =
        keptSnapshot<T>(memory, profileId).value ?? memory.initial;
      putKept<T>(
        memory,
        profileId,
        typeof next === "function"
          ? (next as (previous: T) => T)(previous)
          : next,
      );
    },
    [memory, profileId],
  );
  const ask = useCallback(
    () => askKept<T>(memory, profileId),
    [memory, profileId],
  );
  return [value ?? memory.initial, set, ask];
}
