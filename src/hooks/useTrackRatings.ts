import { useCallback, useState } from "react";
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
  /** `true` until its own write settles. Once settled, the rating the
   *  rows still carried for the track then: the click gives way when the
   *  row says anything else, the refetch its write brought or a rating
   *  set elsewhere since. */
  settledOver: { stale: number | null } | null;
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

/** The stored rating of a local row, `undefined` if the rows do not hold
 *  the track. */
function storedIn(
  rows: readonly RatedRow[],
  trackId: number,
): number | null | undefined {
  const row = rows.find(
    (r) => r.source !== "remote" && Number(r.id) === trackId,
  );
  return row ? row.rating : undefined;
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
 * settled, the click stops counting as soon as the track's row carries
 * another rating than the one it had then — the refetch after
 * `track:updated`, or a rating changed elsewhere (the context menu, the
 * properties dialog) — so a table that reloads always ends on the stored
 * value, and a re-render over the same stale rows does not bring the
 * old stars back.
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
      if (settled && storedIn(rows, id) !== settled.stale) {
        next ??= new Map(state.overrides);
        next.delete(id);
      }
    }
    setState({ rows, overrides: next ?? state.overrides });
  }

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
      setTrackRating(trackId, rating).then(
        () => {
          setState((prev) => {
            // A later click owns the stars now: its own write settles them.
            if (prev.overrides.get(trackId) !== override) return prev;
            const next = new Map(prev.overrides);
            const stored = storedIn(prev.rows, trackId);
            if (stored === undefined || stored === rating) {
              next.delete(trackId);
            } else {
              next.set(trackId, {
                value: rating,
                settledOver: { stale: stored },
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
