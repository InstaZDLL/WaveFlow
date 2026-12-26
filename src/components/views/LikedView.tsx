import { useBlockedTrackIds } from "../../lib/networkTracks";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Heart, Clock, Play } from "lucide-react";
import { EmptyState } from "../common/EmptyState";
import { Artwork } from "../common/Artwork";
import { ArtistLink } from "../common/ArtistLink";
import { HiResBadge } from "../common/HiResBadge";
import { usePlayer } from "../../hooks/usePlayer";
import {
  isPlayClick,
  useSingleClickPlay,
} from "../../hooks/useSingleClickPlay";
import { useTrackContextMenu } from "../../hooks/useTrackContextMenu";
import { useTrackUpdated } from "../../hooks/useTrackUpdated";
import { useLikedChanged } from "../../hooks/useLikedTracks";
import { usePageVirtualizer } from "../../hooks/usePageVirtualizer";
import { useLocateRow, type LocateRowRef } from "../../hooks/useLocateRow";
import { LocateCurrentButton } from "../common/LocateCurrentButton";
import {
  listLikedTracks,
  toggleLikeTrack,
  formatDuration,
  type Track,
} from "../../lib/tauri/track";
import type { Translator } from "../../lib/translator";

interface LikedViewProps {
  onNavigateToAlbum: (albumId: number) => void;
  onNavigateToArtist: (artistId: number) => void;
}

export function LikedView({
  onNavigateToAlbum,
  onNavigateToArtist,
}: LikedViewProps) {
  const { t } = useTranslation();
  const { playTracks, currentTrack, playbackState } = usePlayer();
  const [tracks, setTracks] = useState<Track[]>([]);
  // Init to `true` so the skeleton paints on first render — otherwise
  // we'd flash the empty-state for one frame before the effect schedules.
  const [isLoading, setIsLoading] = useState(true);
  // Local liked-set built from `tracks`: every loaded row is liked by
  // definition, so we just rebuild on each fetch / unlike.
  const likedIds = new Set(tracks.map((t) => t.id));

  const trackContextMenu = useTrackContextMenu({
    likedIds,
    onLikedChanged: (trackId, nowLiked) => {
      // Unliking from the menu also drops the row from the list.
      if (!nowLiked) {
        setTracks((prev) => prev.filter((t) => t.id !== trackId));
      }
    },
    onNavigateToAlbum,
    onNavigateToArtist,
  });

  // Bumped on `track:updated` so a tag edit refreshes the liked
  // table without the user re-navigating to it — and on
  // `track:liked-changed`, so a heart flipped anywhere else (a library
  // row, the player bar, the mini-player in its own webview) adds or
  // removes the row here instead of leaving a stale list (#523) — and on
  // `track:liked-bulk-changed`, a copy that moved many hearts at once.
  const [editRefetch, setEditRefetch] = useState(0);
  const bumpRefetch = useCallback(() => setEditRefetch((k) => k + 1), []);
  useTrackUpdated(bumpRefetch);
  const likedListenerReady = useLikedChanged(bumpRefetch, bumpRefetch);

  // Reload once the liked listener is live — a heart flipped in that
  // window would be missed by the event *and* by a list read that
  // raced the write — and then when playback ends (a new play_event
  // might bump the sidebar counter — keep in sync).
  useEffect(() => {
    if (!likedListenerReady) return;
    let cancelled = false;
    (async () => {
      setIsLoading(true);
      try {
        const list = await listLikedTracks();
        if (!cancelled) setTracks(list);
      } catch (err) {
        if (!cancelled) {
          console.error("[LikedView] failed to load liked tracks", err);
        }
      } finally {
        if (!cancelled) setIsLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [playbackState, editRefetch, likedListenerReady]);

  const handleUnlike = async (trackId: number) => {
    await toggleLikeTrack(trackId);
    setTracks((prev) => prev.filter((t) => t.id !== trackId));
  };

  const handlePlayAll = () => {
    if (tracks.length > 0) {
      playTracks(tracks, 0, { type: "liked", id: null });
    }
  };

  const unknown = t("library.table.unknown");
  const locateRowRef = useRef<(() => void) | null>(null);

  return (
    <div className="space-y-8 animate-fade-in pb-20">
      {/* Header */}
      <div data-page-hero className="flex items-start justify-between">
        <div className="flex items-center space-x-6">
          <div className="w-24 h-24 rounded-2xl bg-pink-100 text-pink-500 flex items-center justify-center shadow-sm dark:bg-pink-950/60 dark:text-pink-400">
            <Heart size={48} className="fill-current" />
          </div>
          <div>
            <div className="text-[10px] font-bold tracking-widest text-zinc-400 uppercase mb-1">
              {t("liked.badge")}
            </div>
            <h1 className="text-4xl font-bold text-zinc-900 dark:text-white">
              {t("liked.title")}
            </h1>
            <div className="text-sm text-zinc-500 mt-1">
              {t("liked.count", { count: tracks.length })}
            </div>
          </div>
        </div>

        {tracks.length > 0 && (
          <button
            type="button"
            onClick={handlePlayAll}
            className="bg-pink-500 hover:bg-pink-600 text-white px-4 py-2.5 rounded-xl text-sm font-semibold flex items-center space-x-2 transition-colors shadow-sm shadow-pink-500/30"
          >
            <Play size={16} className="fill-current" />
            <span>{t("liked.playAll")}</span>
          </button>
        )}
      </div>

      {tracks.some((track) => track.id === currentTrack?.id) && (
        <div className="flex justify-end -my-4">
          <LocateCurrentButton locateRef={locateRowRef} />
        </div>
      )}

      {/* Tracks */}
      {tracks.length === 0 && isLoading ? (
        <LikedSkeleton t={t} />
      ) : tracks.length > 0 ? (
        <div className="rounded-2xl border border-zinc-200 bg-white dark:border-zinc-800 dark:bg-zinc-800/40 overflow-hidden">
          <div className="grid grid-cols-[3rem_2.75rem_1fr_1fr_1fr_5rem_2.5rem] gap-4 px-5 py-3 text-[10px] font-bold tracking-widest text-zinc-400 uppercase border-b border-zinc-100 dark:border-zinc-800">
            <span className="text-end">{t("library.table.number")}</span>
            <span aria-hidden="true" />
            <span>{t("library.table.title")}</span>
            <span>{t("library.table.artist")}</span>
            <span>{t("library.table.album")}</span>
            <span
              className="flex justify-end"
              aria-label={t("library.table.duration")}
            >
              <Clock size={14} />
            </span>
            <span aria-hidden="true" />
          </div>
          <LikedTrackList
            tracks={tracks}
            isLoading={isLoading}
            currentTrackId={currentTrack?.id ?? null}
            locateRef={locateRowRef}
            onPlayTrack={(index) =>
              playTracks(tracks, index, { type: "liked", id: null })
            }
            onUnlike={handleUnlike}
            onNavigateToArtist={onNavigateToArtist}
            onContextMenuRow={trackContextMenu.open}
            onRowMenuKey={trackContextMenu.openFromKeyboard}
            unknownLabel={unknown}
            unlikeLabel={t("liked.unlike")}
          />
        </div>
      ) : (
        <EmptyState
          icon={<Heart size={40} className="fill-current" />}
          title={t("liked.emptyTitle")}
          description={t("liked.emptyDescription")}
          accent="pink"
          shape="circle"
          className="py-20"
        />
      )}

      {trackContextMenu.render()}
    </div>
  );
}

/** Row pitch, border included — the 56 px the playlist and library rows
 *  use, and what a 40 px cover with its padding needed in flow. */
const LIKED_ROW_HEIGHT = 56;

interface LikedTrackListProps {
  tracks: Track[];
  isLoading: boolean;
  currentTrackId: number | null;
  /** Scrolls the page to the playing row, for the view's button. */
  locateRef: LocateRowRef;
  onPlayTrack: (index: number) => void;
  onUnlike: (trackId: number) => void;
  onNavigateToArtist: (artistId: number) => void;
  onContextMenuRow: (event: React.MouseEvent, track: Track) => void;
  /** Keyboard equivalent (Menu / Shift+F10). Returns `true` when it
   *  opened the menu, so the row's own key handling can stand down. */
  onRowMenuKey: (event: React.KeyboardEvent, track: Track) => boolean;
  unknownLabel: string;
  unlikeLabel: string;
}

/** The liked rows, virtualized against the page scroller: nothing bounds
 *  how many tracks someone likes, and every row carries artwork. */
function LikedTrackList({
  tracks,
  isLoading,
  currentTrackId,
  locateRef,
  onPlayTrack,
  onUnlike,
  onNavigateToArtist,
  onContextMenuRow,
  onRowMenuKey,
  unknownLabel,
  unlikeLabel,
}: LikedTrackListProps) {
  "use no memo";
  const blockedIds = useBlockedTrackIds();
  const { value: singleClickPlay } = useSingleClickPlay();
  const { parentRef, virtualizer, scrollMargin } =
    usePageVirtualizer<HTMLUListElement>({
      count: tracks.length,
      estimateSize: () => LIKED_ROW_HEIGHT,
    });
  useLocateRow(
    locateRef,
    virtualizer,
    tracks.findIndex((track) => track.id === currentTrackId),
  );

  return (
    <ul
      ref={parentRef}
      className={isLoading ? "opacity-50" : ""}
      style={{
        height: `${virtualizer.getTotalSize()}px`,
        position: "relative",
      }}
    >
      {virtualizer.getVirtualItems().map((virtualRow) => {
        const index = virtualRow.index;
        const track = tracks[index];
        if (!track) return null;
        const isCurrent = track.id === currentTrackId;
        const isBlocked = blockedIds.has(track.id);
        return (
          // Row can't be a <button> because it contains action
          // buttons; nested buttons are invalid HTML. Keyboard
          // activation still works via tabIndex + onKeyDown.
          <li
            key={track.id}
            tabIndex={0}
            role="button"
            onClick={(e) => {
              if (isPlayClick(e, singleClickPlay)) onPlayTrack(index);
            }}
            onDoubleClick={() => {
              if (!singleClickPlay) onPlayTrack(index);
            }}
            onKeyDown={(e) => {
              // Only play when the row itself is focused — keys
              // fired from nested buttons / links would otherwise
              // bubble here and double-fire playback.
              if (e.target !== e.currentTarget) return;
              if (onRowMenuKey(e, track)) return;
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                onPlayTrack(index);
              }
            }}
            onKeyUp={(e) => {
              if (e.target !== e.currentTarget) return;
              if (e.key === " ") e.preventDefault();
            }}
            onContextMenu={(e) => onContextMenuRow(e, track)}
            style={{
              position: "absolute",
              top: 0,
              left: 0,
              width: "100%",
              height: `${virtualRow.size}px`,
              transform: `translateY(${virtualRow.start - scrollMargin}px)`,
            }}
            className={`group grid grid-cols-[3rem_2.75rem_1fr_1fr_1fr_5rem_2.5rem] gap-4 px-5 items-center select-none transition-colors cursor-pointer focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-emerald-500 ${
              isBlocked ? "opacity-40 " : ""
            }${
              index < tracks.length - 1
                ? "border-b border-zinc-100 dark:border-zinc-800/60"
                : ""
            } ${
              isCurrent
                ? "bg-emerald-50 dark:bg-emerald-900/20"
                : "hover:bg-zinc-50 dark:hover:bg-zinc-800/60"
            }`}
          >
            <span
              className={`text-end text-sm tabular-nums ${
                isCurrent ? "text-emerald-500 font-semibold" : "text-zinc-400"
              }`}
            >
              {index + 1}
            </span>
            <Artwork
              path={track.artwork_path}
              path1x={track.artwork_path_1x}
              path2x={track.artwork_path_2x}
              className="w-10 h-10"
              iconSize={18}
              alt={track.album_title ?? track.title}
              rounded="md"
            />
            <span
              className={`text-sm truncate flex items-center gap-2 ${
                isCurrent
                  ? "text-emerald-600 dark:text-emerald-400 font-semibold"
                  : "text-zinc-800 dark:text-zinc-200"
              }`}
            >
              <span className="truncate">{track.title}</span>
              <HiResBadge
                bitDepth={track.bit_depth}
                sampleRate={track.sample_rate}
                codec={track.codec}
                variant="inline"
              />
            </span>
            <ArtistLink
              name={track.artist_name}
              artistIds={track.artist_ids}
              onNavigate={onNavigateToArtist}
              fallback={unknownLabel}
              className="text-sm text-zinc-500 truncate"
            />
            <span className="text-sm text-zinc-500 truncate">
              {track.album_title ?? unknownLabel}
            </span>
            <span className="text-sm tabular-nums text-zinc-400 text-end">
              {formatDuration(track.duration_ms)}
            </span>
            <div className="flex justify-center">
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  onUnlike(track.id);
                }}
                aria-label={unlikeLabel}
                className="p-1.5 rounded-full text-pink-500 hover:text-pink-600 hover:bg-pink-50 dark:hover:bg-pink-500/10 transition-colors opacity-0 reveal:opacity-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-pink-500/60"
              >
                <Heart size={16} className="fill-current" />
              </button>
            </div>
          </li>
        );
      })}
    </ul>
  );
}

interface LikedSkeletonProps {
  t: Translator;
}

function LikedSkeleton({ t }: LikedSkeletonProps) {
  const tile = "bg-zinc-200/70 dark:bg-zinc-700/40";
  return (
    <div
      role="status"
      aria-busy="true"
      aria-label={t("liked.title")}
      className="rounded-2xl border border-zinc-200 bg-white dark:border-zinc-800 dark:bg-zinc-800/40 overflow-hidden animate-pulse"
    >
      {Array.from({ length: 10 }).map((_, i) => (
        <div
          key={i}
          className="grid grid-cols-[3rem_2.75rem_1fr_1fr_1fr_5rem_2.5rem] gap-4 px-5 py-2 h-14 items-center border-b border-zinc-100 dark:border-zinc-800/60"
        >
          <div className={`h-3 w-4 rounded ${tile} justify-self-end`} />
          <div className={`w-10 h-10 rounded-md ${tile}`} />
          <div className={`h-3 rounded ${tile}`} />
          <div className={`h-3 rounded ${tile}`} />
          <div className={`h-3 rounded ${tile}`} />
          <div className={`h-3 w-10 rounded ${tile} justify-self-end`} />
          <div className={`h-3 w-3 rounded ${tile} justify-self-center`} />
        </div>
      ))}
    </div>
  );
}
