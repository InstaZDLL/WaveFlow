import {
  useLayoutEffect,
  useMemo,
  useState,
  useEffect,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { Check, ChevronRight, Folder, Minus, Plus, Search } from "lucide-react";
import { useModalA11y } from "../../hooks/useModalA11y";
import { usePlaylist } from "../../hooks/usePlaylist";
import { usePlaylistFolders } from "../../hooks/usePlaylistFolders";
import type { PickerAnchor } from "../../hooks/usePlaylistPicker";
import {
  usePlaylistPickerSort,
  type PlaylistPickerSort,
} from "../../hooks/usePlaylistPickerSort";
import {
  usePlaylistTicks,
  type PlaylistTick,
} from "../../hooks/usePlaylistTicks";
import { leftAligned, leftAtPoint } from "../../lib/direction";
import {
  buildFolderTree,
  folderPath,
  type FolderNode,
} from "../../lib/playlistFolders";
import { PlaylistIcon } from "../../lib/PlaylistIcon";
import { resolvePlaylistColor } from "../../lib/playlistVisuals";
import { foldForSearch, searchTerms } from "../../lib/searchFold";
import type { AddToPlaylistTarget, Playlist } from "../../lib/tauri/playlist";

const WIDTH = 320;
const TALLEST = 460;
const MARGIN = 8;
const GAP = 6;

interface PlaylistPickerProps {
  target: AddToPlaylistTarget;
  anchor: PickerAnchor;
  /** Whether a click on the anchor is the one that closes the window. */
  anchorToggles: boolean;
  /** The track, album, artist or folder being added. */
  label?: string;
  onClose: () => void;
  /** "New playlist", with how many tracks it will receive, once known. */
  onCreate: (trackCount: number | null) => void;
}

/**
 * The "Add to playlist" window. A click adds at once and the window stays
 * open, so a track goes into a dozen playlists in as many clicks; each row
 * says whether the playlist holds it already, and a second click undoes the
 * first (see `usePlaylistTicks`).
 *
 * Only the playlists a track can be put in are listed: a smart one is
 * rebuilt from its rules, and a server's holds the server's tracks.
 */
export function PlaylistPicker({
  target,
  anchor,
  anchorToggles,
  label,
  onClose,
  onCreate,
}: PlaylistPickerProps) {
  const { t } = useTranslation();
  const { playlists: all } = usePlaylist();
  const { folders, collator, setFolderCollapsed } = usePlaylistFolders();
  const [sort, setSort] = usePlaylistPickerSort();
  const [query, setQuery] = useState("");
  const { total, unreadable, tickOf, toggle, holding } =
    usePlaylistTicks(target);
  const rootRef = useModalA11y<HTMLDivElement>(true, onClose);
  const style = usePlacement(rootRef, anchor);

  // The order the window opened with. Adding to a playlist makes it the most
  // recent one: followed live, the rows would move under the pointer.
  const [opened] = useState(
    () =>
      new Map(
        [...all]
          .sort((a, b) => b.updated_at - a.updated_at || a.id - b.id)
          .map((pl, i) => [pl.id, i]),
      ),
  );
  const byName = useMemo(
    () =>
      all
        .filter((pl) => pl.is_smart !== 1)
        .sort((a, b) => collator.compare(a.name, b.name) || a.id - b.id),
    [all, collator],
  );
  const listed = useMemo(
    () =>
      sort === "name"
        ? byName
        : [...byName].sort(
            (a, b) => (opened.get(a.id) ?? -1) - (opened.get(b.id) ?? -1),
          ),
    [byName, sort, opened],
  );
  const pathOf = useMemo(() => {
    const names = new Map(
      folders.map((f) => [
        f.id,
        folderPath(folders, f.id)
          .map((step) => step.name)
          .join(" › "),
      ]),
    );
    return (pl: Playlist) =>
      pl.folder_id == null ? "" : (names.get(pl.folder_id) ?? "");
  }, [folders]);
  const terms = searchTerms(query);

  useEffect(() => {
    const onMouseDown = (event: MouseEvent) => {
      const at = event.target as Node;
      if (rootRef.current?.contains(at)) return;
      // A control that toggles it closes it with its own click.
      if (
        anchorToggles &&
        anchor instanceof HTMLElement &&
        anchor.contains(at)
      ) {
        return;
      }
      onClose();
    };
    document.addEventListener("mousedown", onMouseDown);
    return () => document.removeEventListener("mousedown", onMouseDown);
  }, [anchor, anchorToggles, onClose, rootRef]);

  /** Up and Down go through the search field and the rows. */
  const onKeyDown = (event: ReactKeyboardEvent) => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const stops = [
      ...event.currentTarget.querySelectorAll<HTMLElement>(
        "[data-picker-stop]",
      ),
    ];
    const at = stops.indexOf(document.activeElement as HTMLElement);
    if (at < 0) return;
    event.preventDefault();
    const next = at + (event.key === "ArrowDown" ? 1 : -1);
    stops[Math.max(0, Math.min(next, stops.length - 1))]?.focus();
  };

  const row = (pl: Playlist, depth: number, path: string) => (
    <PlaylistRow
      key={pl.id}
      playlist={pl}
      depth={depth}
      path={path}
      tick={tickOf(pl.id)}
      total={total}
      onToggle={() => void toggle(pl.id)}
    />
  );

  const rows = ((): ReactNode[] => {
    if (terms.length > 0 || sort === "recent") {
      return listed
        .filter((pl) => {
          const text = foldForSearch(`${pl.name} ${pathOf(pl)}`);
          return terms.every((term) => text.includes(term));
        })
        .map((pl) => row(pl, 0, pathOf(pl)));
    }
    const out: ReactNode[] = [];
    const add = (
      level: Pick<FolderNode<Playlist>, "folders" | "items">,
      depth: number,
    ) => {
      for (const node of level.folders) {
        // Nothing in there to add to.
        if (node.total === 0) continue;
        const { folder } = node;
        out.push(
          <FolderRow
            key={`folder:${folder.id}`}
            node={node}
            depth={depth}
            holds={folder.is_collapsed && holdsAny(node, holding)}
            onToggle={() => setFolderCollapsed(folder.id, !folder.is_collapsed)}
          />,
        );
        if (!folder.is_collapsed) add(node, depth + 1);
      }
      for (const pl of level.items) out.push(row(pl, depth, ""));
    };
    add(
      buildFolderTree(folders, listed, (pl) => pl.folder_id, collator),
      0,
    );
    return out;
  })();

  return createPortal(
    <div
      ref={rootRef}
      role="dialog"
      aria-modal="true"
      aria-label={t("trackActions.addToPlaylist")}
      onKeyDown={onKeyDown}
      // A portal moves the DOM, not React's events: these would still reach
      // the card or the row the window was opened from.
      onClick={(e) => e.stopPropagation()}
      onMouseDown={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
      onContextMenu={(e) => e.stopPropagation()}
      style={style}
      className="fixed z-100 flex flex-col overflow-hidden rounded-xl border border-zinc-200 bg-white shadow-2xl dark:border-zinc-700 dark:bg-surface-dark-elevated dark:shadow-black/40"
    >
      <div className="space-y-2 p-3 pb-2">
        <div className="text-[10px] font-bold tracking-widest text-zinc-500 dark:text-zinc-400 uppercase">
          {t("trackActions.addToPlaylist")}
        </div>
        {label && (
          <div
            dir="auto"
            className="truncate text-start text-sm font-semibold text-zinc-900 dark:text-white"
          >
            {label}
          </div>
        )}
        <div className="relative">
          <Search
            size={14}
            aria-hidden="true"
            className="absolute start-3 top-1/2 -translate-y-1/2 text-zinc-400"
          />
          <input
            type="text"
            data-picker-stop
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={t("playlistPicker.search")}
            aria-label={t("playlistPicker.search")}
            dir="auto"
            className="w-full rounded-lg border border-zinc-200 bg-zinc-50 py-2 ps-9 pe-3 text-sm text-zinc-900 focus:outline-none focus:ring-2 focus:ring-emerald-500 dark:border-zinc-700 dark:bg-zinc-800/50 dark:text-white"
          />
        </div>
        {unreadable && (
          <p role="alert" className="text-xs text-red-600 dark:text-red-400">
            {t("playlistPicker.unreadable")}
          </p>
        )}
        <SortSwitch sort={sort} onChange={(next) => void setSort(next)} />
      </div>
      <div
        role="group"
        aria-label={t("trackActions.addToPlaylist")}
        className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2 pb-2"
      >
        {rows.length > 0 ? (
          rows
        ) : (
          <div className="px-2 py-4 text-center text-xs text-zinc-500 dark:text-zinc-400">
            {t(
              terms.length > 0
                ? "playlistPicker.noMatch"
                : "trackActions.noPlaylists",
            )}
          </div>
        )}
      </div>
      <button
        type="button"
        data-picker-stop
        onClick={() => onCreate(total)}
        className="flex items-center gap-2 border-t border-zinc-100 px-4 py-2.5 text-start text-sm font-medium text-emerald-600 transition-colors hover:bg-emerald-50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-emerald-500 dark:border-zinc-700/50 dark:text-emerald-400 dark:hover:bg-emerald-900/20"
      >
        <Plus size={14} aria-hidden="true" />
        <span>{t("trackActions.createPlaylist")}</span>
      </button>
    </div>,
    document.body,
  );
}

function holdsAny(node: FolderNode<Playlist>, holding: Set<number>): boolean {
  return (
    node.items.some((pl) => holding.has(pl.id)) ||
    node.folders.some((child) => holdsAny(child, holding))
  );
}

/**
 * Beside the anchor, on the side with room for it, and kept there: a search
 * that shortens the list must not move the field being typed in, so the
 * window never gets smaller than it opened.
 */
function usePlacement(
  ref: React.RefObject<HTMLDivElement | null>,
  anchor: PickerAnchor,
): React.CSSProperties {
  const [style, setStyle] = useState<React.CSSProperties>({
    width: WIDTH,
    maxHeight: TALLEST,
    top: 0,
    left: 0,
    visibility: "hidden",
  });
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    let above: boolean | null = null;
    let smallest = 0;
    let last: DOMRect | null = null;
    const place = () => {
      const vh = window.innerHeight;
      // An anchor in a virtualized list goes when it is scrolled away: the
      // window stays where it last was.
      if (anchor instanceof HTMLElement && anchor.isConnected) {
        last = anchor.getBoundingClientRect();
      }
      const at =
        anchor instanceof HTMLElement
          ? (last ?? new DOMRect())
          : new DOMRect(anchor.x, anchor.y, 0, 0);
      const below = vh - at.bottom - GAP - MARGIN;
      const over = at.top - GAP - MARGIN;
      smallest = Math.max(smallest, el.offsetHeight);
      above ??= below < smallest && over > below;
      const room = Math.max(above ? over : below, 0);
      // Too little room on either side: over the anchor, inside the window.
      const fits = room >= Math.min(smallest, 280);
      const maxHeight = Math.min(TALLEST, fits ? room : vh - 2 * MARGIN);
      const height = Math.min(Math.max(el.offsetHeight, smallest), maxHeight);
      // In the window whatever the anchor does: a row still mounted can be
      // scrolled past its edge.
      const top = Math.max(
        MARGIN,
        Math.min(
          fits && above ? at.top - GAP - height : at.bottom + GAP,
          vh - MARGIN - height,
        ),
      );
      const left =
        anchor instanceof HTMLElement
          ? leftAligned(at, WIDTH, MARGIN, "end")
          : leftAtPoint(at.left, WIDTH, MARGIN);
      setStyle({
        width: WIDTH,
        minHeight: Math.min(smallest, maxHeight),
        maxHeight,
        top,
        left,
      });
    };
    place();
    const observer = new ResizeObserver(place);
    observer.observe(el);
    window.addEventListener("scroll", place, true);
    window.addEventListener("resize", place);
    return () => {
      observer.disconnect();
      window.removeEventListener("scroll", place, true);
      window.removeEventListener("resize", place);
    };
  }, [ref, anchor]);
  return style;
}

function SortSwitch({
  sort,
  onChange,
}: {
  sort: PlaylistPickerSort;
  onChange: (sort: PlaylistPickerSort) => void;
}) {
  const { t } = useTranslation();
  const options: { id: PlaylistPickerSort; label: string }[] = [
    { id: "recent", label: t("playlistPicker.sortRecent") },
    { id: "name", label: t("playlistPicker.sortName") },
  ];
  return (
    <div
      role="group"
      aria-label={t("playlistPicker.sortLabel")}
      className="flex gap-1 rounded-lg bg-zinc-100 p-0.5 dark:bg-zinc-800"
    >
      {options.map(({ id, label }) => (
        <button
          key={id}
          type="button"
          aria-pressed={sort === id}
          onClick={() => onChange(id)}
          className={`flex-1 truncate rounded-md px-2 py-1 text-xs font-medium transition-colors focus-visible:outline-2 focus-visible:outline-emerald-500 ${
            sort === id
              ? "bg-white text-zinc-900 shadow-sm dark:bg-zinc-700 dark:text-white"
              : "text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-white"
          }`}
        >
          {label}
        </button>
      ))}
    </div>
  );
}

const ROW =
  "w-full flex items-center gap-2 rounded-lg p-2 text-start transition-colors hover:bg-zinc-100 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-emerald-500 dark:hover:bg-zinc-700/40";

const indent = (depth: number) => ({
  paddingInlineStart: `${0.5 + Math.min(depth, 6) * 1}rem`,
});

function PlaylistRow({
  playlist,
  depth,
  path,
  tick,
  total,
  onToggle,
}: {
  playlist: Playlist;
  depth: number;
  /** Its folders, in a list that does not show them. */
  path: string;
  tick: PlaylistTick;
  total: number | null;
  onToggle: () => void;
}) {
  const color = resolvePlaylistColor(playlist.color_id);
  return (
    <button
      type="button"
      data-picker-stop
      role="checkbox"
      aria-checked={
        tick.state === "all" ? true : tick.state === "some" ? "mixed" : false
      }
      aria-disabled={tick.settled || undefined}
      onClick={onToggle}
      style={indent(depth)}
      className={ROW}
    >
      <div
        className={`w-7 h-7 rounded-md flex items-center justify-center shrink-0 ${color.tileBg} ${color.tileText}`}
      >
        <PlaylistIcon iconId={playlist.icon_id} size={14} />
      </div>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-medium text-zinc-800 dark:text-zinc-200">
          {playlist.name}
        </span>
        {path && (
          <span className="block truncate text-[11px] text-zinc-500 dark:text-zinc-400">
            {path}
          </span>
        )}
      </span>
      {tick.state === "some" && (
        <span className="shrink-0 text-[11px] tabular-nums text-zinc-500 dark:text-zinc-400">
          {tick.held}/{total}
        </span>
      )}
      <span
        aria-hidden="true"
        className={`flex h-4.5 w-4.5 shrink-0 items-center justify-center rounded border transition-colors ${
          tick.state === "none"
            ? "border-zinc-300 dark:border-zinc-600"
            : tick.settled
              ? "border-transparent bg-zinc-300 text-white dark:bg-zinc-600"
              : "border-transparent bg-emerald-500 text-white"
        }`}
      >
        {tick.state === "all" && <Check size={12} strokeWidth={3} />}
        {tick.state === "some" && <Minus size={12} strokeWidth={3} />}
      </span>
    </button>
  );
}

function FolderRow({
  node,
  depth,
  holds,
  onToggle,
}: {
  node: FolderNode<Playlist>;
  depth: number;
  /** A playlist inside holds some of the tracks, and the fold hides it. */
  holds: boolean;
  onToggle: () => void;
}) {
  const { t } = useTranslation();
  const expanded = !node.folder.is_collapsed;
  return (
    <button
      type="button"
      data-picker-stop
      aria-expanded={expanded}
      onClick={onToggle}
      style={indent(depth)}
      className={ROW}
    >
      <ChevronRight
        size={14}
        aria-hidden="true"
        className={`shrink-0 text-zinc-400 transition-transform ${
          expanded ? "rotate-90" : "rtl:rotate-180"
        }`}
      />
      <Folder size={16} aria-hidden="true" className="shrink-0 text-zinc-400" />
      <span className="min-w-0 flex-1 truncate text-sm font-semibold text-zinc-700 dark:text-zinc-300">
        {node.folder.name}
      </span>
      {holds && (
        <>
          <span className="sr-only">{t("playlistPicker.holds")}</span>
          <span
            title={t("playlistPicker.holds")}
            className="h-2 w-2 shrink-0 rounded-full bg-emerald-500"
          />
        </>
      )}
      <span className="shrink-0 text-xs tabular-nums text-zinc-500 dark:text-zinc-400">
        {node.total}
      </span>
    </button>
  );
}
