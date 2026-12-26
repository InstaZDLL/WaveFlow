import type { usePlayerTrackContextMenu } from "../../../hooks/usePlayerTrackContextMenu";

/** What a section of Home asks of the page's one track menu: opened by a
 *  right click on a track, or by the Menu key and Shift+F10. */
export type HomeTrackMenu = Pick<
  ReturnType<typeof usePlayerTrackContextMenu>,
  "open" | "openFromKeyboard"
>;
