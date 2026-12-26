import {
  Fragment,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import {
  usePlaylistContextMenu,
  type ContextPlaylist,
} from "../../../hooks/usePlaylistContextMenu";
import { useVirtualizer } from "@tanstack/react-virtual";
import { ChevronRight, Folder, ListMusic } from "lucide-react";

import { usePageScroll } from "../../../hooks/usePageScroll";
import { PlaylistIcon } from "../../../lib/PlaylistIcon";
import {
  colorForPlaylistId,
  resolvePlaylistColor,
} from "../../../lib/playlistVisuals";
import { resolveRemoteImage } from "../../../lib/tauri/artwork";
import { formatPlaylistDuration } from "../../../lib/playlistDuration";
import type { SortState } from "../../../hooks/useSortMemory";
import type { LibraryPlaylistRow } from "../../../hooks/useLibraryPlaylists";
import { usePlaylist } from "../../../hooks/usePlaylist";
import { usePlaylistFolders } from "../../../hooks/usePlaylistFolders";
import { usePlaylistFolderMenu } from "../../../hooks/usePlaylistFolderMenu";
import {
  useFolderDrag,
  useFolderDrop,
} from "../../../hooks/usePlaylistFolderDrag";
import { useRemoteSource } from "../../../hooks/useRemoteSource";
import {
  buildFolderTree,
  folderBranch,
  folderPath,
  type FolderNode,
} from "../../../lib/playlistFolders";
import { PlaylistFolderDnd } from "../../playlists/playlistFolderDnd";
import { EmptyState } from "../../common/EmptyState";

interface PlaylistGridProps {
  /** User playlists only — smart ones live in Home's "Made for you". */
  playlists: LibraryPlaylistRow[];
  /** Same `{ orderBy, direction }` shape the other library tabs use, so
   *  this tab gets `SortDropdown` + persisted sort for free. `custom` is
   *  the sidebar's own manual order (`playlist.position`). */
  sort: SortState;
  onOpen: (playlistId: number) => void;
  /** A server playlist has no local rowid and opens its own view. */
  onOpenRemote: (remotePlaylistId: string) => void;
  /** Whether the list is empty because the source filter narrowed it, rather
   *  than because there is nothing to show. Two different messages. */
  sourceFiltered: boolean;
  /** The folder shown, `null` for the top level. The library holds it: its
   *  "New folder" button creates in there. */
  openFolderId: number | null;
  onOpenFolder: (folderId: number | null) => void;
}

type FolderCardNode = FolderNode<LibraryPlaylistRow>;

/** What the grid lays out: the folders of the level first, then its
 *  playlists. */
type GridEntry =
  | { kind: "folder"; node: FolderCardNode }
  | { kind: "playlist"; playlist: LibraryPlaylistRow };

/**
 * Grid of the user's own playlists, as a tile per playlist rather than
 * the sidebar's one-line-at-a-time list (issue #461: someone who builds
 * their own playlists thinks of them as albums and wants to see them all
 * at once).
 *
 * Row-virtualized against the page scroller, mirroring the albums grid:
 * a profile with a few hundred playlists would otherwise mount that many
 * cover images on every tab switch. Consumes `usePageScroll` rather than
 * nesting its own `overflow-y-auto`, which is what keeps the app on a
 * single Spotify-style scrollbar.
 */
/** What the menu needs from a row: the local half keeps its rowid as
 *  text, the remote half carries the server's id instead. */
function subjectOf(playlist: LibraryPlaylistRow): ContextPlaylist {
  return {
    id: playlist.id,
    name: playlist.name,
    isRemote: playlist.source === "remote",
    folderId: playlist.folder_id,
  };
}

export function PlaylistGrid({
  playlists,
  sort,
  onOpen,
  onOpenRemote,
  sourceFiltered,
  openFolderId,
  onOpenFolder,
}: PlaylistGridProps) {
  const { t, i18n } = useTranslation();
  // The same menus the sidebar rows open (#737).
  const menu = usePlaylistContextMenu({ onOpenRemote });
  const folderMenu = usePlaylistFolderMenu();
  const { folders, collator: folderCollator } = usePlaylistFolders();
  const { playlists: everyLocal } = usePlaylist();
  const { playlists: everyRemote } = useRemoteSource();

  const sorted = useMemo(() => {
    // Locale-aware compare: a byte comparison sorts "Été" after "Zoo".
    const collator = new Intl.Collator(i18n.language, {
      sensitivity: "base",
    });
    // Two of the sort keys exist on the local half only: the server's summary
    // carries no modification time, and manual order is the sidebar's, which a
    // server playlist is not in. Rather than reading a missing key as zero —
    // which would file every remote playlist as the oldest, or first — they
    // fall to the end of the list and settle among themselves by name. Same
    // reading as the unratable tracks: absent is not smallest.
    const factor = sort.direction === "desc" ? -1 : 1;
    // The direction applies to the values, never to the missing-last rule.
    // Multiplying the whole comparison by the factor would invert the
    // sentinels too, and "last" would become "first" the moment someone
    // reversed the sort — which is the same defect the track list had when
    // its NULL ratings were left to the ORDER BY direction.
    const missingLast = (
      a: number | null,
      b: number | null,
      byName: number,
    ): number => {
      if (a == null && b == null) return factor * byName;
      if (a == null) return 1;
      if (b == null) return -1;
      return factor * (a - b);
    };
    const compare = (a: LibraryPlaylistRow, b: LibraryPlaylistRow): number => {
      const byName = collator.compare(a.name, b.name);
      switch (sort.orderBy) {
        case "name":
          return factor * byName;
        case "tracks":
          return factor * (a.track_count - b.track_count);
        case "duration":
          return factor * (a.total_duration_ms - b.total_duration_ms);
        case "updated":
          return missingLast(a.updated_at, b.updated_at, byName);
        case "custom":
        default:
          return missingLast(a.position, b.position, byName);
      }
    };
    // Sorting a copy: `playlists` comes straight from the context and is
    // shared with the sidebar, which renders it in `position` order.
    return [...playlists].sort(compare);
  }, [playlists, sort.orderBy, sort.direction, i18n.language]);

  const path = useMemo(
    () => folderPath(folders, openFolderId),
    [folders, openFolderId],
  );
  const entries = useMemo<GridEntry[]>(() => {
    const tree = buildFolderTree(
      folders,
      sorted,
      (pl) => pl.folder_id,
      folderCollator,
    );
    let level: Pick<FolderCardNode, "folders" | "items"> = tree;
    for (const step of path) {
      const next = level.folders.find((n) => n.folder.id === step.id);
      if (next) level = next;
    }
    // A folder this tab has nothing of (the other source's playlists, or
    // mixes, which live on Home) would open on an empty page. One that holds
    // nothing at all stays: it was just made, and waits for its playlists.
    const occupied = new Set(
      [...everyLocal, ...everyRemote].map((pl) => pl.folder_id),
    );
    const shown = level.folders.filter(
      (node) =>
        node.total > 0 ||
        (!sourceFiltered &&
          ![...folderBranch(folders, node.folder.id)].some((id) =>
            occupied.has(id),
          )),
    );
    return [
      ...shown.map((node) => ({ kind: "folder" as const, node })),
      ...level.items.map((playlist) => ({
        kind: "playlist" as const,
        playlist,
      })),
    ];
  }, [
    folders,
    sorted,
    folderCollator,
    path,
    everyLocal,
    everyRemote,
    sourceFiltered,
  ]);

  const isEmpty = entries.length === 0 && path.length === 0;
  const pageScrollRef = usePageScroll();
  const rootRef = useRef<HTMLDivElement>(null);
  const parentRef = useRef<HTMLDivElement>(null);
  const [colCount, setColCount] = useState(1);
  const [tileWidth, setTileWidth] = useState(180);
  const [scrollMargin, setScrollMargin] = useState(0);

  // Same tile metrics as the albums grid so the two read as one system.
  const MIN_TILE = 180;
  const GAP = 20;
  // Square cover + ~64 px of text (name + "N tracks · duration").
  const tileHeight = tileWidth + 64;

  useLayoutEffect(() => {
    const el = parentRef.current;
    if (!el) return;
    const recompute = () => {
      const width = el.getBoundingClientRect().width;
      if (width === 0) return;
      const n = Math.max(1, Math.floor((width + GAP) / (MIN_TILE + GAP)));
      setColCount(n);
      setTileWidth((width - (n - 1) * GAP) / n);
    };
    recompute();
    const ro = new ResizeObserver(recompute);
    ro.observe(el);
    return () => ro.disconnect();
    // The first folder or playlist brings the grid: there was none to
    // measure while the tab was empty.
  }, [isEmpty]);

  // Offset the virtual rows by this grid's position inside the page
  // scroller — without it the rows are placed as if the grid started at
  // the top of the scroller, and the tiles drift as the page scrolls.
  useLayoutEffect(() => {
    const parent = parentRef.current;
    const scroller = pageScrollRef?.current;
    if (!parent || !scroller) return;
    const recompute = () => {
      const pr = parent.getBoundingClientRect();
      const sr = scroller.getBoundingClientRect();
      setScrollMargin(pr.top - sr.top + scroller.scrollTop);
    };
    recompute();
    const ro = new ResizeObserver(recompute);
    ro.observe(parent);
    ro.observe(scroller);
    return () => ro.disconnect();
    // The trail above the grid comes and goes with the folder opened.
  }, [pageScrollRef, entries.length, path.length]);

  const rowCount = Math.ceil(entries.length / colCount);
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: rowCount,
    getScrollElement: () => pageScrollRef?.current ?? null,
    estimateSize: () => tileHeight + GAP,
    overscan: 2,
    scrollMargin,
  });

  // Re-measure when the column count changes: the estimate is derived
  // from tile width, so a window resize otherwise leaves stale offsets.
  useEffect(() => {
    virtualizer.measure();
  }, [virtualizer, tileHeight]);

  // Opening a folder shows other cards in place of these: from its start,
  // and not from wherever the page was scrolled to.
  const shownFolderRef = useRef(openFolderId);
  useLayoutEffect(() => {
    if (shownFolderRef.current === openFolderId) return;
    shownFolderRef.current = openFolderId;
    const top = rootRef.current?.getBoundingClientRect().top;
    const scroller = pageScrollRef?.current;
    if (top == null || !scroller) return;
    const above = top - scroller.getBoundingClientRect().top;
    if (above < 0) scroller.scrollTop += above;
  }, [openFolderId, pageScrollRef]);

  if (isEmpty) {
    return (
      <EmptyState
        icon={<ListMusic size={32} />}
        title={t("library.playlistsGrid.emptyTitle")}
        // A narrowed source is a different emptiness from "you have not made
        // any playlists yet", and telling the user to create one would not
        // help: the half they are looking at is simply not this one.
        description={t(
          sourceFiltered
            ? "library.empty.sourceFiltered.description"
            : "library.playlistsGrid.emptyHint",
        )}
      />
    );
  }

  return (
    <PlaylistFolderDnd>
      <div ref={rootRef}>
        {path.length > 0 && (
          <nav
            aria-label={t("playlistFolders.trail")}
            className="mb-4 flex flex-wrap items-center gap-1 text-sm"
          >
            <Crumb
              folderId={null}
              name={t("library.tabs.playlists")}
              onOpen={onOpenFolder}
            />
            {path.map((folder, i) => (
              <Fragment key={folder.id}>
                <ChevronRight
                  size={14}
                  aria-hidden="true"
                  className="shrink-0 text-zinc-400 rtl:rotate-180"
                />
                <Crumb
                  folderId={folder.id}
                  name={folder.name}
                  current={i === path.length - 1}
                  onOpen={onOpenFolder}
                />
              </Fragment>
            ))}
          </nav>
        )}
        {entries.length === 0 && (
          <EmptyState
            icon={<Folder size={32} />}
            title={t("playlistFolders.emptyTitle")}
            description={t(
              sourceFiltered
                ? "library.empty.sourceFiltered.description"
                : "playlistFolders.emptyHint",
            )}
          />
        )}
        <div ref={parentRef}>
          <div
            style={{
              height: `${virtualizer.getTotalSize()}px`,
              position: "relative",
            }}
          >
            {virtualizer.getVirtualItems().map((row) => {
              const startIdx = row.index * colCount;
              const rowItems = entries.slice(startIdx, startIdx + colCount);
              return (
                <div
                  key={row.key}
                  style={{
                    position: "absolute",
                    top: 0,
                    left: 0,
                    width: "100%",
                    transform: `translateY(${row.start - scrollMargin}px)`,
                    display: "grid",
                    gridTemplateColumns: `repeat(${colCount}, minmax(0, 1fr))`,
                    gap: `${GAP}px`,
                    paddingBottom: `${GAP}px`,
                  }}
                >
                  {rowItems.map((entry) =>
                    entry.kind === "folder" ? (
                      <FolderCard
                        key={`folder:${entry.node.folder.id}`}
                        node={entry.node}
                        parentId={openFolderId}
                        onOpen={() => onOpenFolder(entry.node.folder.id)}
                        onContextMenu={(e) =>
                          folderMenu.open(e, entry.node.folder)
                        }
                        onKeyDown={(e) =>
                          void folderMenu.openFromKeyboard(e, entry.node.folder)
                        }
                      />
                    ) : (
                      <PlaylistCard
                        key={`${entry.playlist.source}:${entry.playlist.id}`}
                        playlist={entry.playlist}
                        folderId={openFolderId}
                        onOpen={onOpen}
                        onOpenRemote={onOpenRemote}
                        onContextMenu={(e) =>
                          menu.open(e, subjectOf(entry.playlist))
                        }
                        onKeyDown={(e) =>
                          void menu.openFromKeyboard(
                            e,
                            subjectOf(entry.playlist),
                          )
                        }
                      />
                    ),
                  )}
                </div>
              );
            })}
          </div>
        </div>
        {menu.render()}
        {folderMenu.render()}
      </div>
    </PlaylistFolderDnd>
  );
}

/** One step of the trail: goes back to that folder, and takes a playlist
 *  dropped on it, which is how one leaves the folder on screen. */
function Crumb({
  folderId,
  name,
  current = false,
  onOpen,
}: {
  folderId: number | null;
  name: string;
  current?: boolean;
  onOpen: (folderId: number | null) => void;
}) {
  const { setDropRef, isTarget } = useFolderDrop(
    `crumb:${folderId ?? "top"}`,
    folderId,
  );
  return (
    <button
      ref={setDropRef}
      type="button"
      aria-current={current ? "page" : undefined}
      onClick={() => onOpen(folderId)}
      className={`max-w-60 truncate rounded-lg px-2 py-1 transition-colors focus-visible:outline-2 focus-visible:outline-emerald-500 ${
        current
          ? "font-semibold text-zinc-900 dark:text-white"
          : "text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-white"
      } ${isTarget ? "ring-2 ring-inset ring-emerald-500" : ""}`}
    >
      {name}
    </button>
  );
}

/** Up to four playlists of the branch, those directly inside first, for the
 *  folder's tile. */
function firstPlaylists(node: FolderCardNode): LibraryPlaylistRow[] {
  const out = node.items.slice(0, 4);
  for (const child of node.folders) {
    if (out.length >= 4) break;
    out.push(...firstPlaylists(child).slice(0, 4 - out.length));
  }
  return out;
}

function FolderCard({
  node,
  parentId,
  onOpen,
  onContextMenu,
  onKeyDown,
}: {
  node: FolderCardNode;
  parentId: number | null;
  onOpen: () => void;
  onContextMenu: (event: React.MouseEvent) => void;
  onKeyDown: (event: React.KeyboardEvent) => void;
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
  const preview = firstPlaylists(node);
  return (
    <button
      ref={(el) => {
        setDragRef(el);
        setDropRef(el);
      }}
      {...listeners}
      type="button"
      onClick={onOpen}
      data-playlist-card
      onContextMenu={onContextMenu}
      onKeyDown={onKeyDown}
      className={`group flex flex-col space-y-2 text-start cursor-pointer rounded-2xl focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 ${
        isDragging ? "opacity-50" : ""
      }`}
    >
      <div
        className={`w-full aspect-square rounded-2xl p-3 bg-zinc-100 dark:bg-zinc-800/60 shadow-sm group-hover:shadow-md transition-shadow ${
          isTarget ? "ring-2 ring-emerald-500" : ""
        }`}
      >
        {preview.length === 0 ? (
          <div className="w-full h-full flex items-center justify-center text-zinc-400">
            <Folder size={44} aria-hidden="true" />
          </div>
        ) : (
          <div className="grid grid-cols-2 grid-rows-2 gap-2 w-full h-full">
            {preview.map((playlist) => (
              <PlaylistTile
                key={`${playlist.source}:${playlist.id}`}
                playlist={playlist}
                iconSize={20}
                className="w-full h-full min-h-0 rounded-lg"
              />
            ))}
          </div>
        )}
      </div>
      <div data-playlist-caption className="min-w-0 w-full">
        <div className="text-sm font-medium text-zinc-900 dark:text-white flex items-center gap-1.5">
          <Folder
            size={14}
            className="shrink-0 text-zinc-400"
            aria-hidden="true"
          />
          <span className="truncate">{folder.name}</span>
        </div>
        <div className="text-xs text-zinc-500 dark:text-zinc-400 truncate">
          {t("library.header.subtext.playlists", { count: node.total })}
        </div>
      </div>
    </button>
  );
}

/** A playlist's cover or, without one, the icon + gradient tile the sidebar
 *  already uses for it, so the same playlist looks the same everywhere. */
function PlaylistTile({
  playlist,
  iconSize,
  className,
}: {
  playlist: LibraryPlaylistRow;
  iconSize: number;
  className: string;
}) {
  const coverUrl = resolveRemoteImage(playlist.cover_path, null);
  if (coverUrl) {
    return (
      <img
        src={coverUrl}
        alt=""
        loading="lazy"
        // The webview's own drag of a picture would take the pointer away
        // from the card's.
        draggable={false}
        className={`object-cover ${className}`}
      />
    );
  }
  // A server playlist carries no `color_id`; the colour is derived from its
  // identifier so it is stable and not the same swatch for all of them.
  const color =
    playlist.source === "remote"
      ? colorForPlaylistId(playlist.id)
      : resolvePlaylistColor(playlist.color_id);
  return (
    <div
      className={`flex items-center justify-center ${color.tileBg} ${color.tileText} ${className}`}
    >
      {/* A server playlist has no icon of its own; the default one keeps
          the tile from being an empty colour block. */}
      <PlaylistIcon iconId={playlist.icon_id ?? "music"} size={iconSize} />
    </div>
  );
}

function PlaylistCard({
  playlist,
  folderId,
  onOpen,
  onOpenRemote,
  onContextMenu,
  onKeyDown,
}: {
  playlist: LibraryPlaylistRow;
  /** The folder on screen, which is where the card is. */
  folderId: number | null;
  onOpen: (playlistId: number) => void;
  onOpenRemote: (remotePlaylistId: string) => void;
  /** The menu lives in the grid, not the card: the grid is virtualized,
   *  so a card can unmount while its menu is open. */
  onContextMenu: (event: React.MouseEvent) => void;
  onKeyDown: (event: React.KeyboardEvent) => void;
}) {
  const { t } = useTranslation();
  const remote = playlist.source === "remote";
  const { setDragRef, listeners, isDragging } = useFolderDrag(
    `playlist:${playlist.source}:${playlist.id}`,
    {
      kind: "playlist",
      ref: remote
        ? { source: "remote", id: playlist.id }
        : { source: "local", id: Number(playlist.id) },
      name: playlist.name,
      folderId,
    },
  );

  return (
    // A button rather than a div with onClick: this is the whole point of
    // the tile, so it should be tabbable and Enter/Space-activatable
    // without bolting a keydown handler onto a non-interactive element.
    <button
      ref={setDragRef}
      {...listeners}
      type="button"
      onClick={() =>
        remote ? onOpenRemote(playlist.id) : onOpen(Number(playlist.id))
      }
      data-playlist-card
      onContextMenu={onContextMenu}
      onKeyDown={onKeyDown}
      className={`group flex flex-col space-y-2 text-start cursor-pointer rounded-2xl focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 ${
        isDragging ? "opacity-50" : ""
      }`}
    >
      <PlaylistTile
        playlist={playlist}
        iconSize={44}
        className="w-full aspect-square rounded-2xl shadow-sm group-hover:shadow-md transition-shadow"
      />
      <div data-playlist-caption className="min-w-0 w-full">
        <div className="text-sm font-medium text-zinc-900 dark:text-white truncate flex items-center gap-1.5">
          <span className="truncate">{playlist.name}</span>
          {/* One list, and every tile says where it comes from. */}
          {remote && (
            <span className="shrink-0 px-1.5 py-0.5 rounded text-[10px] font-medium bg-zinc-200 text-zinc-600 dark:bg-zinc-700 dark:text-zinc-300">
              {t("library.source.remote")}
            </span>
          )}
        </div>
        <div className="text-xs text-zinc-500 dark:text-zinc-400 truncate">
          {t("library.playlistsGrid.meta", {
            count: playlist.track_count,
            duration: formatPlaylistDuration(playlist.total_duration_ms, t),
          })}
        </div>
      </div>
    </button>
  );
}
