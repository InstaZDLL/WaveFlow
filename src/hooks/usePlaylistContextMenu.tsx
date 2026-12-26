import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { useTranslation } from "react-i18next";
import {
  FileDown,
  FolderOpen,
  ListEnd,
  ListPlus,
  Pencil,
  Pin,
  PinOff,
  Play,
  Shuffle,
  Trash2,
} from "lucide-react";
import {
  ContextMenu,
  ContextMenuItem,
  ContextMenuSeparator,
  type ContextMenuPoint,
} from "../components/common/ContextMenu";
import { isContextMenuKey, menuAnchorForElement } from "../lib/contextMenuKeys";
import { CreatePlaylistModal } from "../components/common/CreatePlaylistModal";
import { pickSaveFile } from "../lib/tauri/dialog";
import {
  getPlaylist,
  listPlaylistTracks,
  type Playlist,
} from "../lib/tauri/playlist";
import {
  playerAddToQueue,
  playerPlayNext,
  playerPlayTracks,
} from "../lib/tauri/player";
import {
  exportDialogTitle,
  exportPlaylistAsShown,
  readPlaylistSortMode,
} from "../lib/playlistOrder";
import { MoveToFolderSub } from "../components/playlists/MoveToFolderSub";
import { usePlaylist } from "./usePlaylist";
import { usePlaylistFolderDialog } from "./usePlaylistFolderDialog";
import { usePlaylistFolders } from "./usePlaylistFolders";
import { useProfile } from "./useProfile";
import { toggleSidebarPin, useSidebarPins } from "./useSidebarPins";
import { usePlayer } from "./usePlayer";
import { listLikedTrackIds } from "../lib/tauri/track";
import { listRecentPlays } from "../lib/tauri/browse";

/** The entry the menu acts on. The lists that open it hold a
 *  `LibraryPlaylistRow`, whose `id` is text and may be a server id; the
 *  sidebar's two pinned rows are not playlists at all. */
export interface ContextPlaylist {
  /** Local rowid as text, the server's identifier, or unused for the
   *  pinned rows, which are queries rather than stored playlists. */
  id: string;
  name: string;
  /** A server playlist has no local rowid, so it gets the short menu. */
  isRemote: boolean;
  /** Liked tracks / Recently played: a query, not a row. It can be
   *  played and queued, and nothing else — there is no row to rename,
   *  export or delete. */
  virtual?: "liked" | "recent";
  /** The folder it is filed in, `null` at the top level. Unread for the
   *  pinned rows, which are filed nowhere. */
  folderId?: number | null;
}

/** How many tracks a "play recently played" gathers.
 *
 *  `list_recent_plays` is already one row per track — it groups
 *  `play_event` by track, takes `MAX(played_at)` and orders by it — so
 *  this is a count of distinct tracks, not of plays, and the caller has
 *  nothing to collapse. The raw log with its repeats is a different
 *  command, `list_play_history`, which is what the Recently played view
 *  itself renders. */
const RECENT_LIMIT = 300;

interface UsePlaylistContextMenuArgs {
  /** Called after a delete, so the caller can leave the page it was on. */
  onAfterDelete?: (playlistId: number) => void;
  /** Navigate to a server playlist. It is the only thing this menu can
   *  offer one — see the note on the remote branch below. */
  onOpenRemote?: (remotePlaylistId: string) => void;
}

/**
 * Right-click menu for a playlist, shared by the sidebar rows and the
 * library's cards.
 *
 * Every playlist action lived only as an icon button in the playlist's
 * own header, so reaching any of them meant opening the playlist first.
 * Right-clicking one did nothing: inert in a release build, and in a dev
 * build the webview's own menu came through instead (#737).
 *
 * A server playlist gets two items, Open and "Move to". Every other action
 * here takes a local rowid it does not have, and its playback runs through
 * the view's own remote path rather than `player_play_tracks`. Offering the
 * same list greyed out would be a menu where hardly anything can be chosen,
 * so it offers what does work and leads to where the rest already live.
 */
export function usePlaylistContextMenu({
  onAfterDelete,
  onOpenRemote,
}: UsePlaylistContextMenuArgs = {}) {
  const { t } = useTranslation();
  const { deletePlaylist, updatePlaylist, refresh } = usePlaylist();
  const { isShuffled, toggleShuffle } = usePlayer();
  const { isPinned } = useSidebarPins();
  const { movePlaylist } = usePlaylistFolders();
  const folderDialog = usePlaylistFolderDialog();
  const openFolderDialog = folderDialog.open;
  const renderFolderDialog = folderDialog.render;
  const [state, setState] = useState<{
    point: ContextMenuPoint;
    playlist: ContextPlaylist;
  } | null>(null);
  /** The playlist being edited, once its full row has been fetched —
   *  the menu only carries the summary the lists render. */
  const [editing, setEditing] = useState<Playlist | null>(null);
  /** Rises on every fetch and on every close, so a slow response that
   *  lands after the modal was dismissed cannot reopen it. */
  const editLoadRef = useRef(0);
  const closeEditing = useCallback(() => {
    editLoadRef.current += 1;
    setEditing(null);
  }, []);
  /** Delete is two-step. Cleared whenever the menu closes, so the next
   *  one never opens already armed. */
  const [confirmDelete, setConfirmDelete] = useState(false);
  // Both name a playlist by a number that is another one's in the next
  // profile: a switch closes them.
  const profileId = useProfile().activeProfile?.id ?? null;
  const [shownFor, setShownFor] = useState(profileId);
  if (shownFor !== profileId) {
    setShownFor(profileId);
    setState(null);
    setEditing(null);
    setConfirmDelete(false);
  }
  // A row still being fetched for the editor does not open it either.
  useEffect(
    () => () => {
      editLoadRef.current += 1;
    },
    [profileId],
  );

  const open = useCallback(
    (event: ReactMouseEvent, playlist: ContextPlaylist) => {
      event.preventDefault();
      event.stopPropagation();
      setState({ point: { x: event.clientX, y: event.clientY }, playlist });
    },
    [],
  );

  /** Keyboard counterpart: the Menu key or Shift+F10 on a focused row,
   *  anchored to the row since there is no pointer to place it at.
   *  Returns `true` when it handled the event, so the row's `onKeyDown`
   *  early-returns rather than re-deriving the condition. */
  const openFromKeyboard = useCallback(
    (event: ReactKeyboardEvent, playlist: ContextPlaylist): boolean => {
      if (!isContextMenuKey(event)) return false;
      event.preventDefault();
      event.stopPropagation();
      setState({
        point: menuAnchorForElement(event.currentTarget as HTMLElement),
        playlist,
      });
      return true;
    },
    [],
  );

  const close = useCallback(() => {
    setState(null);
    setConfirmDelete(false);
  }, []);

  const render = useCallback(() => {
    const menu = (() => {
      if (!state) return null;
      const { playlist } = state;
      const localId =
        playlist.isRemote || playlist.virtual ? null : Number(playlist.id);
      const act = (run: () => void) => () => {
        run();
        close();
      };

      // The sidebar's pinned rows. They carry the playable half of the
      // menu and stop there: a query has no row behind it to rename,
      // export or delete.
      if (playlist.virtual) {
        const kind = playlist.virtual;
        const ids = async () => {
          if (kind === "liked") return listLikedTrackIds();
          const plays = await listRecentPlays(null, RECENT_LIMIT);
          return plays.map((play) => play.track_id);
        };
        const withVirtual =
          (use: (trackIds: number[]) => Promise<void>) => () => {
            ids()
              .then((list) => (list.length === 0 ? undefined : use(list)))
              .catch((err: unknown) =>
                console.error("[usePlaylistContextMenu] queue failed", err),
              );
          };
        return (
          <ContextMenu point={state.point} onClose={close}>
            <ContextMenuItem
              icon={<Play size={16} aria-hidden="true" />}
              label={t("playlistView.actions.play")}
              onSelect={act(
                withVirtual((list) =>
                  playerPlayTracks(
                    kind === "liked" ? "liked" : "manual",
                    null,
                    list,
                    0,
                  ),
                ),
              )}
            />
            <ContextMenuItem
              icon={<Shuffle size={16} aria-hidden="true" />}
              label={t("playlistView.actions.shuffle")}
              onSelect={act(
                withVirtual(async (list) => {
                  await playerPlayTracks(
                    kind === "liked" ? "liked" : "manual",
                    null,
                    list,
                    0,
                  );
                  if (!isShuffled) await toggleShuffle();
                }),
              )}
            />
            <ContextMenuItem
              icon={<ListEnd size={16} aria-hidden="true" />}
              label={t("trackActions.playNext")}
              onSelect={act(withVirtual(playerPlayNext))}
            />
            <ContextMenuItem
              icon={<ListPlus size={16} aria-hidden="true" />}
              label={t("trackActions.addToQueue")}
              onSelect={act(withVirtual(playerAddToQueue))}
            />
          </ContextMenu>
        );
      }

      // Filing one is this device's own business, so a server playlist can
      // be moved like any other.
      const move = (folderId: number | null) =>
        movePlaylist(
          localId == null
            ? { source: "remote", id: playlist.id }
            : { source: "local", id: localId },
          folderId,
        );
      const moveTo = (
        <MoveToFolderSub
          current={playlist.folderId ?? null}
          onMove={(folderId) =>
            act(() => {
              move(folderId).catch((err: unknown) =>
                console.error("[usePlaylistContextMenu] move failed", err),
              );
            })()
          }
          onNewFolder={act(() =>
            openFolderDialog({
              mode: "create",
              parentId: playlist.folderId ?? null,
              then: move,
            }),
          )}
        />
      );

      // Everything past here needs a local rowid, so the remote case is
      // its own short menu rather than the same one with every item
      // switched off.
      if (localId == null) {
        return (
          <ContextMenu point={state.point} onClose={close}>
            <ContextMenuItem
              icon={<FolderOpen size={16} aria-hidden="true" />}
              label={t("common.open")}
              onSelect={act(() => onOpenRemote?.(playlist.id))}
            />
            {moveTo}
          </ContextMenu>
        );
      }

      const withTracks = (use: (ids: number[]) => Promise<void>) => () => {
        listPlaylistTracks(localId)
          .then((tracks) => {
            const ids = tracks.map((track) => track.id);
            if (ids.length === 0) return;
            return use(ids);
          })
          .catch((err: unknown) =>
            console.error("[usePlaylistContextMenu] queue failed", err),
          );
      };

      return (
        <ContextMenu point={state.point} onClose={close}>
          <ContextMenuItem
            icon={<Play size={16} aria-hidden="true" />}
            label={t("playlistView.actions.play")}
            onSelect={act(
              withTracks((ids) =>
                playerPlayTracks("playlist", localId, ids, 0),
              ),
            )}
          />
          {/* Only turns shuffle on. `player_toggle_shuffle` really
              toggles, so firing it unconditionally would switch it OFF
              for anyone who already had it on. */}
          <ContextMenuItem
            icon={<Shuffle size={16} aria-hidden="true" />}
            label={t("playlistView.actions.shuffle")}
            onSelect={act(
              withTracks(async (ids) => {
                await playerPlayTracks("playlist", localId, ids, 0);
                if (!isShuffled) await toggleShuffle();
              }),
            )}
          />
          <ContextMenuItem
            icon={<ListEnd size={16} aria-hidden="true" />}
            label={t("trackActions.playNext")}
            onSelect={act(withTracks(playerPlayNext))}
          />
          <ContextMenuItem
            icon={<ListPlus size={16} aria-hidden="true" />}
            label={t("trackActions.addToQueue")}
            onSelect={act(withTracks(playerAddToQueue))}
          />
          <ContextMenuSeparator />
          <ContextMenuItem
            icon={
              isPinned("playlist", localId) ? (
                <PinOff size={16} aria-hidden="true" />
              ) : (
                <Pin size={16} aria-hidden="true" />
              )
            }
            label={
              isPinned("playlist", localId)
                ? t("sidebar.pins.unpin")
                : t("sidebar.pins.pin")
            }
            onSelect={act(() => {
              toggleSidebarPin(
                "playlist",
                localId,
                !isPinned("playlist", localId),
              ).catch((err: unknown) =>
                console.error("[usePlaylistContextMenu] pin failed", err),
              );
            })}
          />
          {moveTo}
          <ContextMenuItem
            icon={<Pencil size={16} aria-hidden="true" />}
            label={t("playlistView.actions.edit")}
            onSelect={act(() => {
              const load = ++editLoadRef.current;
              getPlaylist(localId)
                .then((row) => {
                  if (load === editLoadRef.current) setEditing(row);
                })
                .catch((err: unknown) =>
                  console.error(
                    "[usePlaylistContextMenu] load for edit failed",
                    err,
                  ),
                );
            })}
          />
          <ContextMenuItem
            icon={<FileDown size={16} aria-hidden="true" />}
            label={t("playlistView.actions.exportM3u")}
            onSelect={act(() => {
              // Its page is not open: the order it would show is the one
              // remembered for it, and the one the dialog names.
              const exportShown = async () => {
                const mode = await readPlaylistSortMode(localId);
                const dest = await pickSaveFile(
                  `${playlist.name}.m3u8`,
                  ["m3u8", "m3u"],
                  exportDialogTitle(mode, t),
                );
                if (dest) await exportPlaylistAsShown(localId, mode, dest);
              };
              exportShown().catch((err: unknown) =>
                console.error("[usePlaylistContextMenu] export failed", err),
              );
            })}
          />
          <ContextMenuSeparator />
          {/* Asks twice, the same way the header's button does — and
              reusing its second label. Deleting a playlist cannot be
              undone, and this item sits directly under Export, so a
              single click here is one slip away from losing one. The
              first click only arms it, leaving the menu open. */}
          <ContextMenuItem
            icon={<Trash2 size={16} aria-hidden="true" />}
            label={
              confirmDelete
                ? t("playlistView.actions.deleteConfirm")
                : t("playlistView.actions.delete")
            }
            danger
            onSelect={() => {
              if (!confirmDelete) {
                setConfirmDelete(true);
                return;
              }
              deletePlaylist(localId)
                .then(() => onAfterDelete?.(localId))
                .catch((err: unknown) =>
                  console.error("[usePlaylistContextMenu] delete failed", err),
                );
              close();
            }}
          />
        </ContextMenu>
      );
    })();

    return (
      <>
        {menu}
        {renderFolderDialog()}
        {/* Mounted beside the menu rather than by each caller, so the
            sidebar and the grid cannot drift apart on what Edit opens. */}
        {editing && (
          <CreatePlaylistModal
            isOpen
            existing={editing}
            onClose={closeEditing}
            onCreate={async (data) => {
              await updatePlaylist(editing.id, {
                name: data.name,
                description: data.description,
                color_id: data.colorId,
                color_mode: data.colorMode,
                icon_id: data.iconId,
              });
              closeEditing();
            }}
            onCoverChanged={() => {
              // The modal renders from `existing`, so refreshing only
              // the list would leave its own preview on the old cover.
              void refresh();
              const load = ++editLoadRef.current;
              getPlaylist(editing.id)
                .then((row) => {
                  if (load === editLoadRef.current) setEditing(row);
                })
                .catch((err: unknown) =>
                  console.error(
                    "[usePlaylistContextMenu] reload after cover failed",
                    err,
                  ),
                );
            }}
          />
        )}
      </>
    );
  }, [
    state,
    close,
    editing,
    t,
    deletePlaylist,
    updatePlaylist,
    refresh,
    onAfterDelete,
    onOpenRemote,
    confirmDelete,
    closeEditing,
    isShuffled,
    toggleShuffle,
    isPinned,
    movePlaylist,
    openFolderDialog,
    renderFolderDialog,
  ]);

  return { open, openFromKeyboard, close, render };
}
