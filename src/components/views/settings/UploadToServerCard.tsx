import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useTranslation } from "react-i18next";
import { useProfile } from "../../../hooks/useProfile";
import { listen } from "@tauri-apps/api/event";
import { AlertTriangle, Loader2, Search, Upload, X } from "lucide-react";
import {
  remoteCancelUpload,
  remoteGetStatus,
  remoteUploadLibraries,
  remoteUploadSurvey,
  remoteUploadTracks,
  type UploadLibrary,
  type UploadOutcome,
  type UploadPlan,
  type UploadProgress,
  type UploadSurveyProgress,
} from "../../../lib/tauri/remoteServer";
import { backendErrorText } from "../../../lib/backendError";
import { notifyRemoteChanged } from "../../../hooks/useRemoteSource";
import { useKeptState, type KeptMemory } from "../../../hooks/useKeptSetting";

const VISIBLE: KeptMemory<boolean> = {
  name: "upload visible",
  scope: "profile",
  initial: false,
};
const LIBRARIES: KeptMemory<UploadLibrary[]> = {
  name: "upload libraries",
  scope: "profile",
  initial: [],
};

/** How the last upload ended: its outcome, or the error that cut it. */
interface LastUpload {
  /** The library it was for, by id: another account's is not on screen. */
  libraryId: string;
  libraryName: string;
  outcome: UploadOutcome | null;
  error: unknown;
}

/**
 * Kept until the next upload or a profile switch, a survey and a visit to
 * another page included: a library that takes no uploads refuses the next one
 * too, and a survey that wiped the reason left "34 missing" on screen with
 * nothing to say why they still were.
 */
const LAST_UPLOAD: KeptMemory<LastUpload | null> = {
  name: "last upload",
  scope: "profile",
  initial: null,
};

/**
 * Settings → sending the server what it does not have.
 *
 * The other half of the balance: the library can already pull from the server,
 * and without this the two collections drift apart by design.
 *
 * Two steps rather than one button, because they cost different things. The
 * survey reads every unlinked file to compute a whole-file digest — the price
 * of an identity the server can recognise, paid once and cached — and it is
 * also where most of the work disappears: a digest the mirrored catalogue
 * already knows is a track the server has, linked offline without a single
 * request. Only what is left is offered.
 *
 * Hides itself when `sync_v2` is absent, like every other remote surface.
 */
export function UploadToServerCard() {
  const { t } = useTranslation();
  const [visible, setVisible] = useKeptState(VISIBLE);
  const [libraries, setLibraries] = useKeptState(LIBRARIES);
  const [picked, setPicked] = useState<string | null>(
    libraries[0]?.library_id ?? null,
  );
  // The libraries come from the last read asked for: those shown meanwhile
  // can be another server's, if the profile signed in to it since, and
  // nothing is sent on them.
  const [listed, setListed] = useState(false);
  const readSeqRef = useRef(0);
  const [plan, setPlan] = useState<UploadPlan | null>(null);
  const [last, setLast, askLast] = useKeptState(LAST_UPLOAD);
  const [surveyProgress, setSurveyProgress] =
    useState<UploadSurveyProgress | null>(null);
  const [uploadProgress, setUploadProgress] = useState<UploadProgress | null>(
    null,
  );
  const [busy, setBusy] = useState<null | "survey" | "upload">(null);
  const [error, setError] = useState<string | null>(null);
  const mountedRef = useRef(false);
  const { activeProfile } = useProfile();
  const activeProfileId = activeProfile?.id ?? null;
  // Which profile a result belongs to. `mountedRef` cannot answer that: a
  // profile switch leaves this card mounted, so a survey or an upload started
  // under the previous profile resolves with the flag still true and paints
  // its result over the reset. That matters beyond a stale figure — the plan
  // carries local rowids, and rowids are per-profile, so a plan restored after
  // the switch would offer the *new* profile's tracks by the *old* one's
  // numbers.
  const generationRef = useRef(0);

  /// Read the server libraries the mirror knows about, and keep the current
  /// pick when it is still one of them — a re-read triggered by a mirror walk
  /// must not silently move an upload's destination under the user.
  ///
  /// Takes the caller's `current()` rather than closing over one, so the same
  /// guard covers the mount read and every later refresh.
  const loadDestinations = useCallback(
    async (current: () => boolean) => {
      if (!current()) return;
      const seq = ++readSeqRef.current;
      // A newer read has the say, whichever answers first.
      const latest = () => current() && readSeqRef.current === seq;
      setListed(false);
      try {
        const status = await remoteGetStatus();
        if (!latest()) return;
        const nextVisible = status.signed_in && status.bootstrapped;
        setVisible(nextVisible);
        if (!nextVisible) return;
        const list = await remoteUploadLibraries();
        if (!latest()) return;
        setLibraries(list);
        setListed(true);
        setPicked((previous) =>
          previous && list.some((library) => library.library_id === previous)
            ? previous
            : (list[0]?.library_id ?? null),
        );
      } catch {
        if (latest()) setVisible(false);
      }
    },
    [setVisible, setLibraries],
  );

  // A profile switch that ends on this same profile changes the function:
  // read again, and only that. A pass that is running stays on the card,
  // where the reset below would drop its bar and its result.
  const loadRef = useRef(loadDestinations);
  useEffect(() => {
    if (loadRef.current === loadDestinations) return;
    loadRef.current = loadDestinations;
    const generation = generationRef.current;
    void loadDestinations(
      () => mountedRef.current && generationRef.current === generation,
    );
  }, [loadDestinations]);

  // Subscribe before the first read, for the reason the mirror card gives: an
  // event emitted while `listen()` is still resolving is lost for good.
  //
  // Keyed on the active profile, not mounted once. A profile switch does not
  // remount this tree — it swaps a value in the context — so a card that read
  // its destinations at mount would keep offering the *previous* profile's
  // server libraries, while the backend resolves the pool afresh on every
  // call. Uploading writes to somebody's server; it is the last place to act
  // on a stale picture.
  useEffect(() => {
    mountedRef.current = true;
    generationRef.current += 1;
    const generation = generationRef.current;
    // True only while this profile is still the one on screen. Every write
    // below goes through it, including the ones inside the listeners: a pass
    // still running for the outgoing profile keeps emitting, and its bar must
    // not move under the incoming one.
    const current = () =>
      mountedRef.current && generationRef.current === generation;
    const offs: (() => void)[] = [];
    // A listener whose `listen()` resolves after the cleanup has run would
    // never be removed by it: the array it would be pushed onto has already
    // been walked. So each one is either detached immediately or registered
    // for the cleanup to find, decided after the await rather than before it.
    //
    // Through `current()` rather than `mountedRef`, because a profile switch
    // sets that flag back to true from the incoming effect: a `listen()` from
    // the outgoing one, resolving a moment later, would find it true and push
    // onto an array nobody will read again. The generation is what tells the
    // two apart.
    const keep = (off: () => void) => {
      if (current()) offs.push(off);
      else off();
    };
    // Nothing from the outgoing profile may paint: reset first, then read.
    // Synchronous on purpose — deferring it would let one paint show the
    // previous profile's destinations, which is the whole failure this guards
    // against. Same exception the other profile-scoped surfaces take. The
    // libraries themselves are kept per profile.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setPicked(null);
    setListed(false);
    setPlan(null);
    // Including the busy flag: the in-flight call's `finally` now belongs to
    // the previous generation and will decline to clear it, which would leave
    // the card disabled for good.
    setBusy(null);
    setSurveyProgress(null);
    setUploadProgress(null);
    void (async () => {
      try {
        keep(
          await listen<UploadSurveyProgress>(
            "remote:upload-survey",
            (event) => {
              if (current()) setSurveyProgress(event.payload);
            },
          ),
        );
        keep(
          await listen<UploadProgress>("remote:upload-progress", (event) => {
            if (current()) setUploadProgress(event.payload);
          }),
        );
      } catch {
        // Progress is decoration; the card works without it.
      }
      await loadRef.current(current);
    })();
    // The destinations come from the mirror (`remote_library`), not from a
    // server call, so they only exist once the catalogue has been walked.
    // Read once at mount, this card sat on an empty list for the whole
    // session: the picker was blank and the upload button stayed disabled
    // even after a walk had just supplied what it was missing. The mirror
    // announces itself on `waveflow:remote-changed`; re-read on it.
    const onRemoteChanged = () => {
      void loadRef.current(current);
    };
    window.addEventListener("waveflow:remote-changed", onRemoteChanged);
    return () => {
      mountedRef.current = false;
      window.removeEventListener("waveflow:remote-changed", onRemoteChanged);
      for (const off of offs) off();
    };
  }, [activeProfileId]);

  const survey = useCallback(async () => {
    const generation = generationRef.current;
    const current = () =>
      mountedRef.current && generationRef.current === generation;
    setBusy("survey");
    setError(null);
    setSurveyProgress(null);
    try {
      const next = await remoteUploadSurvey();
      if (current()) setPlan(next);
    } catch (err) {
      if (current()) setError(backendErrorText(err, t));
    } finally {
      if (current()) {
        setBusy(null);
        setSurveyProgress(null);
      }
    }
  }, [t]);

  const upload = useCallback(async () => {
    if (!picked || !plan || plan.candidates.length === 0) return;
    const generation = generationRef.current;
    const current = () =>
      mountedRef.current && generationRef.current === generation;
    const target = {
      libraryId: picked,
      libraryName:
        libraries.find((library) => library.library_id === picked)?.name ?? "",
    };
    setBusy("upload");
    setError(null);
    setLast(null);
    // Kept whether or not the page is still open when the upload ends, but
    // not across a switch to another profile, even one that came back.
    const answered = askLast();
    setUploadProgress(null);
    try {
      const outcome = await remoteUploadTracks(
        picked,
        plan.candidates.map((candidate) => candidate.track_id),
      );
      answered({ ...target, outcome, error: null });
      // The copy of the catalogue lists what was sent: what was read from it
      // before (a playlist's preview) is out of date.
      notifyRemoteChanged();
      if (current()) {
        // Whatever was sent is linked now, so the plan on screen describes a
        // library that no longer exists. Re-surveying is cheap after the
        // first pass — the digests are cached — but it is the user's call.
        setPlan(null);
      }
    } catch (err) {
      answered({ ...target, outcome: null, error: err });
    } finally {
      if (current()) {
        setBusy(null);
        setUploadProgress(null);
      }
    }
  }, [picked, plan, libraries, setLast, askLast]);

  const cancel = useCallback(() => {
    void remoteCancelUpload().catch(() => {});
  }, []);

  if (!visible) return null;

  const running = busy !== null;
  // Only once something really goes: a sweep the server refuses, or one still
  // waiting for its first answer, has no bar to show.
  const moving =
    uploadProgress !== null &&
    (uploadProgress.uploaded > 0 || uploadProgress.sending !== null);
  const pct = moving ? uploadPercent(uploadProgress) : 0;
  const shown =
    last && libraries.some((library) => library.library_id === last.libraryId)
      ? last
      : null;

  return (
    <div className="settings-block">
      <div className="flex items-start space-x-4">
        <Upload size={16} className="settings-row-icon" aria-hidden="true" />
        <div className="flex-1 min-w-0 space-y-4">
          <div className="flex items-start justify-between gap-4">
            <div>
              <h3 className="text-sm font-medium text-zinc-900 dark:text-zinc-100">
                {t("remote.upload.title")}
              </h3>
              <p className="text-xs settings-description">
                {t("remote.upload.subtitle")}
              </p>
            </div>
            <div className="shrink-0 flex items-center gap-2">
              {running && (
                <button
                  type="button"
                  onClick={cancel}
                  className="px-3 py-1.5 text-sm rounded-lg border border-zinc-200 dark:border-zinc-700 inline-flex items-center gap-1.5"
                >
                  <X size={14} aria-hidden="true" />
                  {t("remote.upload.cancel")}
                </button>
              )}
              <button
                type="button"
                onClick={() => void survey()}
                disabled={running}
                className="px-3 py-1.5 text-sm rounded-lg border border-zinc-200 dark:border-zinc-700 inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {busy === "survey" ? (
                  <Loader2
                    size={14}
                    className="animate-spin"
                    aria-hidden="true"
                  />
                ) : (
                  <Search size={14} aria-hidden="true" />
                )}
                {t("remote.upload.survey")}
              </button>
            </div>
          </div>

          {/* A running count, and here it can be a real one: the number of
              unlinked tracks is known before the first file is read. */}
          {surveyProgress && (
            <p className="text-xs text-zinc-500 dark:text-zinc-400">
              {t("remote.upload.surveying", {
                done: surveyProgress.processed,
                total: surveyProgress.total,
              })}
            </p>
          )}

          {plan && (
            <div className="space-y-3">
              <dl className="grid grid-cols-2 sm:grid-cols-5 gap-3 text-sm">
                <div>
                  <dt className="text-xs text-zinc-500 dark:text-zinc-400">
                    {t("remote.upload.statMissing")}
                  </dt>
                  <dd className="tabular-nums text-zinc-900 dark:text-zinc-100">
                    {plan.candidates.length}
                  </dd>
                </div>
                <div>
                  <dt className="text-xs text-zinc-500 dark:text-zinc-400">
                    {t("remote.upload.statLinked")}
                  </dt>
                  <dd className="tabular-nums text-zinc-900 dark:text-zinc-100">
                    {plan.linked_offline}
                  </dd>
                </div>
                <div>
                  <dt className="text-xs text-zinc-500 dark:text-zinc-400">
                    {t("remote.upload.statDuplicates")}
                  </dt>
                  <dd className="tabular-nums text-zinc-900 dark:text-zinc-100">
                    {plan.duplicates}
                  </dd>
                </div>
                <div>
                  <dt className="text-xs text-zinc-500 dark:text-zinc-400">
                    {t("remote.upload.statUnsupported")}
                  </dt>
                  <dd className="tabular-nums text-zinc-900 dark:text-zinc-100">
                    {plan.unsupported}
                  </dd>
                </div>
                <div>
                  <dt className="text-xs text-zinc-500 dark:text-zinc-400">
                    {t("remote.upload.statUnreadable")}
                  </dt>
                  <dd className="tabular-nums text-zinc-900 dark:text-zinc-100">
                    {plan.unreadable}
                  </dd>
                </div>
              </dl>

              {/* No destination to offer means the mirror has not been walked
                  — the list comes from `remote_library`, not from the server.
                  Say so: the picker was simply empty and the button disabled,
                  with nothing tying either back to the card above. */}
              {plan.candidates.length > 0 && libraries.length === 0 && (
                <p className="text-xs text-amber-600 dark:text-amber-500">
                  {t("remote.needsMirror")}
                </p>
              )}

              {plan.candidates.length > 0 && libraries.length > 0 && (
                <div className="flex items-center gap-2 flex-wrap">
                  <label
                    htmlFor="remote-upload-library"
                    className="text-xs text-zinc-500 dark:text-zinc-400"
                  >
                    {t("remote.upload.destination")}
                  </label>
                  <select
                    id="remote-upload-library"
                    value={picked ?? ""}
                    disabled={running || !listed}
                    onChange={(event) => setPicked(event.target.value)}
                    className="px-2 py-1.5 text-sm rounded-lg border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900 text-zinc-900 dark:text-zinc-100 disabled:opacity-50"
                  >
                    {libraries.map((library) => (
                      <option
                        key={library.library_id}
                        value={library.library_id}
                      >
                        {library.name}
                      </option>
                    ))}
                  </select>
                  <button
                    type="button"
                    onClick={() => void upload()}
                    disabled={running || !listed || !picked}
                    className="px-3 py-1.5 text-sm rounded-lg border border-zinc-200 dark:border-zinc-700 inline-flex items-center gap-1.5 disabled:opacity-50"
                  >
                    {busy === "upload" ? (
                      <Loader2
                        size={14}
                        className="animate-spin"
                        aria-hidden="true"
                      />
                    ) : (
                      <Upload size={14} aria-hidden="true" />
                    )}
                    {t("remote.upload.send", { count: plan.candidates.length })}
                  </button>
                </div>
              )}
            </div>
          )}

          {busy === "upload" && (
            <div className="space-y-1.5" role="status">
              <p className="text-xs text-zinc-500 dark:text-zinc-400 tabular-nums">
                {moving
                  ? t("remote.upload.sending", {
                      done: uploadProgress.uploaded,
                      total: uploadProgress.tracks - uploadProgress.present,
                    })
                  : t("remote.upload.asking")}
                {uploadProgress !== null &&
                  uploadProgress.refused > 0 &&
                  ` · ${t("remote.upload.notSent", {
                    count: uploadProgress.refused,
                  })}`}
              </p>
              {moving && (
                <div className="h-1.5 rounded-full bg-zinc-200 dark:bg-zinc-700 overflow-hidden">
                  <div
                    className="h-full bg-emerald-500 transition-[width]"
                    style={{ width: `${pct}%` }}
                  />
                </div>
              )}
            </div>
          )}

          {shown && busy !== "upload" && <LastUploadReport last={shown} />}

          {error && (
            <p className="text-xs text-red-600 dark:text-red-400">{error}</p>
          )}
        </div>
      </div>
    </div>
  );
}

/** How far an upload is, over the tracks it has to send: a track the server
 *  turned out to have is not one of them. A refused one never counts. */
function uploadPercent(progress: UploadProgress): number {
  const { sending } = progress;
  const tracks = progress.tracks - progress.present;
  if (tracks === 0) return 0;
  const partial =
    sending && sending.total > 0 ? sending.sent / sending.total : 0;
  const done = progress.uploaded + partial;
  return Math.min(100, Math.round((done / tracks) * 100));
}

/** How the last upload ended, and what to do about it when it was refused. */
function LastUploadReport({ last }: { last: LastUpload }) {
  const { t } = useTranslation();
  const { outcome } = last;
  if (!outcome) {
    return (
      <Notice title={t("remote.upload.interrupted")}>
        <p>{backendErrorText(last.error, t)}</p>
      </Notice>
    );
  }
  const reasons = new Map<string, number>();
  for (const { reason } of outcome.skipped) {
    reasons.set(reason, (reasons.get(reason) ?? 0) + 1);
  }
  const present = reasons.get("present") ?? 0;
  const closed = reasons.has("library_closed");
  const notSent = outcome.skipped.length - present + outcome.unasked;
  const lines = (
    <>
      {[...reasons.entries()]
        // The closed library is one answer for all that was left, said in
        // full below rather than counted as one track's.
        .filter(([reason]) => reason !== "library_closed")
        .map(([reason, count]) => (
          <p key={reason}>{t(`remote.upload.refusal.${reason}`, { count })}</p>
        ))}
      {closed && (
        <>
          <p>
            {t("remote.upload.closed", { library: last.libraryName })}{" "}
            {t("remote.upload.notSent", { count: notSent })}
          </p>
          <p>{t("remote.upload.closedHelp")}</p>
          <p>{t("remote.upload.closedDocker")}</p>
        </>
      )}
      {reasons.has("failed") && <p>{t("remote.upload.failedHelp")}</p>}
      {outcome.unlisted > 0 && (
        <p>{t("remote.upload.unlisted", { count: outcome.unlisted })}</p>
      )}
    </>
  );
  const sent =
    (outcome.uploaded.length === 0 && notSent > 0
      ? t("remote.upload.nothingSent")
      : t("remote.upload.sent", { count: outcome.uploaded.length })) +
    (outcome.cancelled ? ` · ${t("remote.upload.stopped")}` : "");
  if (notSent > 0 || outcome.unlisted > 0)
    return <Notice title={sent}>{lines}</Notice>;
  return (
    <div className="space-y-1 text-xs text-zinc-500 dark:text-zinc-400">
      <p className="text-zinc-600 dark:text-zinc-300">{sent}</p>
      {lines}
    </div>
  );
}

/** Something did not go through, and the user has to be able to see it. */
function Notice({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div
      role="status"
      className="flex items-start gap-2.5 rounded-lg border border-amber-500/40 bg-amber-500/10 p-3"
    >
      <AlertTriangle
        size={16}
        className="mt-0.5 shrink-0 text-amber-600 dark:text-amber-500"
        aria-hidden="true"
      />
      <div className="min-w-0 space-y-1 text-xs text-zinc-600 dark:text-zinc-300">
        <p className="text-sm font-medium text-zinc-900 dark:text-zinc-100">
          {title}
        </p>
        {children}
      </div>
    </div>
  );
}
