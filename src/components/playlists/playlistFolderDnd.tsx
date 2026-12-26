import { useMemo, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import {
  DndContext,
  DragOverlay,
  PointerSensor,
  pointerWithin,
  useSensor,
  useSensors,
  type CollisionDetection,
  type DragEndEvent,
} from "@dnd-kit/core";
import { Folder, ListMusic } from "lucide-react";
import { usePlaylistFolders } from "../../hooks/usePlaylistFolders";
import { useProfile } from "../../hooks/useProfile";
import { folderBranch } from "../../lib/playlistFolders";
import {
  FolderDropContext,
  TOP_LEVEL_AREA,
  type DraggedEntry,
  type DropPlace,
} from "../../hooks/usePlaylistFolderDrag";

/** What the pointer is over; the list as a whole, which stands for the top
 *  level, only counts where no row is. */
const underPointer: CollisionDetection = (args) => {
  const hits = pointerWithin(args);
  const rows = hits.filter((hit) => hit.id !== TOP_LEVEL_AREA);
  return rows.length > 0 ? rows : hits;
};

/**
 * Drag and drop of playlists and folders into folders, around a list of
 * them (the sidebar's rows, the library's cards). A drop files the entry;
 * it never reorders anything, the lists have an order of their own.
 *
 * The pointer only. From the keyboard the same is done by "Move to" in the
 * row's menu, so the rows carry none of dnd-kit's keyboard attributes,
 * which would announce every one of them as draggable.
 */
export function PlaylistFolderDnd({ children }: { children: ReactNode }) {
  const { folders, moveFolder, movePlaylist } = usePlaylistFolders();
  const profileId = useProfile().activeProfile?.id ?? null;
  /** The profile goes with it: dropped after a switch, its number would be
   *  another entry's, and the drop does nothing. */
  const [drag, setDrag] = useState<{
    entry: DraggedEntry;
    profileId: number | null;
  } | null>(null);
  const dragged = drag && drag.profileId === profileId ? drag.entry : null;
  const [over, setOver] = useState<number | null | undefined>(undefined);
  // Far enough that a click with a shaky hand still opens the row.
  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
  );

  /** Where the entry would go, `undefined` when nowhere: over nothing, over
   *  the folder it is in already, or a folder over its own branch. */
  const targetOf = (event: Pick<DragEndEvent, "over">) => {
    const entry = dragged;
    const place = event.over?.data.current as DropPlace | undefined;
    if (!entry || !place || place.folderId === entry.folderId) return undefined;
    if (
      entry.kind === "folder" &&
      place.folderId != null &&
      folderBranch(folders, entry.id).has(place.folderId)
    ) {
      return undefined;
    }
    return place.folderId;
  };

  const drop = (event: DragEndEvent) => {
    const entry = dragged;
    const target = targetOf(event);
    setDrag(null);
    setOver(undefined);
    if (!entry || target === undefined) return;
    const moved =
      entry.kind === "folder"
        ? moveFolder(entry.id, target)
        : movePlaylist(entry.ref, target);
    moved.catch((err: unknown) =>
      console.error("[PlaylistFolderDnd] move failed", err),
    );
  };

  const value = useMemo(() => ({ over }), [over]);

  return (
    <DndContext
      sensors={sensors}
      collisionDetection={underPointer}
      onDragStart={(event) => {
        const entry = event.active.data.current as DraggedEntry | undefined;
        setDrag(entry ? { entry, profileId } : null);
      }}
      onDragOver={(event) => setOver(targetOf(event))}
      onDragEnd={drop}
      onDragCancel={() => {
        setDrag(null);
        setOver(undefined);
      }}
    >
      <FolderDropContext.Provider value={value}>
        {children}
      </FolderDropContext.Provider>
      {createPortal(
        // The width of its label, not of the row it left: the row is as
        // wide as the list, and a card is a card.
        <DragOverlay
          dropAnimation={null}
          style={{ width: "max-content", height: "auto" }}
          zIndex={110}
        >
          {dragged && (
            <div className="flex max-w-60 items-center gap-2 rounded-lg border border-zinc-200 bg-white px-3 py-2 text-sm font-medium text-zinc-800 shadow-lg dark:border-zinc-700 dark:bg-zinc-800 dark:text-zinc-100">
              {dragged.kind === "folder" ? (
                <Folder size={16} className="shrink-0" aria-hidden="true" />
              ) : (
                <ListMusic size={16} className="shrink-0" aria-hidden="true" />
              )}
              <span className="truncate">{dragged.name}</span>
            </div>
          )}
        </DragOverlay>,
        document.body,
      )}
    </DndContext>
  );
}
