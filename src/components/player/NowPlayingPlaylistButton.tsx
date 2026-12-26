import { ListPlus } from "lucide-react";
import { useAddPlayingToPlaylist } from "../../hooks/useAddPlayingToPlaylist";

/**
 * "Add to playlist" for what is playing, beside the heart. In a window too
 * narrow for it the "⋯" menu has it instead (`MoreActionsMenu`): the width
 * where they swap is written in both, `min-[1100px]`.
 *
 * What cannot go in a playlist greys it out and says why, rather than
 * making it vanish: it is `aria-disabled` and not `disabled`, so the reason
 * reaches the keyboard and a screen reader too.
 */
export function NowPlayingPlaylistButton() {
  const add = useAddPlayingToPlaylist();
  if (!add) return null;
  return (
    <button
      type="button"
      onClick={(e) => add.toggle(e.currentTarget)}
      aria-label={add.label}
      title={add.label}
      aria-disabled={add.refused || undefined}
      aria-haspopup="dialog"
      aria-expanded={add.isOpen}
      className={`hidden min-[1100px]:block p-2 rounded-full transition-colors shrink-0 ${
        add.refused
          ? "text-zinc-300 dark:text-zinc-600 opacity-50 cursor-not-allowed"
          : add.isOpen
            ? "text-emerald-500"
            : "text-zinc-300 dark:text-zinc-600 hover:text-emerald-500"
      }`}
    >
      <ListPlus size={18} aria-hidden="true" />
    </button>
  );
}
