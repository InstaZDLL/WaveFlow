import {
  Suspense,
  useState,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
} from "react";
import { listen } from "@tauri-apps/api/event";
import type { ViewId, LibraryTab, SidebarMode } from "../../types";
import { useLibrary } from "../../hooks/useLibrary";
import { useProfile } from "../../hooks/useProfile";
import { usePlayer } from "../../hooks/usePlayer";
import { getProfileSetting, setProfileSetting } from "../../lib/tauri/profile";
import {
  PLAYLISTS_SETTLED_EVENT,
  type CreatedPlaylist,
} from "../../lib/tauri/remoteServer";
import { Sidebar } from "./Sidebar";
import { SkinAmbientBackdrop } from "./SkinAmbientBackdrop";
import { SkinPlayingState } from "./SkinPlayingState";
import { SkinMotionWrapper } from "./SkinMotionWrapper";
import { useDragDropImport } from "../../hooks/useDragDropImport";
import { DropTargetsOverlay } from "./DropTargetsOverlay";
import {
  OPEN_VIEW_EVENT,
  REPLAY_ONBOARDING_EVENT,
  START_PLAYER_TOUR_EVENT,
  type OpenViewRequest,
} from "../../lib/discovery";
import { useGlobalShortcuts } from "../../hooks/useGlobalShortcuts";
import { useDiscoveryWatchers } from "../../hooks/useDiscoveryWatchers";
import { useWhatsNew } from "../../hooks/useWhatsNew";
import { useUiZoom } from "../../hooks/useUiZoom";
import { useWindowChrome } from "../../hooks/useWindowChrome";
import { useWindowFrameColors } from "../../hooks/useWindowFrameColors";
import { AppTitleBar } from "./AppTitleBar";
import { useMainWindowBounds } from "../../hooks/useMainWindowBounds";
import { useAnswerReleaseAsk } from "../../hooks/useAnswerReleaseAsk";
import { AnimatePresence, motion } from "framer-motion";
import { TopBar } from "./TopBar";
import { QueuePanel } from "./QueuePanel";
import { NowPlayingPanel } from "./NowPlayingPanel";
import { LyricsPanel } from "./LyricsPanel";
import { NowPlayingChevronTab } from "./NowPlayingChevronTab";
import { FluidSidePanel } from "./fluid/FluidSidePanel";
import { ClipHost } from "../player/ClipHost";
import { useSkin } from "../../hooks/useSkin";
import { DeviceMenu } from "./DeviceMenu";
import { PlayerBar } from "../player/PlayerBar";
import { ProfileSelectorModal } from "../common/ProfileSelectorModal";
import { LastfmReauthBanner } from "../common/LastfmReauthBanner";
import { SoftwareRenderingBanner } from "../common/SoftwareRenderingBanner";
import { SkinRecoveryBanner } from "../common/SkinRecoveryBanner";
import { UpdateBanner } from "../common/UpdateBanner";
import { ScanProgressToast } from "../common/ScanProgressToast";
import { ImportNoticeToast } from "../common/ImportNoticeToast";
import { TaskStatusBar } from "./TaskStatusBar";
import { PlaybackAlertToast } from "../common/PlaybackAlertToast";
import { QueueToast } from "../common/QueueToast";
import { RatingNoticeToast } from "../common/RatingNoticeToast";
import { ServerPlaylistToast } from "../common/ServerPlaylistToast";
import { WriteFailedToast } from "../common/WriteFailedToast";
import { WaveSyncDialog } from "../wavesync/WaveSyncDialog";
import { WaveSyncNotice } from "../wavesync/WaveSyncNotice";
import { WaveSyncPanel } from "../wavesync/WaveSyncPanel";
import { PluginAttentionToast } from "../common/PluginAttentionToast";
import { ViewSuspenseFallback } from "../common/ViewSuspenseFallback";
import { ViewErrorBoundary } from "../common/ViewErrorBoundary";
import { PodcastDialogsHost } from "../podcasts/PodcastDialogsHost";
import type { DirectoryPlace } from "../../lib/podcastDirectory";
import { PodcastTranscriptPanel } from "../podcasts/PodcastTranscriptPanel";
import { retryableLazy } from "../../lib/preloadable";
import {
  OPEN_TAG_WORKSHOP_EVENT,
  type TagWorkshopRequest,
} from "../../lib/tagWorkshop";
import { PageScrollContext } from "../../contexts/PageScrollContext";
import { useReleaseWebviewInTray } from "../../hooks/useReleaseWebviewInTray";

const HomeView = retryableLazy(() =>
  import("../views/HomeView").then((module) => module.HomeView),
);
// The Library and Settings render their tabs and pages from chunks of
// their own: those start loading alongside the view's, not after it.
const LibraryView = retryableLazy(() => {
  void import("../views/library/tabs").then((m) => m.preloadLibraryTabs());
  return import("../views/LibraryView").then((module) => module.LibraryView);
});
// Type-only, so it does not pull the lazily-loaded module into this
// bundle: the entry below carries a category and has to spell it the
// same way Settings does.
import type { SettingsCategory } from "../views/SettingsView";
import type {
  SettingsCardId,
  SettingsGroupId,
} from "../views/settings/settingsCatalog";
import {
  forgetMainWindow,
  rememberMainWindow,
  restoredMainWindow,
} from "../../lib/mainWindowRestore";

const SettingsView = retryableLazy(() => {
  void import("../views/settings/sections").then((m) =>
    m.preloadSettingsSections(),
  );
  return import("../views/SettingsView").then((module) => module.SettingsView);
});
const WebRadioView = retryableLazy(() =>
  import("../views/WebRadioView").then((module) => module.WebRadioView),
);
const ExtensionsView = retryableLazy(() =>
  import("../views/ExtensionsView").then((module) => module.ExtensionsView),
);
const ReleaseRadarView = retryableLazy(() =>
  import("../views/ReleaseRadarView").then((module) => module.ReleaseRadarView),
);
const TagWorkshopView = retryableLazy(() =>
  import("../views/TagWorkshopView").then((module) => module.TagWorkshopView),
);
// Shown to a new profile once, and on demand from Settings: no reason to
// carry it in the boot bundle.
const OnboardingModal = retryableLazy(() =>
  import("../onboarding/OnboardingModal").then(
    (module) => module.OnboardingModal,
  ),
);
const WhatsNewPanel = retryableLazy(() =>
  import("../discovery/WhatsNewPanel").then((module) => module.WhatsNewPanel),
);
const PlayerBarTour = retryableLazy(() =>
  import("../discovery/PlayerBarTour").then((module) => module.PlayerBarTour),
);
const PluginUIView = retryableLazy(() =>
  import("../views/PluginUIView").then((module) => module.PluginUIView),
);
const PodcastsView = retryableLazy(() =>
  import("../views/PodcastsView").then((module) => module.PodcastsView),
);
const AboutView = retryableLazy(() =>
  import("../views/AboutView").then((module) => module.AboutView),
);
const FeedbackView = retryableLazy(() =>
  import("../views/FeedbackView").then((module) => module.FeedbackView),
);
const StatisticsView = retryableLazy(() =>
  import("../views/StatisticsView").then((module) => module.StatisticsView),
);
const WrappedView = retryableLazy(() =>
  import("../views/WrappedView").then((module) => module.WrappedView),
);
const LikedView = retryableLazy(() =>
  import("../views/LikedView").then((module) => module.LikedView),
);
const HistoryView = retryableLazy(() =>
  import("../views/HistoryView").then((module) => module.HistoryView),
);
const PlaylistView = retryableLazy(() =>
  import("../views/PlaylistView").then((module) => module.PlaylistView),
);
const AlbumDetailView = retryableLazy(() =>
  import("../views/AlbumDetailView").then((module) => module.AlbumDetailView),
);
const ArtistDetailView = retryableLazy(() =>
  import("../views/ArtistDetailView").then((module) => module.ArtistDetailView),
);
const GenreDetailView = retryableLazy(() =>
  import("../views/GenreDetailView").then((module) => module.GenreDetailView),
);
const YearDetailView = retryableLazy(() =>
  import("../views/YearDetailView").then((module) => module.YearDetailView),
);
// Each entry in the navigation history pairs a view id with its payload
// (when relevant) so back/forward can restore the exact target the user
// visited. Payload fields are optional so callers without a target (e.g.
// the initial "home" entry, or navigating to "wrapped" without a year)
// stay valid.
type HistoryEntry =
  | { id: "home" }
  // Same reasoning as `settingsCategory` below: the tab travels on the
  // entry, so Back and Forward restore the one that was open instead of
  // whatever the tab bar happens to hold now (#745). Optional, so a
  // plain visit lands on the last tab the user chose.
  | { id: "library"; tab?: LibraryTab }
  // `settingsCategory` is for the surfaces that send someone to one
  // card in particular. Carried on the entry rather than in a piece of
  // state beside it, so it expires the way every other payload here
  // does: the next plain visit to Settings pushes an entry without it
  // and lands on whatever the user last had open.
  | {
      id: "settings";
      settingsCategory?: SettingsCategory;
      // The group to scroll to, and what tells two requests for it apart.
      settingsGroup?: SettingsGroupId;
      settingsCard?: SettingsCardId;
      opened?: number;
    }
  | { id: "web-radio" }
  // What is open, so Back and Forward restore it; none of them is the overview.
  | {
      id: "podcasts";
      channelId?: number | null;
      episodeId?: number | null;
      /** A channel of the bound server: its id is the server's, and no row here. */
      serverChannelId?: string | null;
      /** The directory, at a genre or a search; neither is the country's chart. */
      discover?: DirectoryPlace | null;
    }
  | { id: "release-radar" }
  // The files it opened travel on the entry, so Back returns to the same
  // table; `opened` tells two openings of the same source apart, each a
  // fresh workshop rather than the last one's leftovers.
  | { id: "tag-workshop"; request?: TagWorkshopRequest; opened?: number }
  | { id: "extensions" }
  | { id: "about"; changelog?: boolean; opened?: number }
  | { id: "feedback" }
  | { id: "statistics" }
  | { id: "liked" }
  | { id: "recent" }
  | { id: "wrapped"; year?: number | null }
  | { id: "playlist"; playlistId?: number | null }
  // Remote playlists key on the server's string id (opaque `wfa_`-style),
  // not a local rowid — kept distinct from the local "playlist" entry.
  | { id: "remote-playlist"; remotePlaylistId?: string | null }
  | { id: "remote-album"; remoteAlbumId?: string | null }
  | { id: "remote-artist"; remoteArtistId?: string | null }
  | { id: "album-detail"; albumId?: number | null }
  | { id: "artist-detail"; artistId?: number | null }
  | { id: "genre-detail"; genreId?: number | null }
  // `year: null` is the "Unknown year" bucket, not a missing payload.
  | { id: "year-detail"; year: number | null }
  | {
      id: "plugin-ui";
      pluginId: string;
      initialPath?: string | null;
      icon?: string | null;
    };

type NavState = { history: HistoryEntry[]; index: number };

/** What `mainWindowRestore` hands back has the shape of a navigation: a
 *  history of entries with an id, and an index inside it. The ids are the
 *  page's own, written by this same build. */
const LIBRARY_TABS: readonly LibraryTab[] = [
  "tracks",
  "albums",
  "artists",
  "genres",
  "years",
  "playlists",
  "folders",
  "needs-attention",
  "quality",
];

function isLibraryTab(value: unknown): value is LibraryTab {
  return (LIBRARY_TABS as readonly unknown[]).includes(value);
}

function isNavState(value: unknown): value is NavState {
  if (typeof value !== "object" || value === null) return false;
  const { history, index } = value as { history?: unknown; index?: unknown };
  return (
    Array.isArray(history) &&
    history.length > 0 &&
    history.every(
      (entry) =>
        typeof entry === "object" &&
        entry !== null &&
        typeof (entry as { id?: unknown }).id === "string",
    ) &&
    typeof index === "number" &&
    Number.isInteger(index) &&
    index >= 0 &&
    index < history.length
  );
}

/**
 * Where the page lands when another profile becomes active. Every id an
 * entry carries — an album, a playlist, a channel, a server's album — is
 * a row of the profile that was active: the same number in the next
 * profile's database is another row, or none. Such an entry falls back
 * to the page that lists rows of its kind; an entry that names nothing
 * of a profile's stays where it is.
 */
function entryAfterProfileSwitch(entry: HistoryEntry): HistoryEntry {
  switch (entry.id) {
    case "album-detail":
    case "remote-album":
      return { id: "library", tab: "albums" };
    case "artist-detail":
    case "remote-artist":
      return { id: "library", tab: "artists" };
    case "genre-detail":
      return { id: "library", tab: "genres" };
    case "playlist":
    case "remote-playlist":
      return { id: "library", tab: "playlists" };
    case "podcasts":
      return { id: "podcasts" };
    // Its files are the previous profile's, which it refuses to act on.
    case "tag-workshop":
      return { id: "home" };
    // A copy, not the entry itself: the error boundary below resets on a
    // new entry, and a view that failed in one profile may not in the next.
    default:
      return { ...entry };
  }
}

export function AppLayout() {
  const { activeRightPanel } = usePlayer();
  // The Fluid skin shows the three right-edge panels as the tabs of
  // one shell; every other skin mounts them one at a time, as before.
  const { skin } = useSkin();
  const fluidPanel = skin.layout === "fluid";
  // Global keyboard shortcuts. The hook itself attaches the keydown
  // listener and re-reads bindings whenever Settings emits the
  // shortcuts-changed event.
  useGlobalShortcuts();
  // Ticks the Home's first steps for a use only the backend sees.
  useDiscoveryWatchers();
  // UI zoom: hydrate the persisted level on boot, apply through
  // Tauri's WebView `setZoom`, and listen for Ctrl+= / Ctrl+- /
  // Ctrl+0 so users can tune density without diving into Settings.
  useUiZoom();
  // Who draws the frame around the window (#696). The backend resolved the
  // stored choice for this platform already, so there is one instruction to
  // follow here rather than a platform test.
  const windowChrome = useWindowChrome();
  useWindowFrameColors(windowChrome.chrome);
  // Main-window size + position persistence. Saves on every move/resize
  // (debounced 300 ms); restoration is done by the Rust boot path before
  // the window is revealed so there is no visible jump.
  useMainWindowBounds();
  // History entries carry their payload (album/artist/genre/playlist id,
  // wrapped year) directly so back/forward restore the exact target the
  // user visited — not whatever target was set most recently. Without
  // this, navigating album A → home → album B → back → back lands on
  // "album-detail" with activeAlbumId still pointing at B.
  //
  // History + index live in a single state object so push/replace can
  // update both atomically inside one functional setter. Splitting them
  // would let rapid back-to-back navigations queue setters that all read
  // the same stale index, losing entries and leaving `index` past
  // `history.length - 1`.
  // A main window rebuilt after its webview was let go in the tray comes
  // back where the user left it, history included (`mainWindowRestore`).
  const [restored] = useState(() =>
    restoredMainWindow(isNavState, isLibraryTab),
  );
  const [navState, setNavState] = useState<NavState>(
    () =>
      restored?.nav ?? {
        history: [{ id: "home" }],
        index: 0,
      },
  );
  const viewHistory = navState.history;
  const historyIndex = navState.index;
  const [isProfileModalOpen, setIsProfileModalOpen] = useState(false);
  // What a library entry WITHOUT a tab falls back to: the last one the
  // user picked. The rendered tab is derived below — the entry wins
  // whenever it names one.
  const [lastLibraryTab, setLastLibraryTab] = useState<LibraryTab>(
    () => restored?.lastLibraryTab ?? "tracks",
  );

  // Sidebar width (#167): full, icons only, or hidden, cycled in that
  // order by the top bar's one button. Persisted in localStorage rather
  // than `profile_setting` because it's a UI affordance — not data — and
  // users on 1080p screens typically pick once and forget. The Sidebar
  // component stays mounted at `width: 0` so its data fetches / event
  // listeners don't tear down on every toggle. Hydration happens lazily
  // so the initial render matches the persisted choice without a flash.
  const [sidebarMode, setSidebarMode] = useState<SidebarMode>(() => {
    try {
      const mode = localStorage.getItem("waveflow.sidebar.mode");
      if (mode === "full" || mode === "icons" || mode === "hidden") {
        return mode;
      }
      // Before the icons-only width, the button only hid the sidebar,
      // under this key: someone who hid it finds it hidden still.
      return localStorage.getItem("waveflow.sidebar.hidden") === "1"
        ? "hidden"
        : "full";
    } catch {
      return "full";
    }
  });
  const cycleSidebar = useCallback(() => {
    setSidebarMode((prev) =>
      prev === "full" ? "icons" : prev === "icons" ? "hidden" : "full",
    );
  }, []);
  // Persisted here rather than in the updater, which React may run twice
  // and which has to stay pure.
  useEffect(() => {
    try {
      localStorage.setItem("waveflow.sidebar.mode", sidebarMode);
    } catch {
      // Private mode / quota — UI still works for this session.
    }
  }, [sidebarMode]);
  const isSidebarHidden = sidebarMode === "hidden";

  // First-run onboarding: prompt the user to point WaveFlow at a
  // music folder when no library has been populated yet.
  //
  // The decision is **latched once per profile** at the end of the
  // initial fetch and persisted across sessions via the
  // `onboarding.dismissed` profile setting. Concretely:
  //   1. wait for ProfileProvider + LibraryProvider to settle their
  //      first fetch with a non-null `activeProfile`;
  //   2. read `profile_setting['onboarding.dismissed']`. If `true`,
  //      the user has already said "configure later" or completed
  //      the flow on a previous launch — never bother them again
  //      for this profile;
  //   3. otherwise, show the modal iff the library is empty.
  //
  // Why a latched state and not a memo: the loading flags
  // transition through several intermediate values during boot, and
  // a memo recomputed on every render would briefly satisfy "show"
  // mid-boot before flipping back — that's the flash the modal
  // used to do.
  const {
    libraries,
    isLoading: isLibraryLoading,
    loadedProfileId: librariesLoadedFor,
  } = useLibrary();
  const { activeProfile, isLoading: isProfileLoading } = useProfile();
  // Another profile is another database: the history behind the page,
  // and every id it holds, belong to the one that was active (#1067).
  // Reset while rendering, not in an effect, so no view ever mounts
  // with the next profile active and the previous profile's id in hand.
  // The first profile to load is not a switch: there is nothing to undo.
  // `profileSwitches` counts the switches; the views and the top bar are
  // keyed on it, so a switch mounts them afresh and the boot does not.
  const profileId = activeProfile?.id ?? null;
  // A restored navigation counts as its own profile's: if the profile that
  // loads is another one (the window was let go during a switch), the
  // reset below takes it back to the fallback, as a switch would.
  const [navProfileId, setNavProfileId] = useState(() =>
    restored ? restored.profileId : profileId,
  );
  // Until the first profile loads, a restored navigation has nothing to be
  // compared with: the `null` of the boot is not a switch.
  const [awaitingProfile, setAwaitingProfile] = useState(
    () => restored !== null && profileId === null,
  );
  if (awaitingProfile && (profileId !== null || !isProfileLoading)) {
    setAwaitingProfile(false);
  }
  const [profileSwitches, setProfileSwitches] = useState(0);
  if (!awaitingProfile && navProfileId !== profileId) {
    setNavProfileId(profileId);
    if (navProfileId !== null) {
      setProfileSwitches((n) => n + 1);
      setNavState(({ history, index }) => ({
        history: [entryAfterProfileSwitch(history[index])],
        index: 0,
      }));
    }
  }
  // Kept for a rebuilt page while the setting is on, dropped when it is off.
  const releaseInTray = useReleaseWebviewInTray();
  // Close-to-tray asks the page before its webview goes.
  useAnswerReleaseAsk();
  useEffect(() => {
    if (releaseInTray === null) return;
    if (!releaseInTray) {
      forgetMainWindow();
      return;
    }
    if (awaitingProfile) return;
    rememberMainWindow({
      profileId: navProfileId,
      nav: navState,
      lastLibraryTab,
    });
  }, [releaseInTray, awaitingProfile, navProfileId, navState, lastLibraryTab]);
  const [showOnboarding, setShowOnboarding] = useState(false);
  // Opened from Settings rather than by the first-run gate.
  const [onboardingReplay, setOnboardingReplay] = useState(false);
  // The player bar tour, offered at the end of the journey and started
  // again from Settings → General.
  const [showPlayerTour, setShowPlayerTour] = useState(false);
  // The profile the first-run gate below has answered for: until it has,
  // the journey may still be about to open.
  const [onboardingDecidedFor, setOnboardingDecidedFor] = useState<
    number | null
  >(null);
  const whatsNew = useWhatsNew(
    showOnboarding ||
      showPlayerTour ||
      isProfileModalOpen ||
      onboardingDecidedFor !== activeProfile?.id,
  );
  // While the journey is up a drop is the library being chosen: import
  // only, no "play" target over it.
  const dragDrop = useDragDropImport({ importOnly: showOnboarding });
  // Tracks the active profile id we've already evaluated against, so
  // a profile switch re-runs the gate exactly once.
  const evaluatedProfileId = useRef<number | null>(null);
  // Ref handed down to virtualized tables so they share the page-level
  // scroller instead of nesting their own.
  const pageScrollRef = useRef<HTMLDivElement>(null);
  // The next profile's page opens at its top: the scroller is the
  // layout's, and would keep how far down the previous one was left.
  useLayoutEffect(() => {
    if (profileSwitches > 0) pageScrollRef.current?.scrollTo({ top: 0 });
  }, [profileSwitches]);

  // Idle-time chunk warm-up for every lazily-loaded view. Once these
  // imports resolve they're cached in the module registry, so a later
  // navigation hits the Suspense fallback for zero ms instead of
  // pausing for the network round-trip on the first click.
  useEffect(() => {
    const warmup = () => {
      void import("../views/LibraryView");
      // The Library's tabs and the Settings pages are chunks of their own,
      // which those views load on demand: warm them too.
      void import("../views/library/tabs").then((m) => m.preloadLibraryTabs());
      void import("../views/LikedView");
      void import("../views/HistoryView");
      void import("../views/PlaylistView");
      void import("../views/AlbumDetailView");
      void import("../views/ArtistDetailView");
      void import("../views/GenreDetailView");
      void import("../views/YearDetailView");
      void import("../views/StatisticsView");
      void import("../views/WrappedView");
      void import("../views/SettingsView");
      void import("../views/settings/sections").then((m) =>
        m.preloadSettingsSections(),
      );
      void import("../views/WebRadioView");
      void import("../views/ReleaseRadarView");
      void import("../views/AboutView");
      void import("../views/FeedbackView");
    };
    type IdleWindow = Window & {
      requestIdleCallback?: (
        cb: () => void,
        opts?: { timeout?: number },
      ) => number;
      cancelIdleCallback?: (handle: number) => void;
    };
    const w = window as IdleWindow;
    if (typeof w.requestIdleCallback === "function") {
      const handle = w.requestIdleCallback(warmup, { timeout: 2000 });
      return () => w.cancelIdleCallback?.(handle);
    }
    const timer = setTimeout(warmup, 300);
    return () => clearTimeout(timer);
  }, []);

  useEffect(() => {
    if (isProfileLoading || isLibraryLoading) return;
    if (!activeProfile) return;
    // Defer until LibraryContext has refetched FOR this profile. Without
    // this check the gate would evaluate with the previous profile's
    // libraries during a switch — a fresh profile would silently skip
    // onboarding if the previous one happened to have folders.
    if (librariesLoadedFor !== activeProfile.id) return;
    if (evaluatedProfileId.current === activeProfile.id) return;

    const profileId = activeProfile.id;
    evaluatedProfileId.current = profileId;

    let cancelled = false;
    (async () => {
      let dismissed = false;
      try {
        const raw = await getProfileSetting("onboarding.dismissed");
        dismissed = raw === "true";
      } catch (err) {
        // Read failure is non-fatal — fall back to "not dismissed"
        // so a brand new profile still gets the prompt.
        console.error("[AppLayout] read onboarding.dismissed failed", err);
      }
      if (evaluatedProfileId.current === profileId) {
        setOnboardingDecidedFor(profileId);
      }
      if (cancelled || evaluatedProfileId.current !== profileId) return;
      if (dismissed) {
        setShowOnboarding(false);
        return;
      }
      const isEmpty =
        libraries.length === 0 || libraries.every((l) => l.folder_count === 0);
      setShowOnboarding(isEmpty);
    })();

    return () => {
      cancelled = true;
    };
  }, [
    activeProfile,
    isProfileLoading,
    isLibraryLoading,
    librariesLoadedFor,
    libraries,
  ]);

  // Settings → General runs the journey again, whatever the library holds;
  // the modal itself skips the folder when there is one.
  useEffect(() => {
    const onReplay = () => {
      setOnboardingReplay(true);
      setShowOnboarding(true);
    };
    const onTour = () => setShowPlayerTour(true);
    window.addEventListener(REPLAY_ONBOARDING_EVENT, onReplay);
    window.addEventListener(START_PLAYER_TOUR_EVENT, onTour);
    return () => {
      window.removeEventListener(REPLAY_ONBOARDING_EVENT, onReplay);
      window.removeEventListener(START_PLAYER_TOUR_EVENT, onTour);
    };
  }, []);

  const closePlayerTour = useCallback(() => setShowPlayerTour(false), []);

  const dismissOnboarding = useCallback(() => {
    // Persist the choice so the modal doesn't reappear on next
    // launch — the user already told us to leave them alone, even
    // if their library is still empty.
    setShowOnboarding(false);
    setOnboardingReplay(false);
    setProfileSetting("onboarding.dismissed", "true", "bool").catch((err) =>
      console.error("[AppLayout] persist onboarding.dismissed failed", err),
    );
  }, []);

  const currentEntry = viewHistory[historyIndex];
  const activeView: ViewId = currentEntry.id;
  // Derived from the current history entry so back/forward restore the
  // correct payload. `null` for views without a payload.
  const activeAlbumId =
    currentEntry.id === "album-detail" ? (currentEntry.albumId ?? null) : null;
  const activeArtistId =
    currentEntry.id === "artist-detail"
      ? (currentEntry.artistId ?? null)
      : null;
  const activeGenreId =
    currentEntry.id === "genre-detail" ? (currentEntry.genreId ?? null) : null;
  const activeYear =
    currentEntry.id === "year-detail" ? currentEntry.year : undefined;
  const activePlaylistId =
    currentEntry.id === "playlist" ? (currentEntry.playlistId ?? null) : null;
  const activeRemotePlaylistId =
    currentEntry.id === "remote-playlist"
      ? (currentEntry.remotePlaylistId ?? null)
      : null;
  const activeRemoteAlbumId =
    currentEntry.id === "remote-album"
      ? (currentEntry.remoteAlbumId ?? null)
      : null;
  const activeRemoteArtistId =
    currentEntry.id === "remote-artist"
      ? (currentEntry.remoteArtistId ?? null)
      : null;
  const activeWrappedYear =
    currentEntry.id === "wrapped" ? (currentEntry.year ?? null) : null;
  const activePluginId =
    currentEntry.id === "plugin-ui" ? currentEntry.pluginId : null;
  const activeWorkshop =
    currentEntry.id === "tag-workshop"
      ? {
          request: currentEntry.request ?? null,
          opened: currentEntry.opened ?? 0,
        }
      : null;
  const activePluginPath =
    currentEntry.id === "plugin-ui" ? (currentEntry.initialPath ?? "/") : "/";
  const activePluginIcon =
    currentEntry.id === "plugin-ui" ? (currentEntry.icon ?? null) : null;
  const libraryTab: LibraryTab =
    currentEntry.id === "library"
      ? (currentEntry.tab ?? lastLibraryTab)
      : lastLibraryTab;

  const pushEntry = useCallback((entry: HistoryEntry) => {
    setNavState(({ history, index }) => ({
      history: [...history.slice(0, index + 1), entry],
      index: index + 1,
    }));
  }, []);

  // Replace the current entry in place (no index bump). Used when the
  // current target no longer exists — e.g. a playlist that was just
  // deleted — so Back doesn't return to a ghost page.
  const replaceEntry = useCallback((entry: HistoryEntry) => {
    setNavState(({ history, index }) => {
      const next = [...history];
      next[index] = entry;
      return { history: next, index };
    });
  }, []);

  // A playlist made here is open under a placeholder until the server names
  // it. The placeholder's row is gone by then: a page left on it would take
  // edits that go nowhere.
  useEffect(() => {
    const stop = listen<CreatedPlaylist[]>(
      PLAYLISTS_SETTLED_EVENT,
      ({ payload }) => {
        if (payload.length === 0) return;
        const named = new Map(payload.map((p) => [p.placeholder, p.id]));
        setNavState(({ history, index }) => ({
          history: history.map((entry) => {
            if (entry.id !== "remote-playlist") return entry;
            const id = named.get(entry.remotePlaylistId ?? "");
            return id ? { ...entry, remotePlaylistId: id } : entry;
          }),
          index,
        }));
      },
    );
    return () => void stop.then((off) => off());
  }, []);

  // The tag workshop opens from menus and dialogs far from any navigation
  // callback (a track's menu, a folder's, the enrichment review): they
  // dispatch `OPEN_TAG_WORKSHOP_EVENT` and the layout pushes the view.
  useEffect(() => {
    const onOpen = (event: Event) => {
      const request = (event as CustomEvent<TagWorkshopRequest>).detail;
      if (!request?.source || !activeProfile) return;
      // The ids in the source are this profile's: the view refuses to act
      // on them once another profile is active.
      pushEntry({
        id: "tag-workshop",
        request: { ...request, profileId: activeProfile.id },
        opened: Date.now(),
      });
    };
    window.addEventListener(OPEN_TAG_WORKSHOP_EVENT, onOpen);
    return () => window.removeEventListener(OPEN_TAG_WORKSHOP_EVENT, onOpen);
  }, [pushEntry, activeProfile]);

  // Wrapper used by views that only need a plain id (Home, Settings, …).
  // The cast is safe because every `ViewId` matches a HistoryEntry whose
  // payload fields are optional.
  const setActiveView = useCallback(
    (view: ViewId) => {
      pushEntry({ id: view } as HistoryEntry);
    },
    [pushEntry],
  );

  /** Go to the library, on `tab`. Every entry point that names a tab —
   *  the sidebar's five, Home's Playlists card — goes through here, so
   *  they all push an entry that remembers which one. */
  const navigateToLibraryTab = useCallback(
    (tab: LibraryTab) => {
      setLastLibraryTab(tab);
      pushEntry({ id: "library", tab });
    },
    [pushEntry],
  );

  // A view asked for from a place with no navigation callback: a tip in a
  // panel, a first-steps item, the onboarding's last screen.
  useEffect(() => {
    const onOpen = (event: Event) => {
      const request = (event as CustomEvent<OpenViewRequest>).detail;
      if (!request?.view) return;
      if (request.view === "library" && request.libraryTab) {
        navigateToLibraryTab(request.libraryTab);
        return;
      }
      pushEntry(
        request.view === "settings"
          ? {
              id: "settings",
              settingsCategory: request.settingsCategory,
              settingsGroup: request.settingsGroup,
              settingsCard: request.settingsCard,
              opened: Date.now(),
            }
          : request.view === "about"
            ? {
                id: "about",
                changelog: request.aboutChangelog,
                opened: Date.now(),
              }
            : ({ id: request.view } as HistoryEntry),
      );
    };
    window.addEventListener(OPEN_VIEW_EVENT, onOpen);
    return () => window.removeEventListener(OPEN_VIEW_EVENT, onOpen);
  }, [pushEntry, navigateToLibraryTab]);

  /** The tab bar inside the library. It REPLACES the current entry
   *  rather than pushing one: a tab is a filter on the page you are
   *  already on, and pushing would turn every tab click into a step
   *  Back has to undo. */
  const selectLibraryTab = useCallback(
    (tab: LibraryTab) => {
      setLastLibraryTab(tab);
      replaceEntry({ id: "library", tab });
    },
    [replaceEntry],
  );

  // Off a channel that is gone: replaced, so Back does not lead to it again.
  const leavePodcastChannel = useCallback(
    () => replaceEntry({ id: "podcasts" }),
    [replaceEntry],
  );
  const leavePodcastEpisode = useCallback(
    (channelId: number) => replaceEntry({ id: "podcasts", channelId }),
    [replaceEntry],
  );

  const openSettingsAt = useCallback(
    (settingsCategory: SettingsCategory) => {
      pushEntry({ id: "settings", settingsCategory });
    },
    [pushEntry],
  );

  const canGoBack = historyIndex > 0;
  const canGoForward = historyIndex < viewHistory.length - 1;

  const goBack = useCallback(() => {
    setNavState(({ history, index }) =>
      index > 0 ? { history, index: index - 1 } : { history, index },
    );
  }, []);

  const goForward = useCallback(() => {
    setNavState(({ history, index }) =>
      index < history.length - 1
        ? { history, index: index + 1 }
        : { history, index },
    );
  }, []);

  // Mouse Back/Forward side buttons (XButton1 / XButton2) and hardware
  // BrowserBack / BrowserForward keys. Lives in AppLayout so it only
  // runs in the main window — mini-player and desktop lyrics windows do
  // not mount AppLayout.
  useEffect(() => {
    const onMouseDown = (event: MouseEvent) => {
      if (event.button === 3 || event.button === 4) {
        event.preventDefault();
      }
    };
    const onMouseUp = (event: MouseEvent) => {
      if (event.button === 3) {
        event.preventDefault();
        goBack();
      } else if (event.button === 4) {
        event.preventDefault();
        goForward();
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      // A shortcut saved on BrowserBack / BrowserForward (Settings →
      // Shortcuts) ran first, from useGlobalShortcuts' listener registered
      // above, and prevented the default: the key belongs to that action,
      // and the page stays where it is.
      if (event.defaultPrevented) return;
      if (event.key === "BrowserBack") {
        event.preventDefault();
        goBack();
      } else if (event.key === "BrowserForward") {
        event.preventDefault();
        goForward();
      }
    };
    window.addEventListener("mousedown", onMouseDown);
    window.addEventListener("mouseup", onMouseUp);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("mousedown", onMouseDown);
      window.removeEventListener("mouseup", onMouseUp);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [goBack, goForward]);

  const navigateToAlbum = useCallback(
    (albumId: number) => {
      pushEntry({ id: "album-detail", albumId });
    },
    [pushEntry],
  );

  const navigateToArtist = useCallback(
    (artistId: number) => {
      pushEntry({ id: "artist-detail", artistId });
    },
    [pushEntry],
  );

  const navigateToGenre = useCallback(
    (genreId: number) => {
      pushEntry({ id: "genre-detail", genreId });
    },
    [pushEntry],
  );

  const navigateToYear = useCallback(
    (year: number | null) => {
      pushEntry({ id: "year-detail", year });
    },
    [pushEntry],
  );

  const navigateToPlaylist = useCallback(
    (playlistId: number) => {
      pushEntry({ id: "playlist", playlistId });
    },
    [pushEntry],
  );

  const navigateToRemotePlaylist = useCallback(
    (remotePlaylistId: string) => {
      pushEntry({ id: "remote-playlist", remotePlaylistId });
    },
    [pushEntry],
  );

  const navigateToRemoteAlbum = useCallback(
    (remoteAlbumId: string) => {
      pushEntry({ id: "remote-album", remoteAlbumId });
    },
    [pushEntry],
  );

  const navigateToRemoteArtist = useCallback(
    (remoteArtistId: string) => {
      pushEntry({ id: "remote-artist", remoteArtistId });
    },
    [pushEntry],
  );

  const navigateToWrapped = useCallback(
    (year: number | null) => {
      pushEntry({ id: "wrapped", year });
    },
    [pushEntry],
  );

  const navigateToPluginUi = useCallback(
    (pluginId: string, initialPath: string, icon: string | null) => {
      pushEntry({ id: "plugin-ui", pluginId, initialPath, icon });
    },
    [pushEntry],
  );

  function renderView() {
    switch (activeView) {
      case "home":
        return (
          <HomeView
            onNavigate={setActiveView}
            onNavigateToPlaylists={() => navigateToLibraryTab("playlists")}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
            onNavigateToPlaylist={navigateToPlaylist}
            onNavigateToWrapped={navigateToWrapped}
          />
        );
      case "wrapped":
        return (
          <WrappedView
            onNavigate={setActiveView}
            initialYear={activeWrappedYear}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
          />
        );
      case "library":
        return (
          <LibraryView
            activeTab={libraryTab}
            setActiveTab={selectLibraryTab}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToRemoteAlbum={navigateToRemoteAlbum}
            onNavigateToArtist={navigateToArtist}
            onNavigateToRemoteArtist={navigateToRemoteArtist}
            onNavigateToRemotePlaylist={navigateToRemotePlaylist}
            onNavigateToGenre={navigateToGenre}
            onNavigateToYear={navigateToYear}
            onNavigateToPlaylist={navigateToPlaylist}
          />
        );
      case "settings":
        return (
          <SettingsView
            onNavigate={setActiveView}
            initialCategory={
              currentEntry.id === "settings"
                ? currentEntry.settingsCategory
                : undefined
            }
            initialGroup={
              currentEntry.id === "settings"
                ? currentEntry.settingsGroup
                : undefined
            }
            initialCard={
              currentEntry.id === "settings"
                ? currentEntry.settingsCard
                : undefined
            }
            revealToken={
              currentEntry.id === "settings" ? currentEntry.opened : undefined
            }
          />
        );
      case "web-radio":
        return <WebRadioView />;
      case "podcasts":
        return (
          <PodcastsView
            channelId={
              currentEntry.id === "podcasts"
                ? (currentEntry.channelId ?? null)
                : null
            }
            episodeId={
              currentEntry.id === "podcasts"
                ? (currentEntry.episodeId ?? null)
                : null
            }
            serverChannelId={
              currentEntry.id === "podcasts"
                ? (currentEntry.serverChannelId ?? null)
                : null
            }
            discover={
              currentEntry.id === "podcasts"
                ? (currentEntry.discover ?? null)
                : null
            }
            onOpenChannel={(channelId) =>
              pushEntry({ id: "podcasts", channelId })
            }
            onOpenEpisode={(channelId, episodeId) =>
              pushEntry({ id: "podcasts", channelId, episodeId })
            }
            onOpenServerChannel={(serverChannelId) =>
              pushEntry({ id: "podcasts", serverChannelId })
            }
            onOpenDiscover={(discover) =>
              pushEntry(
                discover ? { id: "podcasts", discover } : { id: "podcasts" },
              )
            }
            onChannelGone={leavePodcastChannel}
            onEpisodeGone={leavePodcastEpisode}
          />
        );
      case "extensions":
        return <ExtensionsView />;
      case "release-radar":
        return (
          <ReleaseRadarView
            onNavigateToArtist={navigateToArtist}
            onNavigateToPlaylist={navigateToPlaylist}
            onNavigateToExtensions={() => setActiveView("extensions")}
          />
        );
      case "tag-workshop":
        return (
          <TagWorkshopView
            key={activeWorkshop?.opened ?? 0}
            request={activeWorkshop?.request ?? null}
          />
        );
      case "plugin-ui":
        // `key` forces a fresh mount per plugin so switching between two
        // ui plugins reloads cleanly instead of reusing the last view.
        return activePluginId ? (
          <PluginUIView
            key={activePluginId}
            pluginId={activePluginId}
            initialPath={activePluginPath}
            icon={activePluginIcon}
          />
        ) : null;
      case "about":
        return (
          <AboutView
            onNavigate={setActiveView}
            scrollToChangelog={
              currentEntry.id === "about" ? currentEntry.changelog : undefined
            }
            scrollToken={
              currentEntry.id === "about" ? currentEntry.opened : undefined
            }
          />
        );
      case "feedback":
        return <FeedbackView onNavigate={setActiveView} />;
      case "statistics":
        return (
          <StatisticsView
            onNavigate={setActiveView}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
          />
        );
      case "liked":
        return (
          <LikedView
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
          />
        );
      case "recent":
        return (
          <HistoryView
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
          />
        );
      case "playlist":
        return (
          <PlaylistView
            playlistId={activePlaylistId}
            onAfterDelete={() => replaceEntry({ id: "home" })}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
          />
        );
      case "remote-playlist":
        return (
          <PlaylistView
            playlistId={null}
            remotePlaylistId={activeRemotePlaylistId}
            onAfterDelete={() => replaceEntry({ id: "home" })}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
            onNavigateToRemoteAlbum={navigateToRemoteAlbum}
            onNavigateToRemoteArtist={navigateToRemoteArtist}
          />
        );
      case "remote-album":
        return (
          <AlbumDetailView
            albumId={null}
            remoteAlbumId={activeRemoteAlbumId}
            onNavigateToArtist={navigateToArtist}
            onNavigateToRemoteArtist={navigateToRemoteArtist}
          />
        );
      case "remote-artist":
        return (
          <ArtistDetailView
            artistId={null}
            remoteArtistId={activeRemoteArtistId}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToRemoteAlbum={navigateToRemoteAlbum}
            onNavigateToArtist={navigateToArtist}
          />
        );
      case "album-detail":
        return (
          <AlbumDetailView
            albumId={activeAlbumId}
            onNavigateToArtist={navigateToArtist}
          />
        );
      case "artist-detail":
        return (
          <ArtistDetailView
            artistId={activeArtistId}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
          />
        );
      case "genre-detail":
        return (
          <GenreDetailView
            genreId={activeGenreId}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
          />
        );
      case "year-detail":
        return (
          <YearDetailView
            year={activeYear}
            onNavigateToAlbum={navigateToAlbum}
            onNavigateToArtist={navigateToArtist}
          />
        );
    }
  }

  return (
    <SkinMotionWrapper>
      <SkinAmbientBackdrop />
      <SkinPlayingState />
      <div className="flex flex-col h-screen font-sans">
        <div className="flex flex-col h-screen bg-app-ambient text-zinc-600 dark:text-zinc-300 relative">
          {/* Linux with the decorations turned off: the strip that
              replaces them. */}
          {windowChrome.draw === "titlebar" && <AppTitleBar />}
          {/* macOS with the overlay title bar: the frame is still the
              system's, just transparent over our content, so all this
              needs to be is the room the traffic lights sit in -- and a
              drag region, which an overlay title bar does not provide by
              itself (the window would have nothing to move it by). */}
          {windowChrome.draw === "overlay" && (
            <div data-tauri-drag-region className="h-7 shrink-0" />
          )}
          {/* Drag-and-drop: two targets while files are dragged over the
            window — play them now without importing them, or add them to
            the library. An import's scan then reports in the status bar. */}
          {dragDrop.isDraggingOver && (
            <DropTargetsOverlay
              hoveredTarget={dragDrop.hoveredTarget}
              targetsRef={dragDrop.targetsRef}
              importOnly={showOnboarding}
            />
          )}

          {/* Main Container */}
          <div className="flex flex-1 overflow-hidden">
            {/* Sidebar wrapper. Animates `width` between 0 and the
              Sidebar's intrinsic `w-64` (256 px) so the toggle
              actually frees the screen real estate instead of just
              hiding the content. The Sidebar itself stays mounted at
              full width — `overflow-hidden` on the wrapper clips it
              when collapsed. `shrink-0` keeps the wrapper from
              participating in the flex shrink algorithm during the
              animation.

              `inert` removes the collapsed subtree from the focus
              order and pointer events in one step (no `tabIndex=-1`
              cascade needed). `aria-hidden` is set in parallel for
              older screen-reader engines that don't follow `inert`
              yet. React 19 supports `inert` as a boolean prop. */}
            {/* Was `<motion.aside>` — collapsed to `<motion.div>`
                because the inner `<Sidebar>` already renders its own
                `<aside>` landmark; nesting two created an invalid
                duplicate-landmark for screen-reader landmark
                navigation. The wrapper's only job is the
                width-animation envelope, no landmark semantics
                required. */}
            <motion.div
              initial={false}
              animate={{
                width: isSidebarHidden ? 0 : sidebarMode === "icons" ? 80 : 256,
              }}
              transition={{ duration: 0.22, ease: "easeOut" }}
              className="skin-sidebar-shell shrink-0 overflow-hidden"
              // The skins narrow their padding on it: theirs is sized for
              // 256 px and would leave the icons no room at 80.
              data-collapsed={sidebarMode === "icons" ? "" : undefined}
              aria-hidden={isSidebarHidden}
              inert={isSidebarHidden}
            >
              <Sidebar
                activeView={activeView}
                setActiveView={setActiveView}
                libraryTab={libraryTab}
                navigateToLibraryTab={navigateToLibraryTab}
                activePlaylistId={activePlaylistId}
                navigateToPlaylist={navigateToPlaylist}
                activeRemotePlaylistId={activeRemotePlaylistId}
                navigateToRemotePlaylist={navigateToRemotePlaylist}
                activePluginId={activePluginId}
                navigateToPluginUi={navigateToPluginUi}
                activeAlbumId={activeAlbumId}
                navigateToAlbum={navigateToAlbum}
                activeArtistId={activeArtistId}
                navigateToArtist={navigateToArtist}
                collapsed={sidebarMode === "icons"}
              />
            </motion.div>

            {/* Center Content. `min-w-0` is required so a long playlist
              title or wide table doesn't blow the flex item's intrinsic
              width past `flex-1` and push the right panel off-screen.
              Background uses `/50` opacity so the theme ambient bleeds
              through both modes — without `/50` on the light side, the
              solid `bg-zinc-50` covered the ambient and themed light
              presets (Sunset Light / Lavender Light…) looked stark
              white in the main area. */}
            <div className="flex flex-col flex-1 min-w-0 relative bg-zinc-50/50 dark:bg-zinc-900/50 overflow-hidden">
              {/* Keyed on the profile too: the search, its results and the
                genres its filters offer are the previous profile's rows. */}
              <TopBar
                key={profileSwitches}
                activeView={activeView}
                setActiveView={setActiveView}
                onOpenProfileSelector={() => setIsProfileModalOpen(true)}
                onNavigateToAlbum={navigateToAlbum}
                onNavigateToArtist={navigateToArtist}
                canGoBack={canGoBack}
                canGoForward={canGoForward}
                onGoBack={goBack}
                onGoForward={goForward}
                sidebarMode={sidebarMode}
                onCycleSidebar={cycleSidebar}
                whatsNewAvailable={whatsNew.release != null}
                whatsNewUnseen={whatsNew.unseen}
                onOpenWhatsNew={whatsNew.openPanel}
              />

              {/* Main Scrollable Content */}
              <main
                ref={pageScrollRef}
                className="flex-1 overflow-y-auto p-8 relative"
              >
                <PageScrollContext.Provider value={pageScrollRef}>
                  {/* A view that fails to load or to render is contained
                    here: everything outside `main` keeps working, and the
                    next navigation clears it. */}
                  <ViewErrorBoundary resetKey={currentEntry}>
                    <Suspense fallback={<ViewSuspenseFallback />}>
                      {/* Crossfade + slight slide between views. Keyed on
                      the structural view id (album/artist/genre/playlist
                      keep a single key so the inner view handles its own
                      internal navigation — re-keying on every payload
                      change would jank the transition), and on the
                      profile: a view holds what it read from the one that
                      was active, so a switch mounts every view afresh
                      rather than each one watching for it (#1067). */}
                      <AnimatePresence mode="wait" initial={false}>
                        <motion.div
                          key={`${profileSwitches}:${activeView}`}
                          initial={{ opacity: 0, y: 6 }}
                          animate={{ opacity: 1, y: 0 }}
                          exit={{ opacity: 0, y: -4 }}
                          transition={{ duration: 0.18, ease: "easeOut" }}
                        >
                          {/* A restored view waits for its profile to be
                              known: mounted earlier, it would ask the
                              active profile for the other one's ids. */}
                          {awaitingProfile ? null : renderView()}
                        </motion.div>
                      </AnimatePresence>
                    </Suspense>
                  </ViewErrorBoundary>
                </PageScrollContext.Provider>
              </main>

              {/* Floating overlays anchored to the center column.
                DeviceMenu = popup from the player bar's speaker icon;
                NowPlayingChevronTab = inline-end edge handle, hidden only when
                Now Playing is itself the open panel so it can switch to
                it from Lyrics or Queue. Both must stay inside the center
                container so their `end-0` anchors to the content edge,
                not to the right panel when one is mounted as a sibling —
                which is also what lands the handle on the seam between
                the content and an open panel rather than under it. */}
              <DeviceMenu />
              <NowPlayingChevronTab />
            </div>

            {/* Right Panels — siblings of the center column so opening
              one shrinks the content area instead of overlapping it
              (Spotify-style responsive layout). Only one is mounted at
              a time; the conditional render is the structural mutex.
              Wrapped in AnimatePresence so width/opacity exit animations
              play before unmount. */}
            <AnimatePresence initial={false}>
              {fluidPanel && activeRightPanel != null && (
                <FluidSidePanel
                  onNavigateToArtist={navigateToArtist}
                  onNavigateToAlbum={navigateToAlbum}
                  onNavigateToRemoteArtist={navigateToRemoteArtist}
                />
              )}
              {!fluidPanel && activeRightPanel === "queue" && <QueuePanel />}
              {!fluidPanel && activeRightPanel === "nowPlaying" && (
                <NowPlayingPanel
                  onNavigateToArtist={navigateToArtist}
                  onNavigateToAlbum={navigateToAlbum}
                  onNavigateToRemoteArtist={navigateToRemoteArtist}
                />
              )}
              {!fluidPanel && activeRightPanel === "lyrics" && <LyricsPanel />}
              {!fluidPanel && activeRightPanel === "transcript" && (
                <PodcastTranscriptPanel />
              )}
              {!fluidPanel && activeRightPanel === "wavesync" && (
                <WaveSyncPanel />
              )}
            </AnimatePresence>
          </div>

          {/* One line saying what is running, above the player bar
            (#601). A flex sibling rather than an overlay: it pushes the
            content up instead of covering the last row of a list, and
            it renders nothing at all when nothing is running. */}
          <TaskStatusBar />

          {/* A track's music video (#1073): what it asks of the track —
            pausing it, lining positions up, where the clip shows — once
            for the window. Renders nothing. */}
          <ClipHost />

          {/* Bottom Player Bar */}
          <PlayerBar
            onNavigateToArtist={navigateToArtist}
            onNavigateToAlbum={navigateToAlbum}
          />
        </div>

        <ProfileSelectorModal
          isOpen={isProfileModalOpen}
          onClose={() => setIsProfileModalOpen(false)}
        />

        <LastfmReauthBanner onGoToSettings={() => setActiveView("settings")} />
        <SoftwareRenderingBanner
          onGoToSettings={() => openSettingsAt("diagnostics")}
        />
        <SkinRecoveryBanner />
        <UpdateBanner />
        <ScanProgressToast />
        <ImportNoticeToast />
        <ServerPlaylistToast />
        <PlaybackAlertToast />
        <QueueToast />
        <RatingNoticeToast />
        <WriteFailedToast />
        <WaveSyncNotice />
        <WaveSyncDialog />
        <PluginAttentionToast />
        {showOnboarding && (
          <Suspense fallback={null}>
            <OnboardingModal
              onClose={dismissOnboarding}
              replay={onboardingReplay}
            />
          </Suspense>
        )}
        <PodcastDialogsHost />
        {whatsNew.shown && (
          <Suspense fallback={null}>
            <WhatsNewPanel
              isOpen={whatsNew.open}
              release={whatsNew.shown}
              onClose={whatsNew.closePanel}
            />
          </Suspense>
        )}
        {showPlayerTour && !showOnboarding && (
          <Suspense fallback={null}>
            <PlayerBarTour onClose={closePlayerTour} />
          </Suspense>
        )}
      </div>
    </SkinMotionWrapper>
  );
}
