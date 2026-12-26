import {
  memo,
  useCallback,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  isPlayClick,
  useSingleClickPlay,
} from "../../hooks/useSingleClickPlay";
import { ListMusic, Radio } from "lucide-react";
import { Artwork } from "../common/Artwork";
import { usePlayerQueue } from "../../hooks/usePlayerQueue";
import { usePlayer } from "../../hooks/usePlayer";
import { detachedQueueOf, isRadioTrack } from "../../lib/playerSources";
import { RemoteQueueView } from "../layout/RemoteQueueView";
import {
  playerJumpToIndex,
  type QueueTrackPayload,
} from "../../lib/tauri/player";

/** A row (`p-2` around a 40px cover) and the 2px under it. */
const ROW_HEIGHT = 58;
const ROW_GAP = 2;

/**
 * The queue in the immersive view: a tab of the control panel (issue #328
 * follow-up), or a column of its own beside the lyrics (`QueueColumn` in
 * `ImmersiveView`). Shows the now-playing track + the up-next list; double-click (or
 * Enter) a row to jump. Styled white-on-dark for the immersive backdrop
 * — the side [`QueuePanel`](../layout/QueuePanel.tsx) keeps the
 * theme-aware styling + drag-reorder for the docked surface; this tab is
 * a read-mostly companion, so it reuses the same backend commands
 * (`player_get_queue` / `player_jump_to_index`) without the dnd weight.
 *
 * A remote play session and files played without importing them have
 * their own queue, shown by the docked panel's view, as there; a web
 * radio station plays outside the queue, so none of it is "now playing".
 *
 * Memoized: beside the lyrics, the view around it renders again at every
 * word sung.
 */
export const ImmersiveQueueTab = memo(function ImmersiveQueueTab() {
  const { currentTrack } = usePlayer();
  const detachedSource = detachedQueueOf(currentTrack);
  if (detachedSource) {
    return (
      <div className="flex-1 min-h-0 flex flex-col px-6 pb-8">
        <RemoteQueueView key={detachedSource} source={detachedSource} />
      </div>
    );
  }
  return <LocalQueue onAir={isRadioTrack(currentTrack)} />;
});

/** The library queue. `onAir`: a web radio station plays instead, so
 *  none of it is the playing track. The rows to come are virtualized
 *  against the tab's own scroller, which the playing track above them
 *  shares: the view is an overlay over the page, and a queue started from
 *  the library can hold thousands of rows. */
function LocalQueue({ onAir }: { onAir: boolean }) {
  "use no memo";
  const { t } = useTranslation();
  const { value: singleClickPlay } = useSingleClickPlay();
  const snapshot = usePlayerQueue();

  const items: QueueTrackPayload[] = useMemo(
    () => snapshot?.items ?? [],
    [snapshot],
  );
  const currentIndex = onAir ? -1 : (snapshot?.current_index ?? -1);
  const nowPlaying =
    currentIndex >= 0 && currentIndex < items.length
      ? items[currentIndex]
      : null;
  const upNext = useMemo(
    () => items.slice(Math.max(0, currentIndex + 1)),
    [items, currentIndex],
  );
  const isRadio = snapshot?.source_type === "radio";

  // How far down the scroller the rows start, in layout pixels (`offsetTop`:
  // theater mode's `zoom` scales a client rectangle, not the scroll).
  const scrollRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const [listTop, setListTop] = useState(0);
  const hasNowPlaying = nowPlaying !== null;
  const hasUpNext = upNext.length > 0;
  useLayoutEffect(() => {
    if (listRef.current) setListTop(listRef.current.offsetTop);
  }, [isRadio, hasNowPlaying, hasUpNext]);
  // By place in the queue, not on screen: the focused row stays its track's
  // when the queue moves on.
  const getItemKey = useCallback(
    (index: number) => currentIndex + 1 + index,
    [currentIndex],
  );
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: upNext.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ROW_HEIGHT,
    getItemKey,
    overscan: 8,
    scrollMargin: listTop,
  });

  const handleJump = useCallback((absoluteIndex: number) => {
    playerJumpToIndex(absoluteIndex).catch((err) =>
      console.error("[ImmersiveQueueTab] jump failed", err),
    );
  }, []);

  if (items.length === 0) {
    return (
      <div className="flex-1 flex flex-col items-center justify-center text-center text-white/60 px-8">
        <ListMusic size={48} className="mb-4 opacity-60" aria-hidden="true" />
        <p className="text-base">{t("queue.emptyTitle")}</p>
      </div>
    );
  }

  return (
    <div
      ref={scrollRef}
      className="relative flex-1 min-h-0 overflow-y-auto px-6 pb-8 space-y-6"
    >
      {isRadio && items[0] && (
        <div className="flex items-center gap-3 p-3 rounded-xl bg-white/5 border border-white/10">
          <div className="shrink-0 w-9 h-9 rounded-full bg-emerald-500/20 flex items-center justify-center text-emerald-300">
            <Radio size={18} />
          </div>
          <div className="min-w-0">
            <div className="text-[10px] font-bold tracking-widest uppercase text-emerald-300">
              {t("queue.radio.label")}
            </div>
            <div className="text-xs text-white/70 truncate">
              {t("queue.radio.basedOn", { title: items[0].title })}
            </div>
          </div>
        </div>
      )}

      {nowPlaying && (
        <section>
          <div className="text-[10px] font-bold tracking-widest text-white/40 uppercase mb-2 px-1">
            {t("queue.nowPlaying")}
          </div>
          <ImmersiveQueueRow item={nowPlaying} isCurrent />
        </section>
      )}

      {upNext.length > 0 && (
        <section>
          <div className="text-[10px] font-bold tracking-widest text-white/40 uppercase mb-2 px-1">
            {t("queue.upNext", { count: upNext.length })}
          </div>
          <div
            ref={listRef}
            className="relative"
            style={{ height: virtualizer.getTotalSize() }}
          >
            {virtualizer.getVirtualItems().map((row) => {
              const absoluteIndex = currentIndex + 1 + row.index;
              return (
                <div
                  key={row.key}
                  className="absolute start-0 top-0 w-full"
                  style={{
                    height: ROW_HEIGHT - ROW_GAP,
                    transform: `translateY(${row.start - listTop}px)`,
                  }}
                >
                  <ImmersiveQueueRow
                    item={upNext[row.index]}
                    singleClickPlay={singleClickPlay}
                    onJump={() => handleJump(absoluteIndex)}
                  />
                </div>
              );
            })}
          </div>
        </section>
      )}
    </div>
  );
}

function ImmersiveQueueRow({
  item,
  isCurrent = false,
  singleClickPlay = false,
  onJump,
}: {
  item: QueueTrackPayload;
  isCurrent?: boolean;
  /** Settings → single-click play, read once by the tab. */
  singleClickPlay?: boolean;
  onJump?: () => void;
}) {
  const interactive = !isCurrent && onJump != null;
  return (
    <div
      onClick={(e) => {
        if (onJump && isPlayClick(e, singleClickPlay)) onJump();
      }}
      onDoubleClick={() => {
        if (!singleClickPlay) onJump?.();
      }}
      tabIndex={interactive ? 0 : undefined}
      role={interactive ? "button" : undefined}
      onKeyDown={
        interactive
          ? (e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                onJump?.();
              }
            }
          : undefined
      }
      className={`flex items-center gap-3 p-2 rounded-lg transition-colors select-none ${
        isCurrent
          ? "bg-white/10"
          : "cursor-pointer hover:bg-white/10 focus:outline-none focus-visible:ring-2 focus-visible:ring-white/40"
      }`}
    >
      <Artwork
        path={item.artwork_path}
        path1x={item.artwork_path_1x}
        path2x={item.artwork_path_2x}
        size="1x"
        className="w-10 h-10 shrink-0"
        iconSize={18}
        alt={item.album_title ?? item.title}
        rounded="md"
      />
      <div className="flex-1 min-w-0">
        <div
          className={`text-sm truncate ${
            isCurrent ? "text-emerald-300 font-semibold" : "text-white/90"
          }`}
        >
          {item.title}
        </div>
        <div className="text-xs text-white/50 truncate">
          {item.artist_name ?? "—"}
        </div>
      </div>
    </div>
  );
}
