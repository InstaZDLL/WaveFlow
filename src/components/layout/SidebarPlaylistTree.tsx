import type { KeyboardEvent, MouseEvent, ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ChevronRight, Folder, FolderOpen } from "lucide-react";
import type { LibraryPlaylistRow } from "../../hooks/useLibraryPlaylists";
import {
  TOP_LEVEL_AREA,
  useFolderDrag,
  useFolderDrop,
} from "../../hooks/usePlaylistFolderDrag";
import type { FolderNode, FolderTree } from "../../lib/playlistFolders";
import type { PlaylistFolder } from "../../lib/tauri/playlistFolders";
import { PlaylistFolderDnd } from "../playlists/playlistFolderDnd";
import { SidebarRow } from "./SidebarRow";

/** Deeper than this a row keeps the indent of its parent: the column is
 *  256 px, and a name needs some of it. */
const DEEPEST_INDENT = 5;

/**
 * The sidebar's list of playlists, which entries can be dropped on: into the
 * folder under the pointer, or out of any folder where there is none.
 */
export function SidebarPlaylistList({ children }: { children: ReactNode }) {
  return (
    <PlaylistFolderDnd>
      <PlaylistListArea>{children}</PlaylistListArea>
    </PlaylistFolderDnd>
  );
}

function PlaylistListArea({ children }: { children: ReactNode }) {
  const { setDropRef, isTarget } = useFolderDrop(TOP_LEVEL_AREA, null);
  return (
    <div
      ref={setDropRef}
      data-sidebar-playlists
      className={`space-y-1 rounded-xl ${
        isTarget ? "ring-2 ring-inset ring-emerald-500/50" : ""
      }`}
    >
      {children}
    </div>
  );
}

interface PlaylistTreeRowsProps {
  tree: FolderTree<LibraryPlaylistRow>;
  /** The 80 px sidebar: tiles only, with no room for an indent. */
  collapsed: boolean;
  playlistRow: (playlist: LibraryPlaylistRow) => ReactNode;
  onToggle: (folder: PlaylistFolder) => void;
  onFolderMenu: (event: MouseEvent, folder: PlaylistFolder) => void;
  onFolderKey: (event: KeyboardEvent, folder: PlaylistFolder) => boolean;
}

/** Folders and playlists as one flat run of rows, each a direct child of the
 *  list: the skins lay the list out as a grid of rows. */
export function PlaylistTreeRows(props: PlaylistTreeRowsProps) {
  const rows: ReactNode[] = [];
  const add = (
    level: Pick<FolderNode<LibraryPlaylistRow>, "folders" | "items">,
    depth: number,
    folderId: number | null,
  ) => {
    for (const node of level.folders) {
      rows.push(
        <FolderRow
          key={`folder:${node.folder.id}`}
          {...props}
          node={node}
          parentId={folderId}
        />,
      );
      if (!node.folder.is_collapsed) add(node, depth + 1, node.folder.id);
    }
    for (const playlist of level.items) {
      rows.push(
        <PlaylistRow
          key={`${playlist.source}:${playlist.id}`}
          playlist={playlist}
          depth={props.collapsed ? 0 : depth}
          folderId={folderId}
        >
          {props.playlistRow(playlist)}
        </PlaylistRow>,
      );
    }
  };
  add(props.tree, 0, null);
  return <>{rows}</>;
}

/** The row's place in the tree. The indent is on a wrapper because a skin
 *  sets the padding of the row itself. */
function treeItemStyle(depth: number) {
  return {
    gridColumn: "1 / -1",
    paddingInlineStart: `${Math.min(depth, DEEPEST_INDENT) * 0.875}rem`,
  };
}

function FolderRow({
  node,
  parentId,
  collapsed,
  onToggle,
  onFolderMenu,
  onFolderKey,
}: PlaylistTreeRowsProps & {
  node: FolderNode<LibraryPlaylistRow>;
  parentId: number | null;
}) {
  const { t } = useTranslation();
  const { folder } = node;
  const key = `folder:${folder.id}`;
  const { setDragRef, listeners, isDragging } = useFolderDrag(key, {
    kind: "folder",
    id: folder.id,
    name: folder.name,
    folderId: parentId,
  });
  const { setDropRef, isTarget } = useFolderDrop(key, folder.id);
  const expanded = !folder.is_collapsed;
  const Icon = expanded ? FolderOpen : Folder;
  return (
    <div
      ref={(el) => {
        setDragRef(el);
        setDropRef(el);
      }}
      {...listeners}
      style={treeItemStyle(collapsed ? 0 : node.depth)}
      className={isDragging ? "opacity-50" : undefined}
    >
      <SidebarRow
        kind="playlist"
        collapsed={collapsed}
        icon={
          <div className="w-8 h-8 rounded-lg flex items-center justify-center bg-zinc-100 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
            <Icon size={16} aria-hidden="true" />
          </div>
        }
        label={folder.name}
        subtext={t("library.header.subtext.playlists", { count: node.total })}
        expanded={expanded}
        highlighted={isTarget}
        trailing={
          <ChevronRight
            size={14}
            aria-hidden="true"
            className={`shrink-0 text-zinc-400 transition-transform ${
              expanded ? "rotate-90" : "rtl:rotate-180"
            }`}
          />
        }
        onClick={() => onToggle(folder)}
        onContextMenu={(e) => onFolderMenu(e, folder)}
        onKeyDown={(e) => void onFolderKey(e, folder)}
      />
    </div>
  );
}

function PlaylistRow({
  playlist,
  depth,
  folderId,
  children,
}: {
  playlist: LibraryPlaylistRow;
  depth: number;
  folderId: number | null;
  children: ReactNode;
}) {
  const key = `playlist:${playlist.source}:${playlist.id}`;
  const { setDragRef, listeners, isDragging } = useFolderDrag(key, {
    kind: "playlist",
    ref:
      playlist.source === "remote"
        ? { source: "remote", id: playlist.id }
        : { source: "local", id: Number(playlist.id) },
    name: playlist.name,
    folderId,
  });
  // Dropping on a playlist files the entry beside it.
  const { setDropRef } = useFolderDrop(key, folderId);
  return (
    <div
      ref={(el) => {
        setDragRef(el);
        setDropRef(el);
      }}
      {...listeners}
      style={treeItemStyle(depth)}
      className={isDragging ? "opacity-50" : undefined}
    >
      {children}
    </div>
  );
}
