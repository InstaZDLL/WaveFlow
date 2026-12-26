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
 *
 * What an album, an artist or a folder holds can change while the window is
 * open (a scan), and an addition takes what it holds by then. So the counts
 * are read again after each change; only `added` is kept from the opening.
 */
export function usePlaylistTicks(target: AddToPlaylistTarget) {
  const { refresh } = usePlaylist();
  const profileId = useProfile().activeProfile?.id ?? null;
  // The window is mounted anew for each target.
  const [total, setTotal] = useState<number | null>(null);
  const [unreadable, setUnreadable] = useState(false);
  const [rows, setRows] = useState<ReadonlyMap<number, Row>>(new Map());
  /** One write at a time per playlist: the next click needs the ids the
   *  last one answers with. */
  const busy = useRef(new Set<number>());
  /** Only the newest read lands: each change asks for one. */
  const readRef = useRef(0);

  const read = useCallback(() => {
    const mine = ++readRef.current;
    getPlaylistMembership(target)
      .then((membership) => {
        if (readRef.current !== mine) return;
        const held = new Map(
          membership.playlists.map((p) => [p.playlist_id, p.held]),
        );
        // One being written shows where it is going, and is read again once
        // it is there.
        const writing = new Set(busy.current);
        setUnreadable(false);
        setTotal(membership.total);
        setRows((prev) => {
          const next = new Map<number, Row>();
          for (const id of new Set([...held.keys(), ...prev.keys()])) {
            const row = prev.get(id) ?? NOTHING;
            next.set(
              id,
              writing.has(id)
                ? row
                : { held: held.get(id) ?? 0, added: row.added },
            );
          }
          return next;
        });
      })
      .catch((err: unknown) => {
        console.error("[usePlaylistTicks] membership failed", err);
        if (readRef.current === mine) setUnreadable(true);
      });
  }, [target]);

  useEffect(() => {
    read();
    return () => {
      readRef.current += 1;
    };
  }, [read]);

  const single =
    target.kind === "tracks" && target.ids.length === 1 ? target.ids[0] : null;

  const tickOf = useCallback(
    (playlistId: number): PlaylistTick => {
      const { held, added } = rows.get(playlistId) ?? NOTHING;
      // Nothing left in the album, but this window's addition is still in the
      // playlist: ticked, so that it can be taken back.
      const emptied = total === 0 && added.length > 0;
      const state =
        emptied || (total && held >= total)
          ? "all"
          : held && total
            ? "some"
            : "none";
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
      if (total == null && unreadable) read();
      if (total == null || busy.current.has(playlistId)) return;
      const before = rows.get(playlistId) ?? NOTHING;
      const { state, settled } = tickOf(playlistId);
      if (settled || (total === 0 && state === "none")) return;
      const show = (row: Row) =>
        setRows((prev) => new Map(prev).set(playlistId, row));
      busy.current.add(playlistId);
      try {
        if (state === "all") {
          const ids = single != null ? [single] : before.added;
          // Not below none: some of them may have left the album since.
          show({ held: Math.max(0, before.held - ids.length), added: [] });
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
        read();
        // The lists show counts and covers, and an open playlist its rows.
        void refresh();
      }
    },
    [total, unreadable, read, rows, tickOf, single, target, profileId, refresh],
  );

  /** Playlists that hold at least one of the tracks, for the folders. */
  const holding = useMemo(
    () => new Set([...rows.keys()].filter((id) => tickOf(id).state !== "none")),
    [rows, tickOf],
  );

  // Once there are counts, a read that fails leaves the last ones on show.
  return {
    total,
    unreadable: unreadable && total == null,
    tickOf,
    toggle,
    holding,
  };
}
