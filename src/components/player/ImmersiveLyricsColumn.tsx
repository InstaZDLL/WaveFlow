import { Fragment, useRef } from "react";
import { useTranslation } from "react-i18next";
import { Music2, AlertCircle, Upload, RefreshCcw, Loader2 } from "lucide-react";
import { Artwork } from "../common/Artwork";
import type { Track } from "../../lib/tauri/track";
import {
  type LyricsLine,
  type LyricsPayload,
  wordSeparators,
} from "../../lib/tauri/lyrics";
import { useFullscreenLyricsCentering } from "../../hooks/useFullscreenLyricsCentering";
import type { ActiveInterlude } from "../../hooks/useTrackLyrics";
import { BackgroundVocals, InterludeDots } from "./LyricsVoiceParts";
import { LyricsResumeButton } from "./LyricsResumeButton";
import { useLyricsFollow } from "../../hooks/useLyricsFollow";
import { useKaraokeWordFill } from "../../hooks/useKaraokeWordFill";
import { isHeldNote } from "../../lib/heldNote";
import { HeldNoteText } from "./HeldNote";
import { LyricsSourceLink } from "../common/LyricsSourceLink";
import { shownLyricsSourcePage } from "../../lib/lyricsSourcePage";
import { useHeldNoteGlow } from "../../hooks/useHeldNoteGlow";
import {
  lyricsHighlightColor,
  useLyricsHighlightColor,
} from "../../hooks/useLyricsHighlightColor";
import { useLyricsLocalization } from "../../hooks/useLyricsLocalization";
import { useLyricsExpressiveMotion } from "../../hooks/useLyricsExpressiveMotion";
import { useReducedFollowMotion } from "../../hooks/usePrefersReducedMotion";
import {
  LYRICS_WORD_LIFT_CLASS,
  LYRICS_WORD_LIFT_TRANSITION,
  lyricsWordTransform,
} from "../../lib/lyricsLine";
import {
  availableLocalizations,
  effectiveLocalizationMode,
} from "../../lib/lyricsLocalization";

interface ImmersiveLyricsColumnProps {
  track: Track;
  payload: LyricsPayload | null;
  lrcLines: LyricsLine[];
  isSynced: boolean;
  activeIndex: number;
  activeWordIndex: number;
  /** Active word of the active line's background vocals. */
  activeBackgroundWordIndex: number;
  /** The other voice of a duet, still holding an earlier line, or `-1`
   *  (see `useTrackLyrics`). */
  overlapIndex: number;
  overlapWordIndex: number;
  overlapBackgroundWordIndex: number;
  /** The instrumental stretch being played through, if any. */
  activeInterlude: ActiveInterlude | null;
  isFetching: boolean;
  error: string | null;
  /** Genre that kept the track out of the online search, when that is
   *  why there are no lyrics (see `useTrackLyrics`). */
  excludedGenre?: string | null;
  /** Radio: timestamp-stripped static text (overrides `payload.content`
   *  in the non-synced branch). `null` falls back to the raw content. */
  staticText: string | null;
  /** Live Web Radio session — hides the import / refetch CTA (no library
   *  row to attach lyrics to). */
  isRadio: boolean;
  onSeek: (line: LyricsLine) => void;
  onImport: () => void;
  onRefetch: () => void;
  /** Header with cover + title (shown in the classic lyrics-only
   *  fullscreen; hidden in the dual-column layout where the now-playing
   *  column already carries the cover + big title). */
  showHeader?: boolean;
  /** When set, the header cover becomes a button (classic mode uses it to
   *  flip back to the now-playing fullscreen, like the old overlay). */
  onCoverClick?: () => void;
  /** A word above the lyrics on why they are not followed (a music video
   *  they could not be put on). */
  notice?: string | null;
}

/**
 * Right column of the immersive view (issue #328): the synced karaoke
 * lyrics scroller. Lifted from the old `FullscreenLyrics` body, but the
 * fetch/parse/active-line state now arrives as props from the shared
 * `useTrackLyrics` hook (owned by `ImmersiveView`) instead of being
 * threaded from the side panel — so the merged view never double-fetches.
 *
 * Following the sung line keeps its own ref array here (independent from
 * the side `LyricsPanel`, which scrolls in parallel), and pauses while the
 * user browses the lyrics (`useLyricsFollow`). A clean miss renders a
 * discreet "No lyrics — Import / Fetch" CTA rather than vanishing, so
 * the column width stays stable across track changes.
 */
export function ImmersiveLyricsColumn({
  track,
  payload,
  lrcLines,
  isSynced,
  activeIndex,
  activeWordIndex,
  activeBackgroundWordIndex,
  overlapIndex,
  overlapWordIndex,
  overlapBackgroundWordIndex,
  activeInterlude,
  isFetching,
  error,
  excludedGenre = null,
  staticText,
  isRadio,
  onSeek,
  onImport,
  onRefetch,
  showHeader = true,
  onCoverClick,
  notice = null,
}: ImmersiveLyricsColumnProps) {
  const { t } = useTranslation();
  // Per-profile opt-in (#168). Default OFF — see the hook.
  const { centered: syncCentered } = useFullscreenLyricsCentering();
  // Read, not owned: the toggle lives in the docked panel's header, and
  // both views read the same per-profile preference so opening one over
  // the other never shows two different readings of the same line.
  const { mode: storedLocalization } = useLyricsLocalization();
  const localization = effectiveLocalizationMode(
    storedLocalization,
    availableLocalizations(lrcLines),
  );
  // The user's colour for the line being sung, if they chose one (#751).
  // It sets `color`, which the karaoke fill inherits, so one value covers a
  // whole line and a word-by-word sweep alike.
  const { id: highlightId } = useLyricsHighlightColor();
  // Held notes ripple unless the user turned it off (Settings → Lyrics).
  const heldNotes = useHeldNoteGlow();
  const highlightColor = lyricsHighlightColor(highlightId, activeIndex);
  const overlapColor = lyricsHighlightColor(highlightId, overlapIndex);
  const lineRefs = useRef<Array<HTMLLIElement | null>>([]);
  // Ref for the word currently being sung — attached to that word only,
  // so moving it is what tells the hook to sweep the next one (issue #491).
  const wordFillRef = useKaraokeWordFill(
    isSynced ? lrcLines[activeIndex]?.words?.[activeWordIndex] : undefined,
  );
  // The overlapping line sweeps on its own clock.
  const overlapFillRef = useKaraokeWordFill(
    isSynced ? lrcLines[overlapIndex]?.words?.[overlapWordIndex] : undefined,
  );

  // Keep the active line vertically centered, unless the user is browsing
  // the lyrics (#1096). Own refs so this scroller and the side panel
  // scroll independently.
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
    enabled: isSynced,
    resetKeys: [track.id, payload],
  });
  // A line picked is where the user wants to be: follow from there.
  const seekLine = (line: LyricsLine) => {
    follow.resume();
    onSeek(line);
  };

  return (
    // Under the side panel's tabs it shares a column with them: `flex-1
    // min-h-0` gives it what they leave, where `h-full` alone ran past the
    // window's foot by their height (and the button below off screen).
    <div className="h-full flex-1 min-h-0 flex flex-col text-white">
      {showHeader && (
        <div className="px-8 pt-8 pb-4 shrink-0 flex items-center gap-4">
          {onCoverClick ? (
            <button
              type="button"
              onClick={onCoverClick}
              aria-label={t("playerBar.nowPlaying")}
              title={t("playerBar.nowPlaying")}
              className="shrink-0 rounded-lg focus:outline-none focus-visible:ring-2 focus-visible:ring-white/70"
            >
              <Artwork
                path={track.artwork_path}
                path1x={track.artwork_path_1x}
                path2x={track.artwork_path_2x}
                size="1x"
                className="w-14 h-14 shadow-lg"
                iconSize={20}
                alt={track.title}
                rounded="lg"
              />
            </button>
          ) : (
            <Artwork
              path={track.artwork_path}
              path1x={track.artwork_path_1x}
              path2x={track.artwork_path_2x}
              size="1x"
              className="w-14 h-14 shadow-lg shrink-0"
              iconSize={20}
              alt={track.title}
              rounded="lg"
            />
          )}
          <div className="min-w-0">
            <div className="text-xs uppercase tracking-[0.2em] text-white/40">
              {t("lyrics.title")}
            </div>
            <div className="text-base font-bold text-white truncate">
              {track.title}
            </div>
            <div className="text-sm text-white/50 truncate">
              {track.artist_name ?? "—"}
            </div>
          </div>
        </div>
      )}

      {notice && (
        <p
          role="status"
          className="shrink-0 px-8 pt-3 text-center text-xs text-white/50"
        >
          {notice}
        </p>
      )}
      <div className="relative flex-1 min-h-0 flex flex-col">
        <div
          ref={containerRef}
          // Browsing, every line reads sharp (the skins' blur is lifted).
          data-lyrics-browsing={follow.browsing ? "" : undefined}
          className="flex-1 overflow-y-auto px-8 scroll-smooth"
        >
          <div className="max-w-3xl mx-auto">
            {isFetching && !payload ? (
              <CenteredMessage text={t("lyrics.loading")} />
            ) : error ? (
              <CenteredMessage
                icon={<AlertCircle size={56} />}
                text={t("lyrics.fetchError")}
              />
            ) : !payload || payload.content.trim() === "" ? (
              <CenteredMessage
                icon={<Music2 size={56} />}
                text={
                  excludedGenre
                    ? t("lyrics.excludedGenre", { genre: excludedGenre })
                    : t("lyrics.notFound")
                }
                // Discreet recovery CTA — hidden for radio (no library row
                // to import-to / refetch-for).
                actions={
                  isRadio ? undefined : (
                    <div className="mt-5 flex items-center justify-center gap-3">
                      <button
                        type="button"
                        onClick={onImport}
                        className="flex items-center gap-2 px-4 py-2 rounded-full bg-white/10 hover:bg-white/20 transition-colors text-sm"
                      >
                        <Upload size={15} />
                        {t("lyrics.actions.import")}
                      </button>
                      <button
                        type="button"
                        onClick={onRefetch}
                        disabled={isFetching}
                        className="flex items-center gap-2 px-4 py-2 rounded-full bg-white/10 hover:bg-white/20 transition-colors text-sm disabled:opacity-50"
                      >
                        {isFetching ? (
                          <Loader2 size={15} className="animate-spin" />
                        ) : (
                          <RefreshCcw size={15} />
                        )}
                        {/* A refetch ignores the excluded genres, so here
                          it is the way to search anyway. */}
                        {excludedGenre
                          ? t("lyrics.actions.searchAnyway")
                          : t("lyrics.actions.refetch")}
                      </button>
                    </div>
                  )
                }
              />
            ) : isSynced ? (
              <ul className="py-[40vh] space-y-6">
                {activeInterlude?.afterIndex === -1 && (
                  <InterludeRow
                    progress={activeInterlude.progress}
                    align={syncCentered ? "text-center" : "text-start"}
                  />
                )}
                {lrcLines.map((line, index) => {
                  const distance = Math.abs(index - activeIndex);
                  // Through the interlude after it, a line is sung and done:
                  // dimmed like the past, while the dots below take over.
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
                  const lineFillRef = isOverlap ? overlapFillRef : wordFillRef;
                  const lineColor = isOverlap ? overlapColor : highlightColor;
                  // A duet answers from the other side, unless the user
                  // centred the lyrics, which then holds for every voice.
                  // The sides are the line's own (`dir="auto"` below): an
                  // Arabic line starts at the right.
                  const align = syncCentered
                    ? "text-center"
                    : line.side === "end"
                      ? "text-end"
                      : "text-start";
                  // A fade with the distance from the active line; none
                  // while the user browses, every line being read then.
                  const opacity = isActive
                    ? 1
                    : follow.browsing
                      ? 0.7
                      : Math.max(0.18, 0.7 - distance * 0.08);
                  const hasWords = isActive && (line.words?.length ?? 0) > 0;
                  const separators = hasWords
                    ? wordSeparators(line.words!)
                    : [];
                  const romanizationSeparators = line.romanization?.words
                    ? wordSeparators(line.romanization.words)
                    : [];
                  return (
                    <Fragment key={`${line.timeMs}-${index}`}>
                      <li
                        ref={(el) => {
                          lineRefs.current[index] = el;
                        }}
                        style={{ opacity }}
                      >
                        <button
                          type="button"
                          // The line's direction is its own text's, not the
                          // interface's: bidi sees the word boxes as neutral
                          // objects, so in a left-to-right block an Arabic
                          // line's words would be laid out backwards.
                          dir="auto"
                          onClick={() => seekLine(line)}
                          className={`block w-full text-3xl md:text-4xl font-bold leading-snug cursor-pointer transition-all select-none focus:outline-none focus-visible:ring-2 focus-visible:ring-white/70 rounded ${
                            align
                          } ${
                            isActive
                              ? "text-white scale-[1.04]"
                              : isPast
                                ? "text-white/40"
                                : "text-white/70 hover:text-white"
                          } ${isActive && lineColor ? "wf-lyrics-highlight" : ""}`}
                          style={
                            isActive && lineColor
                              ? { color: lineColor }
                              : undefined
                          }
                        >
                          {hasWords ? (
                            <span>
                              {line.words!.map((word, wi) => {
                                const wState =
                                  wi === lineWordIndex
                                    ? "active"
                                    : wi < lineWordIndex
                                      ? "past"
                                      : "future";
                                const isActiveWord = wState === "active";
                                // A note held long enough for its length
                                // gets a wave through its letters.
                                const isHeld =
                                  heldNotes && isActiveWord && isHeldNote(word);
                                // The gap between adjacent word boxes is a
                                // text node outside them (`inline-block`
                                // drops its own trailing space): the one the
                                // source has, a space or nothing — see
                                // `wordSeparators`.
                                return (
                                  <Fragment key={wi}>
                                    <span
                                      className={
                                        liftWords &&
                                        isActive &&
                                        wState !== "future"
                                          ? `karaoke-word ${LYRICS_WORD_LIFT_CLASS}`
                                          : "karaoke-word"
                                      }
                                      style={{
                                        // Opacity lives on the layers, not
                                        // here: a parent's opacity applies to
                                        // its whole subtree, so dimming the
                                        // box would dim the sung overlay with
                                        // it and no fill would ever read as
                                        // brighter than the unsung text.
                                        //
                                        // No transition, here or on the
                                        // layers: an animated transform or
                                        // opacity shakes the whole line on
                                        // WebKit (`LYRICS_WORD_TRANSITION`).
                                        // The one exception is the rise of
                                        // a sung word, which the expressive
                                        // motion setting opts into.
                                        transform: lyricsWordTransform(
                                          isActiveWord,
                                          !liftWords
                                            ? "off"
                                            : isActive && wState !== "future"
                                              ? "up"
                                              : "down",
                                        ),
                                        transition: liftWords
                                          ? LYRICS_WORD_LIFT_TRANSITION
                                          : undefined,
                                      }}
                                    >
                                      <span
                                        style={{
                                          opacity:
                                            wState === "past"
                                              ? 0.8
                                              : isActiveWord
                                                ? 0.5
                                                : 0.45,
                                        }}
                                      >
                                        {isHeld ? (
                                          <HeldNoteText word={word} glow />
                                        ) : (
                                          word.text
                                        )}
                                      </span>
                                      {isActiveWord && (
                                        // Sung overlay, clipped to the fill
                                        // fraction. `aria-hidden` because the
                                        // base layer above already carries the
                                        // text for assistive tech — without it
                                        // a screen reader would read the word
                                        // twice.
                                        <span
                                          ref={lineFillRef}
                                          aria-hidden="true"
                                          className={`karaoke-word__fill${
                                            isHeld
                                              ? " karaoke-word__fill--held"
                                              : ""
                                          }`}
                                        >
                                          {isHeld ? (
                                            <HeldNoteText word={word} />
                                          ) : (
                                            word.text
                                          )}
                                        </span>
                                      )}
                                    </span>
                                    {separators[wi]}
                                  </Fragment>
                                );
                              })}
                            </span>
                          ) : (
                            line.text || " "
                          )}
                          {line.background && (
                            <BackgroundVocals
                              reading={line.background}
                              active={isActive}
                              activeWordIndex={lineBackgroundWordIndex}
                              className="wf-lyrics-reading mt-1 text-xl md:text-2xl font-semibold"
                            />
                          )}
                          {localization === "romanization" &&
                            line.romanization && (
                              <span
                                dir="auto"
                                className="wf-lyrics-reading block mt-1 text-xl md:text-2xl font-semibold"
                              >
                                {line.romanization.words ? (
                                  // Word for word with the line above it,
                                  // sharing its bounds, so `lineWordIndex`
                                  // addresses both.
                                  //
                                  // No progressive fill here, deliberately:
                                  // `useKaraokeWordFill` returns one ref
                                  // callback for one element, and the sweep
                                  // belongs on the line the eye is following.
                                  // The romanization takes the discrete
                                  // highlight, which still marks the word
                                  // being sung.
                                  line.romanization.words.map((word, wi) => (
                                    <Fragment key={wi}>
                                      <span
                                        style={{
                                          opacity:
                                            isActive && wi === lineWordIndex
                                              ? 1
                                              : isActive && wi < lineWordIndex
                                                ? 0.7
                                                : 0.45,
                                        }}
                                      >
                                        {word.text}
                                      </span>
                                      {romanizationSeparators[wi]}
                                    </Fragment>
                                  ))
                                ) : (
                                  <span
                                    style={{ opacity: isActive ? 0.9 : 0.5 }}
                                  >
                                    {line.romanization.text}
                                  </span>
                                )}
                              </span>
                            )}
                          {/* Lines the file stamped with this one (#821),
                            lit with it: see LyricsPanel. */}
                          {line.companions?.map((companion, ci) => (
                            <span
                              key={ci}
                              dir="auto"
                              className="wf-lyrics-reading block mt-1 text-lg md:text-xl font-medium opacity-80"
                            >
                              {companion}
                            </span>
                          ))}
                          {localization === "translation" &&
                            line.translation && (
                              <span
                                dir="auto"
                                className="wf-lyrics-reading block mt-1 text-lg md:text-xl font-normal italic text-white/60"
                              >
                                {line.translation}
                              </span>
                            )}
                        </button>
                      </li>
                      {beforeInterlude && (
                        <InterludeRow
                          progress={activeInterlude.progress}
                          align={align}
                        />
                      )}
                    </Fragment>
                  );
                })}
              </ul>
            ) : (
              <p className="text-2xl leading-relaxed text-white/90 whitespace-pre-line pt-16 pb-[40vh] text-center">
                {staticText ?? payload.content}
              </p>
            )}
          </div>
        </div>
        {/* The page the lyrics come from, for a provider whose terms ask
            for a link wherever its lyrics are shown (Megalobiz): this
            view has no source label to sit beside. Outside the scroll, so
            it stays put while the lines move; chrome in the theater view,
            hidden with the buttons while idle. */}
        {payload &&
          payload.content.trim() !== "" &&
          shownLyricsSourcePage(payload, track.id, error) && (
            <div
              data-theater-chrome
              className="shrink-0 px-8 py-3 flex justify-end"
            >
              <LyricsSourceLink
                payload={payload}
                trackId={track.id}
                error={error}
                variant="immersive"
              />
            </div>
          )}
        {follow.browsing && (
          <LyricsResumeButton onClick={follow.backToLine} variant="immersive" />
        )}
      </div>
    </div>
  );
}

/** The interlude dots, sized and aligned like the lines around them. */
function InterludeRow({
  progress,
  align,
}: {
  progress: number;
  align: string;
}) {
  return (
    <li className={`text-3xl md:text-4xl text-white ${align}`}>
      <InterludeDots progress={progress} />
    </li>
  );
}

function CenteredMessage({
  icon,
  text,
  actions,
}: {
  icon?: React.ReactNode;
  text: string;
  actions?: React.ReactNode;
}) {
  return (
    <div className="h-[80vh] flex flex-col items-center justify-center text-center text-white/70">
      {icon && <div className="mb-4">{icon}</div>}
      <p className="text-lg">{text}</p>
      {actions}
    </div>
  );
}
