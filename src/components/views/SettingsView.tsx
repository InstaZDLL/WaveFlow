import {
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { SettingsNavigation } from "./settings/SettingsNavigation";
import {
  AppearanceSection,
  AudioSection,
  DataSection,
  DiagnosticsSection,
  GeneralSection,
  IntegrationsSection,
  LibrarySection,
  LyricsSection,
  preloadSettingsSections,
  ShortcutsSection,
} from "./settings/sections";
import {
  SETTINGS_CATEGORIES,
  type SettingsCategory,
  type SettingsCardId,
  type SettingsGroupId,
} from "./settings/settingsCatalog";
import "./settings/settings.css";
import {
  dopPlatformSupported as isDopPlatform,
  SettingsResetScope,
  type CompletedReset,
} from "./settings/settingsReset";
import {
  AUDIO_SETTINGS,
  audioChange,
  AUTO_ANALYZE,
  AUTO_START,
  AUTOMIX,
  DISCORD_RPC,
  DLNA_CONFIG,
  DLNA_STATUS,
  DYNAMIC_CROSSFADE,
  LASTFM_CREDENTIALS,
  LASTFM_STATUS,
  LYRICS_TRANSLATION,
  MINIMIZE_TO_TRAY,
  MPD_CONFIG,
  MPD_STATUS,
  OFFLINE_MODE,
  PREFER_LRCLIB,
  SMART_CROSSFADE,
  TRACK_CHANGE_NOTIFICATION,
  UI_ZOOM,
  VISUALIZER,
} from "../../lib/settingSources";
import { useKeptSetting, useKeptToggle } from "../../hooks/useKeptSetting";
import { flushSync } from "react-dom";
import { useTranslation } from "react-i18next";
import { useSortIgnoreArticles } from "../../hooks/useSortIgnoreArticles";
import { ArrowLeft } from "lucide-react";
import { useScanOnStart } from "../../hooks/useScanOnStart";
import { useSingleClickPlay } from "../../hooks/useSingleClickPlay";
import type { ViewId } from "../../types";
import {
  lastfmLogin,
  lastfmLogout,
  setLastfmApiKey,
  setLastfmApiSecret,
} from "../../lib/tauri/integration";
import {
  batchFetchMissingAlbumCovers,
  batchFetchMissingArtistPictures,
} from "../../lib/tauri/deezer";
import { openLogFolder, readRecentLogs } from "../../lib/tauri/diagnostics";
import {
  ARCHIVE_UNREADABLE,
  exportProfile,
  importProfile,
  previewProfileArchive,
} from "../../lib/tauri/profile_io";
import { pickFile, pickSaveFile } from "../../lib/tauri/dialog";
import { dlnaSetConfig, type DlnaConfig } from "../../lib/tauri/dlna";
import { mpdSetConfig, type MpdConfig } from "../../lib/tauri/mpd";
import { generatePassword } from "../../lib/password";
import { listen } from "@tauri-apps/api/event";
import { useLibrary } from "../../hooks/useLibrary";
import { useTasks } from "../../hooks/useTasks";
import { useProfile } from "../../hooks/useProfile";
import { usePageScroll } from "../../hooks/usePageScroll";
import { useAutoplay } from "../../hooks/useAutoplay";
import { useGeneratorAlbumMode } from "../../hooks/useGeneratorAlbumMode";
import { invoke } from "../../lib/tauri/invoke";
import {
  regenerateThumbnails,
  pruneCachedAlbumCovers,
  rescanLocalArtistImages,
} from "../../lib/tauri/library";
import { UI_ZOOM_MAX, UI_ZOOM_MIN } from "../../lib/tauri/preferences";
import { applyUiZoom } from "../../hooks/useUiZoom";
import { DuplicatesModal } from "../common/DuplicatesModal";
import { ResetAppModal } from "../common/ResetAppModal";
import { ViewErrorBoundary } from "../common/ViewErrorBoundary";
import {
  ProfileArchivePreviewModal,
  type ArchivePreviewState,
} from "../common/ProfileArchivePreviewModal";
import { backendErrorText } from "../../lib/backendError";

interface SettingsViewProps {
  onNavigate: (view: ViewId) => void;
  /**
   * Open on this category instead of the one the user last had open.
   *
   * For the callers that send someone here to see a *particular* card:
   * the remembered category is the right default for opening Settings,
   * and the wrong one when something has just said "look at this".
   */
  initialCategory?: SettingsCategory;
  /** With it, the group of that page to scroll to. */
  initialGroup?: SettingsGroupId;
  /** With a group: the card of it to scroll to, instead of its top. */
  initialCard?: SettingsCardId;
  /** Changes per request, so asking for the same group twice scrolls twice. */
  revealToken?: number;
}

export type { SettingsCategory } from "./settings/settingsCatalog";

const SETTINGS_CATEGORY_STORAGE_KEY = "waveflow.settings.activeCategory";
const SETTINGS_CATEGORY_IDS = new Set<SettingsCategory>(
  SETTINGS_CATEGORIES.map((c) => c.id),
);

/**
 * Runs `onReveal` once the page it sits beside has mounted. Inside the
 * same `Suspense` boundary as the page, so a search result for a page
 * whose chunk is still loading scrolls to its group when the group
 * exists, not before.
 */
function RevealOnMount({
  request,
  onReveal,
}: {
  request: { group: string | null; card?: SettingsCardId; seq: number } | null;
  onReveal: (group: string | null, card?: SettingsCardId) => void;
}) {
  // The latest callback, without making a new render re-run a reveal
  // that already happened: only a new request does.
  const onRevealRef = useRef(onReveal);
  useLayoutEffect(() => {
    onRevealRef.current = onReveal;
  });
  useEffect(() => {
    if (request == null) return;
    requestAnimationFrame(() =>
      onRevealRef.current(request.group, request.card),
    );
  }, [request]);
  return null;
}

/** Holds a page's place, unseen, while its chunk loads. */
function SectionFallback() {
  const { t } = useTranslation();
  return (
    <div
      role="status"
      aria-busy="true"
      aria-label={t("common.loading")}
      className="settings-category min-h-[50vh]"
    />
  );
}

function readStoredCategory(): SettingsCategory {
  if (typeof window === "undefined") return "general";
  try {
    const stored = window.localStorage.getItem(SETTINGS_CATEGORY_STORAGE_KEY);
    if (stored && SETTINGS_CATEGORY_IDS.has(stored as SettingsCategory)) {
      return stored as SettingsCategory;
    }
  } catch {
    // localStorage unavailable — fall through to default.
  }
  return "general";
}

/**
 * Settings, remounted whole after a category is reset to its defaults.
 *
 * Much of what a page shows is state read once from a command when the
 * view mounts: the audio engine's switches, the DLNA and MPD configs, the
 * cards that keep a value of their own. A reset writes through those same
 * commands, and a fresh mount is the one refresh that reaches all of them;
 * the preferences that live in a hook or a provider are told through their
 * own events and never depended on this.
 *
 * The page the reset happened on is the one the fresh mount opens, not
 * whatever `initialCategory` last asked for.
 */
export function SettingsView(props: SettingsViewProps) {
  const [generation, setGeneration] = useState(0);
  const [resetCategory, setResetCategory] = useState<SettingsCategory | null>(
    null,
  );
  // A new request from outside wins over the page a reset left open.
  const [lastInitialCategory, setLastInitialCategory] = useState(
    props.initialCategory,
  );
  const [lastRevealToken, setLastRevealToken] = useState(props.revealToken);
  if (
    lastInitialCategory !== props.initialCategory ||
    lastRevealToken !== props.revealToken
  ) {
    setLastInitialCategory(props.initialCategory);
    setLastRevealToken(props.revealToken);
    setResetCategory(null);
  }
  // Above the remount, so the fresh header learns what it follows.
  const [completed, setCompleted] = useState<CompletedReset | null>(null);
  const handleCategoryReset = useCallback(
    (category: SettingsCategory, failed: number) => {
      setResetCategory(category);
      setCompleted({ category, failed });
      setGeneration((g) => g + 1);
    },
    [],
  );
  const consume = useCallback(() => setCompleted(null), []);
  const scope = useMemo(
    () => ({ onCategoryReset: handleCategoryReset, completed, consume }),
    [handleCategoryReset, completed, consume],
  );
  return (
    <SettingsResetScope.Provider value={scope}>
      <SettingsViewContent
        key={generation}
        {...props}
        initialCategory={resetCategory ?? props.initialCategory}
      />
    </SettingsResetScope.Provider>
  );
}

function SettingsViewContent({
  onNavigate,
  initialCategory,
  initialGroup,
  initialCard,
  revealToken,
}: SettingsViewProps) {
  const { t, i18n } = useTranslation();
  const { libraries, rescanLibrary } = useLibrary();
  // Category tab the user is currently viewing. Persisted to
  // localStorage so re-entering Settings lands them on the same tab
  // they last had open — small but expected polish.
  const [activeCategory, setActiveCategory] = useState<SettingsCategory>(
    () => initialCategory ?? readStoredCategory(),
  );
  // Group a settings-search result asked to reveal; cleared whenever the
  // category changes by any other route, so it never outlives its request.
  const [targetGroup, setTargetGroup] = useState<string | null>(null);
  // The latest navigation request, for `RevealOnMount`: a new object per
  // request, so asking for the same group twice still scrolls to it.
  const [revealRequest, setRevealRequest] = useState<{
    group: string | null;
    card?: SettingsCardId;
    seq: number;
  } | null>(null);
  // The banner that sends people here is visible *on* this page too, so
  // the request can arrive while Settings is already mounted — React
  // keeps the instance and the initializer above never runs again. The
  // value changes once per request, so a tab the user picks afterwards
  // is not fought over.
  useEffect(() => {
    // Falling back to the stored category rather than returning early:
    // two Settings entries can sit next to each other in history — the
    // banner pushes one while Settings is already open — and going back
    // to the ordinary one has to leave Diagnostics rather than stay
    // there. On a first mount this repeats what the initializer already
    // chose, which costs nothing.
    /* eslint-disable-next-line react-hooks/set-state-in-effect */
    setActiveCategory(initialCategory ?? readStoredCategory());
    // A restored entry carries no search target: a group revealed by an
    // earlier search result must not stay expanded in it.
    setTargetGroup(null);
    // `revealToken`: two requests in a row can name one category, with the
    // user having moved to another page between them.
  }, [initialCategory, revealToken]);
  // After the effect above, which clears the target. A group asked for from
  // outside opens like a search result does, and scrolls once its page's
  // chunk has landed (`RevealOnMount`).
  useEffect(() => {
    if (!initialGroup) return;
    /* eslint-disable-next-line react-hooks/set-state-in-effect */
    setTargetGroup(initialGroup);
    setRevealRequest((prev) => ({
      group: initialGroup,
      card: initialCard,
      seq: (prev?.seq ?? 0) + 1,
    }));
  }, [initialGroup, initialCard, revealToken]);
  const panelRef = useRef<HTMLDivElement>(null);
  const pageScroll = usePageScroll();
  const handleCategoryChange = useCallback((next: SettingsCategory) => {
    setActiveCategory(next);
    setTargetGroup(null);
    try {
      window.localStorage.setItem(SETTINGS_CATEGORY_STORAGE_KEY, next);
    } catch {
      // localStorage unavailable — not worth surfacing.
    }
  }, []);
  // Whether a sweep is running, and how far it is, come from the task
  // registry, which outlives this view: a flag of our own was lost on
  // the way to another page and back, and a bar we cleared ourselves
  // stayed full once the view that would have cleared it had gone.
  // `isStartingAnalysis` only covers the moment between the click and
  // the task registering.
  const tasks = useTasks();
  const analysisTask = tasks.find((task) => task.kind === "analysis");
  const [isStartingAnalysis, setIsStartingAnalysis] = useState(false);
  const isAnalyzingLib = isStartingAnalysis || analysisTask != null;
  // Failures are not in the registry; the sweep's own event carries them.
  const [analyzeFailed, setAnalyzeFailed] = useState(0);
  const { on: autoAnalyze, toggle: handleToggleAutoAnalyze } =
    useKeptToggle(AUTO_ANALYZE);
  const { activeProfile, refresh: refreshProfiles } = useProfile();
  const [isRescanning, setIsRescanning] = useState(false);
  const { on: autoStart, toggle: handleToggleAutoStart } =
    useKeptToggle(AUTO_START);
  const { on: minimizeToTray, toggle: handleToggleMinimizeToTray } =
    useKeptToggle(MINIMIZE_TO_TRAY);
  const {
    value: scanOnStart,
    ready: scanOnStartReady,
    setValue: setScanOnStart,
  } = useScanOnStart();
  const handleToggleScanOnStart = useCallback(() => {
    void setScanOnStart((previous) => !previous);
  }, [setScanOnStart]);
  const { value: uiZoom, change: changeUiZoom } = useKeptSetting(UI_ZOOM);
  const {
    value: singleClickPlay,
    ready: singleClickPlayReady,
    setValue: setSingleClickPlay,
  } = useSingleClickPlay();
  const [isDuplicatesOpen, setIsDuplicatesOpen] = useState(false);
  const [isResetOpen, setIsResetOpen] = useState(false);
  // Status of the last "Copy logs" click — null when idle, "ok" or
  // "fail" briefly during the toast period before clearing back to null.
  const [copyLogsStatus, setCopyLogsStatus] = useState<"ok" | "fail" | null>(
    null,
  );

  // `applyUiZoom` clamps, zooms the webview and saves; what it settled on
  // is what is shown, and the keyboard shortcuts end up there too.
  const handleZoom = useCallback(
    (asked: number) => {
      const next = Math.min(
        UI_ZOOM_MAX,
        Math.max(UI_ZOOM_MIN, Math.round(asked * 10) / 10),
      );
      if (uiZoom === null || next === uiZoom) return;
      void changeUiZoom({ apply: () => next, write: applyUiZoom });
    },
    [uiZoom, changeUiZoom],
  );
  const handleZoomDelta = (delta: number) => handleZoom((uiZoom ?? 1) + delta);
  const handleZoomReset = () => handleZoom(1);

  // Through the shared hook, which broadcasts the write: the lists already
  // on screen pick it up without being remounted.
  const handleToggleSingleClickPlay = useCallback(() => {
    void setSingleClickPlay((previous) => !previous);
  }, [setSingleClickPlay]);

  const {
    ignoreArticles,
    ready: ignoreArticlesReady,
    setIgnoreArticles,
  } = useSortIgnoreArticles();
  // The switch moves once the choice is saved, so a second click before
  // then would flip from the same value; it waits instead.
  const [savingIgnoreArticles, setSavingIgnoreArticles] = useState(false);
  const handleToggleIgnoreArticles = useCallback(() => {
    setSavingIgnoreArticles(true);
    setIgnoreArticles(!ignoreArticles)
      .catch((err) =>
        console.error("[Settings] set sort_ignore_articles failed", err),
      )
      .finally(() => setSavingIgnoreArticles(false));
  }, [ignoreArticles, setIgnoreArticles]);

  const handleCopyLogs = useCallback(async () => {
    try {
      const text = await readRecentLogs();
      await navigator.clipboard.writeText(text);
      setCopyLogsStatus("ok");
    } catch (err) {
      console.error("[Settings] copy logs failed", err);
      setCopyLogsStatus("fail");
    }
    // Clear the toast after a short window so the next click reads
    // as a fresh action rather than a still-stale confirmation.
    window.setTimeout(() => setCopyLogsStatus(null), 2000);
  }, []);

  const handleOpenLogFolder = useCallback(() => {
    openLogFolder().catch((err) =>
      console.error("[Settings] open log folder failed", err),
    );
  }, []);

  const handleRescan = async () => {
    if (isRescanning) return;
    setIsRescanning(true);
    try {
      for (const lib of libraries) {
        // Per library, like the two loops in `LibraryView`: one
        // unreadable library used to abort the rescan of every library
        // after it, and the user was told nothing about the ones that
        // never ran.
        try {
          const summary = await rescanLibrary(lib.id);
          // Stopping the scan stops the whole rescan, not just the
          // library it happened to be on.
          if (summary.cancelled) break;
        } catch (err) {
          console.error(
            `[SettingsView] rescan failed for library ${lib.id}`,
            err,
          );
        }
      }
    } catch (err) {
      console.error("[SettingsView] rescan failed", err);
    } finally {
      setIsRescanning(false);
    }
  };

  // `analysis:progress` for the failure count, which the task registry
  // does not carry.
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    listen<{
      processed: number;
      total: number;
      current_track_id: number | null;
      failed: number;
    }>("analysis:progress", (event) => {
      setAnalyzeFailed(event.payload.failed);
    })
      .then((un) => {
        unlisten = un;
      })
      .catch(() => {});
    return () => {
      if (unlisten) unlisten();
    };
  }, []);

  const handleAnalyzeLibrary = async () => {
    if (isAnalyzingLib) return;
    setIsStartingAnalysis(true);
    setAnalyzeFailed(0);
    try {
      const { analyzeLibrary } = await import("../../lib/tauri/analysis");
      await analyzeLibrary();
    } catch (err) {
      console.error("[SettingsView] analyze library failed", err);
    } finally {
      setIsStartingAnalysis(false);
    }
  };

  const handleCancelAnalyzeLibrary = async () => {
    try {
      const { cancelLibraryAnalysis } =
        await import("../../lib/tauri/analysis");
      await cancelLibraryAnalysis();
      // Nothing to flip here: the backend exits at the next track
      // boundary, and the task leaving the registry is what turns the
      // button back, whichever view started the sweep.
    } catch (err) {
      console.error("[SettingsView] cancel analyze library failed", err);
    }
  };

  // Cover batch fetch
  const [isFetchingCovers, setIsFetchingCovers] = useState(false);
  const [coverProgress, setCoverProgress] = useState<{
    current: number;
    total: number;
    albumTitle: string;
  } | null>(null);
  const [coverResultMsg, setCoverResultMsg] = useState<string | null>(null);

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    listen<{ current: number; total: number; album_title: string }>(
      "cover-fetch-progress",
      (event) => {
        setCoverProgress({
          current: event.payload.current,
          total: event.payload.total,
          albumTitle: event.payload.album_title,
        });
      },
    )
      .then((un) => {
        unlisten = un;
      })
      .catch(() => {});
    return () => {
      if (unlisten) unlisten();
    };
  }, []);

  const handleFetchMissingCovers = async () => {
    if (isFetchingCovers) return;
    setIsFetchingCovers(true);
    setCoverProgress(null);
    setCoverResultMsg(null);
    try {
      const fetched = await batchFetchMissingAlbumCovers();
      setCoverResultMsg(t("library.fetchCoversResult", { count: fetched }));
    } catch (err) {
      console.error("[SettingsView] fetch missing covers failed", err);
      setCoverResultMsg(t("library.fetchCoversFailed"));
    } finally {
      setIsFetchingCovers(false);
      window.setTimeout(() => {
        setCoverProgress(null);
        setCoverResultMsg(null);
      }, 4000);
    }
  };

  // Artist picture batch fetch
  const [isFetchingArtists, setIsFetchingArtists] = useState(false);
  const [artistFetchProgress, setArtistFetchProgress] = useState<{
    current: number;
    total: number;
    artistName: string;
  } | null>(null);

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    listen<{ current: number; total: number; artist_name: string }>(
      "artist-fetch-progress",
      (event) => {
        setArtistFetchProgress({
          current: event.payload.current,
          total: event.payload.total,
          artistName: event.payload.artist_name,
        });
      },
    )
      .then((un) => {
        unlisten = un;
      })
      .catch(() => {});
    return () => {
      if (unlisten) unlisten();
    };
  }, []);

  // Rescan local sidecar `artist.jpg` files (see scan.rs::extract_artist_image).
  const [isRescanningLocalArtists, setIsRescanningLocalArtists] =
    useState(false);
  const [localArtistRescanStatus, setLocalArtistRescanStatus] = useState<
    string | null
  >(null);

  const handleRescanLocalArtistImages = useCallback(async () => {
    if (isRescanningLocalArtists) return;
    setIsRescanningLocalArtists(true);
    setLocalArtistRescanStatus(null);
    try {
      const summary = await rescanLocalArtistImages();
      setLocalArtistRescanStatus(
        t("settings.localArtistImages.done", {
          linked: summary.linked,
          considered: summary.considered,
        }),
      );
    } catch (err) {
      console.error("[SettingsView] rescan local artist images failed", err);
    } finally {
      setIsRescanningLocalArtists(false);
      window.setTimeout(() => setLocalArtistRescanStatus(null), 5000);
    }
  }, [isRescanningLocalArtists, t]);

  const handleFetchMissingArtistPictures = async () => {
    if (isFetchingArtists) return;
    setIsFetchingArtists(true);
    setArtistFetchProgress(null);
    try {
      await batchFetchMissingArtistPictures();
    } catch (err) {
      console.error("[SettingsView] fetch missing artist pictures failed", err);
    } finally {
      setIsFetchingArtists(false);
      window.setTimeout(() => setArtistFetchProgress(null), 3000);
    }
  };

  // Lyrics translation language (Musixmatch) — issue #208.
  // `""` = no translation (default). The backend whitelist must
  // stay in sync with `SUPPORTED_TRANSLATION_LANGS` in
  // `commands/lyrics/settings.rs`; we propagate the same set + an "off"
  // sentinel here.
  const {
    value: translationLang,
    pending: translationLangPending,
    change: changeTranslationLang,
  } = useKeptSetting(LYRICS_TRANSLATION);

  const handleTranslationLangChange = async (next: string) => {
    await changeTranslationLang({
      apply: () => next,
      write: async (lang) => {
        const { setLyricsTranslationLang } =
          await import("../../lib/tauri/lyrics");
        return (await setLyricsTranslationLang(lang || null)) ?? "";
      },
    });
  };

  // Prefer LRCLIB / online providers over the track's embedded + sidecar
  // lyrics — issue #378. `false` = local-first (default).
  const { on: preferLrclib, toggle: handlePreferLrclibToggle } =
    useKeptToggle(PREFER_LRCLIB);

  // Lyrics library prefetch
  const [isPrefetchingLyrics, setIsPrefetchingLyrics] = useState(false);
  const [lyricsPrefetchProgress, setLyricsPrefetchProgress] = useState<{
    processed: number;
    total: number;
    hits: number;
    misses: number;
    failed: number;
    currentTitle: string | null;
  } | null>(null);
  const [lyricsResultMsg, setLyricsResultMsg] = useState<string | null>(null);

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    listen<{
      processed: number;
      total: number;
      hits: number;
      misses: number;
      failed: number;
      current_title: string | null;
    }>("lyrics:prefetch-progress", (event) => {
      setLyricsPrefetchProgress({
        processed: event.payload.processed,
        total: event.payload.total,
        hits: event.payload.hits,
        misses: event.payload.misses,
        failed: event.payload.failed,
        currentTitle: event.payload.current_title,
      });
    })
      .then((un) => {
        unlisten = un;
      })
      .catch(() => {});
    return () => {
      if (unlisten) unlisten();
    };
  }, []);

  const handlePrefetchLyrics = async () => {
    if (isPrefetchingLyrics) return;
    setIsPrefetchingLyrics(true);
    setLyricsPrefetchProgress(null);
    setLyricsResultMsg(null);
    try {
      const { prefetchLibraryLyrics } = await import("../../lib/tauri/lyrics");
      const summary = await prefetchLibraryLyrics();
      setLyricsResultMsg(
        t("settings.lyricsPrefetch.result", {
          hits: summary.hits,
          misses: summary.misses,
          failed: summary.failed,
        }),
      );
    } catch (err) {
      console.error("[SettingsView] prefetch lyrics failed", err);
      // Distinguish offline mode (the user can act on it) from a real
      // failure so the message is not just a generic "something broke".
      const msg = String(err);
      setLyricsResultMsg(
        msg.includes("offline")
          ? t("settings.lyricsPrefetch.offline")
          : t("settings.lyricsPrefetch.failed"),
      );
    } finally {
      setIsPrefetchingLyrics(false);
      window.setTimeout(() => {
        setLyricsPrefetchProgress(null);
        setLyricsResultMsg(null);
      }, 5000);
    }
  };

  const handleCancelPrefetchLyrics = async () => {
    try {
      const { cancelLyricsPrefetch } = await import("../../lib/tauri/lyrics");
      await cancelLyricsPrefetch();
    } catch (err) {
      console.error("[SettingsView] cancel prefetch lyrics failed", err);
    }
  };

  // Thumbnail regeneration
  const [isRegeneratingThumbs, setIsRegeneratingThumbs] = useState(false);
  const [thumbsStatus, setThumbsStatus] = useState<string | null>(null);

  const handleRegenerateThumbnails = useCallback(async () => {
    if (isRegeneratingThumbs) return;
    setIsRegeneratingThumbs(true);
    setThumbsStatus(null);
    try {
      const count = await regenerateThumbnails();
      setThumbsStatus(t("settings.regenerateThumbnailsDone", { count }));
    } catch (err) {
      console.error("[SettingsView] regenerate thumbnails failed", err);
    } finally {
      setIsRegeneratingThumbs(false);
      window.setTimeout(() => setThumbsStatus(null), 4000);
    }
  }, [isRegeneratingThumbs, t]);

  const [isPruningCovers, setIsPruningCovers] = useState(false);
  const [pruneCoversStatus, setPruneCoversStatus] = useState<{
    ok: boolean;
    text: string;
  } | null>(null);
  // Auto-clear timer for the prune status — kept in a ref so a rapid re-run (or
  // an unmount) cancels the previous one instead of clearing a newer result.
  const pruneCoversTimeoutRef = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (pruneCoversTimeoutRef.current != null) {
        window.clearTimeout(pruneCoversTimeoutRef.current);
      }
    },
    [],
  );

  const handlePruneCachedCovers = useCallback(async () => {
    if (isPruningCovers) return;
    setIsPruningCovers(true);
    setPruneCoversStatus(null);
    try {
      const r = await pruneCachedAlbumCovers();
      // Locale-aware one-decimal MB (e.g. "12,5" in fr) rather than the
      // always-`.` `toFixed`.
      const mb = new Intl.NumberFormat(i18n.resolvedLanguage ?? i18n.language, {
        minimumFractionDigits: 1,
        maximumFractionDigits: 1,
      }).format(r.bytesFreed / (1024 * 1024));
      setPruneCoversStatus({
        ok: true,
        // `count`, not `files`: i18next selects the plural form on
        // `count` alone, so the old name left every language on its
        // plural wording at one file deleted.
        text: t("settings.pruneAlbumCoversDone", { count: r.filesDeleted, mb }),
      });
    } catch (err) {
      console.error("[SettingsView] prune cached covers failed", err);
      setPruneCoversStatus({
        ok: false,
        text: t("settings.pruneAlbumCoversFailed"),
      });
    } finally {
      setIsPruningCovers(false);
      if (pruneCoversTimeoutRef.current != null) {
        window.clearTimeout(pruneCoversTimeoutRef.current);
      }
      pruneCoversTimeoutRef.current = window.setTimeout(
        () => setPruneCoversStatus(null),
        5000,
      );
    }
  }, [isPruningCovers, t, i18n.language, i18n.resolvedLanguage]);

  // The engine's settings, one kept value for the lot (`AUDIO_SETTINGS`).
  // Shown from the first frame of every visit once read, never another
  // profile's, and a switch or a slider left mid-write is still saved.
  const { value: audio, change: changeAudio } = useKeptSetting(AUDIO_SETTINGS);
  const {
    enabled: generatorAlbumMode,
    resolved: generatorAlbumModeResolved,
    setEnabled: setGeneratorAlbumMode,
  } = useGeneratorAlbumMode();
  const {
    enabled: autoplay,
    resolved: autoplayResolved,
    setEnabled: setAutoplay,
  } = useAutoplay();
  // DoP needs exclusive device access, which WaveFlow has on every
  // desktop OS: WASAPI Exclusive (Windows), raw ALSA `hw:` (Linux),
  // CoreAudio hog mode (macOS). Hidden on mobile (#495 / #497). UA sniff
  // like the ExclusiveModeCard; the WebView is platform-pinned. Shared
  // with the page's modified count, which must skip what is not shown.
  const dopPlatformSupported = isDopPlatform();

  // Integrations
  // What is typed and not saved yet stands over the kept credentials.
  const { value: lastfmCredentials, put: putLastfmCredentials } =
    useKeptSetting(LASTFM_CREDENTIALS);
  const [lastfmKeyDraft, setLastfmKey] = useState<string | null>(null);
  const lastfmKey = lastfmKeyDraft ?? lastfmCredentials?.key ?? "";
  const [lastfmKeyVisible, setLastfmKeyVisible] = useState(false);
  const [lastfmSecretDraft, setLastfmSecret] = useState<string | null>(null);
  const lastfmSecret = lastfmSecretDraft ?? lastfmCredentials?.secret ?? "";
  const [lastfmSecretVisible, setLastfmSecretVisible] = useState(false);
  const [lastfmSaving, setLastfmSaving] = useState(false);
  const [lastfmSaved, setLastfmSaved] = useState(false);
  // Login form state — only shown when keys are set + user not yet
  // connected. Cleared aggressively so the password never lingers.
  const {
    value: lastfmStatus,
    put: setLastfmStatus,
    reread: refreshLastfmStatus,
  } = useKeptSetting(LASTFM_STATUS);
  const [lastfmUsername, setLastfmUsername] = useState("");
  const [lastfmPassword, setLastfmPassword] = useState("");
  const [lastfmLoggingIn, setLastfmLoggingIn] = useState(false);
  const [lastfmLoginError, setLastfmLoginError] = useState<string | null>(null);

  const { on: discordRpc, toggle: handleToggleDiscordRpc } =
    useKeptToggle(DISCORD_RPC);
  // Native OS track-change toast — opt-in (default OFF). Persisted
  // app-wide in `app_setting['notifications.track_change']`.
  const { on: trackChangeNotif, toggle: handleToggleTrackChangeNotif } =
    useKeptToggle(TRACK_CHANGE_NOTIFICATION);
  // Global offline-mode flag. Persisted in app_setting (process-wide,
  // not per-profile).
  const { on: offlineMode, toggle: handleToggleOfflineMode } =
    useKeptToggle(OFFLINE_MODE);

  // Profile export / import — both are async operations that show a
  // transient status string under the row so the user gets feedback
  // without a modal.
  const [profileIoBusy, setProfileIoBusy] = useState<
    "export" | "import" | null
  >(null);
  const [profileIoStatus, setProfileIoStatus] = useState<{
    kind: "ok" | "fail";
    message: string;
  } | null>(null);

  // One timer at a time: a result's pending clear must neither wipe the
  // next result early nor hide the "running" line of the next operation.
  const profileIoStatusTimer = useRef<number | null>(null);
  const clearProfileIoStatus = useCallback(() => {
    if (profileIoStatusTimer.current != null) {
      window.clearTimeout(profileIoStatusTimer.current);
      profileIoStatusTimer.current = null;
    }
    setProfileIoStatus(null);
  }, []);
  const flashStatus = useCallback(
    (kind: "ok" | "fail", message: string) => {
      clearProfileIoStatus();
      setProfileIoStatus({ kind, message });
      profileIoStatusTimer.current = window.setTimeout(() => {
        profileIoStatusTimer.current = null;
        setProfileIoStatus(null);
      }, 4000);
    },
    [clearProfileIoStatus],
  );
  useEffect(() => clearProfileIoStatus, [clearProfileIoStatus]);

  const handleExportProfile = useCallback(async () => {
    if (profileIoBusy) return;
    if (!activeProfile) return;
    const safeName = activeProfile.name.replace(/[^\w.-]+/g, "_");
    const target = await pickSaveFile(
      `${safeName || "profile"}.waveflow`,
      ["waveflow"],
      t("settings.profileIo.export.dialogTitle") ?? undefined,
    );
    if (!target) return;
    clearProfileIoStatus();
    setProfileIoBusy("export");
    try {
      await exportProfile(target, activeProfile.id);
      flashStatus("ok", t("settings.profileIo.export.done"));
    } catch (err) {
      console.error("[SettingsView] export profile failed", err);
      flashStatus("fail", t("settings.profileIo.export.failed"));
    } finally {
      setProfileIoBusy(null);
    }
  }, [activeProfile, clearProfileIoStatus, flashStatus, profileIoBusy, t]);

  // The archive picked for import, and what it was found to hold. The
  // import starts only from the preview's own button, which the backend's
  // verdict enables: nothing is created before the user has seen what the
  // archive is and that this build can take it.
  const [archivePreview, setArchivePreview] =
    useState<ArchivePreviewState | null>(null);
  const archiveSourceRef = useRef<string | null>(null);
  // Bumped per pick, so a slow preview of an archive the user already
  // moved on from cannot fill the dialog.
  const archivePreviewSeqRef = useRef(0);

  const handleImportProfile = useCallback(async () => {
    if (profileIoBusy) return;
    const source = await pickFile(
      ["waveflow"],
      t("settings.profileIo.import.dialogTitle") ?? undefined,
    );
    if (!source) return;
    clearProfileIoStatus();
    const seq = ++archivePreviewSeqRef.current;
    archiveSourceRef.current = source;
    setArchivePreview({ status: "loading" });
    try {
      const preview = await previewProfileArchive(source);
      if (seq !== archivePreviewSeqRef.current) return;
      setArchivePreview({ status: "ready", preview });
    } catch (err) {
      console.error("[SettingsView] preview profile archive failed", err);
      if (seq !== archivePreviewSeqRef.current) return;
      setArchivePreview({
        status: String(err).includes(ARCHIVE_UNREADABLE)
          ? "unreadable"
          : "failed",
      });
    }
  }, [clearProfileIoStatus, profileIoBusy, t]);

  const handleCancelArchivePreview = useCallback(() => {
    archivePreviewSeqRef.current += 1;
    archiveSourceRef.current = null;
    setArchivePreview(null);
  }, []);

  const handleConfirmImportProfile = useCallback(async () => {
    const source = archiveSourceRef.current;
    if (profileIoBusy || !source) return;
    archiveSourceRef.current = null;
    setArchivePreview(null);
    clearProfileIoStatus();
    setProfileIoBusy("import");
    try {
      const imported = await importProfile(source, null);
      // The selector lists what the context last fetched; without this
      // the message points at a profile the selector does not show.
      await refreshProfiles();
      flashStatus(
        "ok",
        t("settings.profileIo.import.done", { name: imported.name }),
      );
    } catch (err) {
      console.error("[SettingsView] import profile failed", err);
      flashStatus("fail", t("settings.profileIo.import.failed"));
    } finally {
      setProfileIoBusy(null);
    }
  }, [clearProfileIoStatus, flashStatus, profileIoBusy, refreshProfiles, t]);

  // DLNA / UPnP MediaServer. `dlnaConfig` carries the persisted
  // settings (name, port, enabled flag), under what is typed and not saved
  // yet; `dlnaStatus` is the live worker-thread snapshot (running, bound
  // URL, last error).
  const { value: dlnaSaved, change: changeDlna } = useKeptSetting(DLNA_CONFIG);
  const [dlnaDraft, setDlnaConfig] = useState<DlnaConfig | null>(null);
  const dlnaConfig = dlnaDraft ?? dlnaSaved;
  const { value: dlnaStatus, put: setDlnaStatus } = useKeptSetting(DLNA_STATUS);
  const [dlnaUrlCopied, setDlnaUrlCopied] = useState(false);

  // MPD protocol server (issue #471). Same config/status split as DLNA:
  // `mpdConfig` is what the user set, `mpdStatus` is what the worker
  // actually bound — they differ when the configured port was taken and
  // the server scanned forward. `mpdSaved` is without what is being typed.
  const { value: mpdSaved, change: changeMpd } = useKeptSetting(MPD_CONFIG);
  const [mpdDraft, setMpdConfig] = useState<MpdConfig | null>(null);
  const mpdConfig = mpdDraft ?? mpdSaved;
  const { value: mpdStatus, put: setMpdStatus } = useKeptSetting(MPD_STATUS);
  const [mpdAddressCopied, setMpdAddressCopied] = useState(false);
  // The password field shows its text once asked to, or once a generated
  // password was put in it: the user has to read it to type it into their
  // client.
  const [mpdPasswordVisible, setMpdPasswordVisible] = useState(false);
  // "Not now" on the suggestion to set a password. Session-only, and
  // cleared by the next switch-on: the suggestion is made on activation.
  const [mpdSuggestDismissed, setMpdSuggestDismissed] = useState(false);
  // A generated password that was saved, so the card can say where it
  // goes. Cleared by any later edit of the field.
  const [mpdPasswordGenerated, setMpdPasswordGenerated] = useState(false);
  // The last save was refused: the card says so instead of leaving the
  // rolled-back value to speak for itself.
  const [mpdSaveFailed, setMpdSaveFailed] = useState(false);
  const mpdPasswordInputRef = useRef<HTMLInputElement>(null);
  // A generated password is not in `mpdConfig` until the backend took it,
  // so any other save sent meanwhile would carry the old password and
  // overwrite it. The card's controls wait for the generation instead.
  const [mpdGenerating, setMpdGenerating] = useState(false);

  // Push a config change to the backend and take the status it answers,
  // which says whether the bind succeeded.
  const persistDlna = useCallback(
    async (next: DlnaConfig) => {
      setDlnaConfig(null);
      await changeDlna({
        apply: () => next,
        write: async () => setDlnaStatus(await dlnaSetConfig(next)),
      });
    },
    [changeDlna, setDlnaStatus],
  );

  const handleToggleDlna = useCallback(() => {
    if (!dlnaConfig) return;
    void persistDlna({ ...dlnaConfig, enabled: !dlnaConfig.enabled });
  }, [dlnaConfig, persistDlna]);

  // `optimistic: false` shows `next` only once the backend took it — for a
  // generated password, which must never be on screen unless it is the one
  // the server now asks for. Saves go one at a time and a refused one
  // leaves the last config the backend took.
  const persistMpd = useCallback(
    async (next: MpdConfig, { optimistic = true } = {}) => {
      setMpdSaveFailed(false);
      if (optimistic) setMpdConfig(null);
      const outcome = await changeMpd({
        lane: optimistic ? "config" : "generated password",
        apply: (held) => (optimistic ? next : held),
        write: async () => {
          setMpdStatus(await mpdSetConfig(next));
          return next;
        },
      });
      if (!optimistic && outcome.saved) setMpdConfig(null);
      setMpdSaveFailed(!outcome.saved);
      return outcome.saved;
    },
    [changeMpd, setMpdStatus],
  );

  const handleToggleMpd = useCallback(() => {
    // Switching on is when the server starts answering the whole network,
    // so that is when a missing password is pointed out again.
    if (!mpdConfig) return;
    if (!mpdConfig.enabled) setMpdSuggestDismissed(false);
    void persistMpd({ ...mpdConfig, enabled: !mpdConfig.enabled });
  }, [mpdConfig, persistMpd]);

  // Saved first, through the same path as a typed password, and put in the
  // field only once the backend confirmed it. The suggestion it came from
  // unmounts with the password set, so focus moves to the field that now
  // holds it.
  const handleGenerateMpdPassword = useCallback(async () => {
    if (!mpdConfig) return;
    setMpdGenerating(true);
    let saved: boolean;
    try {
      saved = await persistMpd(
        { ...mpdConfig, password: generatePassword() },
        { optimistic: false },
      );
    } finally {
      // Rendered now rather than batched: the field is disabled while a
      // password is generated, and a disabled field takes no focus.
      flushSync(() => setMpdGenerating(false));
    }
    if (!saved) return;
    setMpdPasswordVisible(true);
    setMpdPasswordGenerated(true);
    mpdPasswordInputRef.current?.focus();
  }, [mpdConfig, persistMpd]);

  const handleMpdCopyAddress = useCallback(() => {
    if (!mpdStatus?.bound_address) return;
    navigator.clipboard
      .writeText(mpdStatus.bound_address)
      .then(() => {
        setMpdAddressCopied(true);
        setTimeout(() => setMpdAddressCopied(false), 1500);
      })
      .catch((err) => console.error("[SettingsView] mpd copy", err));
  }, [mpdStatus]);

  const handleDlnaCopyUrl = useCallback(() => {
    if (!dlnaStatus?.bound_url) return;
    navigator.clipboard
      .writeText(dlnaStatus.bound_url)
      .then(() => {
        setDlnaUrlCopied(true);
        setTimeout(() => setDlnaUrlCopied(false), 1500);
      })
      .catch(() => {});
  }, [dlnaStatus]);

  const handleSaveLastfmKey = async () => {
    if (lastfmSaving) return;
    setLastfmSaving(true);
    setLastfmSaved(false);
    try {
      // Only what was typed: a field left alone may not have been read.
      if (lastfmKeyDraft !== null) await setLastfmApiKey(lastfmKeyDraft);
      if (lastfmSecretDraft !== null) {
        await setLastfmApiSecret(lastfmSecretDraft);
      }
      putLastfmCredentials({ key: lastfmKey, secret: lastfmSecret });
      // The fields stay editable meanwhile: what was typed since is kept.
      setLastfmKey((typed) => (typed === lastfmKeyDraft ? null : typed));
      setLastfmSecret((typed) => (typed === lastfmSecretDraft ? null : typed));
      setLastfmSaved(true);
      window.setTimeout(() => setLastfmSaved(false), 2000);
      void refreshLastfmStatus();
    } catch (err) {
      console.error("[SettingsView] save Last.fm credentials failed", err);
    } finally {
      setLastfmSaving(false);
    }
  };

  const handleLastfmLogin = async () => {
    if (lastfmLoggingIn) return;
    if (!lastfmUsername.trim() || !lastfmPassword) return;
    setLastfmLoggingIn(true);
    setLastfmLoginError(null);
    try {
      const status = await lastfmLogin(lastfmUsername.trim(), lastfmPassword);
      setLastfmStatus(status);
      setLastfmUsername("");
      setLastfmPassword("");
    } catch (err) {
      const message = backendErrorText(err, t);
      setLastfmLoginError(message);
      console.error("[SettingsView] Last.fm login failed", err);
    } finally {
      setLastfmLoggingIn(false);
    }
  };

  const handleLastfmLogout = async () => {
    try {
      await lastfmLogout();
      void refreshLastfmStatus();
    } catch (err) {
      console.error("[SettingsView] Last.fm logout failed", err);
    }
  };

  // Smart crossfade — skip the fade between two tracks of the same
  // album so concept records / live sets hand off naturally. Persisted
  // backend-side; default OFF (opinionated behaviour, opt-in).
  const { on: smartCrossfade, toggle: handleToggleSmartCrossfade } =
    useKeptToggle(SMART_CROSSFADE);
  const { on: dynamicCrossfade, toggle: handleToggleDynamicCrossfade } =
    useKeptToggle(DYNAMIC_CROSSFADE);
  // AutoMix — the crossfade placed on both tracks' beats.
  const { on: autoMix, toggle: handleToggleAutoMix } = useKeptToggle(AUTOMIX);
  // Persisted backend-side and pushed live to the decoder thread, so
  // flipping it shows / hides the bars on the next emitted frame.
  const { on: visualizer, toggle: handleToggleVisualizer } =
    useKeptToggle(VISUALIZER);

  const handleLanguageChange = (code: string) => {
    i18n.changeLanguage(code).catch((err) => {
      console.error("[i18n] changeLanguage failed", err);
    });
  };

  const handleOpenDataFolder = useCallback(async () => {
    try {
      await invoke("open_data_folder", {
        profileId: activeProfile?.id ?? null,
      });
    } catch (err) {
      console.error("[SettingsView] open data folder failed", err);
    }
  }, [activeProfile]);

  // Bring the page or group a navigation asked for into view, once it is
  // on screen.
  const revealTarget = (group: string | null, card?: SettingsCardId) => {
    const block = group
      ? (document.getElementById(`settings-group-${group}`) ?? panelRef.current)
      : panelRef.current;
    if (block instanceof HTMLDetailsElement) block.open = true;
    const target =
      (card && document.getElementById(`settings-card-${card}`)) || block;
    // A category goes back to the top of the page itself, not
    // to `.settings-view` with its scroll margin: under a skin
    // whose page padding exceeds that margin (Studio's 2rem
    // against 1.5rem), the page scrolled the difference — but
    // only for a category long enough to scroll, so switching
    // between a short and a long one jumped by 8 px (#884).
    const page = pageScroll?.current;
    // In a narrow window the navigation sits above the panel,
    // and the top of the page would show the list just clicked
    // with the chosen category below the fold: scroll to the
    // panel there instead.
    const panel = panelRef.current;
    const nav = panel?.previousElementSibling;
    const stacked =
      panel != null &&
      nav != null &&
      panel.getBoundingClientRect().top >= nav.getBoundingClientRect().bottom;
    if (group) {
      target?.scrollIntoView({ block: "start" });
    } else if (stacked) {
      panel.scrollIntoView({ block: "start" });
    } else if (page) {
      page.scrollTo({ top: 0 });
    } else {
      panelRef.current
        ?.closest(".settings-view")
        ?.scrollIntoView({ block: "start" });
    }
    target?.focus({ preventScroll: true });
  };

  // Every page's chunk, fetched right after Settings mounts.
  useEffect(() => {
    const handle = window.setTimeout(preloadSettingsSections, 0);
    return () => window.clearTimeout(handle);
  }, []);

  return (
    <div className="settings-view @container max-w-6xl mx-auto space-y-8 animate-fade-in pb-20 scroll-mt-6">
      {/* Header */}
      <div className="flex items-center space-x-4">
        <button
          type="button"
          onClick={() => onNavigate("home")}
          aria-label={t("common.back")}
          className="p-1 rounded-lg text-zinc-400 hover:text-zinc-800 dark:hover:text-white transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
        >
          <ArrowLeft className="rtl:rotate-180" size={20} />
        </button>
        <div>
          <h1 className="text-3xl font-bold text-zinc-900 dark:text-white">
            {t("settings.title")}
          </h1>
          <div className="w-8 h-1 bg-emerald-500 rounded-full mt-1" />
        </div>
      </div>

      <div className="grid items-start gap-8 @4xl:grid-cols-[15rem_minmax(0,1fr)] @4xl:gap-10">
        <SettingsNavigation
          activeCategory={activeCategory}
          onSelect={(category, group) => {
            handleCategoryChange(category);
            setTargetGroup(group ?? null);
            setRevealRequest((prev) => ({
              group: group ?? null,
              seq: (prev?.seq ?? 0) + 1,
            }));
          }}
        />
        <div
          ref={panelRef}
          tabIndex={-1}
          className="settings-content min-w-0 scroll-mt-6 outline-none"
        >
          {/* A page that fails leaves the rest of Settings usable. */}
          <ViewErrorBoundary resetKey={activeCategory} size="sm">
            <Suspense fallback={<SectionFallback />}>
              {activeCategory === "general" && (
                <GeneralSection
                  autoStart={autoStart}
                  autoplay={autoplayResolved ? autoplay : null}
                  generatorAlbumMode={
                    generatorAlbumModeResolved ? generatorAlbumMode : null
                  }
                  handleLanguageChange={handleLanguageChange}
                  handleToggleAutoStart={handleToggleAutoStart}
                  handleToggleKeepAwake={() =>
                    void changeAudio(
                      audioChange.toggle("keep_awake", !audio?.keep_awake),
                    )
                  }
                  handleToggleMinimizeToTray={handleToggleMinimizeToTray}
                  handleToggleSingleClickPlay={handleToggleSingleClickPlay}
                  handleToggleTrackChangeNotif={handleToggleTrackChangeNotif}
                  keepAwake={audio?.keep_awake ?? null}
                  minimizeToTray={minimizeToTray}
                  setAutoplay={setAutoplay}
                  setGeneratorAlbumMode={setGeneratorAlbumMode}
                  singleClickPlay={
                    singleClickPlayReady ? singleClickPlay : null
                  }
                  targetGroup={targetGroup}
                  trackChangeNotif={trackChangeNotif}
                />
              )}
              {activeCategory === "appearance" && (
                <AppearanceSection
                  handleToggleVisualizer={handleToggleVisualizer}
                  handleZoomDelta={handleZoomDelta}
                  handleZoomReset={handleZoomReset}
                  targetGroup={targetGroup}
                  uiZoom={uiZoom}
                  visualizer={visualizer}
                />
              )}
              {activeCategory === "playback" && (
                <AudioSection
                  audio={audio}
                  autoMix={autoMix}
                  changeAudio={changeAudio}
                  dopPlatformSupported={dopPlatformSupported}
                  dynamicCrossfade={dynamicCrossfade}
                  handleToggleAutoMix={handleToggleAutoMix}
                  handleToggleDynamicCrossfade={handleToggleDynamicCrossfade}
                  handleToggleSmartCrossfade={handleToggleSmartCrossfade}
                  smartCrossfade={smartCrossfade}
                  targetGroup={targetGroup}
                />
              )}
              {activeCategory === "media" && (
                <LyricsSection
                  handleCancelPrefetchLyrics={handleCancelPrefetchLyrics}
                  handlePreferLrclibToggle={handlePreferLrclibToggle}
                  handlePrefetchLyrics={handlePrefetchLyrics}
                  handleTranslationLangChange={handleTranslationLangChange}
                  isPrefetchingLyrics={isPrefetchingLyrics}
                  lyricsPrefetchProgress={lyricsPrefetchProgress}
                  lyricsResultMsg={lyricsResultMsg}
                  preferLrclib={preferLrclib}
                  targetGroup={targetGroup}
                  translationLang={translationLang}
                  translationLangBusy={translationLangPending}
                />
              )}
              {activeCategory === "library" && (
                <LibrarySection
                  analysisTask={analysisTask}
                  analyzeFailed={analyzeFailed}
                  artistFetchProgress={artistFetchProgress}
                  autoAnalyze={autoAnalyze}
                  coverProgress={coverProgress}
                  coverResultMsg={coverResultMsg}
                  handleAnalyzeLibrary={handleAnalyzeLibrary}
                  handleCancelAnalyzeLibrary={handleCancelAnalyzeLibrary}
                  handleFetchMissingArtistPictures={
                    handleFetchMissingArtistPictures
                  }
                  handleFetchMissingCovers={handleFetchMissingCovers}
                  handleRescan={handleRescan}
                  handleRescanLocalArtistImages={handleRescanLocalArtistImages}
                  handleToggleAutoAnalyze={handleToggleAutoAnalyze}
                  handleToggleIgnoreArticles={handleToggleIgnoreArticles}
                  handleToggleScanOnStart={handleToggleScanOnStart}
                  ignoreArticles={ignoreArticlesReady ? ignoreArticles : null}
                  isAnalyzingLib={isAnalyzingLib}
                  isFetchingArtists={isFetchingArtists}
                  isFetchingCovers={isFetchingCovers}
                  isRescanning={isRescanning}
                  isRescanningLocalArtists={isRescanningLocalArtists}
                  libraries={libraries}
                  localArtistRescanStatus={localArtistRescanStatus}
                  savingIgnoreArticles={savingIgnoreArticles}
                  scanOnStart={scanOnStartReady ? scanOnStart : null}
                  setIsDuplicatesOpen={setIsDuplicatesOpen}
                  targetGroup={targetGroup}
                />
              )}
              {activeCategory === "integrations" && (
                <IntegrationsSection
                  activeProfile={activeProfile}
                  discordRpc={discordRpc}
                  dlnaConfig={dlnaConfig}
                  dlnaStatus={dlnaStatus}
                  dlnaUrlCopied={dlnaUrlCopied}
                  handleDlnaCopyUrl={handleDlnaCopyUrl}
                  handleGenerateMpdPassword={handleGenerateMpdPassword}
                  handleLastfmLogin={handleLastfmLogin}
                  handleLastfmLogout={handleLastfmLogout}
                  handleMpdCopyAddress={handleMpdCopyAddress}
                  handleSaveLastfmKey={handleSaveLastfmKey}
                  handleToggleDiscordRpc={handleToggleDiscordRpc}
                  handleToggleDlna={handleToggleDlna}
                  handleToggleMpd={handleToggleMpd}
                  handleToggleOfflineMode={handleToggleOfflineMode}
                  lastfmKey={lastfmKey}
                  lastfmKnown={lastfmCredentials !== null}
                  lastfmKeyVisible={lastfmKeyVisible}
                  lastfmLoggingIn={lastfmLoggingIn}
                  lastfmLoginError={lastfmLoginError}
                  lastfmPassword={lastfmPassword}
                  lastfmSaved={lastfmSaved}
                  lastfmSaving={lastfmSaving}
                  lastfmSecret={lastfmSecret}
                  lastfmSecretVisible={lastfmSecretVisible}
                  lastfmStatus={lastfmStatus}
                  lastfmUsername={lastfmUsername}
                  mpdAddressCopied={mpdAddressCopied}
                  mpdConfig={mpdConfig}
                  mpdGenerating={mpdGenerating}
                  mpdSaved={mpdSaved}
                  mpdPasswordGenerated={mpdPasswordGenerated}
                  mpdPasswordInputRef={mpdPasswordInputRef}
                  mpdPasswordVisible={mpdPasswordVisible}
                  mpdSaveFailed={mpdSaveFailed}
                  mpdStatus={mpdStatus}
                  mpdSuggestDismissed={mpdSuggestDismissed}
                  offlineMode={offlineMode}
                  persistDlna={persistDlna}
                  persistMpd={persistMpd}
                  setDlnaConfig={setDlnaConfig}
                  setLastfmKey={setLastfmKey}
                  setLastfmKeyVisible={setLastfmKeyVisible}
                  setLastfmLoginError={setLastfmLoginError}
                  setLastfmPassword={setLastfmPassword}
                  setLastfmSaved={setLastfmSaved}
                  setLastfmSecret={setLastfmSecret}
                  setLastfmSecretVisible={setLastfmSecretVisible}
                  setLastfmUsername={setLastfmUsername}
                  setMpdConfig={setMpdConfig}
                  setMpdPasswordGenerated={setMpdPasswordGenerated}
                  setMpdPasswordVisible={setMpdPasswordVisible}
                  setMpdSuggestDismissed={setMpdSuggestDismissed}
                  targetGroup={targetGroup}
                />
              )}
              {activeCategory === "shortcuts" && (
                <ShortcutsSection targetGroup={targetGroup} />
              )}
              {activeCategory === "data" && (
                <DataSection
                  activeProfile={activeProfile}
                  handleExportProfile={handleExportProfile}
                  handleImportProfile={handleImportProfile}
                  handleOpenDataFolder={handleOpenDataFolder}
                  handlePruneCachedCovers={handlePruneCachedCovers}
                  handleRegenerateThumbnails={handleRegenerateThumbnails}
                  isPruningCovers={isPruningCovers}
                  isRegeneratingThumbs={isRegeneratingThumbs}
                  profileIoBusy={profileIoBusy}
                  profileIoStatus={profileIoStatus}
                  pruneCoversStatus={pruneCoversStatus}
                  targetGroup={targetGroup}
                  thumbsStatus={thumbsStatus}
                />
              )}
              {activeCategory === "diagnostics" && (
                <DiagnosticsSection
                  copyLogsStatus={copyLogsStatus}
                  handleCopyLogs={handleCopyLogs}
                  handleOpenLogFolder={handleOpenLogFolder}
                  setIsResetOpen={setIsResetOpen}
                  targetGroup={targetGroup}
                />
              )}
              <RevealOnMount request={revealRequest} onReveal={revealTarget} />
            </Suspense>
          </ViewErrorBoundary>
        </div>
      </div>

      <DuplicatesModal
        isOpen={isDuplicatesOpen}
        onClose={() => setIsDuplicatesOpen(false)}
      />
      <ResetAppModal
        isOpen={isResetOpen}
        onClose={() => setIsResetOpen(false)}
      />
      <ProfileArchivePreviewModal
        state={archivePreview}
        onCancel={handleCancelArchivePreview}
        onImport={() => void handleConfirmImportProfile()}
      />
    </div>
  );
}
