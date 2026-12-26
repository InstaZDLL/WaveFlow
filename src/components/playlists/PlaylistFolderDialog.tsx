import { useId, useState, type FormEvent } from "react";
import { useTranslation } from "react-i18next";
import { useModalA11y } from "../../hooks/useModalA11y";
import { usePlaylistFolders } from "../../hooks/usePlaylistFolders";
import { parentFolder } from "../../lib/playlistFolders";
import type { PlaylistFolder } from "../../lib/tauri/playlistFolders";
import {
  AnimatedModalContent,
  AnimatedModalShell,
} from "../common/AnimatedModalShell";

export type FolderDialogRequest =
  | {
      mode: "create";
      /** Where the folder goes, `null` for the top level. */
      parentId: number | null;
      /** Run once it exists: the playlist "Move to › New folder" was asked
       *  for goes in. */
      then?: (folderId: number) => Promise<unknown>;
    }
  | { mode: "rename" | "delete"; folder: PlaylistFolder };

interface PlaylistFolderDialogProps {
  isOpen: boolean;
  request: FolderDialogRequest;
  onClose: () => void;
}

/**
 * Names a new folder, renames one, or asks before deleting one. The last
 * says what becomes of the content, which is never deleted with it.
 */
export function PlaylistFolderDialog({
  isOpen,
  request,
  onClose,
}: PlaylistFolderDialogProps) {
  const { t } = useTranslation();
  const { folders, createFolder, renameFolder, deleteFolder } =
    usePlaylistFolders();
  const dialogRef = useModalA11y<HTMLDivElement>(isOpen, onClose);
  const titleId = useId();
  const inputId = useId();
  const [name, setName] = useState(
    request.mode === "rename" ? request.folder.name : "",
  );
  const [busy, setBusy] = useState(false);

  const deleting = request.mode === "delete";
  const parent = deleting ? parentFolder(folders, request.folder.id) : null;
  const canSubmit = !busy && (deleting || name.trim().length > 0);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!canSubmit) return;
    setBusy(true);
    try {
      if (request.mode === "create") {
        const id = await createFolder(name.trim(), request.parentId);
        // The folder is there now: what fails from here is announced, and
        // the dialog closes, since asking again would make a second one.
        await request.then?.(id).catch((err: unknown) => {
          console.error("[PlaylistFolderDialog] filing failed", err);
        });
      } else if (request.mode === "rename") {
        await renameFolder(request.folder.id, name.trim());
      } else {
        await deleteFolder(request.folder.id);
      }
      onClose();
    } catch (err) {
      // The toast says it; the dialog stays, with the name typed.
      console.error("[PlaylistFolderDialog] change failed", err);
      setBusy(false);
    }
  };

  return (
    <AnimatedModalShell isOpen={isOpen} onBackdropClick={onClose}>
      <AnimatedModalContent
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="relative w-full max-w-sm rounded-3xl border border-zinc-200 bg-white p-6 shadow-2xl dark:border-zinc-800 dark:bg-surface-dark-elevated"
      >
        <form onSubmit={(e) => void submit(e)}>
          <h2
            id={titleId}
            className="text-lg font-bold text-zinc-900 dark:text-white mb-4 wrap-break-word"
          >
            {request.mode === "create"
              ? t("playlistFolders.new")
              : request.mode === "rename"
                ? t("playlistFolders.renameTitle")
                : t("playlistFolders.deleteTitle", {
                    name: request.folder.name,
                  })}
          </h2>
          {deleting ? (
            <p className="mb-6 text-sm text-zinc-600 dark:text-zinc-300 wrap-break-word">
              {parent
                ? t("playlistFolders.deleteKeepsIn", { name: parent.name })
                : t("playlistFolders.deleteKeeps")}
            </p>
          ) : (
            <div className="mb-6">
              <label
                htmlFor={inputId}
                className="block text-[10px] font-bold tracking-widest text-zinc-500 uppercase mb-2"
              >
                {t("playlistFolders.nameLabel")}
              </label>
              <input
                id={inputId}
                type="text"
                value={name}
                onChange={(e) => setName(e.target.value)}
                autoFocus
                dir="auto"
                maxLength={200}
                className="w-full px-4 py-3 rounded-xl bg-zinc-50 dark:bg-zinc-800/50 border border-zinc-200 dark:border-zinc-700 text-zinc-900 dark:text-white focus:outline-none focus:ring-2 focus:ring-emerald-500 focus:border-transparent transition-colors"
              />
            </div>
          )}
          <div className="flex items-center justify-end gap-3">
            <button
              type="button"
              onClick={onClose}
              className="px-4 py-2 rounded-xl text-sm font-medium text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200 transition-colors"
            >
              {t("common.cancel")}
            </button>
            <button
              type="submit"
              disabled={!canSubmit}
              className={`px-5 py-2 rounded-xl text-sm font-semibold text-white transition-colors disabled:opacity-50 disabled:cursor-not-allowed ${
                deleting
                  ? "bg-red-500 hover:bg-red-400"
                  : "bg-emerald-500 hover:bg-emerald-400"
              }`}
            >
              {request.mode === "create"
                ? t("playlistFolders.create")
                : request.mode === "rename"
                  ? t("common.save")
                  : t("playlistFolders.delete")}
            </button>
          </div>
        </form>
      </AnimatedModalContent>
    </AnimatedModalShell>
  );
}
