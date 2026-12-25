import { useCallback } from "react";
import { usePlaylist } from "./usePlaylist";
import { useProfile } from "./useProfile";
import type { Playlist } from "../lib/tauri/playlist";
import {
  remoteCreatePlaylistFromLocal,
  remoteGetStatus,
} from "../lib/tauri/remoteServer";
import { holdMainPageWork } from "../lib/mainPageWork";
import { inShownOrder, readPlaylistSortMode } from "../lib/playlistOrder";
import { announceServerPlaylist } from "../lib/serverPlaylistNotice";
import { notifyRemoteChanged } from "./useRemoteSource";

/** What `CreatePlaylistModal` hands back on submit. */
export interface CreatePlaylistModalData {
  name: string;
  description: string;
  colorId: string;
  colorMode: "auto" | "manual";
  iconId: string;
  /** "Also create on <server>" — only ever true when a server is linked. */
  alsoOnServer: boolean;
}

/** Two can be under way: each holds the page under a name of its own. */
let creations = 0;

/**
 * Put the tracks in the playlist just created. `null` when it is meant to be
 * empty, which a caller has to say: see {@link useCreatePlaylistFromModal}.
 */
export type FillPlaylist = ((playlistId: number) => Promise<unknown>) | null;

/**
 * Create a playlist the way the modal promises: with its tracks, and with
 * its twin on the server.
 *
 * The modal renders its "also create on the server" checkbox from its own
 * `useRemoteSource()`, so the box appears wherever the modal is mounted —
 * nine places. Honouring it was written once, in the sidebar, and the other
 * eight built the playlist locally and dropped the flag. Then it moved here,
 * but still ran right after the local create, before the caller had added a
 * single track: the server got an empty playlist, every time.
 *
 * So the filling goes through here too. `fill` is a parameter no caller can
 * leave out, and the server's playlist is made from the local one once it has
 * run — read by the backend, which knows which tracks the server has. The
 * next caller cannot get the order wrong, because it does not choose it.
 *
 * A failed fill leaves the playlist created and still returns it: the dialog
 * then closes instead of offering a retry that would create a second one. No
 * twin is made of it, and the user is told, if one was asked for.
 *
 * A hook rather than a plain function, because the local half must go through
 * `usePlaylist()`: that is what refreshes the playlist context, and a raw
 * `createPlaylist` would leave every caller's list stale until something else
 * happened to reload it.
 *
 * The server's half is unawaited: the local playlist is what the user watches
 * land, and a server hiccup must not hold it back. What became of it, failure
 * included, is said by `ServerPlaylistToast`.
 */
export function useCreatePlaylistFromModal() {
  const { createPlaylist } = usePlaylist();
  const profileId = useProfile().activeProfile?.id ?? null;
  return useCallback(
    async (
      data: CreatePlaylistModalData,
      fill: FillPlaylist,
    ): Promise<Playlist> => {
      // The account the box was ticked for, read before anything is written:
      // filling can take a while, and another one can sign in meanwhile.
      const account = data.alsoOnServer
        ? remoteGetStatus().then((status) => status.binding)
        : null;
      // Reported by the twin below, never as an unhandled rejection when the
      // local create fails first.
      account?.catch(() => {});
      // The page drives every step: gone in the middle, it would leave the
      // playlist short of its tracks, or of its twin, with nothing said.
      const work = `new-playlist-${++creations}`;
      holdMainPageWork(work, true);
      let twin: Promise<void> | undefined;
      try {
        const created = await createPlaylist({
          name: data.name,
          description: data.description || null,
          color_id: data.colorId,
          color_mode: data.colorMode,
          icon_id: data.iconId,
        });
        let filled = true;
        if (fill) {
          try {
            await fill(created.id);
          } catch (err) {
            filled = false;
            console.error("[playlist] filling the new playlist failed", err);
          }
        }
        if (account) {
          twin = createServerTwin(created, filled, profileId, account);
        }
        return created;
      } finally {
        void Promise.resolve(twin).finally(() => holdMainPageWork(work, false));
      }
    },
    [createPlaylist, profileId],
  );
}

/** Make the server's playlist out of the filled local one, and say how it
 *  went. Never rejects. */
async function createServerTwin(
  created: Playlist,
  filled: boolean,
  profileId: number | null,
  account: Promise<string | null>,
) {
  const name = created.name;
  try {
    if (!filled) {
      announceServerPlaylist({ profileId, kind: "not_filled", name });
      return;
    }
    const binding = await account;
    if (binding == null || profileId == null) {
      announceServerPlaylist({ profileId, kind: "failed", name, error: null });
      return;
    }
    const report = await inShownOrder(
      created.id,
      await readPlaylistSortMode(created.id),
      (order) =>
        remoteCreatePlaylistFromLocal(created.id, profileId, binding, order),
    );
    announceServerPlaylist({ profileId, kind: "created", name, report });
    notifyRemoteChanged();
  } catch (err) {
    console.error("[playlist] creating it on the server failed", err);
    announceServerPlaylist({ profileId, kind: "failed", name, error: err });
  }
}
