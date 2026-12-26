import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  addSourceToPlaylist,
  addTracksToPlaylist,
  getPlaylistMembership,
  removeTracksFromPlaylist,
  type AddToPlaylistTarget,
} from "../lib/tauri/playlist";
import { usePlaylist } from "./usePlaylist";
import { useProfile } from "./useProfile";

/** Whether a playlist holds what is being added: all of it, part or none. */
export type TickState = "all" | "some" | "none";

export interface PlaylistTick {
  state: TickState;
  /** How many of the tracks it holds. */
  held: number;
  /** Nothing a click can do: it held every one of several tracks before the
   *  window opened, and the click that takes back an addition has none to
   *  take back. Emptying a playlist of an album is not this window's job. */
  settled: boolean;
}

interface Row {
  held: number;
  /** The ids this window put in, which are the ones it can take back. */
  added: number[];
}

const NOTHING: Row = { held: 0, added: [] };

/**
 * Which playlists hold `target`, and the click that changes it.
 *
 * One track is a plain switch: in, or out. Several are added where some are
 * missing, and a second click takes back only what this window added, so a
 * playlist is never left with less than it had when the window opened.
 */
export function usePlaylistTicks(target: AddToPlaylistTarget) {
  const { refresh } = usePlaylist();
  const profileId = useProfile().activeProfile?.id ?? null;
  // The window is mounted anew for each target.
  const [total, setTotal] = useState<number | null>(null);
  const [unreadable, setUnreadable] = useState(false);
  const [reading, setReading] = useState(0);
  const [rows, setRows] = useState<ReadonlyMap<number, Row>>(new Map());
  /** One write at a time per playlist: the next click needs the ids the
   *  last one answers with. */
  const busy = useRef(new Set<number>());

  useEffect(() => {
    let cancelled = false;
    getPlaylistMembership(target)
      .then((membership) => {
        if (cancelled) return;
        setUnreadable(false);
        setTotal(membership.total);
        setRows(
          new Map(
            membership.playlists.map(({ playlist_id, held }) => [
              playlist_id,
              { held, added: [] },
            ]),
          ),
        );
      })
      .catch((err: unknown) => {
        console.error("[usePlaylistTicks] membership failed", err);
        if (!cancelled) setUnreadable(true);
      });
    return () => {
      cancelled = true;
    };
  }, [target, reading]);

  const single =
    target.kind === "tracks" && target.ids.length === 1 ? target.ids[0] : null;

  const tickOf = useCallback(
    (playlistId: number): PlaylistTick => {
      const { held, added } = rows.get(playlistId) ?? NOTHING;
      const state =
        held === 0 || !total ? "none" : held >= total ? "all" : "some";
      return {
        state,
        held,
        settled: state === "all" && single == null && added.length === 0,
      };
    },
    [rows, total, single],
  );

  const toggle = useCallback(
    async (playlistId: number) => {
      // Without the read a click could not tell an addition from a removal:
      // it asks for it again when it failed, and does nothing until it lands.
      if (total == null && unreadable) setReading((n) => n + 1);
      if (!total || busy.current.has(playlistId)) return;
      const before = rows.get(playlistId) ?? NOTHING;
      const { state, settled } = tickOf(playlistId);
      if (settled) return;
      const show = (row: Row) =>
        setRows((prev) => new Map(prev).set(playlistId, row));
      busy.current.add(playlistId);
      try {
        if (state === "all") {
          const ids = single != null ? [single] : before.added;
          show({ held: before.held - ids.length, added: [] });
          await removeTracksFromPlaylist(playlistId, ids, profileId);
        } else {
          show({ held: total, added: before.added });
          const added =
            target.kind === "tracks"
              ? await addTracksToPlaylist(playlistId, target.ids, profileId)
              : await addSourceToPlaylist(
                  playlistId,
                  target.kind,
                  target.id,
                  profileId,
                );
          show({ held: total, added: [...before.added, ...added] });
        }
      } catch (err) {
        console.error("[usePlaylistTicks] change failed", err);
        show(before);
      } finally {
        busy.current.delete(playlistId);
        // The lists show counts and covers, and an open playlist its rows.
        void refresh();
      }
    },
    [total, unreadable, rows, tickOf, single, target, profileId, refresh],
  );

  /** Playlists that hold at least one of the tracks, for the folders. */
  const holding = useMemo(
    () => new Set([...rows].filter(([, r]) => r.held > 0).map(([id]) => id)),
    [rows],
  );

  return { total, unreadable, tickOf, toggle, holding };
}
