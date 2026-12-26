import {
  Fragment,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import { useTranslation } from "react-i18next";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Lock, X } from "lucide-react";

import { usePlayer } from "../../hooks/usePlayer";
import { usePlayerPosition } from "../../hooks/usePlayerPosition";
import { useTrackLyrics } from "../../hooks/useTrackLyrics";
import { useKaraokeWordFill } from "../../hooks/useKaraokeWordFill";
import {
  DESKTOP_LYRICS_SECOND_SCALE,
  desktopLyricsSecondWeight,
  useDesktopLyricsLineStyle,
  useDesktopLyricsStyle,
  type DesktopLyricsStyle,
} from "../../hooks/useDesktopLyricsStyle";
import { useDesktopLyricsStatus } from "../../hooks/useDesktopLyricsStatus";
import {
  closeDesktopLyrics,
  setDesktopLyricsBounds,
} from "../../lib/tauri/desktopLyrics";
import { type LyricsLine, wordSeparators } from "../../lib/tauri/lyrics";

/** The API declares this type but does not export it. */
type ResizeDirection = Parameters<
  ReturnType<typeof getCurrentWindow>["startResizeDragging"]
>[0];

/** How close to the window's edge, in px, a press resizes rather than
 *  moves it. */
const RESIZE_EDGE = 8;

/**
 * The window edge — or corner — under a point, or `null` inside.
 *
 * The overlay is undecorated and every press on it starts a window drag,
 * so nothing was left to grab the sides with: the window could not be
 * widened, and a long line was cut (#735). A press this close to an edge
 * resizes instead, and the cursor says so first.
 */
function edgeAt(x: number, y: number): ResizeDirection | null {
  const w = window.innerWidth;
  const h = window.innerHeight;
  const north = y < RESIZE_EDGE;
  const south = y >= h - RESIZE_EDGE;
  const west = x < RESIZE_EDGE;
  const east = x >= w - RESIZE_EDGE;
  if (north && west) return "NorthWest";
  if (north && east) return "NorthEast";
  if (south && west) return "SouthWest";
  if (south && east) return "SouthEast";
  if (north) return "North";
  if (south) return "South";
  if (west) return "West";
  if (east) return "East";
  return null;
}

const EDGE_CURSOR: Record<ResizeDirection, string> = {
  North: "ns-resize",
  South: "ns-resize",
  East: "ew-resize",
  West: "ew-resize",
  NorthEast: "nesw-resize",
  SouthWest: "nesw-resize",
  NorthWest: "nwse-resize",
  SouthEast: "nwse-resize",
};

/** How far a line may shrink to fit the window before it is cut with an
 *  ellipsis instead: below this it stops being readable at a glance. */
const MIN_FIT_SCALE = 0.6;

/** The steps between full size and that floor a wrapped text is tried at. */
const WRAP_FIT_STEP = 0.05;

/** How long the title and artist stay up over a track without synced
 *  lyrics, when they are asked to go (`hideTitle`), in ms. */
const TITLE_SHOWN_MS = 5000;

/** Space between the lyrics and the progress bar, in px. */
const PROGRESS_GAP = 6.4;

/**
 * Both lines share this: one line, cut with an ellipsis only past
 * {@link MIN_FIT_SCALE}.
 *
 * `truncate` clips at the element's box, and `leading-tight` made that box
 * shorter than the glyphs: the bottom of `g`, `y` and `p` was cut off, on
 * Linux in particular where the font's descent is deeper (#673). The line
 * height, the letter spacing and the padding that keeps descenders and
 * the outline inside the box at any of their values are set inline, from
 * `desktopLyricsLineStyle`.
 */
const LINE_CLASS = "desktop-lyrics-line max-w-full truncate text-center";

/** The same line when it may take several rows (`wrapLines`): nothing
 *  clips it, a single word wider than the window breaks too, and the rows
 *  share the text out rather than leave one word on the last. */
const WRAPPED_LINE_CLASS =
  "desktop-lyrics-line max-w-full wrap-anywhere text-balance text-center";

/**
 * The floating desktop lyrics window (issue #582): the line being sung,
 * and under it either that line's translation or the next line.
 *
 * It follows the song and nothing else. There is no scrolling list, no
 * seeking and no editing — those stay in the main window — because the
 * window is meant to sit over other applications and be read at a
 * glance, and because while it is locked it cannot receive a click at
 * all.
 *
 * Unlocked, hovering shows a frame, a lock button and a close button,
 * and dragging anywhere moves the window. Locked, the backend has turned
 * mouse input off entirely, so nothing here can offer a way back:
 * unlocking happens from the tray, the player bar's "⋯" menu or
 * Settings.
 */
export function DesktopLyrics() {
  const { t } = useTranslation();
  const { currentTrack, playbackState, durationMs } = usePlayer();
  const { lrcLines, isSynced, isFetching, activeIndex, activeWordIndex } =
    useTrackLyrics();
  const { style } = useDesktopLyricsStyle();
  const { status, setLocked } = useDesktopLyricsStatus();
  const [hovered, setHovered] = useState(false);
  const [focusedWithin, setFocusedWithin] = useState(false);
  const [edge, setEdge] = useState<ResizeDirection | null>(null);

  usePersistBounds();

  const activeLine: LyricsLine | undefined =
    isSynced && activeIndex >= 0 ? lrcLines[activeIndex] : undefined;
  const wordFillRef = useKaraokeWordFill(activeLine?.words?.[activeWordIndex]);

  // What the two rows say. Unsynced lyrics cannot follow the song, so
  // they are not shown here at all: the title and artist stand in, the
  // same as before the first line and when nothing is playing.
  let second: string | null = null;
  let first: ReactNode;
  if (activeLine) {
    first = renderLine(
      activeLine,
      activeWordIndex,
      wordFillRef,
      style.wrapLines,
    );
    // The row under the line: its translation, or — unless that preview
    // is turned off (#735) — the next line. A line the LRC stamped with
    // this one (#821) is its translation as far as the file is concerned;
    // only the first fits the overlay's two rows.
    const translation = activeLine.translation ?? activeLine.companions?.[0];
    second =
      style.showTranslation && translation
        ? translation
        : style.showNextLine
          ? (lrcLines[activeIndex + 1]?.text ?? null)
          : null;
  } else if (currentTrack) {
    first = currentTrack.title;
    second =
      isSynced && style.showNextLine
        ? (lrcLines[0]?.text ?? null)
        : (currentTrack.artist_name ?? null);
  } else {
    first = "WaveFlow";
  }

  // The title and artist stand in for the whole of a track without synced
  // lyrics; asked to go, they do after a few seconds. Counted from the end
  // of the lookup, so lyrics found late still find the window up. A radio
  // keeps one id from song to song, hence the title and artist in the key.
  const titleGone = useElapsed(
    style.hideTitle && currentTrack && !isSynced && !isFetching
      ? `${currentTrack.id}:${currentTrack.artist_name ?? ""}:${currentTrack.title}`
      : null,
    TITLE_SHOWN_MS,
  );

  // What changes a line's natural width besides its text, so it is
  // measured again.
  const fitStyle = `${style.outlineWidth}:${style.letterSpacing}:${style.fontWeight}`;
  // Focus counts as much as the pointer: the buttons are reachable from
  // the keyboard, and a frame that only appears under the mouse would
  // leave a keyboard user tabbing through controls they cannot see.
  const showChrome = (hovered || focusedWithin) && !status.locked;
  const background = showChrome
    ? Math.max(style.backgroundOpacity, 35)
    : style.backgroundOpacity;
  // Faded out while nothing is being played, or once the title has been
  // up long enough, when the user asked for it
  // (#814). `loading` is the gap between two tracks, not a pause: the
  // window stays up through it. The frame brings it back under the
  // pointer, so an unlocked window the user cannot see can still be
  // found, moved and closed.
  const faded =
    !showChrome &&
    (titleGone ||
      (style.hideOnPause &&
        (playbackState === "paused" ||
          playbackState === "idle" ||
          playbackState === "ended")));

  const progressThickness =
    style.showProgress && durationMs > 0
      ? Math.max(3, Math.round(style.fontSize / 12))
      : 0;
  const firstKey = `${fitStyle}:${currentTrack?.id ?? ""}:${activeIndex}:${activeLine?.text ?? currentTrack?.title ?? ""}`;
  const firstStyle: CSSProperties = {
    fontWeight: style.fontWeight,
    color:
      activeLine && !activeLine.words?.length
        ? "var(--dl-highlight)"
        : "var(--dl-text)",
  };
  const secondStyle: CSSProperties = {
    fontWeight: desktopLyricsSecondWeight(style.fontWeight),
    color: "var(--dl-text)",
    opacity: 0.85,
  };

  const rootStyle: CSSProperties = {
    backgroundColor: `rgba(0, 0, 0, ${background / 100})`,
    "--dl-text": style.textColor,
    "--dl-highlight": style.highlightColor,
  } as CSSProperties;

  return (
    // Two layers. This outer one is square and fills the window: it takes
    // the pointer, so the resize corners are inside it — a rounded box is
    // hit-tested along its curve, and a press in a corner would miss it.
    // The inner one carries the rounded panel and the text.
    <div
      className={`h-screen w-screen select-none ${
        showChrome ? "cursor-move" : "cursor-default"
      }`}
      style={showChrome && edge ? { cursor: EDGE_CURSOR[edge] } : undefined}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => {
        setHovered(false);
        setEdge(null);
      }}
      onMouseMove={(e) => {
        if (status.locked) return;
        const next = edgeAt(e.clientX, e.clientY);
        if (next !== edge) setEdge(next);
      }}
      onFocus={() => setFocusedWithin(true)}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
          setFocusedWithin(false);
        }
      }}
      onMouseDown={(e) => {
        if (e.button !== 0 || status.locked) return;
        if ((e.target as HTMLElement).closest("button")) return;
        const direction = edgeAt(e.clientX, e.clientY);
        if (direction) {
          getCurrentWindow()
            .startResizeDragging(direction)
            .catch((err) =>
              console.error("[DesktopLyrics] startResizeDragging failed", err),
            );
          return;
        }
        getCurrentWindow()
          .startDragging()
          .catch((err) =>
            console.error("[DesktopLyrics] startDragging failed", err),
          );
      }}
    >
      <div
        className={`group relative flex h-full w-full flex-col items-center justify-center overflow-hidden rounded-2xl px-6 transition-[opacity,background-color] duration-500 motion-reduce:transition-none ${
          showChrome ? "ring-1 ring-inset ring-white/25" : ""
        } ${faded ? "opacity-0" : "opacity-100"}`}
        style={rootStyle}
      >
        {/* Mounted whenever unlocked, not only while shown, so the buttons
          stay in the tab order; locked, the window takes no input at all. */}
        {!status.locked && (
          <div
            className={`absolute end-2 top-2 flex items-center gap-1 transition-opacity ${
              showChrome ? "opacity-100" : "opacity-0"
            }`}
          >
            <button
              type="button"
              onClick={() => setLocked(true)}
              aria-label={t("desktopLyrics.lock")}
              title={t("desktopLyrics.lockHint")}
              className="rounded-full p-1.5 text-white/80 hover:bg-white/15 hover:text-white"
            >
              <Lock size={14} />
            </button>
            <button
              type="button"
              onClick={() => {
                closeDesktopLyrics().catch((err) =>
                  console.error("[DesktopLyrics] close failed", err),
                );
              }}
              aria-label={t("common.close")}
              title={t("common.close")}
              className="rounded-full p-1.5 text-white/80 hover:bg-white/15 hover:text-white"
            >
              <X size={14} />
            </button>
          </div>
        )}

        {style.wrapLines ? (
          <WrappedLines
            size={style.fontSize}
            firstKey={firstKey}
            look={style}
            firstStyle={firstStyle}
            second={second}
            secondStyle={secondStyle}
            reserved={
              progressThickness > 0 ? progressThickness + PROGRESS_GAP : 0
            }
          >
            {first}
          </WrappedLines>
        ) : (
          <>
            <FitLine
              size={style.fontSize}
              fitKey={firstKey}
              look={style}
              className={LINE_CLASS}
              style={firstStyle}
            >
              {first}
            </FitLine>
            {second && (
              <FitLine
                size={Math.round(style.fontSize * DESKTOP_LYRICS_SECOND_SCALE)}
                fitKey={`${fitStyle}:${second}`}
                look={style}
                className={LINE_CLASS}
                style={secondStyle}
              >
                {second}
              </FitLine>
            )}
          </>
        )}
        {progressThickness > 0 && (
          <ProgressBar
            durationMs={durationMs}
            thickness={progressThickness}
            outlined={style.outlineWidth > 0}
          />
        )}
      </div>
    </div>
  );
}

/**
 * How far into the track playback is, as a thin bar under the lyrics.
 * Its own component so the position, which ticks four times a second,
 * re-renders this bar and not the lines above it. Hidden for a stream
 * with no length (radio), where there is nothing to measure against.
 */
function ProgressBar({
  durationMs,
  thickness,
  outlined,
}: {
  durationMs: number;
  thickness: number;
  outlined: boolean;
}) {
  const positionMs = usePlayerPosition();
  const fraction = Math.min(1, Math.max(0, positionMs / durationMs));
  return (
    <div
      aria-hidden="true"
      className="w-full shrink-0 overflow-hidden rounded-full"
      style={{
        marginTop: PROGRESS_GAP,
        height: thickness,
        // The track in the text colour, faint; a dark rim when the text
        // has an outline, so the bar stays visible on a light desktop too.
        backgroundColor: "color-mix(in srgb, var(--dl-text) 25%, transparent)",
        boxShadow: outlined ? "0 0 0 1px rgba(0,0,0,0.55)" : undefined,
      }}
    >
      <div
        className="h-full w-full origin-left rounded-full transition-transform duration-250 ease-linear motion-reduce:transition-none"
        style={{
          backgroundColor: "var(--dl-highlight)",
          transform: `scaleX(${fraction})`,
        }}
      />
    </div>
  );
}

/**
 * One line of the overlay, shrunk to fit the window when it is too long
 * at the chosen size (#673), down to {@link MIN_FIT_SCALE}. Past that it
 * keeps the floor and `truncate` cuts it.
 *
 * The line takes its direction from its own text (`dir="auto"`): bidi
 * sees a word-timed line's boxes as neutral objects, so in a left-to-right
 * block an Arabic line's words would be laid out backwards, and `truncate`
 * would cut its start instead of its end.
 *
 * The natural width is measured at the chosen size, not the size last
 * applied: measuring the already-shrunk line would find it fits and grow
 * it back, and the two would alternate. The inline size is restored right
 * after, so React's own value is the one left in place. `fitKey` changes
 * with the text, the observer covers the window being resized, and a font
 * finishing its load refits too.
 */
function FitLine({
  size,
  fitKey,
  look,
  className,
  style,
  children,
}: {
  size: number;
  fitKey: string;
  look: DesktopLyricsStyle;
  className: string;
  style: CSSProperties;
  children: ReactNode;
}) {
  const ref = useRef<HTMLParagraphElement>(null);
  const [scale, setScale] = useState(1);
  // The box of the line, its balance for the letter spacing read off the
  // line itself. That padding is part of the width fitted below.
  const lineStyle = useDesktopLyricsLineStyle(ref, look, fitKey);
  const { paddingLeft, paddingRight } = lineStyle;

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const fit = () => {
      const applied = el.style.fontSize;
      el.style.fontSize = `${size}px`;
      const natural = el.scrollWidth;
      const room = el.clientWidth;
      // Both widths include the padding, which does not shrink with the
      // font when the outline width sets it: scaling it along with the
      // text would leave the line a few px too wide, and cut. Only the
      // text scales, so only the text is compared. An `em` padding does
      // shrink, which errs toward a line slightly smaller than needed.
      const computed = getComputedStyle(el);
      const pad =
        parseFloat(computed.paddingLeft) + parseFloat(computed.paddingRight);
      el.style.fontSize = applied;
      const text = natural - pad;
      const textRoom = room - pad;
      const next =
        natural > room && text > 0
          ? Math.max(MIN_FIT_SCALE, Math.max(0, textRoom) / text)
          : 1;
      // Always the measured value: the measurement is taken at the chosen
      // size, so it cannot feed back on itself, and rounding a slight
      // overflow away would leave that line cut by a letter.
      setScale(next);
    };
    fit();
    const observer = new ResizeObserver(fit);
    observer.observe(el.parentElement ?? el);
    // The fonts come from `@fontsource` and load after the first paint.
    // A first fit taken in the fallback face is wrong once the real one
    // arrives, and a font swap resizes nothing the observer watches.
    let active = true;
    const refit = () => {
      if (active) fit();
    };
    void document.fonts.ready.then(refit);
    document.fonts.addEventListener("loadingdone", refit);
    return () => {
      active = false;
      observer.disconnect();
      document.fonts.removeEventListener("loadingdone", refit);
    };
  }, [size, fitKey, paddingLeft, paddingRight]);

  return (
    <p
      ref={ref}
      dir="auto"
      className={className}
      style={{ ...lineStyle, ...style, fontSize: size * scale }}
    >
      {children}
    </p>
  );
}

/** The font size of a wrapped row: its own, times the scale the two rows
 *  share, which `WrappedLines` puts on the element that holds them. */
function wrappedSize(size: number): string {
  return `calc(${size}px * var(--dl-scale))`;
}

/**
 * The two rows when a long line may wrap: drawn at the chosen size, on as
 * many rows as the window's width asks for. The window keeps the height
 * the user gave it, so what can run out is that: the two rows then shrink
 * together, down to {@link MIN_FIT_SCALE}, and past that the row under the
 * line (its translation, or the next line) goes, for the line itself to
 * have the room. A window too low even for that shows the top of the line.
 *
 * Measured like {@link FitLine}: from the chosen size every time, never
 * from the size last applied, so it cannot oscillate, and with what React
 * set put back before it returns.
 */
function WrappedLines({
  size,
  firstKey,
  look,
  firstStyle,
  second,
  secondStyle,
  reserved,
  children,
}: {
  size: number;
  /** Changes with the line and with what changes its width. */
  firstKey: string;
  look: DesktopLyricsStyle;
  firstStyle: CSSProperties;
  second: string | null;
  secondStyle: CSSProperties;
  /** Height the progress bar takes under the rows, in px. */
  reserved: number;
  children: ReactNode;
}) {
  const holderRef = useRef<HTMLDivElement>(null);
  const firstRef = useRef<HTMLParagraphElement>(null);
  const secondRef = useRef<HTMLParagraphElement>(null);
  const [fit, setFit] = useState({ scale: 1, second: true });
  const secondKey = `${firstKey}:${second}`;
  const firstLook = useDesktopLyricsLineStyle(firstRef, look, firstKey);
  const secondLook = useDesktopLyricsLineStyle(secondRef, look, secondKey);

  useLayoutEffect(() => {
    const holder = holderRef.current;
    const row = firstRef.current;
    const panel = holder?.parentElement;
    if (!holder || !row || !panel) return;
    const measure = () => {
      const under = secondRef.current;
      const applied = holder.style.getPropertyValue("--dl-scale");
      const shown = under?.style.display ?? "";
      const room = panel.clientHeight - reserved;
      const fits = (scale: number, withSecond: boolean) => {
        holder.style.setProperty("--dl-scale", String(scale));
        const last = withSecond && under ? under : row;
        // Box to box, not the holder's height: a tight line spacing takes
        // it off the rows as a negative margin, and the glyphs are drawn
        // in the padding that makes up for it.
        return (
          last.getBoundingClientRect().bottom -
            row.getBoundingClientRect().top <=
          room
        );
      };
      const largest = (withSecond: boolean): number | null => {
        if (under) under.style.display = withSecond ? "" : "none";
        const steps = Math.round((1 - MIN_FIT_SCALE) / WRAP_FIT_STEP);
        for (let i = 0; i <= steps; i++) {
          const scale = Number((1 - i * WRAP_FIT_STEP).toFixed(2));
          if (fits(scale, withSecond)) return scale;
        }
        return null;
      };
      const both = largest(true);
      const next =
        both != null
          ? { scale: both, second: true }
          : { scale: largest(false) ?? MIN_FIT_SCALE, second: false };
      holder.style.setProperty("--dl-scale", applied);
      if (under) under.style.display = shown;
      setFit((prev) =>
        prev.scale === next.scale && prev.second === next.second ? prev : next,
      );
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(panel);
    let active = true;
    const refit = () => {
      if (active) measure();
    };
    void document.fonts.ready.then(refit);
    document.fonts.addEventListener("loadingdone", refit);
    return () => {
      active = false;
      observer.disconnect();
      document.fonts.removeEventListener("loadingdone", refit);
    };
  }, [
    size,
    secondKey,
    reserved,
    look.lineHeight,
    firstLook.paddingLeft,
    firstLook.paddingRight,
    secondLook.paddingLeft,
    secondLook.paddingRight,
  ]);

  return (
    <div
      ref={holderRef}
      className="flex min-h-0 w-full flex-col items-center"
      style={{ "--dl-scale": fit.scale } as CSSProperties}
    >
      <p
        ref={firstRef}
        dir="auto"
        className={`${WRAPPED_LINE_CLASS} shrink-0`}
        style={{ ...firstLook, ...firstStyle, fontSize: wrappedSize(size) }}
      >
        {children}
      </p>
      {second && (
        <p
          ref={secondRef}
          dir="auto"
          className={`${WRAPPED_LINE_CLASS} shrink-0`}
          style={{
            ...secondLook,
            ...secondStyle,
            fontSize: wrappedSize(
              Math.round(size * DESKTOP_LYRICS_SECOND_SCALE),
            ),
            display: fit.second ? undefined : "none",
          }}
        >
          {second}
        </p>
      )}
    </div>
  );
}

/** Whether `key` has been the same for `ms`. `null` never has; another key
 *  starts over. */
function useElapsed(key: string | null, ms: number): boolean {
  const [elapsed, setElapsed] = useState<string | null>(null);
  useEffect(() => {
    if (key === null) return;
    const timer = window.setTimeout(() => setElapsed(key), ms);
    return () => {
      window.clearTimeout(timer);
      setElapsed(null);
    };
  }, [key, ms]);
  return key !== null && elapsed === key;
}

/** Scripts written without spaces between their words, where a line may
 *  break after any character. */
const UNSPACED_SCRIPT =
  /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}]/u;

/**
 * The current line, word by word when it is word-timed: words already
 * sung take the highlight colour, the one being sung fills across, the
 * rest keep the text colour. Same two-layer technique as the immersive
 * column (`.karaoke-word` in `app.css`).
 *
 * `wraps`: the line may take several rows. Each timed part is a box of its
 * own, and a row may break between any two boxes: a word sung in parts
 * (`Hel` + `lo`) is held together in one more box, which only breaks when
 * the word alone is wider than the window.
 */
function renderLine(
  line: LyricsLine,
  activeWordIndex: number,
  wordFillRef: (el: HTMLElement | null) => void,
  wraps: boolean,
) {
  if (!line.words || line.words.length === 0) return line.text || " ";
  const separators = wordSeparators(line.words);
  const parts = line.words.map((word, wi) => {
    const sung = wi < activeWordIndex;
    const active = wi === activeWordIndex;
    return (
      <Fragment key={wi}>
        <span className="karaoke-word">
          <span style={{ color: sung ? "var(--dl-highlight)" : undefined }}>
            {word.text}
          </span>
          {active && (
            <span
              ref={wordFillRef}
              aria-hidden="true"
              className="karaoke-word__fill"
              style={{ color: "var(--dl-highlight)" }}
            >
              {word.text}
            </span>
          )}
        </span>
        {!wraps && separators[wi]}
      </Fragment>
    );
  });
  if (!wraps) return parts;
  const rows: ReactNode[] = [];
  let from = 0;
  separators.forEach((separator, wi) => {
    if (separator === "" && wi < parts.length - 1) return;
    const word = parts.slice(from, wi + 1);
    const text = line.words?.slice(from, wi + 1).map((w) => w.text) ?? [];
    rows.push(
      <Fragment key={from}>
        {word.length > 1 && !UNSPACED_SCRIPT.test(text.join("")) ? (
          <span className="inline-block max-w-full">{word}</span>
        ) : (
          word
        )}
        {separator}
      </Fragment>,
    );
    from = wi + 1;
  });
  return rows;
}

/**
 * Save position and size a moment after the user stops moving or
 * resizing, like the mini-player: `onMoved` fires continuously during a
 * drag, and the backend reads the last saved rectangle when it next
 * creates the window.
 */
function usePersistBounds() {
  useEffect(() => {
    const win = getCurrentWindow();
    let timer: number | null = null;
    const offs: Array<() => void> = [];
    let cancelled = false;

    const schedule = () => {
      if (timer != null) window.clearTimeout(timer);
      timer = window.setTimeout(async () => {
        try {
          const scale = await win.scaleFactor();
          const pos = await win.outerPosition();
          const size = await win.outerSize();
          await setDesktopLyricsBounds({
            x: pos.x / scale,
            y: pos.y / scale,
            width: size.width / scale,
            height: size.height / scale,
          });
        } catch (err) {
          console.error("[DesktopLyrics] persist bounds failed", err);
        }
      }, 300);
    };

    for (const subscribe of [win.onMoved.bind(win), win.onResized.bind(win)]) {
      subscribe(schedule)
        .then((off) => {
          if (cancelled) off();
          else offs.push(off);
        })
        .catch((err) =>
          console.error("[DesktopLyrics] bounds listener failed", err),
        );
    }

    return () => {
      cancelled = true;
      if (timer != null) window.clearTimeout(timer);
      for (const off of offs) off();
    };
  }, []);
}
