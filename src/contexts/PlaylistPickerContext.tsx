import { useCallback, useMemo, useState, type ReactNode } from "react";
import { CreatePlaylistModal } from "../components/common/CreatePlaylistModal";
import { PlaylistPicker } from "../components/playlists/PlaylistPicker";
import { useCreatePlaylistFromModal } from "../hooks/useCreatePlaylistFromModal";
import { usePlaylist } from "../hooks/usePlaylist";
import {
  PlaylistPickerContext,
  sameTarget,
  type PickerAnchor,
} from "../hooks/usePlaylistPicker";
import { useProfile } from "../hooks/useProfile";
import type { AddToPlaylistTarget } from "../lib/tauri/playlist";

interface OpenPicker {
  target: AddToPlaylistTarget;
  anchor: PickerAnchor;
  anchorToggles: boolean;
  label?: string;
  /** The ids are one profile's: the window goes with it. */
  profileId: number | null;
  turn: number;
}

/**
 * Mounts the "Add to playlist" window and the "New playlist" dialog it leads
 * to. Under `RemoteSourceProvider`: that dialog offers the server too.
 */
export function PlaylistPickerProvider({ children }: { children: ReactNode }) {
  const profileId = useProfile().activeProfile?.id ?? null;
  const createFromModal = useCreatePlaylistFromModal();
  const { addTracksToPlaylist, addSourceToPlaylist } = usePlaylist();
  const [picker, setPicker] = useState<OpenPicker | null>(null);
  // Kept after the dialog closes, so its closing animation keeps its count.
  const [creating, setCreating] = useState<{
    target: AddToPlaylistTarget;
    profileId: number | null;
    /** `null` when it was not known in time: the dialog then names none. */
    count: number | null;
  } | null>(null);
  const [isCreateOpen, setIsCreateOpen] = useState(false);

  // Their ids are one profile's: a switch closes both, or they would open
  // again on the way back.
  if (picker && picker.profileId !== profileId) setPicker(null);
  if (isCreateOpen && creating?.profileId !== profileId) setIsCreateOpen(false);
  const target = picker?.target ?? null;

  const close = useCallback(() => setPicker(null), []);
  const toggle = useCallback(
    (next: AddToPlaylistTarget, anchor: PickerAnchor, label?: string) =>
      setPicker((prev) =>
        prev && prev.anchor === anchor && sameTarget(prev.target, next)
          ? null
          : {
              target: next,
              anchor,
              anchorToggles: true,
              label,
              profileId,
              turn: (prev?.turn ?? 0) + 1,
            },
      ),
    [profileId],
  );
  const open = useCallback(
    (next: AddToPlaylistTarget, anchor: PickerAnchor, label?: string) => {
      if (anchor instanceof HTMLElement) anchor.focus();
      setPicker((prev) => ({
        target: next,
        anchor,
        anchorToggles: false,
        label,
        profileId,
        turn: (prev?.turn ?? 0) + 1,
      }));
    },
    [profileId],
  );

  const value = useMemo(
    () => ({
      toggle,
      open,
      isOpenFor: (other: AddToPlaylistTarget) =>
        target != null && sameTarget(target, other),
    }),
    [toggle, open, target],
  );

  const startCreating = (count: number | null) => {
    if (!target) return;
    setCreating({ target, profileId, count });
    setIsCreateOpen(true);
    close();
  };

  return (
    <PlaylistPickerContext.Provider value={value}>
      {children}
      {picker && (
        <PlaylistPicker
          key={picker.turn}
          target={picker.target}
          anchor={picker.anchor}
          anchorToggles={picker.anchorToggles}
          label={picker.label}
          onClose={close}
          onCreate={startCreating}
        />
      )}
      <CreatePlaylistModal
        isOpen={isCreateOpen}
        onClose={() => setIsCreateOpen(false)}
        incomingTrackCount={creating ? creating.count : undefined}
        onCreate={(data) =>
          // The dialog adds what it was opened for, so it can never leave an
          // empty playlist behind.
          createFromModal(
            data,
            creating &&
              ((playlistId) =>
                creating.target.kind === "tracks"
                  ? addTracksToPlaylist(playlistId, creating.target.ids)
                  : addSourceToPlaylist(
                      playlistId,
                      creating.target.kind,
                      creating.target.id,
                    )),
          )
        }
      />
    </PlaylistPickerContext.Provider>
  );
}
