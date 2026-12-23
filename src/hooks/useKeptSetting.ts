import { useCallback, useEffect, useMemo, useSyncExternalStore } from "react";
import {
  askKept,
  changeKept,
  keptSnapshot,
  keptTurn,
  putKept,
  readKept,
  subscribeKept,
  subscribeKeptTurn,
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
  /** Put in what a command just answered, or what it did to the value the
   *  backend had confirmed. */
  put: (value: T | ((confirmed: T) => T)) => void;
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
      put: (next: T | ((confirmed: T) => T)) =>
        putKept(source, profileId, next),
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
 * The setter is for what an action answered. It reaches the card on screen
 * even from a page that was left, which is right for an action and wrong
 * for a read: a read goes through the third value, called as it is sent,
 * and what that returns is called with the answer. (The setter will do for
 * a read whose answer is thrown away once its card is gone, of something
 * no action on the card changes.) The answer is dropped if something was put in since, or if a later read has answered.
 *
 * Both functions change when a profile switch ends on the profile shown,
 * so an effect that reads through them reads again: what it asked for
 * during the switch was dropped.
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
  const turn = useSyncExternalStore(subscribeKeptTurn, () =>
    keptTurn(profileId),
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
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `turn` is there to change the function
    [memory, profileId, turn],
  );
  const ask = useCallback(
    () => askKept<T>(memory, profileId),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- as above
    [memory, profileId, turn],
  );
  return [value ?? memory.initial, set, ask];
}
