import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Heart, Star, Radio } from "lucide-react";
import { Artwork } from "../common/Artwork";
import { MotionCoverOverlay } from "./MotionCoverOverlay";
import { CanvasStage } from "./CanvasStage";
import { CoverSlideshow } from "./CoverSlideshow";
import { ImmersiveClipFrame } from "./ImmersiveClipFrame";
import { AlbumLink } from "../common/AlbumLink";
import { NowPlayingTitleLink } from "./NowPlayingTitleLink";
import { ArtistLink } from "../common/ArtistLink";
import { MarqueeText } from "../common/MarqueeText";
import { PlaybackControls } from "./PlaybackControls";
import { ProgressBar } from "./ProgressBar";
import { VolumeControl } from "./VolumeControl";
import { SpectrumVisualizer } from "./SpectrumVisualizer";
import { VisualizerColorButton } from "./VisualizerColorButton";
import { VisualizerStyleButton } from "./VisualizerStyleButton";
import { usePlayer } from "../../hooks/usePlayer";
import { useSkin } from "../../hooks/useSkin";
import { useProfile } from "../../hooks/useProfile";
import { useVisualizerColor } from "../../hooks/useVisualizerColor";
import { useVisualizerStyle } from "../../hooks/useVisualizerStyle";
import { SETTING_WRITTEN_EVENT } from "../../lib/settingWrites";
import { getVisualizerEnabled } from "../../lib/tauri/visualizer";
import { useWebRadioFavorites } from "../../hooks/useWebRadioFavorites";
import { usePlayerTrackContextMenu } from "../../hooks/usePlayerTrackContextMenu";
import { useTrackCanvas } from "../../hooks/useTrackCanvas";
import { useCanvasEnabled } from "../../hooks/useCanvasEnabled";
import { usePrefersReducedMotion } from "../../hooks/usePrefersReducedMotion";
import { useAlbumMotionArtwork } from "../../hooks/useAlbumMotionArtwork";
import { useSlideshowLayer } from "../../hooks/useSlideshowLayer";
import { isStreamTrack } from "../../lib/playerSources";

interface ImmersiveNowPlayingProps {
  /** Dismisses the immersive view (used after an artist navigation). */
  onClose: () => void;
  onNavigateToArtist: (artistId: number) => void;
  /** Opens the track's album from the title and the album line, then
   *  closes the view, as an artist link does. */
  onNavigateToAlbum: (albumId: number) => void;
  isLiked: boolean;
  onToggleLike: () => void;
  /** The panel is docked below (portrait window, #1077): the column has
   *  only part of the height, and its parent is a size container. */
  stacked?: boolean;
  /** The track's music video plays in the cover's place, beside the lyrics
   *  that follow it; `onEnlarge` shows it over the whole view. */
  clipFrame?: { onEnlarge: () => void; focusEnlarge?: boolean } | null;
}

/** The cover's cap. `42vh` assumes the column has the whole height; docked
 *  above the panel it has 55 % of it, and the cover alone would push the
 *  title and the transport out of a 900 × 1200 window. Stacked, the cover
 *  also leaves the column 26.5rem — the metadata, the transport, the gaps
 *  and the padding (about 24.5rem, measured), plus some air — and never
 *  shrinks under 6rem. */
const COVER_CAP = "max-w-[min(42vh,24rem)]";
const STACKED_COVER_CAP =
  "max-w-[min(42vh,24rem,max(6rem,calc(100cqh-26.5rem)))]";
/** Stacked, the view's floating buttons sit over this column's top (their
 *  bar is `py-6` around 42px buttons, 66px down to their bottom edge): a
 *  short column centred the cover up under them, its corner behind the
 *  first button on a 600 px window. `pt-20` keeps the cover below them. */
const PADDING_Y = "py-10";
const STACKED_PADDING_Y = "pt-20 pb-10";

/**
 * Left column of the immersive view (issue #328): the cover hero, track
 * metadata, spectrum visualizer, progress bar, and transport controls.
 * Lifted from the old `FullscreenNowPlaying` body minus its top bar —
 * the orchestrator (`ImmersiveView`) owns the shared close / share /
 * lyrics-toggle chrome so it isn't duplicated per column.
 *
 * Fills its flex parent at full height and centres the hero, with the
 * transport pinned to the bottom, so the column reads the same whether
 * it shares the screen with the lyrics column or stands alone.
 */
export function ImmersiveNowPlaying({
  onClose,
  onNavigateToArtist,
  onNavigateToAlbum,
  isLiked,
  onToggleLike,
  stacked = false,
  clipFrame = null,
}: ImmersiveNowPlayingProps) {
  const { t } = useTranslation();
  // The Fluid skin draws the progress as its wave, as in the player bar.
  const { skin } = useSkin();
  const { currentTrack, currentRadioStation } = usePlayer();
  // Right-click the title to reach the same track menu the list views have
  // (Show in Explorer, Properties, queue ops…) — mail reporter request.
  // Only for a real library track: radio (negative sentinel id) and any
  // streamed track with no local file have nothing the file-oriented
  // actions can act on, so require a real `file_path`.
  const trackMenu = usePlayerTrackContextMenu();
  const menuTrack =
    currentTrack && !isStreamTrack(currentTrack) && !!currentTrack.file_path
      ? currentTrack
      : null;
  // Live radio: favorite the STATION (★) instead of liking a track (♥) —
  // a radio session has a negative sentinel id with no library row to
  // like. Mirrors the PlayerBar / mini-player treatment.
  const radioFavorites = useWebRadioFavorites();
  const stationFavorited =
    currentRadioStation != null &&
    radioFavorites.isFavorite(currentRadioStation.id);

  // Spectrum-visualizer colour (issue #468). The cycle button only shows when
  // the visualizer itself is enabled — a per-profile backend toggle, so the
  // read is keyed on the active profile rather than on mount alone: the view
  // usually remounts when it is reopened, but a profile switch under an open
  // immersive view would otherwise leave the previous profile's answer on
  // screen (#698). The chosen colour feeds the visualizer's fill; `rainbow`
  // tints per bar.
  const {
    colorId,
    color: visualizerColor,
    rainbow,
    ready: visualizerColorReady,
    cycle,
  } = useVisualizerColor();
  // Drawing style (issue #699) — the other half of what the visualizer
  // looks like, cycled from its own button beside the colour one.
  const {
    styleId: visualizerStyleId,
    ready: visualizerStyleReady,
    cycle: cycleStyle,
  } = useVisualizerStyle();
  const activeProfileId = useProfile().activeProfile?.id;
  // Tagged with the profile it describes, and only surfaced on a match,
  // so the button never reflects the profile we just left while the new
  // profile's answer is still in flight — the id-gate `useArtistImage`
  // uses, which needs no reset in the effect body.
  const [visualizerOn, setVisualizerOn] = useState<{
    profileId: number | undefined;
    on: boolean;
  }>({ profileId: undefined, on: false });
  // Read again after a setting is written: a switch turned off just before
  // the view opened may still be on its way to the backend at the first
  // read. Only the latest answer is taken.
  useEffect(() => {
    let latest = 0;
    let active = true;
    const read = () => {
      const asked = ++latest;
      getVisualizerEnabled()
        .then((on) => {
          if (!active || asked !== latest) return;
          setVisualizerOn({ profileId: activeProfileId, on });
        })
        .catch(() => undefined);
    };
    read();
    window.addEventListener(SETTING_WRITTEN_EVENT, read);
    return () => {
      active = false;
      window.removeEventListener(SETTING_WRITTEN_EVENT, read);
    };
  }, [activeProfileId]);
  const visualizerEnabled =
    visualizerOn.profileId === activeProfileId && visualizerOn.on;

  // Per-track Canvas (issue #442) — a looping clip replaces the static cover
  // when one is set, the global toggle is on, and motion isn't reduced. It
  // takes precedence over the plugin motion cover (Canvas > motion > cover).
  const canvasEnabled = useCanvasEnabled();
  const reducedMotion = usePrefersReducedMotion();
  const canvasPath = useTrackCanvas(currentTrack);
  const canvasActive = canvasEnabled && !reducedMotion && !!canvasPath;

  // Cover ↔ artist slideshow (issue #466) — the ambient fallback backdrop,
  // one rung below the motion cover: Canvas > motion cover > slideshow >
  // static cover. The gate itself lives in `useSlideshowLayer`, shared with
  // the panel and the mini-player (#702); `useAlbumMotionArtwork` is deduped
  // process-wide (MotionCoverOverlay reads the same key), so asking for the
  // rung above here is free.
  const motionCover = useAlbumMotionArtwork(
    currentTrack?.artist_name,
    currentTrack?.album_title,
    currentTrack?.album_id,
  );
  const slideshow = useSlideshowLayer(currentTrack, {
    blocked: canvasActive || !!motionCover,
  });

  const title = currentTrack?.title ?? t("player.noTrack");
  const album = currentTrack?.album_title;
  const albumId = currentTrack?.album_id ?? null;
  const titleLinkRef = useRef<HTMLButtonElement>(null);
  const openAlbum = (id: number) => {
    onNavigateToAlbum(id);
    onClose();
  };

  return (
    // Whole stack (cover → metadata → transport) is centred together as
    // one group so the column never reads as "cover floating at top,
    // controls stranded at the bottom". The cover is sized so the full
    // stack still fits a 1080p viewport at 125 % DPI (see #54).
    <div
      className={`h-full flex flex-col items-center justify-center text-white px-8 ${
        stacked ? STACKED_PADDING_Y : PADDING_Y
      } gap-7 min-h-0`}
    >
      {trackMenu.render()}
      {clipFrame ? (
        <ImmersiveClipFrame
          stacked={stacked}
          onEnlarge={clipFrame.onEnlarge}
          focusEnlarge={clipFrame.focusEnlarge}
        />
      ) : (
        <div
          className={`relative w-full ${stacked ? STACKED_COVER_CAP : COVER_CAP} aspect-square shrink-0`}
        >
          <Artwork
            path={currentTrack?.artwork_path ?? null}
            path1x={currentTrack?.artwork_path_1x ?? null}
            path2x={currentTrack?.artwork_path_2x ?? null}
            size="full"
            className="w-full h-full shadow-2xl"
            iconSize={96}
            alt={title}
            rounded="2xl"
          />
          {!canvasActive && (
            <MotionCoverOverlay
              artist={currentTrack?.artist_name}
              album={currentTrack?.album_title}
              albumId={currentTrack?.album_id}
              rounded="2xl"
              className="shadow-2xl"
            />
          )}
          {/* The hero keeps the square frame even for a 9:16 clip, where the
            now-playing panel gives it its own (#694): this column does not
            scroll, and the hero shares its height with the metadata and the
            transport below, so a frame tall enough to hold a vertical clip
            would push the controls off a short window. */}
          <CanvasStage
            path={canvasPath}
            enabled={canvasEnabled && !reducedMotion}
            rounded="2xl"
            className="shadow-2xl"
          />
          <CoverSlideshow
            artistSrc={slideshow.artistSrc}
            enabled={slideshow.active}
            rounded="2xl"
            className="shadow-2xl"
          />
        </div>
      )}

      {/* Track info — title + clickable artist + album. */}
      <div className="text-center max-w-2xl w-full shrink-0">
        {/* Long titles scroll instead of being cut by an ellipsis. The
            `pb-1` + `leading-tight` on the marquee container give
            descenders (g / y / p) room so the `overflow: hidden` (needed
            for both truncate + the marquee) doesn't clip them. */}
        {/* The title carries the track menu here — there is no row to
            right-click in this view. Focusable (and announced via
            `aria-haspopup`) only when a menu is actually available, so
            the Menu key / Shift+F10 reach it without a mouse (issue
            #436). Deliberately NOT `role="button"`: it opens a menu but
            it is still the heading, and Enter/Space are left alone. When
            the title also opens the album, that link is a button inside
            the heading: the button is then the one tab stop, Enter opens
            the album, and the Menu key pressed on it still opens the
            track menu. */}
        <h1
          className="text-3xl md:text-4xl font-bold focus:outline-none focus-visible:ring-2 focus-visible:ring-white/70 rounded"
          tabIndex={menuTrack && albumId == null ? 0 : undefined}
          aria-haspopup={menuTrack ? "menu" : undefined}
          onContextMenu={
            menuTrack ? (e) => trackMenu.open(e, menuTrack) : undefined
          }
          onKeyDown={
            menuTrack
              ? (e) => {
                  if (
                    e.target !== e.currentTarget &&
                    e.target !== titleLinkRef.current
                  )
                    return;
                  trackMenu.openFromKeyboard(e, menuTrack);
                }
              : undefined
          }
        >
          <NowPlayingTitleLink
            albumId={albumId}
            onNavigate={openAlbum}
            buttonRef={titleLinkRef}
            className="mx-auto"
          >
            <MarqueeText text={title} className="leading-tight pb-1" />
          </NowPlayingTitleLink>
        </h1>
        <div className="mt-2 text-lg text-white/80 flex items-center justify-center gap-3 flex-wrap">
          {currentTrack?.artist_name && (
            <ArtistLink
              name={currentTrack.artist_name}
              artistIds={currentTrack.artist_ids}
              onNavigate={(id) => {
                onNavigateToArtist(id);
                onClose();
              }}
            />
          )}
          {album && (
            <>
              <span className="text-white/40">·</span>
              <AlbumLink
                title={album}
                albumId={albumId}
                onNavigate={openAlbum}
                className="truncate"
              />
            </>
          )}
        </div>
        {/* Live radio: the station identity under the now-playing song
            (title/artist above carry the ICY song). */}
        {currentRadioStation && (
          <div className="mt-3 flex items-center justify-center gap-2 text-sm text-white/60">
            <Radio size={15} className="shrink-0" />
            <span className="truncate">
              {currentRadioStation.artist
                ? `${currentRadioStation.title} · ${currentRadioStation.artist}`
                : currentRadioStation.title}
            </span>
          </div>
        )}
      </div>

      {/* Transport — visualizer, progress, controls. */}
      <div className="w-full max-w-2xl shrink-0">
        <div className="fullscreen-now-playing-controls">
          {/* Spectrum visualizer — renders an empty canvas + draws
              nothing when the backend toggle is off, so it's safe to
              always mount. `glow` = white bars suited to the dim
              backdrop. */}
          <SpectrumVisualizer
            className="w-full h-16 mb-2 opacity-80"
            color={visualizerColor}
            rainbow={rainbow}
            styleId={visualizerStyleId}
            enabled={visualizerEnabled}
            glow
          />
          <ProgressBar
            variant={
              skin.layout === "fluid" && skin.fluid?.progress === "edge"
                ? "edge"
                : "bar"
            }
          />
          {/* Chrome in the theater view: hidden while idle. */}
          <div
            data-theater-chrome
            className="flex items-center justify-between gap-6 mt-2"
          >
            {/* Left cluster — like / station favorite. Lives down here
                (not in the hero) so the visualizer canvas above never
                sits underneath an interactive control. */}
            <div className="flex-1 min-w-0 flex justify-start items-center gap-1">
              {currentRadioStation ? (
                <button
                  type="button"
                  onClick={() =>
                    radioFavorites.toggleFavorite(currentRadioStation)
                  }
                  aria-label={
                    stationFavorited
                      ? t("webRadio.removeFavorite")
                      : t("webRadio.addFavorite")
                  }
                  aria-pressed={stationFavorited}
                  className={`p-2 rounded-full transition-colors ${
                    stationFavorited
                      ? "text-amber-400 hover:text-amber-300"
                      : "text-white/60 hover:text-amber-400"
                  }`}
                >
                  <Star
                    size={20}
                    fill={stationFavorited ? "currentColor" : "none"}
                  />
                </button>
              ) : currentTrack && !isStreamTrack(currentTrack) ? (
                // `!isStreamTrack` guards the hydration race + idle tail: a
                // radio or remote-queue sentinel track (negative id) must
                // never show a ♥ like (no library row), even before
                // `currentRadioStation` arrives.
                <button
                  type="button"
                  onClick={onToggleLike}
                  aria-label={isLiked ? t("liked.unlike") : t("liked.like")}
                  aria-pressed={isLiked}
                  className={`p-2 rounded-full transition-colors ${
                    isLiked
                      ? "text-pink-400 hover:text-pink-300"
                      : "text-white/60 hover:text-pink-400"
                  }`}
                >
                  <Heart size={20} className={isLiked ? "fill-current" : ""} />
                </button>
              ) : null}
              {/* Visualizer colour cycle (issue #468) — only when the
                  visualizer is on AND the stored colour has loaded, so an
                  early click can't clobber it with a default-derived value. */}
              {visualizerEnabled && visualizerColorReady && (
                <VisualizerColorButton
                  colorId={colorId}
                  color={visualizerColor}
                  rainbow={rainbow}
                  onCycle={() => void cycle()}
                />
              )}
              {/* Same gate, same reason (issue #699). */}
              {visualizerEnabled && visualizerStyleReady && (
                <VisualizerStyleButton
                  styleId={visualizerStyleId}
                  onCycle={() => void cycleStyle()}
                />
              )}
            </div>
            <PlaybackControls />
            <div className="flex-1 min-w-0 flex justify-end">
              <VolumeControl />
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
