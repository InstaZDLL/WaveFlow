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

/** A rating set from the table, and the stored one it was set over. */
interface RatingOverride {
  value: number | null;
  over: number | null;
}

export interface TrackRatings {
  /** The stars a row shows: the rating just set from this table while
   *  its rows still carry the value it was set over, the stored one
   *  otherwise. */
  ratingOf: (trackId: number, stored: number | null) => number | null;
  /** Shows `rating` at once and writes it. A write that fails puts the
   *  stored value back, unless a later click replaced it meanwhile. A
   *  file that could not take it is announced by `setTrackRating`
   *  itself, for `RatingNoticeToast`. Stable across renders. */
  rate: (trackId: number, stored: number | null, rating: number | null) => void;
}

/**
 * The in-place star rating of a track table, shared by the library's
 * Tracks tab and the album and playlist pages.
 *
 * The value set is shown before the write lands, and kept at table level
 * rather than in a row: a virtualized row unmounts when it scrolls out.
 * It stops counting as soon as the rows say something else than the
 * value it was set over — a refetch after `track:updated` carrying it, or
 * a rating changed elsewhere (the context menu, the properties dialog) —
 * so a table that reloads always ends on the stored value, and one that
 * does not keeps showing what was clicked.
 *
 * `label` prefixes the console diagnostic of a failed write.
 */
export function useTrackRatings(
  rows: readonly RatedRow[],
  label: string,
): TrackRatings {
  const [overrides, setOverrides] = useState<
    ReadonlyMap<number, RatingOverride>
  >(() => new Map());

  // Fresh rows: forget the overrides they have moved past, so a later
  // return to the value one was set over does not bring it back. Done
  // while rendering (React's "adjust state when a prop changes"), since
  // the rows are a prop and nothing outside React is involved.
  const [seenRows, setSeenRows] = useState(rows);
  if (seenRows !== rows) {
    setSeenRows(rows);
    if (overrides.size > 0) {
      const stored = new Map<number, number | null>();
      for (const row of rows) {
        if (row.source !== "remote") stored.set(Number(row.id), row.rating);
      }
      let next: Map<number, RatingOverride> | null = null;
      for (const [id, override] of overrides) {
        if (stored.has(id) && stored.get(id) !== override.over) {
          next ??= new Map(overrides);
          next.delete(id);
        }
      }
      if (next) setOverrides(next);
    }
  }

  const ratingOf = useCallback(
    (trackId: number, stored: number | null) => {
      const override = overrides.get(trackId);
      return override && override.over === stored ? override.value : stored;
    },
    [overrides],
  );

  const rate = useCallback(
    (trackId: number, stored: number | null, rating: number | null) => {
      const override: RatingOverride = { value: rating, over: stored };
      setOverrides((prev) => new Map(prev).set(trackId, override));
      setTrackRating(trackId, rating).catch((err) => {
        console.error(`[${label}] set rating failed`, err);
        setOverrides((prev) => {
          if (prev.get(trackId) !== override) return prev;
          const next = new Map(prev);
          next.delete(trackId);
          return next;
        });
      });
    },
    [label],
  );

  return { ratingOf, rate };
}
