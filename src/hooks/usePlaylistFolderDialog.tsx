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
  const [dialog, setDialog] = useState<{
    request: FolderDialogRequest;
    turn: number;
    /** Its folder is one profile's: the same number is another in the
     *  next, so a switch closes it. */
    profileId: number | null;
    isOpen: boolean;
  } | null>(null);
  const profileId = useProfile().activeProfile?.id ?? null;
  if (dialog?.isOpen && dialog.profileId !== profileId) {
    setDialog({ ...dialog, isOpen: false });
  }

  const open = useCallback(
    (request: FolderDialogRequest) =>
      setDialog((prev) => ({
        request,
        turn: (prev?.turn ?? 0) + 1,
        profileId,
        isOpen: true,
      })),
    [profileId],
  );
  /** Closes the opening it was asked by: one cancelled while its write was
   *  under way ends after the next one opened, and must not close it. */
  const close = useCallback(
    (turn: number) =>
      setDialog((prev) =>
        prev?.turn === turn ? { ...prev, isOpen: false } : prev,
      ),
    [],
  );

  const render = useCallback(
    () =>
      dialog && (
        <PlaylistFolderDialog
          key={dialog.turn}
          isOpen={dialog.isOpen}
          request={dialog.request}
          onClose={() => close(dialog.turn)}
        />
      ),
    [dialog, close],
  );

  return { open, render };
}
