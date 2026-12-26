import { useCallback, useState } from "react";
import {
  PlaylistFolderDialog,
  type FolderDialogRequest,
} from "../components/playlists/PlaylistFolderDialog";
import { useProfile } from "./useProfile";

/**
 * The dialog that names, renames and deletes a folder of playlists, for the
 * surfaces that offer it: call `open` and mount `render()`.
 */
export function usePlaylistFolderDialog() {
  // The request outlives the close, so the dialog keeps its text while it
  // fades out. `turn` mounts a fresh one per opening: the name typed last
  // time must not come back.
  const [request, setRequest] = useState<FolderDialogRequest | null>(null);
  // Its folder is one profile's: the same number is another in the next,
  // so a switch closes it.
  const profileId = useProfile().activeProfile?.id ?? null;
  const [openedFor, setOpenedFor] = useState<number | null>(null);
  const [isOpen, setIsOpen] = useState(false);
  const [turn, setTurn] = useState(0);
  if (isOpen && openedFor !== profileId) setIsOpen(false);

  const open = useCallback(
    (next: FolderDialogRequest) => {
      setRequest(next);
      setTurn((n) => n + 1);
      setOpenedFor(profileId);
      setIsOpen(true);
    },
    [profileId],
  );
  const close = useCallback(() => setIsOpen(false), []);

  const render = useCallback(
    () =>
      request && (
        <PlaylistFolderDialog
          key={turn}
          isOpen={isOpen}
          request={request}
          onClose={close}
        />
      ),
    [request, turn, isOpen, close],
  );

  return { open, render };
}
