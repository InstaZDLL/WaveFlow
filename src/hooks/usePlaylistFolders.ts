import { useCallback, useMemo } from "react";
import { useTranslation } from "react-i18next";
import {
  createPlaylistFolder,
  deletePlaylistFolder,
  movePlaylistFolder,
  movePlaylistToFolder,
  renamePlaylistFolder,
  type PlaylistRef,
} from "../lib/tauri/playlistFolders";
import { nameCollator } from "../lib/playlistFolders";
import { usePlaylist } from "./usePlaylist";
import { useProfile } from "./useProfile";
import { useRemoteSource } from "./useRemoteSource";

/**
 * The folders playlists are filed in, and what can be done to them.
 *
 * Each playlist carries its own `folder_id`, the library's and the
 * server's alike, so a change is followed by a new read of both lists:
 * deleting a folder moves playlists of either kind.
 *
 * Every action rejects when it did not land, after `WriteFailedToast` was
 * told; a caller with nothing to undo only has to catch it.
 *
 * And every one names the profile that was active as it was handed out: "Move
 * to › New folder" makes the folder with one and moves the entry with
 * another, and a switch between the two must not move what has the same
 * number in the next profile. So a caller keeps the ones it had when the
 * user acted.
 */
export function usePlaylistFolders() {
  const { i18n } = useTranslation();
  const { folders, setFolderCollapsed, refresh } = usePlaylist();
  const profileId = useProfile().activeProfile?.id ?? null;
  const { available: hasServer, refresh: refreshRemote } = useRemoteSource();

  const reread = useCallback(async () => {
    if (hasServer) refreshRemote();
    await refresh();
  }, [hasServer, refreshRemote, refresh]);

  /** Runs `write`, then reads again whether it landed or not: a refusal
   *  often means the lists on screen were out of date. */
  const change = useCallback(
    async <T>(write: Promise<T>): Promise<T> => {
      try {
        return await write;
      } finally {
        await reread();
      }
    },
    [reread],
  );

  return useMemo(
    () => ({
      folders,
      collator: nameCollator(i18n.language),
      setFolderCollapsed,
      createFolder: (name: string, parentId: number | null) =>
        change(createPlaylistFolder(name, parentId, profileId)),
      renameFolder: (id: number, name: string) =>
        change(renamePlaylistFolder(id, name, profileId)),
      deleteFolder: (id: number) => change(deletePlaylistFolder(id, profileId)),
      moveFolder: (id: number, parentId: number | null) =>
        change(movePlaylistFolder(id, parentId, profileId)),
      movePlaylist: (playlist: PlaylistRef, folderId: number | null) =>
        change(movePlaylistToFolder(playlist, folderId, profileId)),
    }),
    [folders, i18n.language, setFolderCollapsed, change, profileId],
  );
}
