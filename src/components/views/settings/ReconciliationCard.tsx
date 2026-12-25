import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import {
  ArrowLeftRight,
  Check,
  ChevronDown,
  Link2,
  Loader2,
  RefreshCw,
  Search,
  Unlink,
  X,
} from "lucide-react";
import { interfaceIsRtl } from "../../../lib/direction";
import { backendErrorText } from "../../../lib/backendError";
import { notifyRemoteChanged } from "../../../hooks/useRemoteSource";
import { listPlaylists, type Playlist } from "../../../lib/tauri/playlist";
import {
  inShownOrder,
  isPlaylistChanged,
  isPlaylistPreviewChanged,
  playlistSortLabel,
  readPlaylistSortMode,
  type PlaylistSortMode,
} from "../../../lib/playlistOrder";
import {
  remoteApplyReconciliationBulk,
  remoteCancelReconcileScan,
  remoteCatalogueStats,
  remoteConvertPlaylist,
  remoteConfirmReconciliation,
  remoteGetStatus,
  remoteCopyReconciliationFavorite,
  remoteCopyReconciliationRating,
  remoteListPlaylists,
  remotePreviewPlaylistConversion,
  remotePreviewReconciliationBulk,
  remoteReconcileScan,
  remoteReconciliationLinkPage,
  remoteReconciliationSummary,
  remoteRejectReconciliation,
  remoteRemoveReconciliationLink,
  remoteSetReconciliationPreference,
  type MatchCandidateGroup,
  type PlaybackPreference,
  type PlaylistConversionDirection,
  type PlaylistConversionPreview,
  type ReconcileProgress,
  type ReconciliationBulkAction,
  type ReconciliationBulkCounts,
  type ReconciliationBulkPreview,
  type ReconciliationLinkRow,
  type ReconciliationLinkScope,
  type ReconciliationReport,
  type ReconciliationSideCounts,
  type ReconciliationSummary,
  type RemotePlaylistSummary,
} from "../../../lib/tauri/remoteServer";
import { usePageVirtualizer } from "../../../hooks/usePageVirtualizer";
import { useProfile } from "../../../hooks/useProfile";
import { useTasks } from "../../../hooks/useTasks";
import {
  REMOTE_PLAYBACK_PREFERENCE_EVENT,
  useRemotePlaybackPreference,
} from "../../../hooks/useRemotePlaybackPreference";
import { useKeptState, type KeptMemory } from "../../../hooks/useKeptSetting";

const VISIBLE: KeptMemory<boolean> = {
  name: "reconciliation visible",
  scope: "profile",
  initial: false,
};
const MIRROR_IS_EMPTY: KeptMemory<boolean> = {
  name: "reconciliation mirror is empty",
  scope: "profile",
  initial: false,
};
const SUMMARY: KeptMemory<ReconciliationSummary | null> = {
  name: "reconciliation summary",
  scope: "profile",
  initial: null,
};

/** Maps a playlist-conversion item status (a backend enum) to its i18n key. */
const REMOTE_ITEM_STATUS_KEYS: Record<string, string> = {
  confirmed: "remote.reconciliation.itemStatusConfirmed",
  local_changed: "remote.reconciliation.itemStatusLocalChanged",
  file_unreadable: "remote.reconciliation.itemStatusFileUnreadable",
  file_missing: "remote.reconciliation.itemStatusFileMissing",
  server_gone: "remote.reconciliation.itemStatusServerGone",
  stale: "remote.reconciliation.itemStatusStale",
  unlinked_or_ambiguous: "remote.reconciliation.itemStatusUnlinkedOrAmbiguous",
  duplicate: "remote.reconciliation.itemStatusDuplicate",
};

/** Item statuses copied all the same, and named in the preview. */
const COPIED_ANYWAY = new Set(["local_changed", "file_unreadable"]);

/** Links asked of the backend per page of the details list. */
const DETAILS_PAGE = 200;
/** Height a details row starts from before it is measured. */
const DETAILS_ROW_ESTIMATE = 96;
/** The same for a track a playlist's preview names. */
const NAMED_ROW_ESTIMATE = 40;
/** Links asked per call when the loaded rows are read again (the backend cap). */
const DETAILS_RELOAD_PAGE = 500;

/** The task registry's slug for a bulk copy (`TaskKind::ReconcileBulk`). */
const BULK_TASK_KIND = "reconcile_bulk";

const SMALL_BUTTON =
  "px-2.5 py-1 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 disabled:opacity-40";

/** Runs one write of the card on `profileId`, the profile whose rows the
 * card shows; the backend refuses it once another profile is active. */
type RunPair = (
  key: string,
  action: (profileId: number) => Promise<void>,
  rescan: boolean,
) => Promise<void>;

/**
 * M5 identity links. Kept beside the connection card because it only makes
 * sense for a bootstrapped native remote source.
 *
 * A library linked to its server holds tens of thousands of pairs, and
 * nobody settles them one by one: the card counts what differs, carries a
 * whole side across in one action, and lists below only the links that
 * still need a person — folded, paged and virtualized.
 */
export function ReconciliationCard() {
  const { t } = useTranslation();
  const [visible, setVisible] = useKeptState(VISIBLE);
  // Whether the local mirror holds anything to compare against. A scan
  // against an empty one can only report zero matches, which reads as a
  // verdict on the files rather than on the mirror.
  const [mirrorIsEmpty, setMirrorIsEmpty] = useKeptState(MIRROR_IS_EMPTY);
  const [summary, setSummary, askSummary] = useKeptState(SUMMARY);
  // Bumped whenever the links may have changed, so the details list
  // reads its first page again.
  const [revision, setRevision] = useState(0);
  // Bumped after an action on one row: the list reads again the rows it
  // already holds, so the row the user was working on stays where it is.
  const [rowRevision, setRowRevision] = useState(0);
  const [report, setReport] = useState<ReconciliationReport | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [progress, setProgress] = useState<ReconcileProgress | null>(null);
  // A bulk copy runs in the backend whether this card is mounted or not: the
  // registry says so to a card opened while one runs, and its end is what
  // reads the counters again, whichever instance started it.
  const bulkRunning = useTasks().some((task) => task.kind === BULK_TASK_KIND);
  const activity = busy ?? (bulkRunning ? "bulk" : null);
  // The page is mounted again on a profile switch, so what the card shows
  // was read on this profile: every write names it.
  const profileId = useProfile().activeProfile?.id ?? null;

  // Several reads of the counters can be in flight (a preference written,
  // an action on a row, a copy ending): only the last one asked is shown,
  // so an older answer landing late cannot put back what it described.
  const readSummary = useCallback(async () => {
    const answered = askSummary();
    return answered(await remoteReconciliationSummary());
  }, [askSummary]);

  // The links changed whatever the counters answer: the details read their
  // first page again even when the summary fails or a newer read owns it.
  const refreshLinks = useCallback(async () => {
    try {
      await readSummary();
    } finally {
      setRevision((value) => value + 1);
    }
  }, [readSummary]);

  const wasBulkRunning = useRef(false);
  useEffect(() => {
    if (wasBulkRunning.current && !bulkRunning && visible) {
      void refreshLinks().catch(() => {});
    }
    wasBulkRunning.current = bulkRunning;
  }, [bulkRunning, visible, refreshLinks]);

  // The scan hashes files on a background thread and emits
  // `reconcile:progress` per file, so the bar advances even on a large scan.
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    // If the effect is torn down before `listen()` resolves, the cleanup below
    // sees `unlisten` still null and can't detach; mark disposal so the late
    // resolution unlistens immediately instead of leaking the subscription.
    let disposed = false;
    listen<ReconcileProgress>("reconcile:progress", (event) => {
      setProgress(event.payload);
    })
      .then((un) => {
        if (disposed) un();
        else unlisten = un;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  // A new default changes which links play from the other side, so the
  // counters are read again — whoever wrote it: this card, another window,
  // a reset of the page.
  useEffect(() => {
    if (!visible) return;
    const onPreference = () => void refreshLinks().catch(() => {});
    window.addEventListener(REMOTE_PLAYBACK_PREFERENCE_EVENT, onPreference);
    return () =>
      window.removeEventListener(
        REMOTE_PLAYBACK_PREFERENCE_EVENT,
        onPreference,
      );
  }, [visible, refreshLinks]);

  useEffect(() => {
    let cancelled = false;
    const readMirror = async () => {
      try {
        const stats = await remoteCatalogueStats();
        if (!cancelled) setMirrorIsEmpty(stats.tracks === 0);
      } catch {
        // Only decides whether a hint is shown; assume the mirror is fine.
        if (!cancelled) setMirrorIsEmpty(false);
      }
    };
    void (async () => {
      try {
        const status = await remoteGetStatus();
        if (cancelled) return;
        const nextVisible = status.signed_in && status.bootstrapped;
        setVisible(nextVisible);
        if (nextVisible) {
          await refreshLinks();
          await readMirror();
        }
      } catch {
        if (!cancelled) setVisible(false);
      }
    })();
    // A walk finished elsewhere changes the answer — and so does signing out
    // or forgetting the server, which raises the same event. Re-reading only
    // the mirror would leave this card on screen for a binding that is gone.
    const onRemoteChanged = () => {
      void (async () => {
        try {
          const status = await remoteGetStatus();
          if (cancelled) return;
          const nextVisible = status.signed_in && status.bootstrapped;
          setVisible(nextVisible);
          if (!nextVisible) {
            // The binding is gone. Whatever was on screen described it, and
            // leaving it would offer links to a server this profile no longer
            // has — so it goes with the card rather than waiting to reappear
            // behind a different one.
            setSummary(null);
            setReport(null);
            return;
          }
          // A scan report describes the mirror at the moment it ran. The
          // mirror has just changed, so the report is stale by definition:
          // dropping it is what stops a walk from leaving candidates on
          // screen that no longer exist.
          setReport(null);
          await refreshLinks();
          await readMirror();
        } catch {
          if (!cancelled) setVisible(false);
        }
      })();
    };
    window.addEventListener("waveflow:remote-changed", onRemoteChanged);
    return () => {
      cancelled = true;
      window.removeEventListener("waveflow:remote-changed", onRemoteChanged);
    };
  }, [refreshLinks, setVisible, setMirrorIsEmpty, setSummary]);

  const scan = useCallback(async () => {
    setBusy("scan");
    setError(null);
    setProgress(null);
    try {
      const next = await remoteReconcileScan();
      // Another scan already owns the run (e.g. a double-click): keep the
      // current view instead of clearing candidates to a false "0 matches".
      if (next.already_running) return;
      setReport(next);
      await refreshLinks();
    } catch (err) {
      setError(backendErrorText(err, t));
    } finally {
      setBusy(null);
      setProgress(null);
    }
  }, [refreshLinks, t]);

  const cancelScan = useCallback(() => {
    void remoteCancelReconcileScan().catch(() => {});
  }, []);

  const runPair: RunPair = useCallback(
    async (key, action, rescan) => {
      if (profileId === null) return;
      setBusy(key);
      setError(null);
      try {
        await action(profileId);
        if (rescan) {
          const next = await remoteReconcileScan();
          // Keep existing candidates if another scan owns the run.
          if (!next.already_running) setReport(next);
        }
      } catch (err) {
        setError(backendErrorText(err, t));
        setBusy(null);
        return;
      }
      // The action is done: the rows it touched are read again whatever
      // the counters do, and counters that cannot be read say so as a
      // read that failed, not as the action failing.
      try {
        if (rescan) {
          await refreshLinks();
        } else {
          setRowRevision((value) => value + 1);
          await readSummary();
        }
      } catch {
        setError(t("remote.reconciliation.detailsFailed"));
      } finally {
        setBusy(null);
      }
    },
    [profileId, readSummary, refreshLinks, t],
  );

  const onBulkApplying = useCallback((applying: boolean) => {
    setBusy(applying ? "bulk" : null);
  }, []);

  // A scan reads the default for the links it creates: while one is being
  // written, it and every other action wait for the write to land.
  const onPreferenceSaving = useCallback((saving: boolean) => {
    setBusy(saving ? "preference" : null);
  }, []);

  if (!visible) return null;

  return (
    <div className="settings-block">
      <div className="flex items-start gap-4">
        <Link2 size={16} className="settings-row-icon" aria-hidden="true" />
        <div className="flex-1 min-w-0 space-y-4">
          <div className="flex items-start justify-between gap-4">
            <div>
              <h3 className="text-sm font-medium text-zinc-900 dark:text-zinc-100">
                {t("remote.reconciliation.title")}
              </h3>
              <p className="text-xs settings-description">
                {t("remote.reconciliation.subtitle")}
              </p>
            </div>
            <div className="shrink-0 flex items-center gap-2">
              {activity === "scan" && (
                <button
                  type="button"
                  onClick={cancelScan}
                  className="px-3 py-1.5 text-sm rounded-lg border border-zinc-200 dark:border-zinc-700 inline-flex items-center gap-1.5"
                >
                  <X size={14} aria-hidden="true" />
                  {t("remote.reconciliation.cancel")}
                </button>
              )}
              <button
                type="button"
                onClick={() => void scan()}
                disabled={activity !== null}
                className="px-3 py-1.5 text-sm rounded-lg border border-zinc-200 dark:border-zinc-700 inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {activity === "scan" ? (
                  <Loader2
                    size={14}
                    className="animate-spin"
                    aria-hidden="true"
                  />
                ) : (
                  <RefreshCw size={14} aria-hidden="true" />
                )}
                {t("remote.reconciliation.findMatches")}
              </button>
            </div>
          </div>

          {activity === "scan" && progress && progress.total > 0 && (
            <p
              className="text-xs text-zinc-500 dark:text-zinc-400"
              role="status"
              aria-live="polite"
            >
              {t("remote.reconciliation.hashing", {
                processed: progress.processed,
                total: progress.total,
              })}
            </p>
          )}

          {report && <ReportSummary report={report} />}

          {/* A scan that verified nothing against an empty mirror reports a
              truthful "0 matches" that reads like "your files are not on the
              server". The comparison is against `remote_track`, so an unwalked
              catalogue can only ever answer zero. */}
          {report && mirrorIsEmpty && (
            <p className="text-xs text-amber-600 dark:text-amber-500">
              {t("remote.needsMirror")}
            </p>
          )}

          {report?.candidates.map((group) => (
            <CandidateEditor
              key={group.full_hash}
              group={group}
              busy={activity}
              onConfirm={(localId, remoteId) =>
                runPair(
                  `confirm:${localId}:${remoteId}`,
                  (profile) =>
                    remoteConfirmReconciliation(localId, remoteId, profile),
                  true,
                )
              }
              onReject={(localId, remoteId) =>
                runPair(
                  `reject:${localId}:${remoteId}`,
                  (profile) =>
                    remoteRejectReconciliation(localId, remoteId, profile),
                  true,
                )
              }
            />
          ))}

          {summary && summary.links === 0 && (
            <FirstLinksPreference
              locked={activity !== null}
              onSaving={onPreferenceSaving}
            />
          )}

          {summary && summary.links > 0 && (
            <>
              <LinkCounters
                summary={summary}
                groups={report?.candidates.length ?? null}
              />
              <BulkActions
                summary={summary}
                locked={busy !== "bulk" && (busy !== null || bulkRunning)}
                onApplied={refreshLinks}
                onApplying={onBulkApplying}
                onPreferenceSaving={onPreferenceSaving}
              />
              <LinkDetails
                summary={summary}
                revision={revision}
                rowRevision={rowRevision}
                busy={activity}
                runPair={runPair}
              />
            </>
          )}

          <PlaylistConversion />

          {error && (
            <p
              role="status"
              aria-live="polite"
              className="text-xs text-red-600 dark:text-red-400 break-words"
            >
              {error}
            </p>
          )}
        </div>
      </div>
    </div>
  );
}

/** The counters above the bulk actions. Each count is its own plural, so
 * the segments are joined here, like the scan's own summary. */
function LinkCounters({
  summary,
  groups,
}: {
  summary: ReconciliationSummary;
  /** Groups to decide, known only once a scan ran on this page. */
  groups: number | null;
}) {
  const { t } = useTranslation();
  const segments = [
    t("remote.reconciliation.statLinks", { count: summary.confirmed }),
  ];
  if (summary.stale > 0) {
    segments.push(
      t("remote.reconciliation.statStale", { count: summary.stale }),
    );
  }
  if (groups !== null && groups > 0) {
    segments.push(t("remote.reconciliation.statGroups", { count: groups }));
  }
  segments.push(
    t("remote.reconciliation.statFavorites", {
      count: summary.favorites_differ,
    }),
    t("remote.reconciliation.statRatings", { count: summary.ratings_differ }),
  );
  return (
    <p className="text-xs text-zinc-600 dark:text-zinc-300">
      {segments.join(" · ")}
    </p>
  );
}

/**
 * The profile's default for new links. Shown with the bulk actions, and
 * on its own before the first link exists, since it is what the first
 * *Find matches* writes.
 */
function DefaultPreferenceSelect({
  preference,
  disabled,
  onChange,
  onSaving,
}: {
  preference: ReturnType<typeof useRemotePlaybackPreference>;
  disabled: boolean;
  onChange?: () => void;
  /** Told when the write starts and once it landed (or rolled back). */
  onSaving: (saving: boolean) => void;
}) {
  const { t } = useTranslation();
  return (
    <select
      value={preference.value}
      disabled={disabled || !preference.ready}
      onChange={(event) => {
        onChange?.();
        onSaving(true);
        // `setValue` never rejects: a refused write rolls back itself.
        void preference
          .setValue(event.target.value as PlaybackPreference)
          .finally(() => onSaving(false));
      }}
      aria-label={t("remote.reconciliation.defaultPreferenceLabel")}
      title={t("remote.reconciliation.defaultPreferenceLabel")}
      className="px-2 py-1 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900"
    >
      <option value="local_first">
        {t("remote.reconciliation.localFirst")}
      </option>
      <option value="server_first">
        {t("remote.reconciliation.serverFirst")}
      </option>
    </select>
  );
}

/** Before the first link: only the default the first links will take. */
function FirstLinksPreference({
  locked,
  onSaving,
}: {
  locked: boolean;
  onSaving: (saving: boolean) => void;
}) {
  const { t } = useTranslation();
  const preference = useRemotePlaybackPreference();
  return (
    <div className="flex flex-wrap items-center justify-between gap-2">
      <span className="text-xs text-zinc-600 dark:text-zinc-300">
        {t("remote.reconciliation.defaultPreferenceLabel")}
      </span>
      <DefaultPreferenceSelect
        preference={preference}
        disabled={locked}
        onSaving={onSaving}
      />
    </div>
  );
}

/** A bulk action waiting for its confirmation, with what it would do. */
interface PendingBulk {
  action: ReconciliationBulkAction;
  label: string;
  /** With the server account it was counted against, for the write. */
  counts: ReconciliationBulkPreview;
  /** The profile the preview counted: the copy writes there or nowhere. */
  profileId: number;
}

/**
 * The actions over every confirmed link. Each one asks the backend for a
 * preview first and applies only once confirmed; the write counts again
 * inside its own transactions, so what it reports is what it did.
 */
function BulkActions({
  summary,
  locked,
  onApplied,
  onApplying,
  onPreferenceSaving,
}: {
  summary: ReconciliationSummary;
  /** Another action of the card (a scan, a row) or a copy started from
   * another opening of the card is running. */
  locked: boolean;
  onApplied: () => Promise<void>;
  /** Holds the card's other actions while a copy is being written. */
  onApplying: (applying: boolean) => void;
  /** Holds them while the default is being written. */
  onPreferenceSaving: (saving: boolean) => void;
}) {
  const { t } = useTranslation();
  const defaultPreference = useRemotePlaybackPreference();
  const profileId = useProfile().activeProfile?.id ?? null;
  const [overwriteRatings, setOverwriteRatings] = useState(false);
  const [pending, setPending] = useState<PendingBulk | null>(null);
  const [working, setWorking] = useState<"preview" | "apply" | null>(null);
  const [message, setMessage] = useState<{
    tone: "done" | "error";
    text: string;
  } | null>(null);
  // No profile known, nothing to pin the copy to: the backend would take
  // whichever is active when the write starts.
  const disabled = locked || working !== null || profileId === null;

  const ask = useCallback(
    async (action: ReconciliationBulkAction, label: string) => {
      if (profileId === null) return;
      setWorking("preview");
      setMessage(null);
      setPending(null);
      try {
        const counts = await remotePreviewReconciliationBulk(action, profileId);
        setPending({ action, label, counts, profileId });
      } catch (err) {
        setMessage({ tone: "error", text: backendErrorText(err, t) });
      } finally {
        setWorking(null);
      }
    },
    [profileId, t],
  );

  const confirm = useCallback(async () => {
    if (!pending) return;
    setWorking("apply");
    onApplying(true);
    setMessage(null);
    try {
      const outcome = await remoteApplyReconciliationBulk(
        pending.action,
        pending.profileId,
        pending.counts.binding,
      );
      setMessage({
        tone: "done",
        text: t(
          outcome.cancelled
            ? "remote.reconciliation.bulkStopped"
            : "remote.reconciliation.bulkDone",
          { count: outcome.applied.links },
        ),
      });
    } catch (err) {
      setMessage({ tone: "error", text: backendErrorText(err, t) });
    } finally {
      setPending(null);
      setWorking(null);
      onApplying(false);
      // Read again even after a failure: the batches before it committed.
      await onApplied().catch(() => {});
    }
  }, [onApplied, onApplying, pending, t]);

  const toServer = t("remote.reconciliation.conversionLocalToServer");
  const toLocal = t("remote.reconciliation.conversionServerToLocal");
  const favorites = t("remote.reconciliation.favoritesLabel");
  const ratings = t("remote.reconciliation.ratingsLabel");
  const playback = t("remote.reconciliation.playbackLabel");

  return (
    <div className="rounded-lg border border-zinc-200 dark:border-zinc-700 p-3 space-y-3">
      <div>
        <p className="text-xs font-medium text-zinc-800 dark:text-zinc-100">
          {t("remote.reconciliation.bulkTitle")}
        </p>
        <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
          {t("remote.reconciliation.bulkHint")}
        </p>
      </div>

      <BulkRow
        label={favorites}
        count={t("remote.reconciliation.statFavorites", {
          count: summary.favorites_differ,
        })}
      >
        {(
          [
            ["local_to_server", toServer],
            ["server_to_local", toLocal],
            ["merge", t("remote.reconciliation.dirMerge")],
          ] as const
        ).map(([direction, label]) => (
          <button
            key={direction}
            type="button"
            disabled={disabled}
            onClick={() =>
              void ask(
                { kind: "favorites", direction },
                `${favorites} · ${label}`,
              )
            }
            className={SMALL_BUTTON}
          >
            {label}
          </button>
        ))}
      </BulkRow>

      <BulkRow
        label={ratings}
        count={t("remote.reconciliation.statRatings", {
          count: summary.ratings_differ,
        })}
      >
        <select
          value={overwriteRatings ? "overwrite" : "fill"}
          disabled={disabled}
          onChange={(event) =>
            setOverwriteRatings(event.target.value === "overwrite")
          }
          aria-label={t("remote.reconciliation.ratingModeLabel")}
          className="px-2 py-1 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900"
        >
          <option value="fill">
            {t("remote.reconciliation.ratingFillGaps")}
          </option>
          <option value="overwrite">
            {t("remote.reconciliation.ratingOverwrite")}
          </option>
        </select>
        {(
          [
            ["local_to_server", toServer],
            ["server_to_local", toLocal],
          ] as const
        ).map(([direction, label]) => (
          <button
            key={direction}
            type="button"
            disabled={disabled}
            onClick={() =>
              void ask(
                { kind: "ratings", direction, overwrite: overwriteRatings },
                `${ratings} · ${label} · ${t(
                  overwriteRatings
                    ? "remote.reconciliation.ratingOverwrite"
                    : "remote.reconciliation.ratingFillGaps",
                )}`,
              )
            }
            className={SMALL_BUTTON}
          >
            {label}
          </button>
        ))}
      </BulkRow>

      <BulkRow
        label={playback}
        count={t("remote.reconciliation.statOverrides", {
          count: summary.preference_overrides,
        })}
      >
        <DefaultPreferenceSelect
          preference={defaultPreference}
          disabled={disabled}
          onChange={() => setPending(null)}
          onSaving={onPreferenceSaving}
        />
        {/* Only a value read from the profile goes to every link: before a
            read succeeds the select shows the default, which may not be
            what the profile holds. */}
        <button
          type="button"
          disabled={disabled || !defaultPreference.loaded}
          onClick={() =>
            defaultPreference.loaded &&
            void ask(
              { kind: "preference", preference: defaultPreference.value },
              `${playback} · ${t(
                defaultPreference.value === "server_first"
                  ? "remote.reconciliation.serverFirst"
                  : "remote.reconciliation.localFirst",
              )}`,
            )
          }
          className={SMALL_BUTTON}
        >
          {t("remote.reconciliation.applyToAll")}
        </button>
      </BulkRow>

      {working === "preview" && (
        <p className="text-xs text-zinc-500 dark:text-zinc-400 inline-flex items-center gap-1.5">
          <Loader2 size={12} className="animate-spin" aria-hidden="true" />
          {t("remote.reconciliation.bulkCounting")}
        </p>
      )}

      {pending && (
        <div
          className="rounded-md bg-zinc-50 dark:bg-zinc-800/60 p-3 space-y-2"
          role="group"
          aria-label={pending.label}
        >
          <p className="text-xs font-medium text-zinc-800 dark:text-zinc-100">
            {pending.label}
          </p>
          <BulkPreviewText
            counts={pending.counts}
            includesStale={pending.action.kind === "preference"}
          />
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              onClick={() => void confirm()}
              disabled={
                locked ||
                working !== null ||
                pending.counts.links === 0 ||
                pending.profileId !== profileId
              }
              className="px-2.5 py-1 text-xs rounded-md bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-900 inline-flex items-center gap-1 disabled:opacity-40"
            >
              {working === "apply" ? (
                <Loader2
                  size={12}
                  className="animate-spin"
                  aria-hidden="true"
                />
              ) : (
                <Check size={12} aria-hidden="true" />
              )}
              {t("remote.reconciliation.bulkConfirm")}
            </button>
            <button
              type="button"
              onClick={() => setPending(null)}
              disabled={working !== null}
              className={SMALL_BUTTON}
            >
              {t("remote.reconciliation.cancel")}
            </button>
          </div>
        </div>
      )}

      {message && (
        <p
          role="status"
          aria-live="polite"
          className={`text-xs break-words ${
            message.tone === "error"
              ? "text-red-600 dark:text-red-400"
              : "text-emerald-600 dark:text-emerald-400"
          }`}
        >
          {message.text}
        </p>
      )}
    </div>
  );
}

function BulkRow({
  label,
  count,
  children,
}: {
  label: string;
  count: string;
  children: ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
      <div className="min-w-0 w-40 shrink-0">
        <p className="text-xs text-zinc-800 dark:text-zinc-100">{label}</p>
        <p className="text-[11px] text-zinc-500 dark:text-zinc-400">{count}</p>
      </div>
      <div className="flex flex-wrap items-center gap-1.5">{children}</div>
    </div>
  );
}

/** "On the server: 12 to add · 3 to remove", one line per side that moves. */
function BulkPreviewText({
  counts,
  includesStale,
}: {
  counts: ReconciliationBulkCounts;
  /** The playback preference goes to every link, unlike the copies. */
  includesStale: boolean;
}) {
  const { t } = useTranslation();
  if (counts.links === 0) {
    return (
      <p className="text-xs text-zinc-600 dark:text-zinc-300">
        {t("remote.reconciliation.previewNothing")}
      </p>
    );
  }
  const changes = (side: ReconciliationSideCounts) =>
    [
      side.added > 0 &&
        t("remote.reconciliation.previewAdd", { count: side.added }),
      side.changed > 0 &&
        t("remote.reconciliation.previewChange", { count: side.changed }),
      side.removed > 0 &&
        t("remote.reconciliation.previewRemove", { count: side.removed }),
    ]
      .filter(Boolean)
      .join(" · ");
  const server = changes(counts.server);
  const local = changes(counts.local);
  return (
    <div className="text-xs text-zinc-600 dark:text-zinc-300 space-y-0.5">
      {server && (
        <p>{t("remote.reconciliation.previewServer", { changes: server })}</p>
      )}
      {local && (
        <p>{t("remote.reconciliation.previewLocal", { changes: local })}</p>
      )}
      {/* A preference moves no value on either side: only the links. */}
      {!server && !local && (
        <p>
          {t("remote.reconciliation.previewLinks", { count: counts.links })}
        </p>
      )}
      {includesStale && counts.links > 0 && (
        <p>{t("remote.reconciliation.previewIncludesStale")}</p>
      )}
    </div>
  );
}

/**
 * The links one at a time, folded by default: those that need a decision
 * (stale, a favourite or a rating that differs, a preference other than
 * the default), or all of them to find one by its title. Read a page at a
 * time from the backend and virtualized on the page's own scroll.
 */
function LinkDetails({
  summary,
  revision,
  rowRevision,
  busy,
  runPair,
}: {
  summary: ReconciliationSummary;
  revision: number;
  rowRevision: number;
  busy: string | null;
  runPair: RunPair;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [scope, setScope] = useState<ReconciliationLinkScope>("needs_decision");
  const [query, setQuery] = useState("");
  const [search, setSearch] = useState("");
  const [rows, setRows] = useState<ReconciliationLinkRow[]>([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(false);
  // A read that failed, shown in place of the rows: an empty list or the
  // previous search's rows would read as an answer. Cleared by the next
  // read that succeeds; until then no further page is asked.
  const [failure, setFailure] = useState<unknown>(null);
  const [attempt, setAttempt] = useState(0);
  const request = useRef(0);
  const loadingMore = useRef(false);

  // Typing asks the backend once the user pauses.
  useEffect(() => {
    const timer = window.setTimeout(() => setSearch(query.trim()), 250);
    return () => window.clearTimeout(timer);
  }, [query]);

  useEffect(() => {
    if (!open) return;
    const id = ++request.current;
    // No next page while the first one is replaced: one asked now would
    // start from the old length and append after the new first page.
    loadingMore.current = true;
    // The list dims while its first page is asked for again.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setLoading(true);
    remoteReconciliationLinkPage(scope, search, 0, DETAILS_PAGE)
      .then((page) => {
        if (id !== request.current) return;
        setRows(page.rows);
        setTotal(page.total);
        setFailure(null);
      })
      .catch((err) => {
        if (id !== request.current) return;
        console.error("[ReconciliationCard] link page failed", err);
        setRows([]);
        setTotal(0);
        setFailure(err ?? new Error("link page failed"));
      })
      .finally(() => {
        if (id === request.current) {
          loadingMore.current = false;
          setLoading(false);
        }
      });
  }, [open, scope, search, revision, attempt]);

  // After an action on one row, read again the range already loaded, page
  // by page, and swap it in at once: starting over from the first page
  // would shrink the list under the user and lose their place in it. The
  // row they acted on stays, or leaves when it no longer needs a decision.
  const loadedCount = useRef(0);
  useEffect(() => {
    loadedCount.current = rows.length;
  }, [rows.length]);
  const seenRowRevision = useRef(rowRevision);
  useEffect(() => {
    if (seenRowRevision.current === rowRevision) return;
    seenRowRevision.current = rowRevision;
    if (!open) return;
    const id = ++request.current;
    const wanted = Math.max(loadedCount.current, DETAILS_PAGE);
    loadingMore.current = true;
    void (async () => {
      const reloaded: ReconciliationLinkRow[] = [];
      let reloadedTotal = 0;
      try {
        while (reloaded.length < wanted) {
          const page = await remoteReconciliationLinkPage(
            scope,
            search,
            reloaded.length,
            Math.min(DETAILS_RELOAD_PAGE, wanted - reloaded.length),
          );
          if (id !== request.current) return;
          reloaded.push(...page.rows);
          reloadedTotal = page.total;
          if (page.rows.length === 0 || reloaded.length >= page.total) break;
        }
        setRows(reloaded);
        setTotal(reloadedTotal);
        setFailure(null);
      } catch (err) {
        if (id !== request.current) return;
        console.error("[ReconciliationCard] link reload failed", err);
        setRows([]);
        setTotal(0);
        setFailure(err ?? new Error("link reload failed"));
      } finally {
        // This read replaced any first page still on its way, so it
        // also ends that one's dimming.
        if (id === request.current) {
          loadingMore.current = false;
          setLoading(false);
        }
      }
    })();
  }, [rowRevision, open, scope, search]);

  const loadMore = useCallback(() => {
    if (
      loadingMore.current ||
      loading ||
      failure !== null ||
      rows.length >= total
    )
      return;
    loadingMore.current = true;
    const id = request.current;
    remoteReconciliationLinkPage(scope, search, rows.length, DETAILS_PAGE)
      .then((page) => {
        if (id !== request.current) return;
        setRows((previous) => [...previous, ...page.rows]);
        setTotal(page.total);
      })
      .catch((err) => {
        if (id !== request.current) return;
        console.error("[ReconciliationCard] next page failed", err);
        // The rows above are a true beginning of the list; what follows
        // waits for a read that succeeds.
        setFailure(err ?? new Error("next page failed"));
      })
      .finally(() => {
        if (id === request.current) loadingMore.current = false;
      });
  }, [failure, loading, rows.length, scope, search, total]);

  const { parentRef, virtualizer, scrollMargin } = usePageVirtualizer({
    count: open ? rows.length : 0,
    estimateSize: () => DETAILS_ROW_ESTIMATE,
    getItemKey: (index) => rows[index].local_track_id,
  });
  const items = virtualizer.getVirtualItems();
  const lastIndex = items.length > 0 ? items[items.length - 1].index : -1;
  useEffect(() => {
    if (open && lastIndex >= rows.length - 20) loadMore();
  }, [open, lastIndex, rows.length, loadMore]);

  return (
    <div className="space-y-2">
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        className="inline-flex items-center gap-1.5 text-xs font-medium text-zinc-700 dark:text-zinc-200"
      >
        <ChevronDown
          size={14}
          aria-hidden="true"
          className={open ? "" : "-rotate-90 rtl:rotate-90"}
        />
        {open
          ? t("remote.reconciliation.detailsHide")
          : t("remote.reconciliation.detailsShow", {
              n: summary.needs_decision,
            })}
      </button>

      {open && (
        <>
          <div className="flex flex-wrap items-center gap-2">
            {/* A radio group: one tab stop, on the chosen option, and the
                arrows move both the focus and the choice. */}
            <div
              role="radiogroup"
              aria-label={t("remote.reconciliation.detailsScope")}
              className="inline-flex rounded-md border border-zinc-200 dark:border-zinc-700 overflow-hidden"
              onKeyDown={(event) => {
                // Left and right follow the reading direction, as a
                // native radio group's do; up and down do not.
                const rtl = interfaceIsRtl();
                const step =
                  event.key === "ArrowDown"
                    ? 1
                    : event.key === "ArrowUp"
                      ? -1
                      : event.key === "ArrowRight"
                        ? rtl
                          ? -1
                          : 1
                        : event.key === "ArrowLeft"
                          ? rtl
                            ? 1
                            : -1
                          : 0;
                if (step === 0) return;
                event.preventDefault();
                const radios = Array.from(
                  event.currentTarget.querySelectorAll<HTMLButtonElement>(
                    '[role="radio"]',
                  ),
                );
                const at = radios.indexOf(
                  document.activeElement as HTMLButtonElement,
                );
                const next =
                  radios[(at + step + radios.length) % radios.length];
                next?.focus();
                next?.click();
              }}
            >
              {(
                [
                  [
                    "needs_decision",
                    "remote.reconciliation.detailsScopeDecision",
                  ],
                  ["all", "remote.reconciliation.detailsScopeAll"],
                ] as const
              ).map(([value, key]) => (
                <button
                  key={value}
                  type="button"
                  role="radio"
                  aria-checked={scope === value}
                  tabIndex={scope === value ? 0 : -1}
                  onClick={() => setScope(value)}
                  className={`px-2.5 py-1 text-xs ${
                    scope === value
                      ? "bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-900"
                      : "text-zinc-600 dark:text-zinc-300"
                  }`}
                >
                  {t(key)}
                </button>
              ))}
            </div>
            <label className="relative flex-1 min-w-40">
              <Search
                size={13}
                aria-hidden="true"
                className="absolute start-2 top-1/2 -translate-y-1/2 text-zinc-400"
              />
              <input
                type="search"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
                placeholder={t("remote.reconciliation.detailsSearch")}
                aria-label={t("remote.reconciliation.detailsSearch")}
                className="w-full ps-7 pe-2 py-1 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900"
              />
            </label>
            {failure === null && (
              <span className="text-[11px] text-zinc-500 dark:text-zinc-400">
                {t("remote.reconciliation.detailsCount", { count: total })}
              </span>
            )}
          </div>

          {failure !== null && (
            <div className="flex flex-wrap items-center gap-2">
              <p
                role="alert"
                className="text-xs text-red-600 dark:text-red-400 break-words"
              >
                {backendErrorText(
                  failure,
                  t,
                  t("remote.reconciliation.detailsFailed"),
                )}
              </p>
              <button
                type="button"
                disabled={loading}
                onClick={() => setAttempt((value) => value + 1)}
                className={`${SMALL_BUTTON} inline-flex items-center gap-1`}
              >
                <RefreshCw size={12} aria-hidden="true" />
                {t("remote.reconciliation.detailsRetry")}
              </button>
            </div>
          )}

          {!loading && failure === null && rows.length === 0 && (
            <p className="text-xs text-zinc-500 dark:text-zinc-400">
              {t("remote.reconciliation.detailsEmpty")}
            </p>
          )}

          <div
            ref={parentRef}
            className={loading ? "opacity-50" : ""}
            style={{
              height: `${virtualizer.getTotalSize()}px`,
              position: "relative",
            }}
          >
            {items.map((item) => {
              const link = rows[item.index];
              return (
                <div
                  key={link.local_track_id}
                  data-index={item.index}
                  ref={virtualizer.measureElement}
                  className="pb-2"
                  style={{
                    position: "absolute",
                    top: 0,
                    insetInlineStart: 0,
                    width: "100%",
                    transform: `translateY(${item.start - scrollMargin}px)`,
                  }}
                >
                  <LinkRowView
                    link={link}
                    defaultPreference={summary.default_preference}
                    busy={busy}
                    runPair={runPair}
                  />
                </div>
              );
            })}
          </div>
        </>
      )}
    </div>
  );
}

/** One link of the details list, with the only per-track actions left. */
function LinkRowView({
  link,
  defaultPreference,
  busy,
  runPair,
}: {
  link: ReconciliationLinkRow;
  defaultPreference: PlaybackPreference;
  busy: string | null;
  runPair: RunPair;
}) {
  const { t } = useTranslation();
  const favoriteDiffers =
    link.actionable && link.local_favorite !== link.remote_favorite;
  const ratingDiffers =
    link.actionable && link.local_stars !== link.remote_stars;
  const reasons = [
    favoriteDiffers && t("remote.reconciliation.reasonFavorite"),
    ratingDiffers && t("remote.reconciliation.reasonRating"),
    link.playback_preference !== defaultPreference &&
      t("remote.reconciliation.reasonPreference"),
  ].filter((reason): reason is string => Boolean(reason));
  const stale =
    link.server_side === "changed"
      ? t("remote.reconciliation.linkServerChanged")
      : link.server_side === "absent"
        ? t("remote.reconciliation.linkServerAbsent")
        : link.status !== "stale"
          ? null
          : link.actionable
            ? t("remote.reconciliation.linkLocalChanged")
            : t("remote.reconciliation.linkFileMissing");

  const copies: Array<
    ["favorite" | "rating", PlaylistConversionDirection, string]
  > = [];
  if (favoriteDiffers) {
    copies.push(
      [
        "favorite",
        "local_to_server",
        t("remote.reconciliation.copyFavoriteLocalToServer"),
      ],
      [
        "favorite",
        "server_to_local",
        t("remote.reconciliation.copyFavoriteServerToLocal"),
      ],
    );
  }
  if (ratingDiffers) {
    copies.push(
      [
        "rating",
        "local_to_server",
        t("remote.reconciliation.copyRatingLocalToServer"),
      ],
      [
        "rating",
        "server_to_local",
        t("remote.reconciliation.copyRatingServerToLocal"),
      ],
    );
  }

  return (
    <div className="flex items-start gap-3 rounded-lg border border-zinc-200 dark:border-zinc-700 px-3 py-2">
      <div className="min-w-0 flex-1">
        <p className="text-sm text-zinc-800 dark:text-zinc-100 truncate">
          {link.local_title}
        </p>
        <p className="text-xs text-zinc-500 truncate">
          {link.remote_title ?? link.remote_track_id}
        </p>
        <p className="text-[10px] text-zinc-500 mt-1">
          {t("remote.reconciliation.favoritesRatings", {
            localFav: link.local_favorite
              ? t("remote.reconciliation.yes")
              : t("remote.reconciliation.no"),
            remoteFav: link.remote_favorite
              ? t("remote.reconciliation.yes")
              : t("remote.reconciliation.no"),
            localRating: link.local_stars > 0 ? `${link.local_stars}/5` : "—/5",
            remoteRating: link.remote_stars > 0 ? link.remote_stars : "—",
          })}
        </p>
        {reasons.length > 0 && (
          <p className="text-[10px] font-medium text-amber-600 dark:text-amber-400 mt-0.5">
            {reasons.join(" · ")}
          </p>
        )}
        {stale && (
          <p className="text-[10px] text-amber-600 dark:text-amber-400 mt-0.5">
            {stale}
          </p>
        )}
        {copies.length > 0 && (
          <div className="flex flex-wrap gap-1 mt-1.5">
            {copies.map(([kind, direction, label]) => (
              <button
                key={`${kind}:${direction}`}
                type="button"
                disabled={busy !== null}
                onClick={() =>
                  void runPair(
                    `copy:${kind}:${direction}:${link.local_track_id}`,
                    (profile) =>
                      kind === "favorite"
                        ? remoteCopyReconciliationFavorite(
                            link.local_track_id,
                            direction,
                            profile,
                          )
                        : remoteCopyReconciliationRating(
                            link.local_track_id,
                            direction,
                            profile,
                          ),
                    false,
                  )
                }
                className="px-2 py-1 text-[10px] rounded border border-zinc-200 dark:border-zinc-700 disabled:opacity-40"
              >
                {label}
              </button>
            ))}
          </div>
        )}
      </div>
      <select
        value={link.playback_preference}
        disabled={busy !== null}
        onChange={(event) => {
          const preference = event.target.value as PlaybackPreference;
          void runPair(
            `preference:${link.local_track_id}`,
            (profile) =>
              remoteSetReconciliationPreference(
                link.local_track_id,
                preference,
                profile,
              ),
            false,
          );
        }}
        aria-label={t("remote.reconciliation.playbackPreference", {
          title: link.local_title,
        })}
        className="px-2 py-1 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900"
      >
        <option value="local_first">
          {t("remote.reconciliation.localFirst")}
        </option>
        <option value="server_first">
          {t("remote.reconciliation.serverFirst")}
        </option>
      </select>
      <button
        type="button"
        onClick={() =>
          void runPair(
            `unlink:${link.local_track_id}`,
            (profile) =>
              remoteRemoveReconciliationLink(link.local_track_id, profile),
            false,
          )
        }
        disabled={busy !== null}
        aria-label={t("remote.reconciliation.unlink", {
          title: link.local_title,
        })}
        className="p-1.5 rounded-md text-zinc-500 hover:text-red-600 hover:bg-red-50 dark:hover:bg-red-950/30 disabled:opacity-50"
      >
        <Unlink size={14} aria-hidden="true" />
      </button>
    </div>
  );
}

/** The tracks a playlist's preview has something to say about, driven by the
 *  page's scroller: a playlist has no natural bound. */
function NamedTracks({ items }: { items: PlaylistConversionPreview["items"] }) {
  const { t } = useTranslation();
  const { parentRef, virtualizer, scrollMargin } = usePageVirtualizer({
    count: items.length,
    estimateSize: () => NAMED_ROW_ESTIMATE,
    getItemKey: (index) => items[index].position,
  });
  return (
    <div
      ref={parentRef}
      style={{
        height: `${virtualizer.getTotalSize()}px`,
        position: "relative",
      }}
    >
      {virtualizer.getVirtualItems().map((row) => {
        const item = items[row.index];
        return (
          <div
            key={row.key}
            data-index={row.index}
            ref={virtualizer.measureElement}
            className="text-[11px] pb-1.5"
            style={{
              position: "absolute",
              top: 0,
              insetInlineStart: 0,
              width: "100%",
              transform: `translateY(${row.start - scrollMargin}px)`,
            }}
          >
            <p className="truncate text-zinc-800 dark:text-zinc-100">
              {item.title}
            </p>
            <p
              className={
                COPIED_ANYWAY.has(item.status)
                  ? "text-zinc-500 dark:text-zinc-400"
                  : "text-amber-600 dark:text-amber-400"
              }
            >
              {t(
                REMOTE_ITEM_STATUS_KEYS[item.status] ??
                  "remote.reconciliation.itemStatusUnlinkedOrAmbiguous",
              )}
            </p>
          </div>
        );
      })}
    </div>
  );
}

function PlaylistConversion() {
  const { t } = useTranslation();
  const [direction, setDirection] =
    useState<PlaylistConversionDirection>("local_to_server");
  const [localPlaylists, setLocalPlaylists] = useState<Playlist[]>([]);
  const [remotePlaylists, setRemotePlaylists] = useState<
    RemotePlaylistSummary[]
  >([]);
  const [sourceId, setSourceId] = useState("");
  const [preview, setPreview] = useState<PlaylistConversionPreview | null>(
    null,
  );
  // The order a local playlist was previewed in, the one its page shows it
  // in. Kept with the preview: what is confirmed is what was announced, even
  // if the sort changes in between.
  const [previewSort, setPreviewSort] = useState<PlaylistSortMode | null>(null);
  // The profile the preview was read on, which the conversion names.
  const [previewProfileId, setPreviewProfileId] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [success, setSuccess] = useState<string | null>(null);
  const profileId = useProfile().activeProfile?.id ?? null;

  const loadPlaylists = useCallback(async (isCancelled?: () => boolean) => {
    const [local, remote] = await Promise.all([
      listPlaylists(),
      remoteListPlaylists(),
    ]);
    if (isCancelled?.()) return;
    setLocalPlaylists(local.filter((playlist) => playlist.is_smart === 0));
    setRemotePlaylists(remote);
  }, []);

  useEffect(() => {
    let cancelled = false;
    const reload = () =>
      void Promise.resolve()
        .then(() => loadPlaylists(() => cancelled))
        .catch((err) => {
          if (!cancelled) setError(String(err));
        });
    reload();
    // A preview names the tracks each entry would link to, resolved against
    // the mirror at the moment it was built. A walk, a sign-out or an emptied
    // mirror all raise this event and all change those answers, so the
    // preview is dropped rather than left to be confirmed against a
    // catalogue it no longer describes.
    const onRemoteChanged = () => {
      if (cancelled) return;
      setPreview(null);
      setSuccess(null);
      reload();
    };
    window.addEventListener("waveflow:remote-changed", onRemoteChanged);
    return () => {
      cancelled = true;
      window.removeEventListener("waveflow:remote-changed", onRemoteChanged);
    };
  }, [loadPlaylists]);

  const sources =
    direction === "local_to_server" ? localPlaylists : remotePlaylists;
  const selectedSourceId = sources.some(
    (playlist) => String(playlist.id) === sourceId,
  )
    ? sourceId
    : sources[0]
      ? String(sources[0].id)
      : "";

  const inspect = useCallback(async () => {
    if (!selectedSourceId || profileId === null) return;
    setBusy(true);
    setError(null);
    setSuccess(null);
    try {
      const sort =
        direction === "local_to_server"
          ? await readPlaylistSortMode(Number(selectedSourceId))
          : null;
      setPreview(
        await inShownOrder(
          Number(selectedSourceId),
          sort ?? "custom",
          (order) =>
            remotePreviewPlaylistConversion(direction, selectedSourceId, order),
        ),
      );
      setPreviewSort(sort);
      setPreviewProfileId(profileId);
    } catch (err) {
      setError(backendErrorText(err, t));
    } finally {
      setBusy(false);
    }
  }, [direction, profileId, selectedSourceId, t]);

  const convert = useCallback(async () => {
    if (!selectedSourceId || !preview?.can_convert || previewProfileId === null)
      return;
    setBusy(true);
    setError(null);
    setSuccess(null);
    try {
      const result = await remoteConvertPlaylist(
        direction,
        selectedSourceId,
        previewProfileId,
        previewSort === null || previewSort === "custom"
          ? null
          : preview.items.flatMap((item) => item.local_track_id ?? []),
        preview.fingerprint,
      );
      // Before the message, which this clears: the sidebar has a playlist more.
      notifyRemoteChanged();
      if (result.push === "refused" || result.push === "partial") {
        setError(t(`serverPlaylist.${result.push}`));
      } else if (result.push === "waiting") {
        setSuccess(t("serverPlaylist.waiting"));
      } else {
        setSuccess(
          t(
            direction === "local_to_server"
              ? "remote.reconciliation.conversionSuccessServer"
              : "remote.reconciliation.conversionSuccessLocal",
            { count: result.converted_tracks },
          ),
        );
      }
      setPreview(null);
      await loadPlaylists();
    } catch (err) {
      // The preview no longer describes the playlist: it is to be asked again.
      if (isPlaylistChanged(err) || isPlaylistPreviewChanged(err))
        setPreview(null);
      setError(backendErrorText(err, t));
    } finally {
      setBusy(false);
    }
  }, [
    direction,
    loadPlaylists,
    preview,
    previewProfileId,
    previewSort,
    selectedSourceId,
    t,
  ]);

  // What the preview has something to say about, what blocks the copy first.
  const unconfirmed =
    preview?.items.filter((item) => item.status !== "confirmed") ?? [];
  const named = [
    ...unconfirmed.filter((item) => !COPIED_ANYWAY.has(item.status)),
    ...unconfirmed.filter((item) => COPIED_ANYWAY.has(item.status)),
  ];

  return (
    <div className="border-t border-zinc-200 dark:border-zinc-800 pt-4 space-y-3">
      <div className="flex items-center gap-2">
        <ArrowLeftRight
          size={15}
          className="text-zinc-400"
          aria-hidden="true"
        />
        <div>
          <p className="text-xs font-medium text-zinc-800 dark:text-zinc-100">
            {t("remote.reconciliation.conversionTitle")}
          </p>
          <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
            {t("remote.reconciliation.conversionSubtitle")}
          </p>
        </div>
      </div>

      <div className="grid grid-cols-1 xl:grid-cols-[180px_minmax(0,1fr)_auto] gap-2">
        <select
          value={direction}
          onChange={(event) => {
            setDirection(event.target.value as PlaylistConversionDirection);
            setSourceId("");
            setPreview(null);
            setSuccess(null);
          }}
          disabled={busy}
          aria-label={t("remote.reconciliation.conversionDirection")}
          className="px-2 py-1.5 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900"
        >
          <option value="local_to_server">
            {t("remote.reconciliation.conversionLocalToServer")}
          </option>
          <option value="server_to_local">
            {t("remote.reconciliation.conversionServerToLocal")}
          </option>
        </select>
        <select
          value={selectedSourceId}
          onChange={(event) => {
            setSourceId(event.target.value);
            setPreview(null);
            setSuccess(null);
          }}
          disabled={busy || sources.length === 0}
          aria-label={t("remote.reconciliation.conversionSource")}
          className="min-w-0 px-2 py-1.5 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900"
        >
          {sources.length === 0 && (
            <option value="">
              {t("remote.reconciliation.conversionNoPlaylists")}
            </option>
          )}
          {sources.map((playlist) => (
            <option key={playlist.id} value={String(playlist.id)}>
              {t("remote.reconciliation.conversionSourceOption", {
                name: playlist.name,
                count: playlist.track_count,
              })}
            </option>
          ))}
        </select>
        <button
          type="button"
          onClick={() => void inspect()}
          disabled={busy || !selectedSourceId}
          className="px-3 py-1.5 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 disabled:opacity-50"
        >
          {t("remote.reconciliation.conversionPreview")}
        </button>
      </div>

      {preview && (
        <div className="rounded-lg border border-zinc-200 dark:border-zinc-700 p-3 space-y-3">
          <p className="text-xs text-zinc-600 dark:text-zinc-300">
            {t("remote.reconciliation.conversionPreviewSummary", {
              count: preview.total_tracks,
              name: preview.source_name,
              convertible: preview.convertible_tracks,
              total: preview.total_tracks,
            })}
            {preview.blocked_tracks > 0
              ? t("remote.reconciliation.conversionBlocked", {
                  count: preview.blocked_tracks,
                })
              : ""}
          </p>
          {previewSort !== null && (
            <p className="text-xs text-zinc-600 dark:text-zinc-300">
              {t("playlistView.order", {
                order: playlistSortLabel(previewSort, t),
              })}
            </p>
          )}
          {preview.blocked_tracks > 0 && (
            <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
              {t(
                direction === "local_to_server"
                  ? "remote.reconciliation.conversionBlockedHint"
                  : "remote.reconciliation.conversionBlockedHintLocal",
              )}
            </p>
          )}
          <button
            type="button"
            onClick={() => void convert()}
            disabled={busy || !preview.can_convert}
            className="px-3 py-1.5 text-xs rounded-md bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-900 disabled:opacity-40"
          >
            {t("remote.reconciliation.conversionConfirm")}
          </button>
          {/* Below the button: it can run to thousands of rows. */}
          {named.length > 0 && <NamedTracks items={named} />}
        </div>
      )}

      {success && (
        <p
          role="status"
          aria-live="polite"
          className="text-xs text-emerald-600 dark:text-emerald-400"
        >
          {success}
        </p>
      )}
      {error && (
        <p
          role="status"
          aria-live="polite"
          className="text-xs text-red-600 dark:text-red-400"
        >
          {error}
        </p>
      )}
    </div>
  );
}

function ReportSummary({ report }: { report: ReconciliationReport }) {
  const { t } = useTranslation();
  if (report.cancelled) {
    return (
      <p className="text-xs text-zinc-500 dark:text-zinc-400">
        {t("remote.reconciliation.cancelledSummary")}
      </p>
    );
  }
  // Three independent counts can't share one plural form, so each segment is
  // its own key and they're joined here.
  return (
    <p className="text-xs text-zinc-500 dark:text-zinc-400">
      {[
        t("remote.reconciliation.summaryVerified", {
          count: report.hashed_local_tracks,
        }),
        t("remote.reconciliation.summaryLinked", { count: report.auto_linked }),
        t("remote.reconciliation.summaryGroups", {
          count: report.candidates.length,
        }),
      ].join(" · ")}
      {report.stale_links > 0
        ? t("remote.reconciliation.summaryStale", { count: report.stale_links })
        : ""}
      {report.unreadable_local_tracks > 0
        ? t("remote.reconciliation.summaryUnreadable", {
            count: report.unreadable_local_tracks,
          })
        : ""}
    </p>
  );
}

function CandidateEditor({
  group,
  busy,
  onConfirm,
  onReject,
}: {
  group: MatchCandidateGroup;
  busy: string | null;
  onConfirm: (localId: number, remoteId: string) => Promise<void>;
  onReject: (localId: number, remoteId: string) => Promise<void>;
}) {
  const { t } = useTranslation();
  const [localId, setLocalId] = useState(group.local_tracks[0]?.track_id ?? 0);
  const [remoteId, setRemoteId] = useState(
    group.remote_tracks[0]?.track_id ?? "",
  );

  // A rescan hands a fresh `group` under the same `full_hash` key, so this
  // instance (and its selection state) is reused — a stored id can now point
  // at a track the rescan removed. Derive the effective ids from the current
  // group, falling back to the first entry, so the selects and the
  // confirm/reject handlers only ever act on ids still present.
  const effectiveLocalId = group.local_tracks.some(
    (t) => t.track_id === localId,
  )
    ? localId
    : (group.local_tracks[0]?.track_id ?? 0);
  const effectiveRemoteId = group.remote_tracks.some(
    (t) => t.track_id === remoteId,
  )
    ? remoteId
    : (group.remote_tracks[0]?.track_id ?? "");

  return (
    <div className="rounded-lg border border-amber-200 dark:border-amber-900/60 bg-amber-50/40 dark:bg-amber-950/10 p-3 space-y-2">
      <p className="text-xs font-medium text-amber-800 dark:text-amber-300">
        {t("remote.reconciliation.candidateHeading")}
      </p>
      <div className="grid grid-cols-1 xl:grid-cols-2 gap-2">
        <select
          value={effectiveLocalId}
          onChange={(event) => setLocalId(Number(event.target.value))}
          disabled={busy !== null}
          aria-label={t("remote.reconciliation.candidateLocalTrack")}
          className="min-w-0 px-2 py-1.5 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900"
        >
          {group.local_tracks.map((track) => (
            <option key={track.track_id} value={track.track_id}>
              {t("remote.reconciliation.candidateLocalOption", {
                title: track.title,
                path: track.file_path,
              })}
            </option>
          ))}
        </select>
        <select
          value={effectiveRemoteId}
          onChange={(event) => setRemoteId(event.target.value)}
          disabled={busy !== null}
          aria-label={t("remote.reconciliation.candidateServerTrack")}
          className="min-w-0 px-2 py-1.5 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900"
        >
          {group.remote_tracks.map((track) => (
            <option key={track.track_id} value={track.track_id}>
              {track.artist
                ? t("remote.reconciliation.candidateServerOptionArtist", {
                    title: track.title,
                    artist: track.artist,
                  })
                : t("remote.reconciliation.candidateServerOption", {
                    title: track.title,
                  })}
            </option>
          ))}
        </select>
      </div>
      <div className="flex gap-2">
        <button
          type="button"
          onClick={() => void onConfirm(effectiveLocalId, effectiveRemoteId)}
          disabled={busy !== null || !effectiveRemoteId}
          className="px-2.5 py-1 text-xs rounded-md bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-900 inline-flex items-center gap-1 disabled:opacity-50"
        >
          <Check size={12} aria-hidden="true" />{" "}
          {t("remote.reconciliation.candidateConfirmPair")}
        </button>
        <button
          type="button"
          onClick={() => void onReject(effectiveLocalId, effectiveRemoteId)}
          disabled={busy !== null || !effectiveRemoteId}
          className="px-2.5 py-1 text-xs rounded-md border border-zinc-200 dark:border-zinc-700 inline-flex items-center gap-1 disabled:opacity-50"
        >
          <X size={12} aria-hidden="true" />{" "}
          {t("remote.reconciliation.candidateRejectPair")}
        </button>
      </div>
    </div>
  );
}
