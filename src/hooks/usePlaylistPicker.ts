import { createContext, useContext } from "react";
import type { AddToPlaylistTarget } from "../lib/tauri/playlist";

/** Where the window opens: beside the control that asked for it, or at the
 *  point of the menu that did. */
export type PickerAnchor = HTMLElement | { x: number; y: number };

export interface PlaylistPickerValue {
  /**
   * Open the "Add to playlist" window for what `target` names. Asked again
   * from the same control with the same target, it closes, so a button only
   * has to call it. `label` names what is being added: the window can stay
   * open past the row, or the playing track, it was opened from.
   */
  toggle: (
    target: AddToPlaylistTarget,
    anchor: PickerAnchor,
    label?: string,
  ) => void;
  /**
   * Open it from a menu's entry, at the menu's point or beside its button.
   * That button opens the menu and not this window, so clicking it again
   * does not close this one the way `toggle` does. It takes the focus the
   * entry is about to lose, and has it again when the window closes.
   */
  open: (
    target: AddToPlaylistTarget,
    anchor: PickerAnchor,
    label?: string,
  ) => void;
  /** Whether it is open for that target: a button's `aria-expanded`. */
  isOpenFor: (target: AddToPlaylistTarget) => boolean;
}

export const PlaylistPickerContext = createContext<PlaylistPickerValue | null>(
  null,
);

export function sameTarget(
  a: AddToPlaylistTarget,
  b: AddToPlaylistTarget,
): boolean {
  if (a.kind === "tracks") {
    return (
      b.kind === "tracks" &&
      a.ids.length === b.ids.length &&
      a.ids.every((id, i) => id === b.ids[i])
    );
  }
  return b.kind === a.kind && b.id === a.id;
}

/**
 * The one "Add to playlist" window of the app: the track, album, artist and
 * folder lists, the track menu, the selection bar and the player bar all
 * open this one, mounted once by `PlaylistPickerProvider`.
 */
export function usePlaylistPicker(): PlaylistPickerValue {
  const value = useContext(PlaylistPickerContext);
  if (!value) {
    throw new Error("usePlaylistPicker needs a PlaylistPickerProvider");
  }
  return value;
}
