import { useCallback, useRef, useState } from "react";
import type { LibrarySource } from "../lib/tauri/browse";
import { setTrackRating } from "../lib/tauri/track";

/** What a track table hands over: its rows as loaded. A server row is
 *  skipped — it has no file here, so nothing rates it. */
export interface RatedRow {
  id: number | string;
  rating: number | null;
  source?: LibrarySource;
}

/** A rating set from the table. Each click makes a new one, so a write
 *  can tell whether it is still the latest click on its track. */
interface RatingOverride {
  value: number | null;
  /** `null` until its own write settles. Once settled, the row the
   *  table still held for the track then: the click gives way as soon as
   *  the rows bring another row object for it, the refetch its write
   *  brought or one after a rating set elsewhere, whatever rating that
   *  row carries — a rating set back to the old value included. */
  settledOver: { stale: RatedRow } | null;
}

interface RatingState {
  /** The rows the overrides were last checked against. */
  rows: readonly RatedRow[];
  overrides: ReadonlyMap<number, RatingOverride>;
}

export interface TrackRatings {
  /** The stars a row shows: the rating just set from this table until
   *  the rows have caught up with it, the stored one otherwise. */
  ratingOf: (trackId: number, stored: number | null) => number | null;
  /** Shows `rating` at once and writes it. A write that fails puts the
   *  stored value back, unless a later click replaced it meanwhile. A
   *  file that could not take it is announced by `setTrackRating`
   *  itself, for `RatingNoticeToast`. Stable across renders. */
  rate: (trackId: number, rating: number | null) => void;
}

/** The local row of a track, `undefined` if the rows do not hold it. */
function rowIn(
  rows: readonly RatedRow[],
  trackId: number,
): RatedRow | undefined {
  return rows.find((r) => r.source !== "remote" && Number(r.id) === trackId);
}

/**
 * The in-place star rating of a track table, shared by the library's
 * Tracks tab and the album and playlist pages.
 *
 * The value set is shown before the write lands, and kept at table level
 * rather than in a row: a virtualized row unmounts when it scrolls out.
 * It holds while its write is pending, whatever the rows say meanwhile:
 * two quick clicks each write, and the refresh the first one brings must
 * not show it over the second. Once the latest click's write has
 * settled, the click stops counting as soon as the rows bring a new row
 * for the track — the refetch after `track:updated`, or one after a
 * rating changed elsewhere (the context menu, the properties dialog) —
 * so a table that reloads always ends on the stored value, and a
 * re-render over the same stale rows does not bring the old stars back.
 * The row is told apart by identity, not by its rating: a rating set
 * back elsewhere to the one the row held before the click is still news.
 *
 * The writes of one track go one after the other, in click order, so the
 * last click is the one the library, the file and the sync queue keep:
 * two quick clicks sent side by side could land in either order.
 *
 * `label` prefixes the console diagnostic of a failed write.
 */
export function useTrackRatings(
  rows: readonly RatedRow[],
  label: string,
): TrackRatings {
  const [state, setState] = useState<RatingState>(() => ({
    rows,
    overrides: new Map(),
  }));

  // Fresh rows: forget the settled clicks whose row has moved on, which
  // the rows now speak for. Done while rendering (React's "adjust state
  // when a prop changes"), since the rows are a prop and nothing outside
  // React is involved.
  if (state.rows !== rows) {
    let next: Map<number, RatingOverride> | null = null;
    for (const [id, override] of state.overrides) {
      const settled = override.settledOver;
      if (settled && rowIn(rows, id) !== settled.stale) {
        next ??= new Map(state.overrides);
        next.delete(id);
      }
    }
    setState({ rows, overrides: next ?? state.overrides });
  }

  // The last write sent for each track, which the next one waits for.
  const writes = useRef(new Map<number, Promise<unknown>>());

  const { overrides } = state;
  const ratingOf = useCallback(
    (trackId: number, stored: number | null) => {
      const override = overrides.get(trackId);
      return override ? override.value : stored;
    },
    [overrides],
  );

  const rate = useCallback(
    (trackId: number, rating: number | null) => {
      const override: RatingOverride = { value: rating, settledOver: null };
      setState((prev) => ({
        ...prev,
        overrides: new Map(prev.overrides).set(trackId, override),
      }));
      const before = writes.current.get(trackId) ?? Promise.resolve();
      const write = before
        .catch(() => undefined)
        .then(() => setTrackRating(trackId, rating));
      writes.current.set(trackId, write);
      void write
        .finally(() => {
          if (writes.current.get(trackId) === write) {
            writes.current.delete(trackId);
          }
        })
        .catch(() => undefined);
      write.then(
        () => {
          setState((prev) => {
            // A later click owns the stars now: its own write settles them.
            if (prev.overrides.get(trackId) !== override) return prev;
            const next = new Map(prev.overrides);
            const row = rowIn(prev.rows, trackId);
            if (row === undefined || row.rating === rating) {
              next.delete(trackId);
            } else {
              next.set(trackId, {
                value: rating,
                settledOver: { stale: row },
              });
            }
            return { ...prev, overrides: next };
          });
        },
        (err: unknown) => {
          console.error(`[${label}] set rating failed`, err);
          setState((prev) => {
            if (prev.overrides.get(trackId) !== override) return prev;
            const next = new Map(prev.overrides);
            next.delete(trackId);
            return { ...prev, overrides: next };
          });
        },
      );
    },
    [label],
  );

  return { ratingOf, rate };
}
