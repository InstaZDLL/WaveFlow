import { Fragment, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { motion } from "framer-motion";
import {
  X,
  Music2,
  Upload,
  RefreshCcw,
  Trash2,
  Maximize2,
  Pencil,
  AlertCircle,
  ChevronDown,
  Check,
  Languages,
  Loader2,
  Share2,
} from "lucide-react";
import { usePlayer } from "../../hooks/usePlayer";
import { useTrackLyrics } from "../../hooks/useTrackLyrics";
import { useLyricsLocalization } from "../../hooks/useLyricsLocalization";
import { useLyricsPlugins, usePluginNames } from "../../hooks/usePluginNames";
import {
  availableLocalizations,
  cycleLocalizationMode,
  effectiveLocalizationMode,
} from "../../lib/lyricsLocalization";
import {
  LYRICS_PROVIDERS,
  type LyricsLine,
  type LyricsPayload,
  type LyricsProvider,
  PLUGIN_PROVIDER_PREFIX,
  type PluginLyricsProvider,
  wordSeparators,
} from "../../lib/tauri/lyrics";
import { LyricsEditorModal } from "../common/LyricsEditorModal";
import { useLyricsShare } from "../../hooks/useLyricsShare";
import {
  LYRICS_WORD_LIFT_CLASS,
  LYRICS_WORD_LIFT_TRANSITION,
  LYRICS_WORD_TRANSITION,
  lyricsLineClass,
  lyricsWordTransform,
} from "../../lib/lyricsLine";
import { shareableLyricLines } from "../../lib/lyricsCard";
import { BackgroundVocals, InterludeDots } from "../player/LyricsVoiceParts";
import { LyricsResumeButton } from "../player/LyricsResumeButton";
import { useLyricsFollow } from "../../hooks/useLyricsFollow";
import { useLyricsExpressiveMotion } from "../../hooks/useLyricsExpressiveMotion";
import { useReducedFollowMotion } from "../../hooks/usePrefersReducedMotion";
import { ContextTip } from "../discovery/ContextTip";
import { useTip } from "../discovery/useTip";
import {
  OPEN_LYRICS_EDITOR_EVENT,
  openView,
  takeLyricsEditorRequest,
} from "../../lib/discovery";
import type { Translator } from "../../lib/translator";
import { LyricsSourceLink } from "../common/LyricsSourceLink";

/**
 * Spotify-style right-edge panel showing the currently-playing track's
 * lyrics. Resolves them lazily via the three-tier `fetch_lyrics`
 * command (cache → embedded tag → LRCLIB).
 *
 * Renders synchronized LRC lyrics with a karaoke-style highlight when
 * timestamps are present; falls back to plain wrapped text otherwise.
 *
 * Shares the w-80 right-edge slot with `QueuePanel` and
 * `NowPlayingPanel` via mutual exclusion in `PlayerContext`.
 */
export function LyricsPanel({
  embedded = false,
}: {
  /** Inside the Fluid skin's tabbed shell: no frame, no title, no close;
   *  the header keeps its actions as a row of their own. */
  embedded?: boolean;
} = {}) {
  const { t } = useTranslation();
  const { isLyricsOpen, toggleLyrics, currentTrack, openFullscreenLyrics } =
    usePlayer();

  // All lyrics fetch / parse / active-line state + the import / refetch /
  // clear mutations live in the shared hook so the immersive view reuses
  // the exact same logic (and staleness guards) without a second fetch
  // path. Auto-scroll stays here — it's view-local (own ref array).
  const {
    payload,
    isFetching,
    error,
    lrcLines,
    isSynced,
    radioPlainText,
    isRadio,
    isRemote,
    isFile,
    isPodcast,
    activeIndex,
    activeWordIndex,
    activeBackgroundWordIndex,
    overlapIndex,
    overlapWordIndex,
    overlapBackgroundWordIndex,
    activeInterlude,
    importLyrics,
    refetch,
    excludedGenre,
    clear,
    seekToLine,
    applyPayload,
  } = useTrackLyrics();

  // A track with no lyrics at all: once per profile, say that the store
  // has more sources. Not for an excluded genre, where none was looked
  // for, nor for a radio, which no source covers.
  const noLyrics =
    currentTrack != null &&
    !isFetching &&
    !error &&
    !isRadio &&
    !excludedGenre &&
    (!payload || payload.content.trim() === "");
  const sourcesTip = useTip("lyricsSources", noLyrics);

  // Which extra reading rides under each line. Per-profile, so it
  // follows the reader rather than the track — resolved against what
  // THIS document carries just below.
  const { mode: storedLocalization, setMode: setLocalization } =
    useLyricsLocalization();
  const localizations = availableLocalizations(lrcLines);
  const localization = effectiveLocalizationMode(
    storedLocalization,
    localizations,
  );

  // Installed plugin ids → the display name their manifest declares,
  // so a plugin-sourced badge reads as a name rather than as the
  // filesystem-safe id.
  const pluginNames = usePluginNames();
  const lyricsPlugins = useLyricsPlugins();

  const [isEditing, setIsEditing] = useState(false);
  // The excerpt picker, opened on the line playing.
  const lyricsShare = useLyricsShare();
  const shareLines = shareableLyricLines({
    isSynced,
    lrcLines,
    isRadio,
    radioPlainText,
    payload,
  });
  // Not while a fetch runs: a library track keeps the previous track's
  // payload until the new one lands, and the card would put those lines
  // under the new title.
  const canShare = !isFetching && shareLines.some((line) => line.trim() !== "");
  // Provider picker dropdown — opens on click of the source label so the
  // user can re-query a specific source when the auto-waterfall cached a
  // low-quality hit. Closed by an outside click + by `handleRefetch`
  // itself after the new fetch lands. Anchored to the source-label
  // button via a wrapper `<span class="relative">` so the menu floats
  // above the footer instead of pushing the row.
  const [pickerOpen, setPickerOpen] = useState(false);
  // Attached to the `<span class="relative inline-flex">` wrapper
  // around the source label, so the type must match — using
  // `HTMLDivElement` would compile under React's loose ref typing but
  // any future code that read `pickerRef.current.classList` etc. would
  // get a `DOMTokenList | undefined` mismatch with the actual span.
  const pickerRef = useRef<HTMLSpanElement | null>(null);

  const trackId = currentTrack?.id ?? null;
  // A radio session and a remote-source stream both lack a library row, so
  // the row-scoped actions (edit / import / refetch / clear / the provider
  // picker) apply to neither — they're keyed by track_id / file_hash.
  const noLibraryRow = isRadio || isRemote || isFile || isPodcast;

  // The "What's new" panel asks for the editor, on a panel it may have just
  // opened. The editor reads its lyrics once, when it opens, so a request
  // waits for the fetch this mount starts (its effect runs in the same
  // commit as this one, so the two states land together).
  const [editorWanted, setEditorWanted] = useState(false);
  useEffect(() => {
    const claim = () => {
      if (takeLyricsEditorRequest()) setEditorWanted(true);
    };
    claim();
    window.addEventListener(OPEN_LYRICS_EDITOR_EVENT, claim);
    return () => window.removeEventListener(OPEN_LYRICS_EDITOR_EVENT, claim);
  }, []);
  useEffect(() => {
    if (!editorWanted || isFetching) return;
    /* eslint-disable react-hooks/set-state-in-effect */
    setEditorWanted(false);
    if (currentTrack != null && !noLibraryRow) setIsEditing(true);
    /* eslint-enable react-hooks/set-state-in-effect */
  }, [editorWanted, isFetching, currentTrack, noLibraryRow]);

  // ── Following the sung line (view-local) ─────────────────────────
  // The active index itself comes from the shared hook; the centring on
  // it, and its pause while the user browses (#1096), target *this*
  // panel's line nodes. The immersive view follows with its own.
  const lineRefs = useRef<Array<HTMLLIElement | null>>([]);
  // Each sung word rises and stays up until its line ends, with the
  // expressive motion on and less motion not asked for (the system or
  // reduced effects).
  const expressiveMotion = useLyricsExpressiveMotion();
  const reducedMotion = useReducedFollowMotion();
  const liftWords = expressiveMotion && !reducedMotion;
  const containerRef = useRef<HTMLDivElement | null>(null);
  const follow = useLyricsFollow({
    containerRef,
    lineRefs,
    activeIndex,
    enabled: isLyricsOpen && isSynced,
    resetKeys: [currentTrack?.id, payload],
  });

  // Provider picker closes itself, then the shared refetch runs.
  const handleRefetch = async (
    provider?: LyricsProvider | PluginLyricsProvider,
  ) => {
    setPickerOpen(false);
    await refetch(provider);
  };

  const handleClear = () => {
    void clear();
  };

  // A line picked is where the user wants to be: follow from there.
  const handleSeekToLine = (line: LyricsLine) => {
    follow.resume();
    seekToLine(line);
  };

  // Close the provider picker on any click outside the menu (or its
  // anchor button) AND on Escape — both gestures are part of the
  // WAI-ARIA menu dismissal pattern. The mousedown handler skips
  // when the click landed inside the menu wrapper; the keydown
  // handler is unconditional so Escape closes the menu regardless
  // of whether focus sits on the trigger button (post-click default)
  // or on a menu item (after a Tab). The menu has no portal — it
  // sits inside the panel root — so document-level listeners are
  // enough.
  useEffect(() => {
    if (!pickerOpen) return;
    const handleMouseDown = (e: MouseEvent) => {
      if (
        pickerRef.current &&
        e.target instanceof Node &&
        pickerRef.current.contains(e.target)
      ) {
        return;
      }
      setPickerOpen(false);
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setPickerOpen(false);
      }
    };
    document.addEventListener("mousedown", handleMouseDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("mousedown", handleMouseDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [pickerOpen]);

  // ── Render ──────────────────────────────────────────────────────
  const body = (
    <div
      className={
        embedded ? "flex flex-col h-full" : "flex flex-col h-full w-80"
      }
    >
      {/* Header — embedded, only its actions, right-aligned. */}
      <div
        className={
          embedded
            ? "flex items-center justify-end px-4 pb-1"
            : "flex items-center justify-between p-6 pb-4 border-b border-zinc-100 dark:border-zinc-800"
        }
      >
        {!embedded && (
          <div className="min-w-0">
            <h2 className="text-sm font-bold tracking-widest uppercase text-zinc-500 dark:text-zinc-400">
              {t("lyrics.title")}
            </h2>
            {currentTrack && (
              <p className="text-xs text-zinc-400 truncate mt-1">
                {currentTrack.title}
              </p>
            )}
          </div>
        )}
        <div className="flex items-center gap-1 shrink-0">
          {/* Only when this document has something to show: a toggle
                that cycles to the same state it left is worse than no
                toggle, and most lyrics carry neither reading. */}
          {localizations.any && (
            <button
              type="button"
              onClick={() =>
                setLocalization(
                  cycleLocalizationMode(localization, localizations),
                )
              }
              // Action AND state, in that order. Three states means
              // there is no `aria-pressed` to carry the state, so
              // neither half can be dropped: a name with only the
              // mode leaves a screen-reader user unable to tell what
              // pressing it does, and one with only the action leaves
              // them unable to tell what they are looking at. The
              // tooltip stays the state alone — a sighted user can
              // see the button.
              aria-label={`${t("lyrics.actions.cycleLocalization")}. ${t(
                `lyrics.localization.${localization}`,
              )}`}
              title={t(`lyrics.localization.${localization}`)}
              className={`p-2 rounded-full transition-colors hover:bg-zinc-100 dark:hover:bg-zinc-800 ${
                localization !== "off"
                  ? "text-emerald-600 dark:text-emerald-400"
                  : ""
              }`}
            >
              <Languages size={16} />
            </button>
          )}
          <button
            type="button"
            onClick={() => setIsEditing(true)}
            aria-label={t("lyrics.actions.edit")}
            title={t("lyrics.actions.edit")}
            disabled={currentTrack == null || noLibraryRow}
            className="p-2 hover:bg-zinc-100 dark:hover:bg-zinc-800 rounded-full transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
          >
            <Pencil size={16} />
          </button>
          <button
            type="button"
            onClick={() =>
              currentTrack &&
              lyricsShare.open(currentTrack, shareLines, activeIndex, {
                payload,
                error,
              })
            }
            aria-label={t("lyrics.share.open")}
            title={t("lyrics.share.open")}
            disabled={currentTrack == null || !canShare}
            className="p-2 hover:bg-zinc-100 dark:hover:bg-zinc-800 rounded-full transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
          >
            <Share2 size={16} />
          </button>
          <button
            type="button"
            onClick={openFullscreenLyrics}
            aria-label={t("lyrics.actions.fullscreen")}
            title={t("lyrics.actions.fullscreen")}
            disabled={currentTrack == null}
            className="p-2 hover:bg-zinc-100 dark:hover:bg-zinc-800 rounded-full transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
          >
            <Maximize2 size={16} />
          </button>
          {!embedded && (
            <button
              type="button"
              onClick={toggleLyrics}
              aria-label={t("common.close")}
              className="p-2 hover:bg-zinc-100 dark:hover:bg-zinc-800 rounded-full transition-colors"
            >
              <X size={18} />
            </button>
          )}
        </div>
      </div>

      {/* Body */}
      <div className="relative flex-1 min-h-0 flex flex-col">
        <div
          ref={containerRef}
          // Browsing, every line reads sharp (the skins' blur is lifted).
          data-lyrics-browsing={follow.browsing ? "" : undefined}
          className="flex-1 overflow-y-auto px-6 py-4"
        >
          {currentTrack == null ? (
            <EmptyState
              icon={<Music2 size={40} />}
              text={t("lyrics.noTrack")}
            />
          ) : isFetching && !payload ? (
            <EmptyState text={t("lyrics.loading")} />
          ) : error ? (
            // Transient error (network, DB, profile pool) — distinct
            // from a cached empty miss so the user knows to retry via
            // the refetch button below rather than reaching for Import.
            // The raw error stays in console.error; the panel surfaces
            // a localized, action-oriented message.
            <EmptyState
              icon={<AlertCircle size={40} />}
              text={t("lyrics.fetchError")}
            />
          ) : !payload || payload.content.trim() === "" ? (
            <>
              <EmptyState
                icon={<Music2 size={40} />}
                text={
                  excludedGenre
                    ? t("lyrics.excludedGenre", { genre: excludedGenre })
                    : t("lyrics.notFound")
                }
              />
              {sourcesTip.visible && (
                <ContextTip
                  title={t("tips.lyricsSources.title")}
                  body={t("tips.lyricsSources.body")}
                  action={{
                    label: t("tips.lyricsSources.action"),
                    onClick: () => openView({ view: "extensions" }),
                  }}
                  onDismiss={sourcesTip.dismiss}
                />
              )}
            </>
          ) : isSynced ? (
            <ul className="space-y-3 py-32">
              {activeInterlude?.afterIndex === -1 && (
                <PanelInterlude progress={activeInterlude.progress} />
              )}
              {lrcLines.map((line, index) => {
                // Through the interlude after it, a line is sung and done.
                const beforeInterlude = activeInterlude?.afterIndex === index;
                // The other voice of a duet, still holding its line, stays lit
                // beside the active one.
                const isOverlap = index === overlapIndex;
                const isActive =
                  (index === activeIndex && !beforeInterlude) || isOverlap;
                const isPast =
                  (index < activeIndex && !isOverlap) || beforeInterlude;
                const lineWordIndex = isOverlap
                  ? overlapWordIndex
                  : activeWordIndex;
                const lineBackgroundWordIndex = isOverlap
                  ? overlapBackgroundWordIndex
                  : activeBackgroundWordIndex;
                const hasWords = isActive && (line.words?.length ?? 0) > 0;
                const separators = hasWords ? wordSeparators(line.words!) : [];
                const romanizationSeparators = line.romanization?.words
                  ? wordSeparators(line.romanization.words)
                  : [];
                // A duet's second voice answers from the other side, the
                // sides being the line's own (`dir="auto"` below).
                const align = line.side === "end" ? "text-end" : "text-start";
                return (
                  <Fragment key={`${line.timeMs}-${index}`}>
                    <li
                      ref={(el) => {
                        lineRefs.current[index] = el;
                      }}
                    >
                      <button
                        type="button"
                        // The line's direction is its own text's: bidi sees
                        // the word boxes as neutral objects, so in a
                        // left-to-right block an Arabic line's words would
                        // be laid out backwards.
                        dir="auto"
                        onClick={() => handleSeekToLine(line)}
                        className={`block w-full ${align} ${lyricsLineClass(isActive, isPast)}`}
                      >
                        {hasWords ? (
                          <span>
                            {line.words!.map((word, wi) => (
                              // `inline-block` drops a space at the end of
                              // its own text, so the gap between two words
                              // is a text node outside the box: the one
                              // `wordSeparators` says the source has, a
                              // space or nothing (a Chinese line timed per
                              // character).
                              <Fragment key={wi}>
                                <span
                                  className={`${
                                    wi === lineWordIndex
                                      ? "text-pink-500 dark:text-pink-400"
                                      : wi < lineWordIndex
                                        ? ""
                                        : "opacity-60"
                                  } ${
                                    liftWords && isActive && wi <= lineWordIndex
                                      ? LYRICS_WORD_LIFT_CLASS
                                      : ""
                                  }`}
                                  style={{
                                    display: "inline-block",
                                    transform: lyricsWordTransform(
                                      wi === lineWordIndex,
                                      !liftWords
                                        ? "off"
                                        : isActive && wi <= lineWordIndex
                                          ? "up"
                                          : "down",
                                    ),
                                    transition: liftWords
                                      ? LYRICS_WORD_LIFT_TRANSITION
                                      : LYRICS_WORD_TRANSITION,
                                  }}
                                >
                                  {word.text}
                                </span>
                                {separators[wi]}
                              </Fragment>
                            ))}
                          </span>
                        ) : (
                          line.text || " "
                        )}
                        {line.background && (
                          <BackgroundVocals
                            reading={line.background}
                            active={isActive}
                            activeWordIndex={lineBackgroundWordIndex}
                            className="wf-lyrics-reading mt-0.5 text-sm font-normal"
                          />
                        )}
                        {localization === "romanization" &&
                          line.romanization && (
                            <span
                              dir="auto"
                              className="wf-lyrics-reading block mt-0.5 text-sm font-normal"
                            >
                              {line.romanization.words ? (
                                // Word for word with the line above, sharing
                                // its bounds, so `lineWordIndex` addresses
                                // both: a romanized word lights up with the
                                // word it reads out.
                                line.romanization.words.map((word, wi) => (
                                  <Fragment key={wi}>
                                    <span
                                      className={
                                        isActive && wi === lineWordIndex
                                          ? "text-pink-500 dark:text-pink-400"
                                          : isActive && wi < lineWordIndex
                                            ? ""
                                            : "opacity-60"
                                      }
                                      style={{ display: "inline-block" }}
                                    >
                                      {word.text}
                                    </span>
                                    {romanizationSeparators[wi]}
                                  </Fragment>
                                ))
                              ) : (
                                // A line-timed document romanizes the line
                                // and stops there. Nothing to highlight
                                // inside it — which is just as true of the
                                // line above.
                                <span className="opacity-70">
                                  {line.romanization.text}
                                </span>
                              )}
                            </span>
                          )}
                        {/* Lines the file stamped with this one (#821):
                            inside the button, so they take its colour and
                            light with it. Always shown — the file's author
                            wrote them; the toggle governs the TTML's own. */}
                        {line.companions?.map((companion, ci) => (
                          <span
                            key={ci}
                            dir="auto"
                            className="wf-lyrics-reading block mt-0.5 text-sm font-normal opacity-80"
                          >
                            {companion}
                          </span>
                        ))}
                        {localization === "translation" && line.translation && (
                          <span
                            dir="auto"
                            className="wf-lyrics-reading block mt-0.5 text-sm font-normal italic opacity-70"
                          >
                            {line.translation}
                          </span>
                        )}
                      </button>
                    </li>
                    {beforeInterlude && (
                      <PanelInterlude
                        progress={activeInterlude.progress}
                        align={align}
                      />
                    )}
                  </Fragment>
                );
              })}
            </ul>
          ) : (
            <p className="text-sm leading-relaxed text-zinc-700 dark:text-zinc-200 whitespace-pre-line">
              {isRadio ? radioPlainText : payload.content}
            </p>
          )}
        </div>
        {follow.browsing && (
          <LyricsResumeButton onClick={follow.backToLine} variant="panel" />
        )}
      </div>

      {/* Editor modal — sibling so it floats above the panel. */}
      <LyricsEditorModal
        isOpen={isEditing}
        onClose={() => setIsEditing(false)}
        trackId={trackId}
        trackTitle={currentTrack?.title ?? null}
        trackFilePath={currentTrack?.file_path ?? null}
        initial={payload}
        onSaved={(next) => applyPayload(next)}
      />
      {lyricsShare.render()}

      {/* Footer actions */}
      {currentTrack != null && (
        <div className="flex items-center justify-between p-4 border-t border-zinc-100 dark:border-zinc-800 text-xs text-zinc-500 dark:text-zinc-400">
          <span className="flex items-center gap-2 min-w-0">
            {/* Source label is a chip-button whenever the track has a
                  library row, so the user can pop the provider picker and
                  ask one source about it — whatever answered before, if
                  anything did: embedded or sidecar lyrics may be worse
                  than what a plugin has, and a miss is exactly when one
                  wants to try another source. Radio and remote streams
                  have no row to cache against, so their label is text. */}
            <span ref={pickerRef} className="relative inline-flex">
              {!noLibraryRow ? (
                <button
                  type="button"
                  onClick={() => setPickerOpen((v) => !v)}
                  disabled={isFetching}
                  aria-haspopup="menu"
                  aria-expanded={pickerOpen}
                  title={t("lyrics.source.pickerHint")}
                  className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors disabled:opacity-50 truncate"
                >
                  <span className="truncate">
                    {payload
                      ? sourceLabel(payload, t, pluginNames)
                      : t("lyrics.source.pickerHint")}
                  </span>
                  <ChevronDown size={11} className="shrink-0" />
                </button>
              ) : (
                <span className="truncate">
                  {payload ? sourceLabel(payload, t, pluginNames) : ""}
                </span>
              )}
              {pickerOpen && !noLibraryRow && (
                <div
                  role="menu"
                  aria-label={t("lyrics.source.pickerHint")}
                  onKeyDown={(e) => {
                    // Local Escape handler in addition to the
                    // document-level one in the picker useEffect.
                    // Redundant in practice (both fire on the same
                    // event) but keeps the WAI-ARIA menu pattern
                    // self-contained on the element itself + stops
                    // the event from bubbling further into ancestor
                    // panels that might also listen for Escape.
                    if (e.key === "Escape") {
                      e.stopPropagation();
                      setPickerOpen(false);
                    }
                  }}
                  className="absolute start-0 bottom-full mb-1 z-20 min-w-44 rounded-lg border border-zinc-200 dark:border-zinc-700 bg-white dark:bg-zinc-900 shadow-lg p-1"
                >
                  {[
                    ...LYRICS_PROVIDERS.map((p) => ({
                      value: p as LyricsProvider | PluginLyricsProvider,
                      label: t(`lyrics.provider.${p}`),
                      plugin: false,
                    })),
                    // The enabled lyrics plugins, after the built-in
                    // providers: picked here, one is asked about this
                    // track alone, which is also how to tell whether it
                    // answers at all.
                    ...lyricsPlugins.map((plugin) => ({
                      value:
                        `${PLUGIN_PROVIDER_PREFIX}${plugin.id}` as PluginLyricsProvider,
                      label: plugin.name,
                      plugin: true,
                    })),
                  ].map((option, index, all) => {
                    const isActive = payload?.provider === option.value;
                    const firstPlugin =
                      option.plugin && !all[index - 1]?.plugin;
                    return (
                      <button
                        key={option.value}
                        type="button"
                        role="menuitemradio"
                        aria-checked={isActive}
                        onClick={() => handleRefetch(option.value)}
                        className={`w-full flex items-center justify-between gap-2 px-2.5 py-1.5 rounded text-xs hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors text-zinc-700 dark:text-zinc-200 ${
                          firstPlugin
                            ? "mt-1 border-t border-zinc-200 dark:border-zinc-700 rounded-t-none"
                            : ""
                        }`}
                      >
                        <span>{option.label}</span>
                        {isActive && (
                          <Check
                            size={12}
                            className="shrink-0 text-emerald-500"
                          />
                        )}
                      </button>
                    );
                  })}
                </div>
              )}
            </span>
            {/* The page the lyrics come from, beside the label naming
                  their provider, for a provider whose terms ask for the
                  link (Megalobiz). */}
            <LyricsSourceLink
              payload={payload}
              trackId={currentTrack?.id}
              error={error}
              variant="panel"
            />
            {payload &&
              (payload.format === "enhanced_lrc" ||
                payload.format === "ttml") && (
                <span
                  className="shrink-0 px-1.5 py-0.5 rounded text-[10px] font-medium uppercase tracking-wider bg-pink-100 dark:bg-pink-950/40 text-pink-600 dark:text-pink-300"
                  title={t(`lyrics.format.${payload.format}`)}
                >
                  {payload.format === "ttml" ? "TTML" : "WORD"}
                </span>
              )}
          </span>
          <div className="flex items-center space-x-1 shrink-0">
            {/* Import / refetch / clear operate on a library row
                  (track_id / file_hash); a radio session has neither, so
                  they're hidden for radio — the lyrics auto-fetch by
                  artist + title and there's nothing to import-to or
                  clear-from. */}
            {!noLibraryRow && (
              <>
                <button
                  type="button"
                  onClick={() => void importLyrics()}
                  aria-label={t("lyrics.actions.import")}
                  title={t("lyrics.actions.import")}
                  className="p-1.5 rounded hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors"
                >
                  <Upload size={14} />
                </button>
                <button
                  type="button"
                  onClick={() => handleRefetch()}
                  disabled={isFetching}
                  aria-label={t("lyrics.actions.refetch")}
                  title={t("lyrics.actions.refetch")}
                  className="p-1.5 rounded hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors disabled:opacity-50"
                >
                  {isFetching ? (
                    <Loader2 size={14} className="animate-spin" />
                  ) : (
                    <RefreshCcw size={14} />
                  )}
                </button>
                {payload && (
                  <button
                    type="button"
                    onClick={handleClear}
                    aria-label={t("lyrics.actions.clear")}
                    title={t("lyrics.actions.clear")}
                    className="p-1.5 rounded hover:bg-zinc-100 dark:hover:bg-zinc-800 transition-colors text-zinc-400 hover:text-red-500"
                  >
                    <Trash2 size={14} />
                  </button>
                )}
              </>
            )}
          </div>
        </div>
      )}
    </div>
  );

  if (embedded) return <div className="h-full">{body}</div>;
  return (
    <motion.aside
      key="lyrics"
      initial={{ width: 0, opacity: 0 }}
      animate={{ width: 320, opacity: 1 }}
      exit={{ width: 0, opacity: 0 }}
      transition={{ type: "spring", stiffness: 320, damping: 32, mass: 0.8 }}
      className="h-full shrink-0 overflow-hidden border-s bg-surface-light border-zinc-200 text-zinc-800 dark:bg-surface-dark dark:border-zinc-800 dark:text-zinc-100"
    >
      {body}
    </motion.aside>
  );
}

/** The interlude dots, in the panel's line size. */
function PanelInterlude({
  progress,
  align = "text-start",
}: {
  progress: number;
  align?: string;
}) {
  return (
    <li className={`text-base text-zinc-500 dark:text-zinc-400 ${align}`}>
      <InterludeDots progress={progress} />
    </li>
  );
}

function EmptyState({ icon, text }: { icon?: React.ReactNode; text: string }) {
  return (
    <div className="flex-1 flex flex-col items-center justify-center text-center text-zinc-400 py-16">
      {icon && <div className="mb-3">{icon}</div>}
      <p className="text-sm">{text}</p>
    </div>
  );
}

function sourceLabel(
  payload: LyricsPayload,
  t: Translator,
  pluginNames: Record<string, string>,
): string {
  switch (payload.source) {
    case "embedded":
      return t("lyrics.source.embedded");
    case "lrc_file":
      return t("lyrics.source.lrc_file");
    case "api":
      // Surface the actual provider when known (LRCLIB / Genius /
      // NetEase / Megalobiz / Musixmatch). Pre-1.5.1 rows + the
      // empty-miss rows still leave `provider` null — fall back to
      // the generic "Online source" label so the badge stays
      // informative without lying about which provider ran.
      if (!payload.provider) return t("lyrics.source.api");
      // A plugin id is not one of the five built-in providers and has no
      // translation key — `lyrics.provider.plugin:apple-lyrics` exists in
      // none of the 17 locales, and i18next renders a missing key as the
      // key itself, so the badge would read as that literal string.
      //
      // The name comes from the plugin's own manifest instead, which is
      // where a plugin says what to call it, and is already what
      // Settings → Plugins shows. The id is the fallback and not a good
      // one: it is constrained to `[a-z0-9-]+` because it doubles as a
      // directory name, a log scope and a storage key, so it is written
      // for the filesystem rather than for a reader. It still beats an
      // empty badge while the listing is in flight.
      if (payload.provider.startsWith(PLUGIN_PROVIDER_PREFIX)) {
        const id = payload.provider.slice(PLUGIN_PROVIDER_PREFIX.length);
        return pluginNames[id] ?? id;
      }
      return t(`lyrics.provider.${payload.provider}`);
    case "manual":
      return t("lyrics.source.manual");
  }
}
