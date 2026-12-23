/**
 * The last known raw value of each `profile_setting` row this window has
 * read or written, per profile.
 *
 * A preference hook lives as long as the component that shows it. Leaving
 * a Settings page and coming back mounted a new one, which started from
 * the default and showed it as the user's choice until its read landed.
 * The rows are kept here instead, so a hook that mounts starts from what
 * the row last held, and reads again behind it.
 *
 * Only two things enter it: a row the backend answered or acknowledged,
 * and one being written right now, which is held apart so a refused write
 * leaves nothing behind. It is a starting point, never the authority:
 * every mount still reads the row.
 *
 * Emptied when the profile changes, on top of being keyed by it.
 */

interface Row {
  /** What the backend last answered or acknowledged. */
  confirmed?: { raw: string | null };
  /** Writes on their way, oldest first; the last one is what is shown. */
  held: Array<{ raw: string }>;
  /** Bumped by everything but a read: an answer asked for before the last
   *  bump describes a row that has moved since. */
  version: number;
}

const rows = new Map<string, Row>();
/** Bumped when the rows are emptied, so an answer asked for before does
 *  not put a row of the profile that was left back. */
let generation = 0;

const idOf = (profileId: number, key: string) => `${profileId}:${key}`;

function rowFor(profileId: number, key: string): Row {
  const id = idOf(profileId, key);
  let row = rows.get(id);
  if (!row) {
    row = { held: [], version: 0 };
    rows.set(id, row);
  }
  return row;
}

/** The newest write on its way, or what the backend last said. */
function known(row: Row): { raw: string | null } | undefined {
  return row.held.length > 0 ? row.held[row.held.length - 1] : row.confirmed;
}

/** The row's last known value, or `undefined` when this window has not
 *  seen it yet (`raw: null` is a known answer: the row is not set). */
export function keptProfileRow(
  profileId: number | null,
  key: string,
): { raw: string | null } | undefined {
  if (profileId === null) return undefined;
  const row = rows.get(idOf(profileId, key));
  return row && known(row);
}

/** What the backend last said the row holds, a write on its way left out:
 *  what a refused one goes back to. */
export function confirmedProfileRow(
  profileId: number | null,
  key: string,
): { raw: string | null } | undefined {
  if (profileId === null) return undefined;
  return rows.get(idOf(profileId, key))?.confirmed;
}

/**
 * Show `raw` as the row's value while a write of it is on its way. Call
 * what it returns once the write settled, with whether it was saved.
 */
export function holdProfileRow(
  profileId: number | null,
  key: string,
  raw: string,
): (saved: boolean) => void {
  if (profileId === null) return () => {};
  const row = rowFor(profileId, key);
  const entry = { raw };
  row.held.push(entry);
  row.version += 1;
  return (saved) => {
    row.held = row.held.filter((other) => other !== entry);
    row.version += 1;
    if (saved) row.confirmed = { raw };
  };
}

/** A row this window just wrote, whoever wrote it. `null` stands for the
 *  active profile, not known here: the key is then forgotten everywhere
 *  rather than kept on a value it no longer has. */
export function profileRowWritten(
  profileId: number | null,
  key: string,
  raw: string,
): void {
  if (profileId === null) {
    forgetProfileRow(key);
    return;
  }
  const row = rowFor(profileId, key);
  row.version += 1;
  row.confirmed = { raw };
}

/**
 * Keep the answer of a read, unless the row moved while it was away.
 * Returns the value to show: a write still on its way, asked for before
 * the read or since, else what the backend last said.
 */
export function profileRowReader(
  profileId: number,
  key: string,
): (raw: string | null) => string | null {
  const row = rowFor(profileId, key);
  const { version } = row;
  const startedIn = generation;
  return (raw) => {
    if (generation !== startedIn) return raw;
    if (row.version === version) row.confirmed = { raw };
    const now = known(row);
    return now ? now.raw : raw;
  };
}

/** Another window wrote this key: what is kept of it is out of date. */
export function forgetProfileRow(key: string): void {
  for (const [id, row] of rows) {
    if (id.slice(id.indexOf(":") + 1) !== key) continue;
    row.version += 1;
    row.confirmed = undefined;
  }
}

/** The profile changed: start over. */
export function forgetProfileRows(): void {
  generation += 1;
  rows.clear();
}
