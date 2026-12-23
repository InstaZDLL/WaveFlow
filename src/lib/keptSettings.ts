/**
 * Settings that live on the backend behind a command of their own (the
 * engine's, the app-wide switches, the DLNA and MPD configs), kept for as
 * long as the window lives rather than for as long as a page does.
 *
 * Each Settings card used to hold its own copy: a state that started at
 * the setting's default, filled by a read at mount. Coming back to a page
 * therefore showed the default as the chosen option until the read
 * landed, and a card that had started a change forgot about it on the way
 * out. What a setting holds is kept here instead, once per setting.
 *
 * The guarantees, for every setting that goes through it:
 *
 * - **Unknown is not the default.** Until a value has been read, the
 *   setting shows `null` and refuses a decision, so a click during the
 *   first read cannot save a value nobody chose.
 * - **Last known first, then read again.** A page that opens shows what
 *   the setting last held from its first frame, and every mount reads it
 *   again: what changed elsewhere meanwhile still lands.
 * - **A decision outlives its page.** It shows at once, and what is not
 *   confirmed yet (a slider's pause, an output being rebuilt) goes on
 *   with nothing mounted.
 * - **Writes go one at a time, and the last decision wins.** One that is
 *   still waiting is merged with a later one of the same lane.
 * - **A read never lands on a decision.** An answer asked for before the
 *   last decision or write is dropped, and the setting read again once
 *   nothing is in flight. Between two reads the one asked for last wins,
 *   once it has answered: one that fails, or that a page left behind never
 *   hands over, takes nothing from the other.
 * - **A refused write undoes itself.** What is shown is the confirmed
 *   value with the open decisions applied over it, so dropping one leaves
 *   the others; the setting is then read again.
 * - **Nothing crosses profiles.** A profile's settings are keyed by it
 *   and forgotten when it is left. The commands read whichever profile is
 *   active, so nothing asked for before or during a switch is kept, and a
 *   write still waiting is not sent under another profile, whether the
 *   switch succeeded or failed halfway.
 */
import { listen } from "@tauri-apps/api/event";

export interface KeptSource<T> {
  /** Unique among the kept settings. */
  name: string;
  /** `profile` for one that follows the active profile. */
  scope: "app" | "profile";
  /**
   * Handed the profile it is read for (`null` under `app`). Left out for
   * what a card reads by itself and puts in (`useKeptState`).
   */
  read?: (profileId: number | null) => Promise<T>;
  /**
   * Shown when the very first read fails, so the control is usable rather
   * than waiting forever. Without one the setting stays unknown.
   */
  fallback?: T;
  /** Backend events after which the setting may have changed. */
  events?: readonly string[];
}

export interface KeptSnapshot<T> {
  /** `null` until the setting has been read. */
  value: T | null;
  /** A decision is still on its way to the backend. */
  pending: boolean;
  /** Why the last read failed, `null` once one succeeds. The value stays
   *  what it was. */
  error: unknown;
}

export interface KeptChange<T> {
  /** Sets everything its lane covers, or its `part` of it: once a later
   *  one waits in its place, it is not applied any more. */
  apply: (value: T) => T;
  /**
   * Save it, from the value as it stands when its turn comes. Resolving to
   * a value says what the backend now holds, for a command whose outcome
   * is not what was asked. Never one made from the value handed in, which
   * has the other changes still waiting in it: they would be confirmed.
   */
  write: (value: T, profileId: number | null) => Promise<void | T>;
  /** Changes that replace each other while they wait. One lane for the
   *  whole setting unless named. */
  lane?: string;
  /** What it sets of the lane, for a lane whose changes each set some of
   *  it: only a later change of the same part replaces it, so a drag
   *  leaves one step behind, not one per position. */
  part?: string;
  /** Wait for a pause of this length, for a control that fires on every
   *  pixel of a drag. */
  delayMs?: number;
}

export type KeptOutcome = { saved: true } | { saved: false; error: unknown };

interface Decision {
  lane: string;
  /** What it does to the value, one step per part, in order. */
  steps: Map<string, (value: unknown) => unknown>;
  write: (value: unknown, profileId: number | null) => Promise<unknown>;
  state: "waiting" | "queued" | "sending";
  timer: number | undefined;
  settle: Array<(outcome: KeptOutcome) => void>;
}

interface Entry {
  source: KeptSource<unknown>;
  profileId: number | null;
  confirmed: { value: unknown } | null;
  decisions: Decision[];
  snapshot: KeptSnapshot<unknown>;
  /** The newest read asked for. */
  read: number;
  /** The newest read whose answer was taken. */
  landed: number;
  /** Bumped by every decision, every write that settles and every value
   *  put in. */
  version: number;
  /** An answer was dropped, or a write refused: read again when idle. */
  stale: boolean;
  error: unknown;
}

const UNKNOWN: KeptSnapshot<never> = {
  value: null,
  pending: false,
  error: null,
};

const entries = new Map<string, Entry>();
// Apart from the entries, which a profile switch throws away while the
// components showing them stay mounted.
const listeners = new Map<string, Set<() => void>>();
const heard = new Set<string>();

/** Bumped when a switch starts and when it ends. */
let switches = 0;
/** Switches under way: a second one can be asked for during the first. */
let switching = 0;
/** The profile the last switch left active, `null` before the first one. */
let switchedTo: number | null = null;

/** How many times a switch ended on the profile, whose settings can have
 *  been on screen during it. */
const turns = new Map<number, number>();
const turnListeners = new Set<() => void>();

/**
 * Moves when a switch ends on `profileId`. What a card asked for during it
 * was dropped, and the switch may leave that same profile on screen (it
 * failed, or was asked for twice): the card then asks again.
 */
export function keptTurn(profileId: number | null): number {
  return profileId === null ? 0 : (turns.get(profileId) ?? 0);
}

export function subscribeKeptTurn(listener: () => void): () => void {
  turnListeners.add(listener);
  return () => turnListeners.delete(listener);
}

const LEFT = "the profile changed before the setting was saved";
const STUCK = "a change sent before this one did not answer";
const notSaved = (reason: string): KeptOutcome => ({
  saved: false,
  error: new Error(reason),
});

const applied = (decision: Decision, value: unknown) =>
  [...decision.steps.values()].reduce((held, step) => step(held), value);

const isProfile = (entry: Entry) => entry.source.scope === "profile";

const keyOf = (source: KeptSource<unknown>, profileId: number | null) =>
  source.scope === "app" ? source.name : `${profileId}:${source.name}`;

function same(a: unknown, b: unknown): boolean {
  return Object.is(a, b) || JSON.stringify(a) === JSON.stringify(b);
}

function shown(entry: Entry): unknown {
  return entry.decisions.reduce<unknown>(
    (value, decision) => applied(decision, value),
    entry.confirmed?.value,
  );
}

/** Drop the changes not sent yet; one already sent cannot be taken back. */
function dropUnsent(entry: Entry, reason: string): void {
  const unsent = entry.decisions.filter((d) => d.state !== "sending");
  if (unsent.length === 0) return;
  entry.decisions = entry.decisions.filter((d) => d.state === "sending");
  entry.version += 1;
  for (const decision of unsent) {
    window.clearTimeout(decision.timer);
    decision.settle.forEach((settle) => settle(notSaved(reason)));
  }
}

function publish(key: string, entry: Entry): void {
  if (entries.get(key) !== entry) return;
  const { error } = entry;
  const next: KeptSnapshot<unknown> = entry.confirmed
    ? { value: shown(entry), pending: entry.decisions.length > 0, error }
    : { ...UNKNOWN, error };
  if (
    next.pending === entry.snapshot.pending &&
    next.error === entry.snapshot.error &&
    same(next.value, entry.snapshot.value)
  ) {
    return;
  }
  entry.snapshot = next;
  listeners.get(key)?.forEach((listener) => listener());
}

function entryFor(
  source: KeptSource<unknown>,
  profileId: number | null,
): Entry {
  const key = keyOf(source, profileId);
  let entry = entries.get(key);
  if (!entry) {
    entry = {
      source,
      profileId: source.scope === "app" ? null : profileId,
      confirmed: null,
      decisions: [],
      snapshot: UNKNOWN,
      read: 0,
      landed: 0,
      version: 0,
      stale: false,
      error: null,
    };
    entries.set(key, entry);
  }
  return entry;
}

/** Hear the source's events from its first use on, page open or not. */
function hear(source: KeptSource<unknown>): void {
  for (const event of source.events ?? []) {
    const id = `${event} ${source.name}`;
    if (heard.has(id)) continue;
    heard.add(id);
    const reread = () => {
      for (const [key, entry] of entries) {
        if (entry.source.name !== source.name) continue;
        // Its own write announcing itself, as often as not: one read once
        // it is through, not one per event of a drag.
        if (entry.decisions.length > 0) entry.stale = true;
        else void readAgain(key, entry);
      }
    };
    listen(event, reread)
      // Deaf until now: what changed since the first read was missed.
      .then(reread)
      .catch((err) => {
        heard.delete(id);
        console.error(`[${source.name}] listen to ${event} failed`, err);
      });
  }
}

async function readAgain(key: string, entry: Entry): Promise<void> {
  const { read } = entry.source;
  if (!read || (isProfile(entry) && switching > 0)) return;
  const { version } = entry;
  const ticket = ++entry.read;
  const startedAt = switches;
  let answer: { value: unknown } | null = null;
  let error: unknown = null;
  try {
    answer = { value: await read(entry.profileId) };
  } catch (err) {
    error = err;
    console.error(`[${entry.source.name}] read failed`, err);
  }
  // Forgotten, or a newer read has answered already.
  if (entries.get(key) !== entry || ticket <= entry.landed) return;
  // The command answered for whichever profile was active.
  if (isProfile(entry) && switches !== startedAt) return;
  // A newer read is still on its way: this one only counts for what it
  // can say, in case that one fails.
  if (ticket !== entry.read) {
    const usable = entry.version === version && entry.decisions.length === 0;
    if (!answer || !usable) return;
  }
  if (entry.version !== version || entry.decisions.length > 0) {
    entry.stale = true;
    if (entry.decisions.length === 0) await readAgain(key, entry);
    return;
  }
  entry.stale = false;
  entry.error = error;
  if (answer) {
    entry.landed = ticket;
    entry.confirmed = answer;
  } else if (!entry.confirmed && entry.source.fallback !== undefined) {
    entry.confirmed = { value: entry.source.fallback };
  }
  publish(key, entry);
}

/** Send the next change that is due, unless one is already on its way. */
async function pump(key: string, entry: Entry): Promise<void> {
  if (entry.decisions.some((d) => d.state === "sending")) return;
  // Sent or thrown away once the switch says which.
  if (switching > 0 && isProfile(entry)) return;
  const next = entry.decisions.find((d) => d.state === "queued");
  if (!next) {
    if (entry.stale && entry.decisions.length === 0) {
      await readAgain(key, entry);
    }
    return;
  }
  next.state = "sending";
  let outcome: KeptOutcome;
  try {
    const held = await next.write(shown(entry), entry.profileId);
    // A command that answers nothing comes back as `null` over the bridge.
    entry.confirmed = {
      value: held == null ? applied(next, entry.confirmed?.value) : held,
    };
    outcome = { saved: true };
  } catch (error) {
    console.error(`[${entry.source.name}] write failed`, error);
    // What it left behind is the backend's to say.
    entry.stale = true;
    outcome = { saved: false, error };
  }
  entry.version += 1;
  entry.decisions = entry.decisions.filter((d) => d !== next);
  publish(key, entry);
  next.settle.forEach((settle) => settle(outcome));
  // Not the profile on screen any more: the rest is not to be sent.
  if (entries.get(key) === entry) await pump(key, entry);
}

/** What the setting shows. Stable until something changes. */
export function keptSnapshot<T>(
  source: KeptSource<T>,
  profileId: number | null,
): KeptSnapshot<T> {
  const entry = entries.get(keyOf(source, profileId));
  return (entry?.snapshot ?? UNKNOWN) as KeptSnapshot<T>;
}

export function subscribeKept<T>(
  source: KeptSource<T>,
  profileId: number | null,
  listener: () => void,
): () => void {
  const key = keyOf(source, profileId);
  let set = listeners.get(key);
  if (!set) {
    set = new Set();
    listeners.set(key, set);
  }
  set.add(listener);
  return () => {
    set.delete(listener);
    if (set.size === 0 && listeners.get(key) === set) listeners.delete(key);
  };
}

/** Ask the backend what the setting holds. */
export function readKept<T>(
  source: KeptSource<T>,
  profileId: number | null,
): Promise<void> {
  if (source.scope === "profile" && profileId === null) {
    return Promise.resolve();
  }
  hear(source);
  return readAgain(keyOf(source, profileId), entryFor(source, profileId));
}

/** An answer that comes in after the switch may be the next profile's. */
function isLeft(
  source: KeptSource<unknown>,
  profileId: number | null,
): boolean {
  return (
    source.scope === "profile" &&
    (profileId === null ||
      switching > 0 ||
      (switchedTo !== null && switchedTo !== profileId))
  );
}

/**
 * For a card that reads by itself: call it as the read is sent, and what
 * it returns with the answer. The answer is dropped (`false`) when
 * something was put in since, which it knows nothing of, or when a read
 * asked for after it has answered already.
 */
export function askKept<T>(
  source: KeptSource<T>,
  profileId: number | null,
): (value: T) => boolean {
  if (isLeft(source, profileId)) return () => false;
  const key = keyOf(source, profileId);
  const entry = entryFor(source, profileId);
  const { version } = entry;
  const ticket = ++entry.read;
  return (value) => {
    if (entries.get(key) !== entry || isLeft(source, profileId)) return false;
    if (ticket <= entry.landed || entry.version !== version) return false;
    entry.landed = ticket;
    entry.confirmed = { value };
    entry.error = null;
    publish(key, entry);
    return true;
  };
}

/**
 * Put in what a command just answered the setting holds, or with a
 * function, what it did to the value the backend had confirmed: the
 * changes still waiting are not in it, and stay to be saved.
 */
export function putKept<T>(
  source: KeptSource<T>,
  profileId: number | null,
  value: T | ((confirmed: T) => T),
): void {
  if (isLeft(source, profileId)) return;
  const entry = entryFor(source, profileId);
  if (typeof value === "function") {
    if (!entry.confirmed) return;
    const did = value as (confirmed: T) => T;
    entry.confirmed = { value: did(entry.confirmed.value as T) };
  } else {
    entry.confirmed = { value };
  }
  entry.version += 1;
  entry.error = null;
  publish(keyOf(source, profileId), entry);
}

/**
 * Change the setting: shown at once, saved behind. Refused while it is not
 * known. Never rejects; the outcome says whether it was saved.
 */
export function changeKept<T>(
  source: KeptSource<T>,
  profileId: number | null,
  change: KeptChange<T>,
): Promise<KeptOutcome> {
  const key = keyOf(source, profileId);
  const entry = entries.get(key);
  if (!entry?.confirmed || (switching > 0 && isProfile(entry))) {
    return Promise.resolve(notSaved("the setting has not been read yet"));
  }
  const lane = change.lane ?? "";
  const part = change.part ?? "";
  const apply = change.apply as (value: unknown) => unknown;
  const write = change.write as Decision["write"];
  return new Promise((resolve) => {
    let decision = entry.decisions.find(
      (d) => d.lane === lane && d.state !== "sending",
    );
    if (decision) {
      // Its turn is now the newest change's, in the lane as in the queue.
      decision.steps.delete(part);
      decision.steps.set(part, apply);
      decision.write = write;
      window.clearTimeout(decision.timer);
      const merged = decision;
      entry.decisions = entry.decisions.filter((d) => d !== merged);
      entry.decisions.push(merged);
    } else {
      decision = {
        lane,
        steps: new Map([[part, apply]]),
        write,
        state: "queued",
        timer: undefined,
        settle: [],
      };
      entry.decisions.push(decision);
    }
    decision.settle.push(resolve);
    entry.version += 1;
    const due = decision;
    if (change.delayMs) {
      due.state = "waiting";
      due.timer = window.setTimeout(() => {
        due.state = "queued";
        void pump(key, entry);
      }, change.delayMs);
    } else {
      due.state = "queued";
    }
    publish(key, entry);
    void pump(key, entry);
  });
}

/** How long `flushKept` waits: past it, a command is stuck (an audio
 *  driver that does not answer), and it holds nothing else up. */
const FLUSH_LIMIT_MS = 3000;

/**
 * Send what waits for a pause or for its turn, and resolve once nothing of
 * it is left, saved or refused. For what writes around the store (a page
 * put back to its defaults): a change still waiting would land after it.
 * Past `FLUSH_LIMIT_MS`, what could not be sent is dropped for that reason,
 * and shows its saved value again.
 */
export async function flushKept(): Promise<void> {
  const through: Promise<void>[] = [];
  for (const [key, entry] of entries) {
    for (const decision of entry.decisions) {
      through.push(
        new Promise((resolve) => decision.settle.push(() => resolve())),
      );
      if (decision.state !== "waiting") continue;
      window.clearTimeout(decision.timer);
      decision.state = "queued";
    }
    void pump(key, entry);
  }
  if (through.length === 0) return;
  let limit: number | undefined;
  const stuck = await Promise.race([
    Promise.all(through).then(() => false),
    new Promise<boolean>((resolve) => {
      limit = window.setTimeout(() => resolve(true), FLUSH_LIMIT_MS);
    }),
  ]);
  window.clearTimeout(limit);
  if (!stuck) return;
  for (const [key, entry] of entries) {
    dropUnsent(entry, STUCK);
    publish(key, entry);
  }
}

/**
 * Read everything kept again, for a change that went around the store (a
 * page put back to its defaults). Resolves once every answer is in.
 */
export async function readAllKept(): Promise<void> {
  await Promise.all([...entries].map(([key, entry]) => readAgain(key, entry)));
}

/** A profile switch is being asked for: the commands answer for one
 *  profile or the other from here on. Until `keptProfileSwitchEnded` says
 *  which, a profile's settings are shown but neither read nor changed. */
export function keptProfileSwitchStarted(): void {
  switching += 1;
  switches += 1;
}

/**
 * The switch is over, and `active` is the profile the backend now answers
 * for: called only once that is known. What was kept of any other profile
 * goes, its waiting writes with it: they name no profile, and would land in
 * that one. A switch that changed nothing leaves the settings of `active`,
 * and what was dropped meanwhile is read again.
 */
export function keptProfileSwitchEnded(active: number): void {
  switching = Math.max(0, switching - 1);
  switches += 1;
  switchedTo = active;
  for (const [key, entry] of [...entries]) {
    if (!isProfile(entry)) continue;
    if (entry.profileId !== active) {
      entries.delete(key);
      dropUnsent(entry, LEFT);
      listeners.get(key)?.forEach((listener) => listener());
      continue;
    }
    void readAgain(key, entry);
    void pump(key, entry);
  }
  // Another switch is still under way: its end is the one to wait for.
  if (switching > 0) return;
  turns.set(active, (turns.get(active) ?? 0) + 1);
  turnListeners.forEach((listener) => listener());
}
