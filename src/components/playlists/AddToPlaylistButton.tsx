import { Plus } from "lucide-react";
import { useTranslation } from "react-i18next";
import { usePlaylistPicker } from "../../hooks/usePlaylistPicker";
import type { AddToPlaylistTarget } from "../../lib/tauri/playlist";

interface AddToPlaylistButtonProps {
  target: AddToPlaylistTarget;
  /** Its name, which the window says it is adding. */
  label: string;
  /** The button's own look, which differs with what it stands on; `open`
   *  while its window is up, when it must stay visible off the pointer. */
  className: (open: boolean) => string;
}

/** The "+" of a track row, an album, an artist or a folder. */
export function AddToPlaylistButton({
  target,
  label,
  className,
}: AddToPlaylistButtonProps) {
  const { t } = useTranslation();
  const picker = usePlaylistPicker();
  const open = picker.isOpenFor(target);
  return (
    <button
      type="button"
      data-add-to-playlist-trigger
      onClick={(e) => {
        e.stopPropagation();
        picker.toggle(target, e.currentTarget, label);
      }}
      aria-label={t("trackActions.addToPlaylist")}
      aria-haspopup="dialog"
      aria-expanded={open}
      className={className(open)}
    >
      <Plus size={16} />
    </button>
  );
}
