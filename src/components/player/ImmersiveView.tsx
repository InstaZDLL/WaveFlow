import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  X,
  Clapperboard,
  ListMusic,
  PanelBottom,
  PanelRight,
  Mic2,
  MoreHorizontal,
  Tv,
} from "lucide-react";
import { useModalA11y } from "../../hooks/useModalA11y";
import { usePlayer } from "../../hooks/usePlayer";
import { useTrackLyrics, type TrackLyrics } from "../../hooks/useTrackLyrics";
import {
  useClipLyricsSync,
  type ClipLyricsSync,
} from "../../hooks/useClipLyricsSync";
import { LyricsClockContext } from "../../hooks/useLyricsClock";
import { lineAsPlainText } from "../../lib/tauri/lyrics";
import {
  useLyricsLocalization,
  type LyricsLocalizationMode,
} from "../../hooks/useLyricsLocalization";
import {
  availableLocalizations,
  effectiveLocalizationMode,
} from "../../lib/lyricsLocalization";
import {
  IMMERSIVE_PREF_KEYS,
  IMMERSIVE_PREFS_EVENT,
  useImmersivePrefs,
} from "../../hooks/useImmersivePrefs";
import { useProfile } from "../../hooks/useProfile";
import { setProfileSetting } from "../../lib/tauri/profile";
import { playerHoldDisplay } from "../../lib/tauri/player";
import { useTrackCanvas } from "../../hooks/useTrackCanvas";
import {
  useCanvasEnabled,
  setCanvasEnabled,
} from "../../hooks/useCanvasEnabled";
import { isRemoteCanvasUrl } from "../../lib/tauri/canvas";
import { usePrefersReducedMotion } from "../../hooks/usePrefersReducedMotion";
import { isRadioTrack, isStreamTrack } from "../../lib/playerSources";
import { PrecomputedBlur } from "../common/PrecomputedBlur";
import { resolveArtwork } from "../../lib/tauri/artwork";
import { ImmersiveNowPlaying } from "./ImmersiveNowPlaying";
import { ImmersiveSidePanel, type ImmersiveTab } from "./ImmersiveSidePanel";
import { ImmersiveQueueTab } from "./ImmersiveQueueTab";
import { ImmersiveLyricsColumn } from "./ImmersiveLyricsColumn";
import { ImmersiveShareButton } from "./ImmersiveShareButton";
import { shareableLyricLines } from "../../lib/lyricsCard";
import { CanvasToggleButton } from "./CanvasToggleButton";
import { CanvasPickerModal } from "../common/CanvasPickerModal";
import { LINUX } from "../../hooks/usePlayableVideo";
import { ClipStage } from "./ClipStage";
import { openClipForTrack, useOpenClip } from "../../lib/clipPlayer";
import { useTrackClip } from "../../hooks/useTrackClip";

/** Below this width the dual-column layout collapses to a single column
 *  with a now-playing ⇄ panel toggle — two columns only make sense at
 *  desktop widths. */
const NARROW_BREAKPOINT = 900;
/** The same floor for a portrait window, where the panel stacks below
 *  now-playing and does not need the width beside it. Measured: at 600 px
 *  the cover, the title, the transport and the tabs still fit without
 *  overlap or overflow. */
const PORTRAIT_NARROW_BREAKPOINT = 600;
/** Stacking also needs height: now-playing gets 55 % of it, and its fixed
 *  part (metadata, transport, gaps, padding) takes about 26.5rem. Below
 *  this, a window taller than wide (600 × 601) would leave the cover no
 *  room and push the transport out of a column that does not scroll; at
 *  1000 px the cover still keeps about 8rem. */
const STACKED_MIN_HEIGHT = 1000;
/** What the queue's own column asks for, in layout pixels. Three columns
 *  leave now-playing about 530 px at this width, what the two leave it at
 *  their own floor, and enough for the transport row. */
const QUEUE_COLUMN_MIN_WIDTH = 1240;
/** On a portrait window the queue shares the row below now-playing with
 *  the lyrics, and only has to leave them a readable width. */
const PORTRAIT_QUEUE_COLUMN_MIN_WIDTH = 800;

/**
 * Theater mode lays the view out as if the window were this wide and
 * scales it up to the real width (`zoom`), so a 1080p TV shows it half as
 * large again — readable from the sofa — and a wider one up to twice. A
 * window narrower than this keeps the normal scale.
 */
const THEATER_BASE_WIDTH = 1280;
const THEATER_MAX_ZOOM = 2;
/** Without a pointer move or a key for this long, the theater view hides
 *  its controls and the pointer. */
const THEATER_IDLE_MS = 3000;
/** What wakes the theater view's controls. */
const THEATER_WAKE_EVENTS = [
  "pointermove",
  "pointerdown",
  "keydown",
  "wheel",
] as const;

/**
 * The view fades in everywhere but Linux. WebKitGTK 2.54 rebuilds its
 * layers each time a video appears inside a full-window layer that is
 * still animating, and a motion cover or Canvas mounting during the fade
 * blacked the whole window out three times before it settled. Without the
 * fade one short flash is left: WebKit creating the video layer itself.
 */
const FADE_IN = LINUX ? "" : " animate-fade-in";

interface ImmersiveViewProps {
  /** Which entry point opened the view — only used to pick the first
   *  column in the narrow single-column fallback. */
  initialTab: "nowPlaying" | "lyrics";
  /** Theater mode for this visit, whatever the setting says. */
  startsInTheater?: boolean;
  onClose: () => void;
  onNavigateToArtist: (artistId: number) => void;
  onNavigateToAlbum: (albumId: number) => void;
  isLiked: boolean;
  onToggleLike: () => void;
}

/**
 * Immersive view (issue #328) — the now-playing cover/transport and the
 * synced lyrics merged into one fullscreen view so the user can switch
 * tracks while reading lyrics, with no empty side space on wide
 * displays. Replaces the old mutually-exclusive `FullscreenNowPlaying` /
 * `FullscreenLyrics` overlays.
 *
 * Two genuinely distinct interfaces, chosen by `immersive.merged_lyrics`
 * (forced to the classic one on narrow windows where two columns don't
 * fit):
 *  - **merged** (pref ON + wide window): now-playing on the left + a
 *    tabbed control panel ([`ImmersiveSidePanel`] — Lyrics / Queue) on
 *    the right — below it on a portrait window (#1077); a `PanelRight`
 *    (`PanelBottom`) button hides/shows the panel. The Queue button, in
 *    the opposite corner, gives the play queue a column of its own there
 *    while the lyrics keep theirs (`immersive.queue_column`, discussion
 *    #1268), on a window with room for the three.
 *  - **classic** (pref OFF or narrow window): now-playing fullscreen with
 *    a Mic2 button flipping to a lyrics-only fullscreen — the pre-#328
 *    behaviour, deliberately left intact (no panel, no queue).
 *
 * Native fullscreen (`immersive.use_native_fullscreen`, default OFF)
 * drives the OS window into real fullscreen on open and restores the
 * prior window state on close.
 *
 * Theater mode (`immersive.theater_mode`, the Tv button) is the same view
 * set up as a display across the room: always the two columns, the
 * Tracklist tab beside the cover, scaled up to the window, in native
 * fullscreen, the controls and the pointer hidden after a few idle
 * seconds, and the display kept on while the music plays. Escape closes the view; exiting OS
 * fullscreen another way (F11) is deliberately decoupled — it leaves the
 * view as a windowed overlay rather than dismissing it.
 */
export function ImmersiveView({
  initialTab,
  startsInTheater,
  onClose,
  onNavigateToArtist,
  onNavigateToAlbum,
  isLiked,
  onToggleLike,
}: ImmersiveViewProps) {
  const { t } = useTranslation();
  const { currentTrack } = usePlayer();
  const {
    mergedLyrics,
    useNativeFullscreen,
    hideEmptyLyrics,
    theaterMode,
    queueColumn,
    loaded: prefsLoaded,
  } = useImmersivePrefs();
  const {
    value: theater,
    overridden: theaterOverridden,
    toggle: toggleTheater,
  } = usePrefToggle(
    IMMERSIVE_PREF_KEYS.theaterMode,
    theaterMode,
    startsInTheater ? true : null,
  );
  const { value: queueWanted, toggle: toggleQueuePref } = usePrefToggle(
    IMMERSIVE_PREF_KEYS.queueColumn,
    queueColumn,
  );
  const openClip = useOpenClip();
  const clipShown = openClip !== null;
  // The track's music video, when one is open over it: whether its lyrics
  // can follow it, and the clock they follow — the song's moment in the
  // clip, not the paused track's position. Aligned only while the clip
  // plays in the frame with the lyrics shown beside it, which is known
  // further down, once the lyrics and the panel are: kept in state and
  // updated during the render that learns it.
  const [alignWanted, setAlignWanted] = useState(false);
  const clipSync = useClipLyricsSync(currentTrack, alignWanted);
  const lyrics = useTrackLyrics({ clock: clipSync.clock });
  // The reading the lines are drawn with (the panel header's toggle), so
  // the unfollowed text keeps the translation or romanization the synced
  // lines show.
  const { mode: storedLocalization } = useLyricsLocalization();
  // What the lyrics surfaces draw: followed on the clip, or shown without
  // being followed when no mapping is trusted (yet).
  const shownLyrics = lyricsBesideClip(
    lyrics,
    clipSync.sync,
    clipSync.seekToSong,
    storedLocalization,
  );
  const lyricsNotice =
    clipSync.sync.status === "unsynced" ? t("clip.lyricsNotSynced") : null;

  // Per-track Canvas (issue #442). Only a real library track can carry one
  // (radio uses a negative sentinel id and has no local row), so the
  // toggle + set/remove entry gate on that. The toggle only shows when the
  // track actually has a Canvas and motion isn't reduced — never a dead
  // control; the "⋯" set/remove entry shows for any eligible track.
  const canvasEnabled = useCanvasEnabled();
  const reducedMotion = usePrefersReducedMotion();
  const canvasPath = useTrackCanvas(currentTrack);
  // The playing track's music video, probed as the now-playing panel does.
  const trackClip = useTrackClip(currentTrack, true);
  const [canvasPickerOpen, setCanvasPickerOpen] = useState(false);
  // Freeze the target track + its Canvas state when the picker opens, so an
  // auto-advance to the next track mid-dialog can't redirect a set/remove
  // onto the wrong track. Kept after close for the exit animation; the next
  // open overwrites it with a fresh snapshot.
  const [canvasPickerTarget, setCanvasPickerTarget] = useState<{
    trackId: number;
    hasCanvas: boolean;
  } | null>(null);
  // Two questions, and conflating them hid the server Canvas entirely.
  //
  // `canvasShowable` asks whether this track can DISPLAY one. A server track
  // can: it plays under a negative sentinel, but its clip comes from the
  // server, not from a local row. Requiring a non-negative id here left the
  // "Show Canvas" toggle unrendered — and since the toggle defaults to OFF,
  // that meant the clip could never be revealed at all.
  //
  // `canvasEditable` asks whether the PICKER may act on it, which does need a
  // real library row: the picker writes `track_canvas` keyed on a rowid, and
  // a server clip is not ours to replace or delete in any case.
  const canvasShowable =
    currentTrack && !isRadioTrack(currentTrack) ? currentTrack : null;
  const canvasEditable =
    canvasShowable && canvasShowable.id >= 0 ? canvasShowable : null;
  const canvasAvailable = !!canvasPath && !reducedMotion;
  // The picker sets/removes the MANUAL local Canvas only. A Canvas that came
  // from a plugin (issue #473) or from the bound server is a URL, and must
  // NOT read as "has a Canvas to remove" — neither is ours to delete.
  // `canvasEditable` already keeps a server track out of the picker. Shared
  // local-vs-remote split with CanvasStage.
  const hasManualCanvas = !!canvasPath && !isRemoteCanvasUrl(canvasPath);

  // Escape close + focus trap. Only mounted while open → pass `true`.
  const dialogRef = useModalA11y<HTMLDivElement>(true, onClose);

  // Track the viewport size so the dual layout collapses on narrow
  // windows and stacks on portrait ones. `window.innerWidth` is fine — the
  // view is always full-window so there's no inner container to measure.
  const [viewport, setViewport] = useState(() => ({
    width: window.innerWidth,
    height: window.innerHeight,
  }));
  useEffect(() => {
    const onResize = () =>
      setViewport({ width: window.innerWidth, height: window.innerHeight });
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);
  const viewportWidth = viewport.width;
  const theaterZoom = theater
    ? Math.min(
        THEATER_MAX_ZOOM,
        Math.max(1, viewportWidth / THEATER_BASE_WIDTH),
      )
    : 1;
  // A window taller than wide (a monitor turned to portrait, #1077) has the
  // height to spare and not the width: the panel goes below now-playing,
  // across the whole width, instead of beside it in a strip of 40 %. Only
  // when there is height enough for it — measured in layout pixels, since
  // theater mode's zoom shrinks the height the foreground is laid out in.
  const portrait =
    viewport.height > viewportWidth &&
    viewport.height / theaterZoom >= STACKED_MIN_HEIGHT;
  // Stacked, the layout needs far less width than two columns: a 1080 px
  // portrait screen at 125 % or 150 % Windows scaling is only 864 or 720
  // CSS px wide, and would otherwise fall back to the classic view.
  const narrow =
    viewportWidth < (portrait ? PORTRAIT_NARROW_BREAKPOINT : NARROW_BREAKPOINT);

  // The track's music video beside its lyrics: in the hero, where the
  // cover is, with the lyrics panel following it — whenever the track has
  // lyrics and the window two columns. Enlarged, it covers the whole view
  // as before (`ClipStage`), and shrinking it brings it back here. Without
  // lyrics, or for another track's clip, the clip covers the view.
  const [expandedClip, setExpandedClip] = useState<number | null>(null);
  // The frame takes the focus when Shrink, which had it, gives way to it.
  const [shrunkClip, setShrunkClip] = useState<number | null>(null);
  // Lyrics still being looked up count as lyrics: the view opened from the
  // panel's Enlarge, the clip already playing, would otherwise cover the
  // view for the moment the lookup takes, then fold into the frame.
  const lyricsPending =
    lyrics.payload == null && lyrics.error == null && lyrics.isFetching;
  const clipHasLyrics =
    lyricsPending ||
    (lyrics.payload != null &&
      lyrics.payload.content.trim() !== "" &&
      lyrics.error == null);
  const clipBesideLyrics =
    clipSync.sync.status !== "none" && clipHasLyrics && !narrow;
  const clipFramed =
    clipBesideLyrics && openClip !== null && expandedClip !== openClip.session;
  // Two genuinely distinct interfaces, chosen by the merged pref (and
  // forced to the classic one on narrow windows where two columns don't
  // fit):
  //  - `dual` → NEW merged view: now-playing + a tabbed control panel
  //    (Lyrics / Queue) on the right, toggled with a PanelRight button.
  //  - else  → CLASSIC view: now-playing fullscreen with a Mic2 button
  //    that flips to a lyrics-only fullscreen (the pre-#328 behaviour,
  //    unchanged — no panel, no queue).
  // Theater mode always has the two columns: the tracklist beside the
  // cover is what it is for.
  // A clip beside its lyrics asks for them too: the classic view shows one
  // column at a time, and the clip would have nowhere to play while the
  // lyrics are up.
  const dual = (mergedLyrics || theater || clipFramed) && !narrow;
  // Where the panel docks in the dual layout: beside now-playing, or below
  // it on a portrait window. Theater mode follows the same rule — a TV
  // turned on its side wants its tracklist below the cover too.
  const panelBelow = dual && portrait;
  // The queue in a column of its own, the lyrics staying in theirs: at the
  // other end of a landscape window, beside the lyrics in the row below on
  // a portrait one. Without the room, or in the classic view, the setting
  // waits and the queue is a tab again.
  const queueFits =
    dual &&
    viewportWidth / theaterZoom >=
      (portrait ? PORTRAIT_QUEUE_COLUMN_MIN_WIDTH : QUEUE_COLUMN_MIN_WIDTH);
  const queueBeside = queueWanted && queueFits && currentTrack !== null;

  // Static source for the blurred backdrop: a pre-resized variant or
  // nothing. Never a library track's `artwork_path`, which can be the
  // animated file the cover picker accepts — see the background comment
  // below (#615). A stream (radio, remote queue) has no variants and no
  // cover picker: its `artwork_path` is a cover fetched for the song or
  // the station's logo, both still images, and without it a radio played
  // on plain black while the mini-player took its colours (#763).
  const streamBackdrop = isStreamTrack(currentTrack)
    ? (currentTrack?.artwork_path ?? null)
    : null;
  const staticBackdrop =
    currentTrack?.artwork_path_2x ??
    currentTrack?.artwork_path_1x ??
    streamBackdrop;

  // Dual: which tab the control panel shows + whether it's open.
  const [chosenTab, setActiveTab] = useState<ImmersiveTab>("lyrics");
  // The queue has no tab while it has its column.
  const activeTab: ImmersiveTab =
    queueBeside && chosenTab === "queue" ? "lyrics" : chosenTab;
  const [panelOpen, setPanelOpen] = useState(true);
  // Classic: which of the two fullscreens is visible. Opening via the
  // lyrics button lands on lyrics.
  const [classicSide, setClassicSide] = useState<"nowPlaying" | "lyrics">(
    initialTab === "lyrics" ? "lyrics" : "nowPlaying",
  );

  // A track with no lyrics can close the lyrics column on its own
  // (#794, opt-in). Only a finished lookup decides: while the next one
  // runs, the column keeps the previous verdict, so two tracks without
  // lyrics in a row do not flash it open in between. A failed lookup is
  // not "no lyrics" — the column carries its retry.
  const lyricsAreEmpty =
    (lyrics.payload == null ||
      lyrics.payload.content.trim() === "" ||
      lyrics.excludedGenre != null) &&
    lyrics.error == null;
  const [settledEmpty, setSettledEmpty] = useState(false);
  if (!lyrics.isFetching && settledEmpty !== lyricsAreEmpty) {
    setSettledEmpty(lyricsAreEmpty);
  }
  // Reopening the column by hand wins until the song changes. A radio
  // station keeps one id from song to song, so the title and artist are
  // part of what "this song" means.
  const songKey = currentTrack
    ? `${currentTrack.id}:${currentTrack.artist_name ?? ""}:${currentTrack.title}`
    : null;
  const [shownAnywayFor, setShownAnywayFor] = useState<string | null>(null);
  // Forgotten as soon as the song changes, so coming back to it later
  // starts from the setting again.
  const [lastSongKey, setLastSongKey] = useState(songKey);
  if (lastSongKey !== songKey) {
    setLastSongKey(songKey);
    setShownAnywayFor(null);
  }
  const autoHidden =
    hideEmptyLyrics &&
    settledEmpty &&
    activeTab === "lyrics" &&
    shownAnywayFor !== songKey;
  const panelShown = panelOpen && !autoHidden;
  // Aligned only while the lyrics are on screen beside the framed clip:
  // enlarged, the clip covers them; with the panel closed or another tab
  // chosen, nothing shows them. Turning false cancels a request in flight.
  const lyricsBesideFrame = clipFramed && panelShown && activeTab === "lyrics";
  if (alignWanted !== lyricsBesideFrame) setAlignWanted(lyricsBesideFrame);

  const togglePanel = () => {
    // Hidden for want of lyrics, whatever the user's own toggle says: one
    // press shows it, not two.
    if (autoHidden) {
      setShownAnywayFor(songKey);
      setPanelOpen(true);
      return;
    }
    setPanelOpen((v) => !v);
  };
  const toggleClassicLyrics = () =>
    setClassicSide((s) => (s === "lyrics" ? "nowPlaying" : "lyrics"));

  // The queue beside the lyrics: turning it on brings them up in the panel
  // rather than the tracklist, which lists what the queue column does.
  const toggleQueue = () => {
    if (!queueWanted) setActiveTab("lyrics");
    toggleQueuePref();
  };

  // ── Theater mode ─────────────────────────────────────────────────
  // Entering theater mode opens the panel on the tracklist — unless the
  // view was opened for its lyrics and is only starting in theater mode, or
  // the queue has its column, which lists the same tracks. Decided once the
  // prefs are known: a view that starts in theater mode would otherwise
  // take the queue for having no column.
  const [theaterShown, setTheaterShown] = useState(false);
  if (prefsLoaded && theater !== theaterShown) {
    setTheaterShown(theater);
    if (theater) {
      setPanelOpen(true);
      if (!queueBeside && (theaterOverridden || initialTab !== "lyrics")) {
        setActiveTab("tracklist");
      }
    }
  }

  // Idle: no pointer move and no key for a few seconds hides the controls
  // and the pointer (CSS on `data-idle`); any of them brings them back.
  // Focus goes back to the view itself, so the key that wakes it reaches
  // the shortcuts — Space, the arrows, what a remote sends — rather than
  // pressing an unseen button or jumping to a focused tracklist row. Not
  // from a dialog or a menu opened over the view (the Canvas picker):
  // that one is being read, and keeps its focus.
  const [idle, setIdle] = useState(false);
  useEffect(() => {
    if (!theater) return;
    let timer = 0;
    const arm = () => {
      window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        setIdle(true);
        const view = dialogRef.current;
        const focused = document.activeElement;
        if (
          view &&
          focused instanceof HTMLElement &&
          focused !== view &&
          view.contains(focused) &&
          focused.closest('[role="dialog"], [role="menu"]') === view
        ) {
          view.focus({ preventScroll: true });
        }
      }, THEATER_IDLE_MS);
    };
    const wake = () => {
      setIdle(false);
      arm();
    };
    arm();
    for (const type of THEATER_WAKE_EVENTS) {
      window.addEventListener(type, wake, { capture: true, passive: true });
    }
    return () => {
      window.clearTimeout(timer);
      for (const type of THEATER_WAKE_EVENTS) {
        window.removeEventListener(type, wake, { capture: true });
      }
    };
  }, [theater, dialogRef]);
  const chromeHidden = theater && idle;

  // The display stays on while the music plays, for as long as theater
  // mode lasts (`power.rs`); given back when it ends or the view closes.
  // The backend lets it lapse on its own while the window is minimized or
  // hidden to the tray, where the view stays mounted but shows nobody —
  // the page is still "visible" to itself there.
  useEffect(() => {
    if (!theater) return;
    playerHoldDisplay(true).catch((err) =>
      console.error("[ImmersiveView] hold display failed", err),
    );
    return () => {
      playerHoldDisplay(false).catch((err) =>
        console.error("[ImmersiveView] release display failed", err),
      );
    };
  }, [theater]);

  // ── Native fullscreen (reversible) ───────────────────────────────
  // The floating top-right buttons, which the side panel measures.
  const buttonBarRef = useRef<HTMLDivElement>(null);

  // Enter on mount, restore the prior window state on unmount. Refs so
  // the cleanup restores exactly what we changed even if mount/unmount
  // race a very fast open→close.
  //
  // Theater mode asks for it too, whatever the pref: turning it off leaves
  // fullscreen again, unless the pref wants it for the whole view.
  const wantNativeFullscreen = useNativeFullscreen || theater;
  const enteredFullscreenRef = useRef(false);
  const priorMaximizedRef = useRef(false);
  useEffect(() => {
    // Wait for the real pref before touching the OS window — acting on
    // the optimistic default would flash a user who disabled native
    // fullscreen into fullscreen for one tick.
    if (!prefsLoaded || !wantNativeFullscreen) return;
    let cancelled = false;
    (async () => {
      try {
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        const win = getCurrentWindow();
        const alreadyFullscreen = await win.isFullscreen();
        if (alreadyFullscreen || cancelled) return;
        priorMaximizedRef.current = await win.isMaximized();
        if (cancelled) return;
        await win.setFullscreen(true);
        // The cleanup may have fired while `setFullscreen(true)` was in
        // flight (fast open→close). It skips restoration because
        // `enteredFullscreenRef` was still false, so undo here and don't
        // claim ownership — otherwise the window stays fullscreen after
        // unmount.
        if (cancelled) {
          await win.setFullscreen(false);
          if (priorMaximizedRef.current) await win.maximize();
          return;
        }
        enteredFullscreenRef.current = true;
      } catch (err) {
        console.error("[ImmersiveView] enter fullscreen failed", err);
      }
    })();
    return () => {
      cancelled = true;
      if (!enteredFullscreenRef.current) return;
      enteredFullscreenRef.current = false;
      const wasMaximized = priorMaximizedRef.current;
      (async () => {
        try {
          const { getCurrentWindow } = await import("@tauri-apps/api/window");
          const win = getCurrentWindow();
          await win.setFullscreen(false);
          // Leaving fullscreen drops back to a normal window; restore the
          // maximized state if that's where the user was.
          if (wasMaximized) await win.maximize();
        } catch (err) {
          console.error("[ImmersiveView] exit fullscreen failed", err);
        }
      })();
    };
  }, [prefsLoaded, wantNativeFullscreen]);

  const showNowPlaying = dual || classicSide === "nowPlaying";

  return (
    <div
      ref={dialogRef}
      role="dialog"
      aria-modal="true"
      aria-label={t("playerBar.openFullscreen")}
      // Marker so skins exclude the immersive view from their modal /
      // surface chrome overrides — it's a full-screen takeover with its
      // own always-dark styling and must look identical across skins
      // (without this, Liquid repaints it as a light glass modal).
      data-immersive="true"
      // `dark` establishes an always-dark context so the shared player
      // controls (PlaybackControls / VolumeControl / ProgressBar) render
      // their dark-theme variants (hover / track) over the dark backdrop,
      // even when the app theme is light.
      className="dark fixed inset-0 z-100 bg-zinc-950 outline-none!"
      // Theater mode, and whether its controls are hidden for want of
      // input (`app.css`).
      data-theater={theater || undefined}
      data-idle={chromeHidden || undefined}
      // Where focus goes when theater mode turns idle; never outlined (the
      // global ring is unlayered, hence the important).
      tabIndex={-1}
    >
      {/* Blurred artwork background — flat dark gradient fallback. Same
          recipe as the old overlays. The fade-in (`FADE_IN`, none on
          Linux) lives here so the opaque `bg-zinc-950` above paints solid
          from frame 1.

          Deliberately a pre-resized variant, and **only** one: behind a
          64 px blur at 150% scale a 128 px source is indistinguishable,
          and the thumbnails the artwork pipeline generates are
          single-frame. An animated cover — what "Change cover → Local
          file" accepts, since it takes webp and refuses video — was
          otherwise decoded frame by frame *and* blurred over the whole
          screen, which is the stutter reported in #615.

          Hence the branch on `staticBackdrop` rather than on
          `artwork_path`, and no `path` passed for a library track:
          `size="2x"` falls back to the full source when neither thumbnail
          exists, which would have put the animated file right back here on
          an album the thumbnail worker has not caught up with. No static
          variant means the gradient, not the animation. It still plays,
          once, on the foreground cover. A stream's `path` is the one
          exception — see `streamBackdrop`.

          Blurred once, not once per frame (`PrecomputedBlur`): a CSS blur
          over the whole screen is recomputed under every frame the lyrics
          or the visualizer repaint, which held the view to 4–9 frames a
          second under WebKitGTK's software renderer. */}
      <div className={`absolute inset-0 overflow-hidden${FADE_IN}`}>
        {staticBackdrop ? (
          <PrecomputedBlur
            key={staticBackdrop}
            src={resolveArtwork(
              {
                full: streamBackdrop,
                x1: currentTrack?.artwork_path_1x ?? null,
                x2: currentTrack?.artwork_path_2x ?? null,
              },
              "2x",
            )}
            blur={64}
            scale={1.5}
          />
        ) : (
          <div className="w-full h-full bg-linear-to-br from-zinc-800 to-zinc-950" />
        )}
        <div className="absolute inset-0 bg-black/65" />
      </div>

      {/* Foreground. Inert while a music video covers it (#1073): out of
          reach of Tab and of the pointer, so nothing unseen can be pressed.
          The lyrics in it follow the clip's clock while one plays beside
          them (`LyricsClockContext`: the karaoke fill and the held notes
          read it too). */}
      <LyricsClockContext.Provider value={clipSync.clock}>
        <div
          inert={clipShown && !clipFramed}
          className={`relative h-full flex flex-col text-white${FADE_IN}`}
          style={theaterZoom !== 1 ? { zoom: theaterZoom } : undefined}
        >
          {/* Shared top bar — panel toggle + share + close. Absolute so
            the columns own the full height underneath. The side panel
            measures it to know how much of its own top line is free.

            Its padding is click-through: only the buttons take the
            pointer. The bar sits above the columns (`z-10`), so its
            transparent 32px left padding and 24px above and below the
            buttons swallowed clicks meant for what is underneath — the
            end of the side panel's tabs when they fit with little to
            spare (#752 review), and a strip of the lyrics or queue. */}
          <div
            ref={buttonBarRef}
            data-theater-chrome
            className="absolute top-0 end-0 z-10 flex items-center justify-end gap-3 px-8 py-6 pointer-events-none *:pointer-events-auto"
          >
            {currentTrack &&
              (dual ? (
                <button
                  type="button"
                  onClick={togglePanel}
                  aria-label={t("immersive.togglePanel")}
                  aria-pressed={panelShown}
                  title={t("immersive.togglePanel")}
                  className={`p-2.5 rounded-full transition-colors ${
                    panelShown
                      ? "bg-white/25 text-white"
                      : "bg-white/10 hover:bg-white/20 text-white/80"
                  }`}
                >
                  {panelBelow ? (
                    <PanelBottom size={22} />
                  ) : (
                    <PanelRight className="rtl:-scale-x-100" size={22} />
                  )}
                </button>
              ) : (
                <button
                  type="button"
                  onClick={toggleClassicLyrics}
                  aria-label={t("playerBar.lyrics")}
                  aria-pressed={classicSide === "lyrics"}
                  title={t("playerBar.lyrics")}
                  className={`p-2.5 rounded-full transition-colors ${
                    classicSide === "lyrics"
                      ? "bg-white/25 text-white"
                      : "bg-white/10 hover:bg-white/20 text-white/80"
                  }`}
                >
                  <Mic2 size={22} />
                </button>
              ))}
            {/* Open the track's music video (#1073), as the now-playing
              panel's "Switch to video" does: the clip covers this view
              (`ClipStage`), whose own controls go back to the audio. The
              clapperboard, not the Canvas's play square beside it. */}
            {currentTrack && trackClip && !clipShown && (
              <button
                type="button"
                onClick={() =>
                  openClipForTrack(currentTrack, trackClip, currentTrack)
                }
                aria-label={t("clip.switchToVideo")}
                title={t("clip.switchToVideo")}
                className="p-2.5 rounded-full bg-white/10 hover:bg-white/20 text-white/80 transition-colors"
              >
                <Clapperboard size={22} />
              </button>
            )}
            {/* Show Canvas toggle — only when the current track has a Canvas
              and motion isn't reduced (never a dead control). */}
            {canvasShowable && canvasAvailable && (
              <CanvasToggleButton
                enabled={canvasEnabled}
                onToggle={() => setCanvasEnabled(!canvasEnabled)}
                className={`p-2.5 rounded-full transition-colors ${
                  canvasEnabled
                    ? "bg-white/25 text-white"
                    : "bg-white/10 hover:bg-white/20 text-white/80"
                }`}
              />
            )}
            {/* Set / remove the track's Canvas — the immersive "⋯". */}
            {canvasEditable && (
              <button
                type="button"
                onClick={() => {
                  setCanvasPickerTarget({
                    trackId: canvasEditable.id,
                    hasCanvas: hasManualCanvas,
                  });
                  setCanvasPickerOpen(true);
                }}
                aria-label={t("canvas.setTitle")}
                title={t("canvas.setTitle")}
                className="p-2.5 rounded-full bg-white/10 hover:bg-white/20 text-white/80 transition-colors"
              >
                <MoreHorizontal size={22} />
              </button>
            )}
            {currentTrack && (
              <ImmersiveShareButton
                track={currentTrack}
                // Empty while a fetch runs: the previous track's lyrics
                // linger until the new ones land.
                lyricLines={
                  lyrics.isFetching ? [] : shareableLyricLines(lyrics)
                }
                activeLyricIndex={shownLyrics.activeIndex}
                lyricsSource={{ payload: lyrics.payload, error: lyrics.error }}
              />
            )}
            <button
              type="button"
              onClick={toggleTheater}
              aria-label={t("immersive.theater")}
              aria-pressed={theater}
              title={t("immersive.theater")}
              className={`p-2.5 rounded-full transition-colors ${
                theater
                  ? "bg-white/25 text-white"
                  : "bg-white/10 hover:bg-white/20 text-white/80"
              }`}
            >
              <Tv size={22} />
            </button>
            <button
              type="button"
              onClick={onClose}
              aria-label={t("common.close")}
              className="p-2.5 rounded-full bg-white/10 hover:bg-white/20 transition-colors"
            >
              <X size={22} />
            </button>
          </div>

          {/* The queue's column opens under its button, in the corner the
            bar leaves free: one more button in the bar would take room
            from the panel's tabs, on every window. Only when there is
            room for the column (never a dead control). After the bar, so
            the view still opens with the focus on the panel's button. */}
          {currentTrack && queueFits && (
            <div
              data-theater-chrome
              className="absolute top-0 start-0 z-10 px-6 py-6 pointer-events-none *:pointer-events-auto"
            >
              <button
                type="button"
                onClick={toggleQueue}
                aria-label={t("immersive.toggleQueue")}
                aria-pressed={queueBeside}
                title={t("immersive.toggleQueue")}
                className={`p-2.5 rounded-full transition-colors ${
                  queueBeside
                    ? "bg-white/25 text-white"
                    : "bg-white/10 hover:bg-white/20 text-white/80"
                }`}
              >
                <ListMusic size={22} />
              </button>
            </div>
          )}

          {/* Columns — or rows, with the panel below on a portrait window. */}
          <div
            className={`flex-1 flex min-h-0${panelBelow ? " flex-col" : ""}`}
          >
            {queueBeside && !panelBelow && (
              <QueueColumn className="w-1/5 min-w-68 shrink-0 border-e border-white/10" />
            )}
            {showNowPlaying && (
              <div
                // Stacked, the column is a size container: the cover is
                // capped by the column's height, not the window's.
                className={`min-w-0 min-h-0 flex-1 transition-all duration-300${
                  panelBelow ? " [container-type:size]" : ""
                }`}
              >
                <ImmersiveNowPlaying
                  stacked={panelBelow}
                  onClose={onClose}
                  onNavigateToArtist={onNavigateToArtist}
                  onNavigateToAlbum={onNavigateToAlbum}
                  isLiked={isLiked}
                  onToggleLike={onToggleLike}
                  clipFrame={
                    clipFramed && openClip
                      ? {
                          onEnlarge: () => setExpandedClip(openClip.session),
                          focusEnlarge: shrunkClip === openClip.session,
                        }
                      : null
                  }
                />
              </div>
            )}
            {/* NEW merged view → tabbed control panel on the right, or
              below on a portrait window. Below, the floating buttons sit
              over now-playing, not over the panel, so the panel does not
              measure them: its tabs have the whole line. */}
            {((dual && panelShown) || (panelBelow && queueBeside)) &&
              currentTrack && (
                <div
                  className={
                    panelBelow
                      ? "min-h-0 h-[45%] shrink-0 border-t border-white/10 flex"
                      : `min-w-0 shrink-0 border-s border-white/10 ${
                          queueBeside ? "w-[36%]" : "w-2/5"
                        }`
                  }
                >
                  {queueBeside && panelBelow && (
                    <QueueColumn
                      below
                      className={
                        panelShown
                          ? "w-2/5 shrink-0 border-e border-white/10"
                          : "flex-1 min-w-0"
                      }
                    />
                  )}
                  {panelShown && (
                    <div className="h-full min-w-0 flex-1">
                      <ImmersiveSidePanel
                        track={currentTrack}
                        lyrics={shownLyrics}
                        lyricsNotice={lyricsNotice}
                        activeTab={activeTab}
                        onTabChange={setActiveTab}
                        buttonBarRef={panelBelow ? undefined : buttonBarRef}
                        queueBeside={queueBeside}
                      />
                    </div>
                  )}
                </div>
              )}
            {/* CLASSIC view → lyrics-only fullscreen (pre-#328 behaviour). */}
            {!dual && classicSide === "lyrics" && currentTrack && (
              <div className="min-w-0 flex-1">
                <ImmersiveLyricsColumn
                  track={currentTrack}
                  payload={shownLyrics.payload}
                  lrcLines={shownLyrics.lrcLines}
                  isSynced={shownLyrics.isSynced}
                  activeIndex={shownLyrics.activeIndex}
                  activeWordIndex={shownLyrics.activeWordIndex}
                  activeBackgroundWordIndex={
                    shownLyrics.activeBackgroundWordIndex
                  }
                  overlapIndex={shownLyrics.overlapIndex}
                  overlapWordIndex={shownLyrics.overlapWordIndex}
                  overlapBackgroundWordIndex={
                    shownLyrics.overlapBackgroundWordIndex
                  }
                  activeInterlude={shownLyrics.activeInterlude}
                  isFetching={shownLyrics.isFetching}
                  error={shownLyrics.error}
                  excludedGenre={shownLyrics.excludedGenre}
                  staticText={shownLyrics.radioPlainText}
                  isRadio={shownLyrics.isRadio || shownLyrics.isPodcast}
                  onSeek={shownLyrics.seekToLine}
                  onImport={() => void shownLyrics.importLyrics()}
                  onRefetch={() => void shownLyrics.refetch()}
                  onCoverClick={toggleClassicLyrics}
                  notice={lyricsNotice}
                />
              </div>
            )}
          </div>
        </div>
      </LyricsClockContext.Provider>

      {/* A track's music video enlarged (#1073), over everything above and
          outside the theater zoom — unless it plays in the hero beside its
          lyrics, where Shrink brings it back to. */}
      {!clipFramed && (
        <ClipStage
          onShrink={
            clipBesideLyrics
              ? () => {
                  setShrunkClip(openClip?.session ?? null);
                  setExpandedClip(null);
                }
              : undefined
          }
        />
      )}

      {canvasPickerTarget && (
        <CanvasPickerModal
          trackId={canvasPickerTarget.trackId}
          hasCanvas={canvasPickerTarget.hasCanvas}
          isOpen={canvasPickerOpen}
          onClose={() => setCanvasPickerOpen(false)}
          onSuccess={() => {
            /* invalidateTrackCanvas already ran in the modal; the hooks
               re-resolve on the next render tick. */
          }}
        />
      )}
    </div>
  );
}

/** The play queue in a column of its own, beside the lyrics (discussion
 *  #1268), titled on the line of the view's buttons: past the one that
 *  opened it, which floats over the column's corner — or, `below`
 *  now-playing on a portrait window, just under the border like the tabs
 *  beside it. */
function QueueColumn({
  className,
  below = false,
}: {
  className: string;
  below?: boolean;
}) {
  const { t } = useTranslation();
  return (
    <section
      aria-label={t("queue.title")}
      className={`h-full min-h-0 flex flex-col text-white ${className}`}
    >
      <div
        className={`shrink-0 pb-4 pe-6 ${below ? "ps-7 pt-4" : "ps-20 pt-6"}`}
      >
        <h2 className="min-h-10.5 flex items-center text-sm font-medium text-white/90">
          {t("queue.title")}
        </h2>
      </div>
      <ImmersiveQueueTab />
    </section>
  );
}

/**
 * A pref of the view toggled from the view itself: it answers at once, the
 * stored one catches up. `initial` stands in for it for this visit, without
 * writing anything (`overridden`: so does a toggle made here).
 *
 * Writes go one after the other, so two quick toggles cannot store the
 * first value last; only the latest one's failure undoes the toggle.
 */
function usePrefToggle(
  key: string,
  stored: boolean,
  initial: boolean | null = null,
) {
  const profileId = useProfile().activeProfile?.id ?? null;
  const [override, setOverride] = useState<boolean | null>(initial);
  const value = override ?? stored;
  const writesRef = useRef<Promise<void>>(Promise.resolve());
  const seqRef = useRef(0);
  const toggle = useCallback(() => {
    const next = !value;
    const seq = ++seqRef.current;
    setOverride(next);
    const write = writesRef.current.then(async () => {
      await setProfileSetting(key, next ? "true" : "false", "bool", profileId);
      window.dispatchEvent(new CustomEvent(IMMERSIVE_PREFS_EVENT));
    });
    writesRef.current = write.catch(() => undefined);
    write.catch((err) => {
      console.error(`[ImmersiveView] save ${key} failed`, err);
      // Back to what is stored, which the failed write did not change.
      if (seq === seqRef.current) setOverride(null);
    });
  }, [key, value, profileId]);
  return { value, overridden: override !== null, toggle };
}

/**
 * The lyrics as drawn beside the track's music video. Followed on the clip
 * (`synced`: the lines are the song's, the clock is the clip's, and a line
 * picked seeks the clip, the track waiting paused under it); shown and not
 * followed while there is no mapping to trust — every line as plain text
 * with the reading the synced lines would show, none lit, nothing scrolled
 * to. With no clip of the track, as they are.
 */
function lyricsBesideClip(
  lyrics: TrackLyrics,
  sync: ClipLyricsSync,
  seekToSong: (songMs: number) => void,
  storedLocalization: LyricsLocalizationMode,
): TrackLyrics {
  if (sync.status === "none") return lyrics;
  if (sync.status === "synced") {
    return { ...lyrics, seekToLine: (line) => seekToSong(line.timeMs) };
  }
  if (!lyrics.isSynced) return lyrics;
  return {
    ...lyrics,
    isSynced: false,
    radioPlainText: plainTextWithReading(lyrics.lrcLines, storedLocalization),
    activeIndex: -1,
    activeWordIndex: -1,
    activeLine: undefined,
    activeBackgroundWordIndex: -1,
    overlapIndex: -1,
    overlapWordIndex: -1,
    overlapBackgroundWordIndex: -1,
    activeInterlude: null,
  };
}

/** Every line as plain text, each with the reading the synced lines would
 *  show (the stored mode, as far as these lines carry it). */
function plainTextWithReading(
  lines: TrackLyrics["lrcLines"],
  stored: LyricsLocalizationMode,
): string {
  const reading = effectiveLocalizationMode(
    stored,
    availableLocalizations(lines),
  );
  return lines.map((line) => lineAsPlainText(line, reading)).join("\n");
}
