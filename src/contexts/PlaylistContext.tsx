import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { listen } from "@tauri-apps/api/event";
import { PlaylistContext } from "../hooks/usePlaylist";
import { useProfile } from "../hooks/useProfile";
import {
  addSourceToPlaylist as apiAddSourceToPlaylist,
  addTracksToPlaylist as apiAddTracksToPlaylist,
  createPlaylist as apiCreatePlaylist,
  deletePlaylist as apiDeletePlaylist,
  listPlaylists,
  listPlaylistTracks,
  removeTracksFromPlaylist as apiRemoveTracksFromPlaylist,
  updatePlaylist as apiUpdatePlaylist,
  type CreatePlaylistInput,
  type Playlist,
  type UpdatePlaylistInput,
} from "../lib/tauri/playlist";
import {
  listPlaylistFolders,
  setPlaylistFolderCollapsed,
  type PlaylistFolder,
} from "../lib/tauri/playlistFolders";

interface Lists {
  /** The profile they were read for. */
  profileId: number | null;
  playlists: Playlist[];
  folders: PlaylistFolder[];
}

const NO_LISTS: Lists = { profileId: null, playlists: [], folders: [] };

/**
 * The profile's playlists and their folders, and what can be done to them.
 *
 * Every write names the profile that was active as the function was handed
 * out, so the backend refuses one that a switch overtook. A caller with
 * several steps (create, then fill) takes the functions before the first
 * one, and the later steps are refused with it.
 */
export function PlaylistProvider({ children }: { children: ReactNode }) {
  const { activeProfile } = useProfile();
  const profileId = activeProfile?.id ?? null;
  // A number in them means another playlist in another profile: what was
  // read for one is not shown, and so not acted on, in the next.
  const [lists, setLists] = useState<Lists>(NO_LISTS);
  const { playlists, folders } =
    lists.profileId === profileId ? lists : NO_LISTS;
  const [isLoading, setIsLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** Only the newest read lands: two changes in a row (a window ticking one
   *  playlist after another) overlap their reads, and the older list must
   *  not come back over the newer one. A profile switch counts as one. */
  const readRef = useRef(0);
  /** The profile on screen. A write made in the last one ends with a read of
   *  its own, which would get this one's lists under that one's name. */
  const shownRef = useRef(profileId);
  /** Folds being written, per profile. The last one reads the lists again
   *  when it ends, so a read that lands before is dropped and loses nothing:
   *  shown, it would undo a fold the backend does not have yet. */
  const foldsRef = useRef(new Map<number | null, number>());

  /** Playlists and folders are read together and shown together: a
   *  playlist filed in a folder the list does not have yet would stand at
   *  the top level for a frame. */
  const refresh = useCallback(async () => {
    if (shownRef.current !== (activeProfile?.id ?? null)) return;
    const mine = ++readRef.current;
    if (!activeProfile) {
      setLists(NO_LISTS);
      return;
    }
    try {
      const [list, tree] = await Promise.all([
        listPlaylists(),
        listPlaylistFolders(),
      ]);
      if (readRef.current !== mine) return;
      if (foldsRef.current.get(activeProfile.id)) return;
      setLists({
        profileId: activeProfile.id,
        playlists: list,
        folders: tree,
      });
      setError(null);
    } catch (err) {
      if (readRef.current !== mine) return;
      const message = err instanceof Error ? err.message : String(err);
      setError(message);
      console.error("[PlaylistContext] refresh failed", err);
    }
  }, [activeProfile]);

  // Re-fetch whenever the active profile changes — playlists are scoped
  // to the profile's `data.db` which is swapped on profile switch.
  useEffect(() => {
    let cancelled = false;
    shownRef.current = profileId;
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setIsLoading(true);
    void refresh().finally(() => {
      if (!cancelled) setIsLoading(false);
    });
    return () => {
      cancelled = true;
      readRef.current += 1;
    };
  }, [refresh, profileId]);

  // A playlist's contents changed without the frontend asking: a scan
  // brought in a track an imported playlist was waiting for, or a mix
  // was rebuilt. Refreshing bumps that row's `updated_at`, which the
  // playlist view keys its own refetch on.
  useEffect(() => {
    if (!activeProfile) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    (async () => {
      try {
        const off = await listen("playlist:changed", () => {
          refresh().catch(() => {});
        });
        if (cancelled) {
          off();
        } else {
          unlisten = off;
        }
      } catch (err) {
        console.error("[PlaylistContext] listen playlist:changed failed", err);
      }
    })();
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [activeProfile, refresh]);

  const createPlaylist = useCallback(
    async (input: CreatePlaylistInput) => {
      const created = await apiCreatePlaylist(input, profileId);
      await refresh();
      return created;
    },
    [refresh, profileId],
  );

  const updatePlaylist = useCallback(
    async (playlistId: number, input: UpdatePlaylistInput) => {
      await apiUpdatePlaylist(playlistId, input, profileId);
      await refresh();
    },
    [refresh, profileId],
  );

  const deletePlaylist = useCallback(
    async (playlistId: number) => {
      await apiDeletePlaylist(playlistId, profileId);
      await refresh();
    },
    [refresh, profileId],
  );

  const addTracksToPlaylist = useCallback(
    async (playlistId: number, trackIds: number[]) => {
      const inserted = await apiAddTracksToPlaylist(
        playlistId,
        trackIds,
        profileId,
      );
      // Refresh to update track_count / total_duration_ms on the row.
      await refresh();
      return inserted;
    },
    [refresh, profileId],
  );

  const removeTracksFromPlaylist = useCallback(
    async (playlistId: number, trackIds: number[]) => {
      await apiRemoveTracksFromPlaylist(playlistId, trackIds, profileId);
      await refresh();
    },
    [refresh, profileId],
  );

  // Shown at once: the click folds the list under it. The list is read
  // again after the last write, which puts back one that failed (and was
  // announced). Counted per profile: the last write of the profile just
  // left reads nothing for the one on screen.
  const setFolderCollapsed = useCallback(
    (folderId: number, collapsed: boolean) => {
      setLists((prev) => ({
        ...prev,
        folders: prev.folders.map((f) =>
          f.id === folderId ? { ...f, is_collapsed: collapsed } : f,
        ),
      }));
      const folds = foldsRef.current;
      folds.set(profileId, (folds.get(profileId) ?? 0) + 1);
      setPlaylistFolderCollapsed(folderId, collapsed, profileId)
        .catch((err: unknown) =>
          console.error("[PlaylistContext] fold failed", err),
        )
        .finally(() => {
          const left = (folds.get(profileId) ?? 1) - 1;
          folds.set(profileId, left);
          if (left === 0) void refresh();
        });
    },
    [refresh, profileId],
  );

  const getPlaylistTracks = useCallback((playlistId: number) => {
    return listPlaylistTracks(playlistId);
  }, []);

  const addSourceToPlaylist = useCallback(
    async (
      playlistId: number,
      sourceType: "folder" | "album" | "artist",
      sourceId: number,
    ) => {
      const inserted = await apiAddSourceToPlaylist(
        playlistId,
        sourceType,
        sourceId,
        profileId,
      );
      await refresh();
      return inserted;
    },
    [refresh, profileId],
  );

  return (
    <PlaylistContext.Provider
      value={{
        playlists,
        isLoading,
        error,
        refresh,
        createPlaylist,
        updatePlaylist,
        deletePlaylist,
        addTracksToPlaylist,
        removeTracksFromPlaylist,
        folders,
        setFolderCollapsed,
        getPlaylistTracks,
        addSourceToPlaylist,
      }}
    >
      {children}
    </PlaylistContext.Provider>
  );
}
