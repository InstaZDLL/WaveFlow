import {
  useCallback,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { useTranslation } from "react-i18next";
import { FolderPlus, Pencil, Trash2 } from "lucide-react";
import {
  ContextMenu,
  ContextMenuItem,
  ContextMenuSeparator,
  type ContextMenuPoint,
} from "../components/common/ContextMenu";
import { MoveToFolderSub } from "../components/playlists/MoveToFolderSub";
import { isContextMenuKey, menuAnchorForElement } from "../lib/contextMenuKeys";
import { parentFolder } from "../lib/playlistFolders";
import type { PlaylistFolder } from "../lib/tauri/playlistFolders";
import { usePlaylistFolderDialog } from "./usePlaylistFolderDialog";
import { usePlaylistFolders } from "./usePlaylistFolders";
import { useProfile } from "./useProfile";

/**
 * Right-click menu of a folder of playlists, shared by the sidebar rows and
 * the library's cards, with the dialogs it opens. `create` opens the one
 * that makes a folder, for the buttons beside the lists.
 */
export function usePlaylistFolderMenu() {
  const { t } = useTranslation();
  const { folders, moveFolder } = usePlaylistFolders();
  const dialog = usePlaylistFolderDialog();
  const openDialog = dialog.open;
  const renderDialog = dialog.render;
  const [state, setState] = useState<{
    point: ContextMenuPoint;
    folder: PlaylistFolder;
  } | null>(null);
  // Its folder is one profile's: a switch closes it, as it does the dialog.
  const profileId = useProfile().activeProfile?.id ?? null;
  const [shownFor, setShownFor] = useState(profileId);
  if (shownFor !== profileId) {
    setShownFor(profileId);
    setState(null);
  }
  const close = useCallback(() => setState(null), []);

  const open = useCallback((event: ReactMouseEvent, folder: PlaylistFolder) => {
    event.preventDefault();
    event.stopPropagation();
    setState({ point: { x: event.clientX, y: event.clientY }, folder });
  }, []);

  /** The Menu key and Shift+F10, as on every other row; `true` when it
   *  handled the event. */
  const openFromKeyboard = useCallback(
    (event: ReactKeyboardEvent, folder: PlaylistFolder): boolean => {
      if (!isContextMenuKey(event)) return false;
      event.preventDefault();
      event.stopPropagation();
      setState({
        point: menuAnchorForElement(event.currentTarget as HTMLElement),
        folder,
      });
      return true;
    },
    [],
  );

  const create = useCallback(
    (parentId: number | null) => openDialog({ mode: "create", parentId }),
    [openDialog],
  );

  const render = useCallback(() => {
    const menu = (() => {
      if (!state) return null;
      const { folder, point } = state;
      const act = (run: () => void) => () => {
        close();
        run();
      };
      // Where it stands on screen, which for a broken parent is the top.
      const parentId = parentFolder(folders, folder.id)?.id ?? null;
      const move = (to: number | null) => moveFolder(folder.id, to);
      return (
        <ContextMenu point={point} onClose={close}>
          <ContextMenuItem
            icon={<Pencil size={16} aria-hidden="true" />}
            label={t("playlistFolders.rename")}
            onSelect={act(() => openDialog({ mode: "rename", folder }))}
          />
          <ContextMenuItem
            icon={<FolderPlus size={16} aria-hidden="true" />}
            label={t("playlistFolders.newInside")}
            onSelect={act(() => create(folder.id))}
          />
          <MoveToFolderSub
            current={parentId}
            moving={folder.id}
            onMove={(to) =>
              act(() => {
                move(to).catch((err: unknown) =>
                  console.error("[usePlaylistFolderMenu] move failed", err),
                );
              })()
            }
            onNewFolder={act(() =>
              openDialog({ mode: "create", parentId, then: move }),
            )}
          />
          <ContextMenuSeparator />
          <ContextMenuItem
            icon={<Trash2 size={16} aria-hidden="true" />}
            label={t("playlistFolders.deleteEllipsis")}
            danger
            onSelect={act(() => openDialog({ mode: "delete", folder }))}
          />
        </ContextMenu>
      );
    })();
    return (
      <>
        {menu}
        {renderDialog()}
      </>
    );
  }, [state, close, folders, moveFolder, create, openDialog, renderDialog, t]);

  return { open, openFromKeyboard, create, render };
}
