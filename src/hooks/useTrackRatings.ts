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

/** A click whose write is still pending. Each click makes a new one, so a
 *  write can tell whether it is still the latest click on its track. */
interface PendingRating {
  value: number | null;
  /** The click's place among every click on the stars, in click order. */
  order: number;
}

/** Hands out [`PendingRating.order`]. */
let clicks = 0;

/** A rating whose write succeeded while the rows still showed the track
 *  as it was before: `stale` is the row the table held then. It gives way
 *  as soon as the rows bring another row object for the track, the
 *  refetch its write brought or one after a rating set elsewhere,
 *  whatever rating that row carries — a rating set back to the old value
 *  included. */
interface ConfirmedRating {
  value: number | null;
  stale: RatedRow;
  /** The order of the click it came from. */
  order: number;
}

interface RatingState {
  /** The rows the ratings below were last checked against. */
  rows: readonly RatedRow[];
  pending: ReadonlyMap<number, PendingRating>;
  confirmed: ReadonlyMap<number, ConfirmedRating>;
  /** The order of the latest click whose write succeeded or was dropped,
   *  per track. A success that comes back after a later click's answer is
   *  out of date: the library keeps the rating asked for last. */
  settled: ReadonlyMap<number, number>;
}

export interface TrackRatings {
  /** The stars a row shows: the latest pending click, else the last
   *  rating written that the rows do not show yet, else the stored one. */
  ratingOf: (trackId: number, stored: number | null) => number | null;
  /** Shows `rating` at once and writes it. A write that fails, or that
   *  the library drops because a rating asked for later was already in,
   *  puts back the last rating that did reach the library, unless a later
   *  click replaced it meanwhile. A file that could not take it is announced by
   *  `setTrackRating` itself, for `RatingNoticeToast`. Stable across
   *  renders. */
  rate: (trackId: number, rating: number | null) => void;
}

/** The local row of a track, `undefined` if the rows do not hold it. */
function rowIn(
  rows: readonly RatedRow[],
  trackId: number,
): RatedRow | undefined {
  return rows.find((r) => r.source !== "remote" && Number(r.id) === trackId);
}

function without<V>(
  map: ReadonlyMap<number, V>,
  key: number,
): ReadonlyMap<number, V> {
  if (!map.has(key)) return map;
  const next = new Map(map);
  next.delete(key);
  return next;
}

/**
 * The in-place star rating of a track table, shared by the library's
 * Tracks tab and the album and playlist pages.
 *
 * The value set is shown before the write lands, and kept at table level
 * rather than in a row: a virtualized row unmounts when it scrolls out.
 * A click holds while its write is pending, whatever the rows say
 * meanwhile: two quick clicks each write, and the refresh the first one
 * brings must not show it over the second. A write that succeeds before
 * the rows show it is kept apart as the confirmed rating, which a later
 * click that fails falls back to; it stops counting as soon as the rows
 * bring a new row for the track — the refetch after `track:updated`, or
 * one after a rating changed elsewhere (the context menu, the properties
 * dialog) — so a table that reloads always ends on the stored value, and
 * a re-render over the same stale rows does not bring the old stars back.
 * The row is told apart by identity, not by its rating: a rating set back
 * elsewhere to the one the row held before the click is still news.
 *
 * `label` prefixes the console diagnostic of a failed write.
 */
export function useTrackRatings(
  rows: readonly RatedRow[],
  label: string,
): TrackRatings {
  const [state, setState] = useState<RatingState>(() => ({
    rows,
    pending: new Map(),
    confirmed: new Map(),
    settled: new Map(),
  }));

  // Fresh rows: forget the confirmed ratings whose row has moved on, which
  // the rows now speak for. Done while rendering (React's "adjust state
  // when a prop changes"), since the rows are a prop and nothing outside
  // React is involved.
  if (state.rows !== rows) {
    let confirmed: Map<number, ConfirmedRating> | null = null;
    for (const [id, rating] of state.confirmed) {
      if (rowIn(rows, id) !== rating.stale) {
        confirmed ??= new Map(state.confirmed);
        confirmed.delete(id);
      }
    }
    setState({ ...state, rows, confirmed: confirmed ?? state.confirmed });
  }

  const { pending, confirmed } = state;
  const ratingOf = useCallback(
    (trackId: number, stored: number | null) =>
      (pending.get(trackId) ?? confirmed.get(trackId) ?? { value: stored })
        .value,
    [pending, confirmed],
  );

  const rate = useCallback(
    (trackId: number, rating: number | null) => {
      const click: PendingRating = { value: rating, order: ++clicks };
      setState((prev) => ({
        ...prev,
        pending: new Map(prev.pending).set(trackId, click),
      }));
      setTrackRating(trackId, rating).then(
        (applied) => {
          setState((prev) => {
            // Dropped: a rating asked for later, from anywhere (the context
            // menu, the properties dialog), was already in the library.
            // This click wrote nothing and must not cover it, nor may an
            // earlier click whose success is still on its way: the rating
            // in the library is newer than both.
            if (!applied) {
              const pending =
                prev.pending.get(trackId) === click
                  ? without(prev.pending, trackId)
                  : prev.pending;
              // A rating confirmed from an earlier click is older than the
              // one in the library too, even if the rows already show it.
              const earlier = prev.confirmed.get(trackId);
              const confirmed =
                earlier !== undefined && earlier.order < click.order
                  ? without(prev.confirmed, trackId)
                  : prev.confirmed;
              const settled = new Map(prev.settled).set(
                trackId,
                Math.max(prev.settled.get(trackId) ?? 0, click.order),
              );
              return { ...prev, pending, confirmed, settled };
            }
            // A later click was written first: this one changes nothing.
            if ((prev.settled.get(trackId) ?? 0) > click.order) return prev;
            // Written: the library holds this rating now, whether or not
            // a later click is still on its way.
            const row = rowIn(prev.rows, trackId);
            const confirmed =
              row === undefined || row.rating === rating
                ? without(prev.confirmed, trackId)
                : new Map(prev.confirmed).set(trackId, {
                    value: rating,
                    stale: row,
                    order: click.order,
                  });
            // A later click owns the stars until its own write settles.
            const pending =
              prev.pending.get(trackId) === click
                ? without(prev.pending, trackId)
                : prev.pending;
            const settled = new Map(prev.settled).set(trackId, click.order);
            return { ...prev, pending, confirmed, settled };
          });
        },
        (err: unknown) => {
          console.error(`[${label}] set rating failed`, err);
          setState((prev) => {
            if (prev.pending.get(trackId) !== click) return prev;
            return { ...prev, pending: without(prev.pending, trackId) };
          });
        },
      );
    },
    [label],
  );

  return { ratingOf, rate };
}
