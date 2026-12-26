import { useCallback, useState } from "react";
import { usePlaylist } from "./usePlaylist";
import { useProfile } from "./useProfile";

/** The folder last open in the library's Playlists tab, by profile. Kept for
 *  the session: opening a playlist unmounts the library, and Back has to come
 *  back to the folder it was opened from. */
const lastOpen = new Map<number, number | null>();

/**
 * Which folder the library's Playlists tab shows, `null` for the top level.
 * A folder that is gone, deleted here or from the sidebar, reads as the top.
 */
export function useOpenPlaylistFolder(): [
  number | null,
  (folderId: number | null) => void,
] {
  const profileId = useProfile().activeProfile?.id ?? null;
  const { folders } = usePlaylist();
  const [, redraw] = useState(0);
  const kept = profileId == null ? null : (lastOpen.get(profileId) ?? null);
  const open = folders.some((f) => f.id === kept) ? kept : null;
  const setOpen = useCallback(
    (folderId: number | null) => {
      if (profileId != null) lastOpen.set(profileId, folderId);
      redraw((n) => n + 1);
    },
    [profileId],
  );
  return [open, setOpen];
}
