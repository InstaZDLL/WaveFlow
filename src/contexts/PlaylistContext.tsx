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

export function PlaylistProvider({ children }: { children: ReactNode }) {
  const { activeProfile } = useProfile();
  const [playlists, setPlaylists] = useState<Playlist[]>([]);
  const [folders, setFolders] = useState<PlaylistFolder[]>([]);
  const [isLoading, setIsLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** Only the newest read lands: two changes in a row (a window ticking one
   *  playlist after another) overlap their reads, and the older list must
   *  not come back over the newer one. A profile switch counts as one. */
  const readRef = useRef(0);

  /** Playlists and folders are read together and shown together: a
   *  playlist filed in a folder the list does not have yet would stand at
   *  the top level for a frame. */
  const refresh = useCallback(async () => {
    const mine = ++readRef.current;
    if (!activeProfile) {
      setPlaylists([]);
      setFolders([]);
      return;
    }
    try {
      const [list, tree] = await Promise.all([
        listPlaylists(),
        listPlaylistFolders(),
      ]);
      if (readRef.current !== mine) return;
      setPlaylists(list);
      setFolders(tree);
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
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setIsLoading(true);
    void refresh().finally(() => {
      if (!cancelled) setIsLoading(false);
    });
    return () => {
      cancelled = true;
      readRef.current += 1;
    };
  }, [refresh]);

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
      const created = await apiCreatePlaylist(input);
      await refresh();
      return created;
    },
    [refresh],
  );

  const updatePlaylist = useCallback(
    async (playlistId: number, input: UpdatePlaylistInput) => {
      await apiUpdatePlaylist(playlistId, input);
      await refresh();
    },
    [refresh],
  );

  const deletePlaylist = useCallback(
    async (playlistId: number) => {
      await apiDeletePlaylist(playlistId);
      await refresh();
    },
    [refresh],
  );

  const addTracksToPlaylist = useCallback(
    async (playlistId: number, trackIds: number[]) => {
      const inserted = await apiAddTracksToPlaylist(playlistId, trackIds);
      // Refresh to update track_count / total_duration_ms on the row.
      await refresh();
      return inserted;
    },
    [refresh],
  );

  const removeTracksFromPlaylist = useCallback(
    async (playlistId: number, trackIds: number[]) => {
      await apiRemoveTracksFromPlaylist(playlistId, trackIds);
      await refresh();
    },
    [refresh],
  );

  // Shown at once: the click folds the list under it. The list is read
  // again after the write, which puts back one that failed (and was
  // announced). After the last write only: a read between two would undo
  // the fold still being written.
  const foldsRef = useRef(0);
  const setFolderCollapsed = useCallback(
    (folderId: number, collapsed: boolean) => {
      setFolders((prev) =>
        prev.map((f) =>
          f.id === folderId ? { ...f, is_collapsed: collapsed } : f,
        ),
      );
      foldsRef.current += 1;
      // A read already under way has the state from before this click.
      readRef.current += 1;
      setPlaylistFolderCollapsed(folderId, collapsed)
        .catch((err: unknown) =>
          console.error("[PlaylistContext] fold failed", err),
        )
        .finally(() => {
          foldsRef.current -= 1;
          if (foldsRef.current === 0) void refresh();
        });
    },
    [refresh],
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
      );
      await refresh();
      return inserted;
    },
    [refresh],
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
