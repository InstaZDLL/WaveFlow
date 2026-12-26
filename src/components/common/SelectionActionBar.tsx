import { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { Play, ListPlus, ListEnd, Plus, Trash2, X } from "lucide-react";
import {
  playerAddToQueue,
  playerPlayNext,
  playerPlayTracks,
} from "../../lib/tauri/player";
import type { AddToPlaylistTarget } from "../../lib/tauri/playlist";
import { usePlaylist } from "../../hooks/usePlaylist";
import { Tooltip } from "./Tooltip";
import { usePlaylistPicker } from "../../hooks/usePlaylistPicker";
import { useAnyModalOpen } from "../../hooks/useModalA11y";

export type SelectionContext =
  | { type: "playlist"; playlistId: number }
  | { type: "album"; albumId: number }
  | null;

interface SelectionActionBarProps {
  trackIds: number[];
  context?: SelectionContext;
  onClear: () => void;
  /** Optional: parent can refresh its track list after a remove. */
  onAfterRemoveFromPlaylist?: (removedIds: number[]) => void;
}

export function SelectionActionBar({
  trackIds,
  context,
  onClear,
  onAfterRemoveFromPlaylist,
}: SelectionActionBarProps) {
  const { t } = useTranslation();
  const { removeTracksFromPlaylist } = usePlaylist();
  const picker = usePlaylistPicker();
  const target: AddToPlaylistTarget = { kind: "tracks", ids: trackIds };
  const isAddOpen = picker.isOpenFor(target);
  // Escape belongs to an open dialog (the playlist window included), not to the
  // selection behind it.
  const anyModalOpen = useAnyModalOpen();

  const count = trackIds.length;

  useEffect(() => {
    if (count === 0 || anyModalOpen) return;
    const handleKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClear();
    };
    document.addEventListener("keydown", handleKey);
    return () => document.removeEventListener("keydown", handleKey);
  }, [count, onClear, anyModalOpen]);

  const handlePlay = () => {
    playerPlayTracks("manual", null, trackIds, 0).catch((err) =>
      console.error("[SelectionActionBar] play failed", err),
    );
  };

  const handleAddToQueue = () => {
    playerAddToQueue(trackIds).catch((err) =>
      console.error("[SelectionActionBar] add to queue failed", err),
    );
  };

  const handlePlayNext = () => {
    playerPlayNext(trackIds).catch((err) =>
      console.error("[SelectionActionBar] play next failed", err),
    );
  };

  const handleRemoveFromPlaylist = async () => {
    if (context?.type !== "playlist") return;
    const playlistId = context.playlistId;
    const ids = [...trackIds];
    try {
      await removeTracksFromPlaylist(playlistId, ids);
      onAfterRemoveFromPlaylist?.(ids);
      onClear();
    } catch (err) {
      console.error("[SelectionActionBar] remove from playlist failed", err);
    }
  };

  // Only show the toolbar once the user has explicitly selected
  // *multiple* tracks. A single-track click is ambiguous (often the
  // user is just trying to play it) — showing the bar then feels like
  // an intrusive popup.
  if (count < 2) return null;
  return (
    <div
      role="toolbar"
      aria-label={t("selection.toolbarLabel")}
      className="fixed bottom-36 left-1/2 -translate-x-1/2 z-40 flex items-center gap-2 rounded-full border border-zinc-200 bg-white/95 backdrop-blur px-3 py-2 shadow-2xl dark:border-zinc-700 dark:bg-zinc-900/95"
    >
      <span className="px-2 text-sm font-semibold text-zinc-700 dark:text-zinc-200 tabular-nums">
        {t("selection.count", { count })}
      </span>

      <div
        className="h-5 w-px bg-zinc-200 dark:bg-zinc-700"
        aria-hidden="true"
      />

      <Tooltip label={t("selection.play")}>
        <button
          type="button"
          onClick={handlePlay}
          aria-label={t("selection.play")}
          className="p-2 rounded-full text-zinc-600 hover:text-emerald-600 hover:bg-emerald-50 dark:text-zinc-300 dark:hover:text-emerald-400 dark:hover:bg-emerald-500/10 transition-colors"
        >
          <Play size={16} className="fill-current" />
        </button>
      </Tooltip>

      <Tooltip label={t("selection.addToQueue")}>
        <button
          type="button"
          onClick={handleAddToQueue}
          aria-label={t("selection.addToQueue")}
          className="p-2 rounded-full text-zinc-600 hover:text-zinc-900 hover:bg-zinc-100 dark:text-zinc-300 dark:hover:text-white dark:hover:bg-zinc-800 transition-colors"
        >
          <ListPlus size={16} />
        </button>
      </Tooltip>

      <Tooltip label={t("selection.playNext")}>
        <button
          type="button"
          onClick={handlePlayNext}
          aria-label={t("selection.playNext")}
          className="p-2 rounded-full text-zinc-600 hover:text-zinc-900 hover:bg-zinc-100 dark:text-zinc-300 dark:hover:text-white dark:hover:bg-zinc-800 transition-colors"
        >
          <ListEnd size={16} />
        </button>
      </Tooltip>

      <Tooltip label={t("selection.addToPlaylist")}>
        <button
          type="button"
          onClick={(e) =>
            picker.toggle(
              target,
              e.currentTarget,
              t("selection.count", { count }),
            )
          }
          aria-haspopup="dialog"
          aria-expanded={isAddOpen}
          aria-label={t("selection.addToPlaylist")}
          className={`p-2 rounded-full transition-colors ${
            isAddOpen
              ? "bg-emerald-500 text-white"
              : "text-zinc-600 hover:text-zinc-900 hover:bg-zinc-100 dark:text-zinc-300 dark:hover:text-white dark:hover:bg-zinc-800"
          }`}
        >
          <Plus size={16} />
        </button>
      </Tooltip>

      {context?.type === "playlist" && (
        <Tooltip label={t("selection.removeFromPlaylist")}>
          <button
            type="button"
            onClick={handleRemoveFromPlaylist}
            aria-label={t("selection.removeFromPlaylist")}
            className="p-2 rounded-full text-red-500 hover:text-red-600 hover:bg-red-50 dark:hover:bg-red-500/10 transition-colors"
          >
            <Trash2 size={16} />
          </button>
        </Tooltip>
      )}

      <div
        className="h-5 w-px bg-zinc-200 dark:bg-zinc-700"
        aria-hidden="true"
      />

      <Tooltip label={t("selection.clear")}>
        <button
          type="button"
          onClick={onClear}
          aria-label={t("selection.clear")}
          className="p-2 rounded-full text-zinc-500 hover:text-zinc-900 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:text-white dark:hover:bg-zinc-800 transition-colors"
        >
          <X size={16} />
        </button>
      </Tooltip>
    </div>
  );
}
