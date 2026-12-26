import { useTranslation } from "react-i18next";
import { playlistRefusal } from "../lib/playerSources";
import { usePlayer } from "./usePlayer";
import { usePlaylistPicker } from "./usePlaylistPicker";

/**
 * "Add to playlist" for what is playing, for the player bar's button and its
 * "⋯" menu. `null` when nothing is. A playlist holds tracks of the library,
 * so a station, an episode, a file played without importing it and a
 * server's track are refused, and `label` says which.
 */
export function useAddPlayingToPlaylist() {
  const { t } = useTranslation();
  const { currentTrack } = usePlayer();
  const picker = usePlaylistPicker();
  if (!currentTrack) return null;
  const refusal = playlistRefusal(currentTrack);
  const target = { kind: "tracks" as const, ids: [currentTrack.id] };
  return {
    label: refusal
      ? t(`playlistPicker.unavailable.${refusal}`)
      : t("trackActions.addToPlaylist"),
    refused: refusal != null,
    isOpen: picker.isOpenFor(target),
    toggle: (anchor: HTMLElement) => {
      if (!refusal) picker.toggle(target, anchor, currentTrack.title);
    },
    /** From the menu, whose button is `anchor`. */
    openFromMenu: (anchor: HTMLElement) => {
      if (!refusal) picker.open(target, anchor, currentTrack.title);
    },
  };
}
