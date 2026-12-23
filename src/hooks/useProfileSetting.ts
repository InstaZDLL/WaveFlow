import { useCallback, useEffect, useRef, useState } from "react";
import { readProfileRow, setProfileSetting } from "../lib/tauri/profile";
import {
  confirmedProfileRow,
  holdProfileRow,
  keptProfileRow,
} from "../lib/profileRows";
import { useProfile } from "./useProfile";
import {
  PROFILE_SETTING_CHANGED,
  profileSettingBridgeReady,
  startProfileSettingBridge,
} from "../lib/profileSettingBridge";

/**
 * One implementation of the per-profile preference pattern, shared by
 * every `profile_setting`-backed hook (issue #485).
 *
 * It used to be copy-pasted per preference, and the copies drifted:
 * some had a readiness flag, some rolled back to the optimistic value
 * instead of the confirmed one, only one invalidated a stale read. The
 * guarantees below are the union of the best of each, so a new
 * preference gets all of them for free:
 *
 * - **Optimistic UI.** `setValue` updates the render state and a
 *   synchronous ref immediately; persistence happens behind it.
 * - **Serialized writes.** Each write waits for the previous one, so
 *   two rapid toggles land in click order and the last user action wins
 *   the final DB state.
 * - **Cross-invalidation.** Reads and writes share one monotonic token.
 *   A read applies its result only while it's still the newest thing
 *   that happened, so a read in flight can't clobber a toggle fired
 *   meanwhile — and only the newest write broadcasts.
 * - **Rollback to confirmed truth.** A failed write reverts to the last
 *   value the backend acknowledged, not to the pre-toggle optimistic
 *   value, which may itself never have been persisted after a run of
 *   failures. It only reverts when nothing newer replaced the value it
 *   installed (identity comparison).
 * - **Last known first.** A mount starts from what the row last held in
 *   this window ([`profileRows`](../lib/profileRows.ts)), a write still on
 *   its way included, and reads it again behind that. Only a row never
 *   seen starts from the default, with `ready` still false.
 * - **Profile isolation.** The value is tagged with the profile it was
 *   read for, so the render that follows a switch already shows the new
 *   profile's last known value, or the default with `ready` false — never
 *   the outgoing profile's, even if the read then fails.
 *   Both IPC calls carry the captured profile id, so the backend
 *   refuses a queued write whose profile changed under it instead of
 *   writing it into the new one (a JS-side check can't cover that gap;
 *   it runs before the IPC hop).
 * - **Cross-consumer sync.** A successful write broadcasts `event`, and
 *   every mounted instance re-reads.
 *
 * `parse`, `serialize` and `defaultValue` must be stable across renders
 * — declare them at module level. They're held in refs, so changing
 * their identity mid-life is ignored rather than re-running the read.
 */
export interface ProfileSettingOptions<T> {
  /** `profile_setting` key, e.g. `"ui.artist_hero"`. */
  key: string;
  /** Value used before the first read lands, and after a profile switch. */
  defaultValue: T;
  /** Turn the stored string (or `null` when unset) into a value. */
  parse: (raw: string | null) => T;
  /** Turn a value into the string to persist. */
  serialize: (value: T) => string;
  /** Typed marker stored alongside the raw string. */
  valueType: "bool" | "int" | "string" | "json";
  /** Window event broadcast after a successful write. */
  event: string;
  /** Prefix for console diagnostics, e.g. `"useArtistHero"`. */
  label: string;
}

export interface ProfileSetting<T> {
  value: T;
  /**
   * `false` until the active profile's value is known: read by this
   * mount, or by an earlier one. Consumers whose default would paint
   * something (a backdrop, a hidden card, a switch in its off position)
   * gate on this so nothing flashes before the preference loads.
   */
  ready: boolean;
  /**
   * `true` once this mount's read of the value succeeded. `ready`
   * also flips on a failed read, which leaves the default in place: a
   * consumer that writes the value somewhere else (to every row of a
   * table, say) waits for this instead, so a default the profile may not
   * hold is shown but never spread.
   */
  loaded: boolean;
  /**
   * Optimistic update. Accepts a value or an updater, which receives the
   * synchronously-current value so back-to-back calls each build on the
   * previous one rather than on a render-lagged snapshot.
   *
   * Never rejects: failures are logged and rolled back internally.
   */
  setValue: (next: T | ((previous: T) => T)) => Promise<void>;
  /** Bumped every time a read lands, whatever it read. A consumer whose
   *  value has effects outside React state -- a document attribute, a
   *  cache the next launch reads -- keys on this as well as on `value`,
   *  because the case that needs re-applying is exactly the one where
   *  the value did not change: a rollback broadcast reaches an instance
   *  that never saw the optimistic value, so its own state is already
   *  correct while the document is not. */
  revision: number;
}

/** Parse a persisted boolean. Anything other than the two truthy forms
 *  reads as false; a missing key falls back to the caller's default. */
export function parseBoolean(raw: string | null, fallback: boolean): boolean {
  if (raw == null) return fallback;
  return raw === "true" || raw === "1";
}

/**
 * [`useProfileSetting`] specialised for the on/off preferences that make
 * up most of Settings → Appearance. Same guarantees, minus the
 * parse/serialize boilerplate every boolean was repeating.
 */
export function useProfileBooleanSetting(options: {
  key: string;
  defaultValue: boolean;
  event: string;
  label: string;
}): ProfileSetting<boolean> {
  const { key, defaultValue, event, label } = options;
  return useProfileSetting<boolean>({
    key,
    defaultValue,
    // Defined inline but read through a ref by the hook, so the fresh
    // identity on each render is harmless — see the options contract.
    parse: (raw) => parseBoolean(raw, defaultValue),
    serialize: (value) => (value ? "true" : "false"),
    valueType: "bool",
    event,
    label,
  });
}

/** The value on screen, and the profile it belongs to. */
interface Held<T> {
  profileId: number | null;
  value: T;
  ready: boolean;
  loaded: boolean;
}

/** What `profileId`'s value is shown as before this mount has read it. */
function startingFrom<T>(
  options: ProfileSettingOptions<T>,
  profileId: number | null,
): Held<T> {
  const kept = keptProfileRow(profileId, options.key);
  return {
    profileId,
    value: kept ? options.parse(kept.raw) : options.defaultValue,
    ready: kept !== undefined,
    loaded: false,
  };
}

export function useProfileSetting<T>(
  options: ProfileSettingOptions<T>,
): ProfileSetting<T> {
  // `label`, `parse`, `serialize` and `defaultValue` are read through
  // `optionsRef` instead — they must not enter a dependency array.
  const { key, valueType, event } = options;
  const { activeProfile } = useProfile();
  const activeProfileId = activeProfile?.id ?? null;

  // Stable-by-contract inputs, held in refs so their identity never
  // feeds a dependency array (a caller passing an inline arrow would
  // otherwise re-run the read on every render).
  const optionsRef = useRef(options);
  // Refreshed after every render rather than during it (refs are not
  // render-time state). Declared before the read effect below so that
  // effect always sees the latest — and by contract these values don't
  // change anyway.
  useEffect(() => {
    optionsRef.current = options;
  });

  const [state, setState] = useState<Held<T>>(() =>
    startingFrom(options, activeProfileId),
  );
  // The render that follows a switch, before the effect below has run: the
  // state is the previous profile's, so start over without waiting for it.
  // Kept in state as well (set during render, as React has it), so what is
  // returned keeps its identity from one render to the next.
  let held = state;
  if (state.profileId !== activeProfileId) {
    held = startingFrom(options, activeProfileId);
    setState(held);
  }
  const { value, ready, loaded } = held;

  // Authoritative copy read synchronously by `setValue` — React state
  // lags a render behind, so two rapid updates would otherwise both
  // branch off the same stale snapshot.
  const valueRef = useRef<T>(value);
  // A write that settles after a switch must not land on the new
  // profile's state, hence the tag comparison in the updater.
  const commit = useCallback(
    (profileId: number | null, next: T, read = false) => {
      valueRef.current = next;
      setState((prev) =>
        prev.profileId === profileId
          ? {
              ...prev,
              value: next,
              ready: prev.ready || read,
              loaded: prev.loaded || read,
            }
          : prev,
      );
    },
    [],
  );

  // See `revision` on the returned shape: a counter, not a value, so
  // that a read landing on an unchanged value still wakes the consumers
  // whose side effects live outside React state.
  const [revision, setRevision] = useState(0);

  // Last value the backend acknowledged — the rollback target.
  const confirmedRef = useRef<T>(value);
  const writeChainRef = useRef<Promise<unknown>>(Promise.resolve());
  // Who owns the value: bumped by every read AND every write, so
  // whoever acted last wins and stale results drop themselves.
  const ownerSeqRef = useRef(0);
  // Who broadcasts: bumped by writes only. Kept separate from
  // `ownerSeqRef` because a read landing mid-write must invalidate that
  // write's *value*, not silence its broadcast — other consumers still
  // need to hear about it.
  const writeSeqRef = useRef(0);
  const activeProfileIdRef = useRef<number | null>(activeProfileId);
  useEffect(() => {
    activeProfileIdRef.current = activeProfileId;
  }, [activeProfileId]);

  useEffect(() => {
    let cancelled = false;
    const { defaultValue, parse } = optionsRef.current;
    // The refs follow the state onto this profile: the rollback target
    // and the value an updater builds on are never the previous one's.
    const start = startingFrom(optionsRef.current, activeProfileId).value;
    valueRef.current = start;
    // The row can be shown on a write another mount still has on its way:
    // that one is not confirmed, and may be refused. With no row confirmed
    // yet, what it goes back to is the default.
    const confirm = (otherwise: T) => {
      const row = confirmedProfileRow(activeProfileId, key);
      confirmedRef.current = row ? parse(row.raw) : otherwise;
    };
    confirm(defaultValue);

    const refresh = async () => {
      // A read does NOT take the token on the way in; it notes what the
      // token was and claims it only when it has an answer to commit.
      //
      // Taking it up front and handing it back on failure -- which is
      // what this did -- moves the counter backwards, and everything
      // here relies on it only ever going up. Two reads in flight, the
      // newer one failing and rewinding, left the token reading exactly
      // what the OLDER one had claimed: that one then passed the
      // ownership test and committed a value it had read before the
      // newer read was even sent.
      //
      // Claiming late costs nothing, because a read has nothing to
      // protect until it commits: a write claims up front instead, and
      // must, since it paints its value immediately.
      const startedAt = ownerSeqRef.current;
      let relevant = false;
      try {
        const raw = await readProfileRow(key, activeProfileId);
        // Stale: a write (or a newer read) took the token while we
        // awaited and owns the value now.
        if (cancelled || ownerSeqRef.current !== startedAt) return;
        relevant = true;
        ownerSeqRef.current += 1;
        const parsed = parse(raw);
        commit(activeProfileId, parsed, true);
        confirm(parsed);
      } catch (err) {
        console.error(`[${optionsRef.current.label}] read failed`, err);
        // Nothing to hand back -- this read never took the token. It
        // still gets to finalise if nobody claimed one while it was
        // away, which is what "still the read that matters" means here.
        // And because it took nothing, a write in flight keeps the
        // token it claimed, so its rollback is still recognised as
        // wanted rather than skipped over an optimistic value the
        // database had refused.
        relevant = ownerSeqRef.current === startedAt;
        // What is shown may be a write another mount had on its way, and
        // refused since, which is then why this read was asked for: what
        // is known of the row without it is put back.
        const kept = keptProfileRow(activeProfileId, key);
        if (!cancelled && relevant) {
          commit(
            activeProfileId,
            kept ? parse(kept.raw) : confirmedRef.current,
          );
        }
      } finally {
        // Ready on any OUTCOME -- a read that failed leaves the
        // default in place, and never flipping this would gate the
        // consumer forever -- but only from the read that still owns
        // the value.
        //
        // Owning is not the same as having committed, which is what an
        // earlier version of this comment got wrong. For a row never
        // seen before, `value` is the default until the newest read
        // lands; a stale read announcing ready in that window hands the
        // consumer the default as though it were the stored answer. For
        // `useContrastMode` that is the flash of ordinary contrast the
        // gate exists to prevent, written over what the bootstrap had
        // already stamped correctly.
        //
        // Nothing is gated forever by this: whatever took ownership
        // either lands its own read, or is a write, and every write
        // broadcasts -- on success and, since the rollback path does it
        // too, on failure -- which brings a fresh read that flips it.
        //
        // `revision` follows the same gate, and matters for a reason
        // that is not symmetry: the read this counter serves is the one
        // a rollback broadcasts, and a write and the read behind it
        // fail for the same reasons -- a closed pool, a profile going
        // away. Bumping only on success would leave the case it exists
        // for broken exactly when it is most likely. On a failed read
        // the consumer re-applies its last confirmed value, which is
        // the right one to put back.
        if (!cancelled && relevant) {
          setState((prev) =>
            prev.profileId === activeProfileId && !prev.ready
              ? { ...prev, ready: true }
              : prev,
          );
          setRevision((r) => r + 1);
        }
      }
    };
    void refresh();
    window.addEventListener(event, refresh);

    // The same re-read, asked for by another webview. `event` is a
    // `window` event and `window` is per document, so without this the
    // mini-player and the lyrics overlay never hear about a preference
    // changed in the main window (issue #741). The bridge is idempotent.
    const onOtherWindow = (e: Event) => {
      const detail = (e as CustomEvent<{ key?: string }>).detail;
      if (detail?.key === key) void refresh();
    };
    window.addEventListener(PROFILE_SETTING_CHANGED, onOtherWindow);
    // Registering the listener is itself asynchronous, so a write that
    // lands while a window is still opening would be missed. Read once
    // more when it goes live — only the mounts that raced it pay for it,
    // and the first read above is not delayed behind it.
    const wasReady = profileSettingBridgeReady();
    void startProfileSettingBridge().then(() => {
      if (!wasReady && !cancelled) void refresh();
    });

    return () => {
      cancelled = true;
      window.removeEventListener(event, refresh);
      window.removeEventListener(PROFILE_SETTING_CHANGED, onOtherWindow);
    };
  }, [activeProfileId, key, event, commit]);

  const setValue = useCallback(
    async (next: T | ((previous: T) => T)) => {
      const resolved =
        typeof next === "function"
          ? (next as (previous: T) => T)(valueRef.current)
          : next;
      const profileAtWrite = activeProfileIdRef.current;
      commit(profileAtWrite, resolved);
      const ownerSeq = ++ownerSeqRef.current;
      const writeSeq = ++writeSeqRef.current;
      const raw = optionsRef.current.serialize(resolved);
      // Kept from now on, not from the acknowledgement: the page can be
      // left and opened again while the write is on its way.
      const release = holdProfileRow(profileAtWrite, key, raw);
      const write = writeChainRef.current
        // Leading no-op catch: a prior failure must not break the chain
        // for later writes.
        .catch(() => {})
        .then(async () => {
          await setProfileSetting(
            key,
            raw,
            valueType,
            // The backend re-checks this under the switch lock; the JS
            // guard below is only an early out that saves an IPC hop.
            profileAtWrite,
          );
          release(true);
          if (activeProfileIdRef.current !== profileAtWrite) return;
          confirmedRef.current = resolved;
          // Only the newest write broadcasts — an older one completing
          // late must not make everyone re-read over a newer state.
          if (writeSeq === writeSeqRef.current) {
            window.dispatchEvent(new CustomEvent(event));
          }
        });
      writeChainRef.current = write;
      try {
        await write;
      } catch (err) {
        release(false);
        console.error(`[${optionsRef.current.label}] write failed`, err);
        if (activeProfileIdRef.current !== profileAtWrite) return;
        // Roll back only when nothing newer took ownership. Comparing
        // the token rather than the value itself is what makes this work
        // for primitives, where two writes of `true` are indistinguishable.
        if (ownerSeq === ownerSeqRef.current) {
          commit(profileAtWrite, confirmedRef.current);
        }
        // Broadcast the rollback too, not just the success. Other
        // mounted consumers of this key were never told about the
        // optimistic value, so they cannot undo it on their own --
        // and the instance that *can* may be gone: a settings card
        // that started a write and was unmounted when its panel
        // closed never runs its own rollback, leaving whatever side
        // effect it painted (a document attribute, a cached choice)
        // describing a value the database refused. Nor does this
        // instance once a read answered in between: it was given the
        // value being written, and took the token with it. Guarded like
        // the success path, so a stale failure cannot pull everyone
        // back over a newer write.
        if (writeSeq === writeSeqRef.current) {
          window.dispatchEvent(new CustomEvent(event));
        }
      }
    },
    [commit, key, valueType, event],
  );

  return { value, ready, loaded, revision, setValue };
}
