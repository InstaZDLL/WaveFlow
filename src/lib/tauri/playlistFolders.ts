import { invoke } from "./invoke";
import { announceWriteFailure } from "./writeFailed";

/**
 * A folder of playlists. Local to the profile: a server knows nothing of
 * it, even when one of its playlists is filed inside.
 */
export interface PlaylistFolder {
  id: number;
  /** `null` at the top level. */
  parent_id: number | null;
  name: string;
  is_collapsed: boolean;
}

/** A playlist to file, from either source. */
export type PlaylistRef =
  { source: "local"; id: number } | { source: "remote"; id: string };

export function listPlaylistFolders(): Promise<PlaylistFolder[]> {
  return invoke<PlaylistFolder[]>("list_playlist_folders");
}

/** Every write below that does not land is announced, for
 *  `WriteFailedToast`: the row is back where it was either way, and
 *  without a word a drop would look like one the app ignored.
 *
 *  `expectedProfileId` is the profile the user acted in, taken as they did
 *  and not after an await: the backend refuses the write once another one is
 *  active, where the same numbers are other folders and playlists. */
function write<T>(call: Promise<T>): Promise<T> {
  return announceWriteFailure("playlistFolder", call);
}

export function createPlaylistFolder(
  name: string,
  parentId: number | null,
  expectedProfileId: number | null,
): Promise<number> {
  return write(
    invoke<number>("create_playlist_folder", {
      name,
      parentId,
      expectedProfileId,
    }),
  );
}

export function renamePlaylistFolder(
  folderId: number,
  name: string,
  expectedProfileId: number | null,
): Promise<void> {
  return write(
    invoke<void>("rename_playlist_folder", {
      folderId,
      name,
      expectedProfileId,
    }),
  );
}

/** Its folders and playlists move up to its parent; none is deleted. */
export function deletePlaylistFolder(
  folderId: number,
  expectedProfileId: number | null,
): Promise<void> {
  return write(
    invoke<void>("delete_playlist_folder", { folderId, expectedProfileId }),
  );
}

/** Refused by the backend into the folder itself or one it holds. */
export function movePlaylistFolder(
  folderId: number,
  parentId: number | null,
  expectedProfileId: number | null,
): Promise<void> {
  return write(
    invoke<void>("move_playlist_folder", {
      folderId,
      parentId,
      expectedProfileId,
    }),
  );
}

export function setPlaylistFolderCollapsed(
  folderId: number,
  collapsed: boolean,
  expectedProfileId: number | null,
): Promise<void> {
  return write(
    invoke<void>("set_playlist_folder_collapsed", {
      folderId,
      collapsed,
      expectedProfileId,
    }),
  );
}

export function movePlaylistToFolder(
  playlist: PlaylistRef,
  folderId: number | null,
  expectedProfileId: number | null,
): Promise<void> {
  return write(
    invoke<void>("move_playlist_to_folder", {
      playlist,
      folderId,
      expectedProfileId,
    }),
  );
}
