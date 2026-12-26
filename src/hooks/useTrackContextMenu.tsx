import {
  useCallback,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import {
  TrackContextMenu,
  type TrackContextMenuProps,
} from "../components/common/TrackContextMenu";
import { TrackPropertiesModal } from "../components/common/TrackPropertiesModal";
import { BatchTagEditModal } from "../components/common/BatchTagEditModal";
import { ReplaceFileModal } from "../components/common/ReplaceFileModal";
import type { Track } from "../lib/tauri/track";
import { isContextMenuKey, menuAnchorForElement } from "../lib/contextMenuKeys";
import { getTrack, setTrackRating, toggleLikeTrack } from "../lib/tauri/track";
import {
  playerAddToQueue,
  playerPlayNext,
  playerPlayTracks,
} from "../lib/tauri/player";
import { startRadio } from "../lib/tauri/radio";
import { usePlaylist } from "./usePlaylist";
import { useCreatePlaylistWithTracks } from "./useCreatePlaylistWithTracks";
import type { ContextMenuPoint } from "../components/common/ContextMenu";

interface UseTrackContextMenuArgs {
  /** Set of liked track IDs the parent already maintains. */
  likedIds: Set<number>;
  /** Called after a successful like/unlike so the parent can update its set. */
  onLikedChanged: (trackId: number, nowLiked: boolean) => void;
  /** Optional: navigation handlers (omit on screens that don't support it). */
  onNavigateToAlbum?: (albumId: number) => void;
  onNavigateToArtist?: (artistId: number) => void;
  /** When set, the menu shows "Remove from this playlist" pointing at it. */
  currentPlaylistId?: number | null;
  onRemoveFromPlaylist?: (playlistId: number, trackId: number) => void;
  /** Set of currently-selected track IDs (multi-select). When the
   * right-clicked track is part of this set AND it has 2+ entries,
   * a "Edit tags for N tracks…" item appears that opens the batch
   * editor. Omit on views without multi-select. */
  selectedTrackIds?: number[];
  /** Whether the rating submenu is shown. Defaults to `true`. Set
   * `false` on surfaces whose `Track` doesn't carry a real `rating`
   * (e.g. the queue-payload-derived tracks in the player surfaces),
   * where the submenu would misreport an already-rated track as
   * unrated. */
  enableRating?: boolean;
}

/** Does this row lack fields its library track has (`Track.partial`)? A
 *  stream has no row to read, and keeps what it came with. */
const isPartial = (track: Track) => track.partial === true && track.id >= 0;

/**
 * Bundles trigger + render for the Spotify-style track context menu.
 * Keeps every view's per-row code to a single `onContextMenu` handler
 * and a single `{render()}` call near its root.
 *
 * The like/queue/add-to-playlist actions are wired internally so views
 * don't repeat the tauri invocations or error handling — "New playlist"
 * included, whose dialog this hook mounts and which adds the
 * right-clicked track once the playlist exists. Navigation and
 * remove-from-playlist stay caller-controlled because they depend on
 * the surrounding view's state.
 */
export function useTrackContextMenu({
  likedIds,
  onLikedChanged,
  onNavigateToAlbum,
  onNavigateToArtist,
  currentPlaylistId,
  onRemoveFromPlaylist,
  selectedTrackIds,
  enableRating = true,
}: UseTrackContextMenuArgs) {
  const { playlists, addTracksToPlaylist } = usePlaylist();
  const newPlaylist = useCreatePlaylistWithTracks();
  const openNewPlaylist = newPlaylist.open;
  const renderNewPlaylist = newPlaylist.render;
  const [state, setState] = useState<{
    point: ContextMenuPoint;
    track: Track;
  } | null>(null);
  // Track currently shown in the Properties modal — `null` means
  // the modal is closed. Keeping it separate from the context-menu
  // state means closing the menu doesn't immediately dismiss the
  // dialog the user just opened.
  const [propertiesTrack, setPropertiesTrack] = useState<Track | null>(null);
  // IDs currently shown in the batch tag editor — `null` means the
  // modal is closed. Independent of the context-menu state so closing
  // the menu doesn't dismiss a modal the user just opened.
  const [batchEditIds, setBatchEditIds] = useState<number[] | null>(null);

  /**
   * Opens the menu on a row. A surface that lists something other than
   * library rows (a play, a queue entry) hands over a `Track` widened from
   * a slimmer one, with no rating, codec or size, and says so with
   * `partial`. The full row is read behind the menu: its rating submenu
   * waits for it, disabled, and the Properties it opens are the track's
   * own rather than blanks.
   */
  const openAt = useCallback((point: ContextMenuPoint, track: Track) => {
    setState({ point, track });
    if (!isPartial(track)) return;
    getTrack(track.id)
      .then((full) => {
        if (!full) return;
        // Only the menu still open on this very row.
        setState((prev) =>
          prev?.track === track ? { ...prev, track: full } : prev,
        );
      })
      .catch((err) =>
        console.error("[trackContextMenu] read track failed", err),
      );
  }, []);

  const open = useCallback(
    (event: ReactMouseEvent, track: Track) => {
      event.preventDefault();
      event.stopPropagation();
      openAt({ x: event.clientX, y: event.clientY }, track);
    },
    [openAt],
  );

  /**
   * Keyboard counterpart of {@link open}: answers the Menu key and
   * Shift+F10 on a focused row, anchoring the menu to that row since
   * there is no pointer to place it at.
   *
   * Returns `true` when it handled the event, so a caller's existing
   * `onKeyDown` can early-return instead of re-deriving the condition:
   *
   * ```tsx
   * onKeyDown={(e) => {
   *   if (openFromKeyboard(e, track)) return;
   *   // …existing Enter/Space activation
   * }}
   * ```
   *
   * The `e.target !== e.currentTarget` guard stays the caller's job —
   * each surface already applies it so a keystroke inside a row's own
   * action button doesn't act on the row.
   */
  const openFromKeyboard = useCallback(
    (event: ReactKeyboardEvent, track: Track): boolean => {
      if (!isContextMenuKey(event)) return false;
      event.preventDefault();
      event.stopPropagation();
      openAt(menuAnchorForElement(event.currentTarget as HTMLElement), track);
      return true;
    },
    [openAt],
  );

  const close = useCallback(() => setState(null), []);

  const handleAddToPlaylist: TrackContextMenuProps["onAddToPlaylist"] =
    useCallback(
      async (playlistId, trackId) => {
        try {
          await addTracksToPlaylist(playlistId, [trackId]);
        } catch (err) {
          console.error("[trackContextMenu] add to playlist failed", err);
        }
      },
      [addTracksToPlaylist],
    );

  const handlePlayNext = useCallback((trackId: number) => {
    playerPlayNext([trackId]).catch((err) =>
      console.error("[trackContextMenu] play next failed", err),
    );
  }, []);

  const handleAddToQueue = useCallback((trackId: number) => {
    playerAddToQueue([trackId]).catch((err) =>
      console.error("[trackContextMenu] add to queue failed", err),
    );
  }, []);

  const handleStartRadio = useCallback(async (trackId: number) => {
    try {
      const ids = await startRadio(trackId);
      if (ids.length === 0) return;
      await playerPlayTracks("radio", null, ids, 0);
    } catch (err) {
      console.error("[trackContextMenu] start radio failed", err);
    }
  }, []);

  const handleToggleLike = useCallback(
    async (trackId: number) => {
      try {
        const nowLiked = await toggleLikeTrack(trackId);
        onLikedChanged(trackId, nowLiked);
      } catch (err) {
        console.error("[trackContextMenu] toggle like failed", err);
      }
    },
    [onLikedChanged],
  );

  const handleSetRating = useCallback(
    async (trackId: number, popm: number | null) => {
      try {
        await setTrackRating(trackId, popm);
        // Backend emits `track:updated` — views listening via
        // useTrackUpdated refetch on their own. No local state to
        // touch here.
      } catch (err) {
        console.error("[trackContextMenu] set rating failed", err);
      }
    },
    [],
  );

  // The dialog asked for last. A row still being read opens the editor only
  // while nothing was asked for since: a late answer would otherwise put its
  // track in place of the one being edited, or open over another dialog.
  const dialogRequestRef = useRef(0);

  // The editor saves every field it shows: opened on a partial row before the
  // full one was read, it would erase the track and disc numbers it lacks.
  const handleShowProperties = useCallback((track: Track) => {
    const request = ++dialogRequestRef.current;
    if (!isPartial(track)) {
      setPropertiesTrack(track);
      return;
    }
    getTrack(track.id)
      .then((full) => {
        if (full && dialogRequestRef.current === request) {
          setPropertiesTrack(full);
        }
      })
      .catch((err) =>
        console.error("[trackContextMenu] read track failed", err),
      );
  }, []);

  const [replaceTrack, setReplaceTrack] = useState<Track | null>(null);
  const handleReplaceFile = useCallback((track: Track) => {
    dialogRequestRef.current += 1;
    setReplaceTrack(track);
  }, []);
  const closeReplace = useCallback(() => setReplaceTrack(null), []);

  const closeProperties = useCallback(() => {
    dialogRequestRef.current += 1;
    setPropertiesTrack(null);
  }, []);

  const handleCreatePlaylist = useCallback(
    (trackId: number) => {
      dialogRequestRef.current += 1;
      openNewPlaylist([trackId]);
    },
    [openNewPlaylist],
  );

  const handleShowBatchEdit = useCallback((ids: number[]) => {
    dialogRequestRef.current += 1;
    setBatchEditIds(ids);
  }, []);

  const closeBatchEdit = useCallback(() => setBatchEditIds(null), []);

  const render = useCallback(() => {
    return (
      <>
        {state != null && (
          <TrackContextMenu
            point={state.point}
            track={state.track}
            playlists={playlists}
            isLiked={likedIds.has(state.track.id)}
            currentPlaylistId={currentPlaylistId ?? null}
            onClose={close}
            onPlayNext={handlePlayNext}
            onAddToQueue={handleAddToQueue}
            onStartRadio={handleStartRadio}
            onAddToPlaylist={handleAddToPlaylist}
            onCreatePlaylist={handleCreatePlaylist}
            onToggleLike={handleToggleLike}
            onSetRating={enableRating ? handleSetRating : undefined}
            ratingUnread={isPartial(state.track)}
            onRemoveFromPlaylist={onRemoveFromPlaylist}
            onNavigateToAlbum={onNavigateToAlbum}
            onNavigateToArtist={onNavigateToArtist}
            onShowProperties={handleShowProperties}
            onReplaceFile={handleReplaceFile}
            batchEditIds={selectedTrackIds}
            onShowBatchEdit={handleShowBatchEdit}
          />
        )}
        {/* The two keyed dialogs are siblings: each key carries its own
            prefix, or both read "none" while closed and React warns on
            every render of every track list. */}
        <TrackPropertiesModal
          key={`properties-${propertiesTrack?.id ?? "none"}`}
          track={propertiesTrack}
          onClose={closeProperties}
        />
        <BatchTagEditModal trackIds={batchEditIds} onClose={closeBatchEdit} />
        {renderNewPlaylist()}
        {/* Keyed so each opening starts from the picker, not the last
            dialog's outcome. */}
        <ReplaceFileModal
          key={`replace-${replaceTrack?.id ?? "none"}`}
          track={replaceTrack}
          onClose={closeReplace}
        />
      </>
    );
  }, [
    state,
    playlists,
    likedIds,
    currentPlaylistId,
    close,
    handlePlayNext,
    handleAddToQueue,
    handleStartRadio,
    handleAddToPlaylist,
    handleCreatePlaylist,
    renderNewPlaylist,
    handleToggleLike,
    handleSetRating,
    enableRating,
    onRemoveFromPlaylist,
    onNavigateToAlbum,
    onNavigateToArtist,
    handleShowProperties,
    handleReplaceFile,
    replaceTrack,
    closeReplace,
    propertiesTrack,
    closeProperties,
    selectedTrackIds,
    handleShowBatchEdit,
    batchEditIds,
    closeBatchEdit,
  ]);

  /** The menu itself is open (not a dialog it opened): a surface with an
   *  Escape of its own (the search dropdown) leaves that key to the menu. */
  const isOpen = state != null;

  return { open, openFromKeyboard, close, render, isOpen };
}
