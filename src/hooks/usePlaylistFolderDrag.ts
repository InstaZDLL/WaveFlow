import { createContext, useContext } from "react";
import { useDraggable, useDroppable } from "@dnd-kit/core";
import type { PlaylistRef } from "../lib/tauri/playlistFolders";

/** What is being dragged: `folderId` is where it stands now. */
export type DraggedEntry =
  | {
      kind: "playlist";
      ref: PlaylistRef;
      name: string;
      folderId: number | null;
    }
  | { kind: "folder"; id: number; name: string; folderId: number | null };

/** A place an entry can be dropped on, by the folder it puts it in. */
export interface DropPlace {
  folderId: number | null;
}

/** The droppable standing for the whole list. */
export const TOP_LEVEL_AREA = "playlist-folder:area";

/** The folder a drop would file the dragged entry in right now: `null` for
 *  the top level, `undefined` when it would do nothing. */
export const FolderDropContext = createContext<{
  over: number | null | undefined;
}>({ over: undefined });

/** Makes a row or a card draggable. Spread `listeners` on it and give it
 *  the ref; dnd-kit swallows the click that ends a drag. */
export function useFolderDrag(key: string, entry: DraggedEntry) {
  const { setNodeRef, listeners, isDragging } = useDraggable({
    id: `drag:${key}`,
    data: entry,
  });
  return { setDragRef: setNodeRef, listeners, isDragging };
}

/**
 * Makes an element a place to drop on. `isTarget` lights the folder an entry
 * would go into, which is this element's own only when it stands for the
 * folder: a playlist lying in one accepts the drop on its behalf.
 */
export function useFolderDrop(key: string, folderId: number | null) {
  const { setNodeRef } = useDroppable({
    id: key,
    data: { folderId } satisfies DropPlace,
  });
  const { over } = useContext(FolderDropContext);
  return { setDropRef: setNodeRef, isTarget: over === folderId };
}
