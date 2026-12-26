import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { Check, Folder, FolderInput, FolderPlus, FolderX } from "lucide-react";
import {
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuSub,
} from "../common/ContextMenu";
import { usePlaylistFolders } from "../../hooks/usePlaylistFolders";
import {
  buildFolderTree,
  folderBranch,
  type FolderNode,
} from "../../lib/playlistFolders";

interface MoveToFolderSubProps {
  /** Where the entry is now: marked, and nothing to choose. */
  current: number | null;
  /** The folder being moved, for a folder: neither it nor what it holds is
   *  a place it can go. */
  moving?: number;
  onMove: (folderId: number | null) => void;
  /** "New folder…": the caller opens the dialog, then moves the entry in. */
  onNewFolder: () => void;
}

/**
 * "Move to", in the menu of a playlist and of a folder: every folder, the
 * tree shown by its indentation, the top level first.
 */
export function MoveToFolderSub({
  current,
  moving,
  onMove,
  onNewFolder,
}: MoveToFolderSubProps) {
  const { t } = useTranslation();
  const { folders, collator } = usePlaylistFolders();
  const rows = useMemo(() => {
    const out: FolderNode<never>[] = [];
    const walk = (nodes: FolderNode<never>[]) => {
      for (const node of nodes) {
        out.push(node);
        walk(node.folders);
      }
    };
    walk(buildFolderTree<never>(folders, [], () => null, collator).folders);
    return out;
  }, [folders, collator]);
  const blocked = useMemo(
    () => (moving == null ? new Set<number>() : folderBranch(folders, moving)),
    [folders, moving],
  );
  const here = <Check size={16} aria-hidden="true" />;

  return (
    <ContextMenuSub
      icon={<FolderInput size={16} aria-hidden="true" />}
      label={t("playlistFolders.moveTo")}
      width={248}
    >
      <ContextMenuItem
        icon={<FolderPlus size={16} aria-hidden="true" />}
        label={t("playlistFolders.newEllipsis")}
        onSelect={onNewFolder}
      />
      {/* Offered only once there is somewhere to come out of. */}
      {(rows.length > 0 || current != null) && (
        <>
          <ContextMenuSeparator />
          <div className="max-h-72 overflow-y-auto">
            <ContextMenuItem
              icon={
                current == null ? (
                  here
                ) : (
                  <FolderX size={16} aria-hidden="true" />
                )
              }
              label={t("playlistFolders.topLevel")}
              disabled={current == null}
              onSelect={() => onMove(null)}
            />
            {rows.map(({ folder, depth }) => (
              <div
                key={folder.id}
                style={{
                  paddingInlineStart: `${Math.min(depth, 6) * 0.75}rem`,
                }}
              >
                <ContextMenuItem
                  icon={
                    current === folder.id ? (
                      here
                    ) : (
                      <Folder size={16} aria-hidden="true" />
                    )
                  }
                  label={folder.name}
                  disabled={current === folder.id || blocked.has(folder.id)}
                  onSelect={() => onMove(folder.id)}
                />
              </div>
            ))}
          </div>
        </>
      )}
    </ContextMenuSub>
  );
}
