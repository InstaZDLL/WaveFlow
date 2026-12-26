import {
  useCallback,
  useLayoutEffect,
  useState,
  type CSSProperties,
  type RefObject,
} from "react";

import { useProfileSetting } from "./useProfileSetting";
import { SETTINGS } from "../lib/settingsRegistry";

/**
 * How the floating desktop lyrics window draws its text (issue #582).
 * Edited in Settings → Appearance, read by the overlay window.
 */
export interface DesktopLyricsStyle {
  /** Font size of the current line, in px. The next line is smaller. */
  fontSize: number;
  /** CSS weight of the current line, 100 to 900. The line under it is one
   *  step lighter. A font without that weight draws its nearest one. */
  fontWeight: number;
  /** Space added after each character, in em, so it grows with the text.
   *  `0` is the font's own spacing; below it the characters close up. */
  letterSpacing: number;
  /** Height of each row as a multiple of its font size: what sets the two
   *  rows apart. */
  lineHeight: number;
  /** Colour of text not yet sung, and of the next line. `#rrggbb`. */
  textColor: string;
  /** Colour of the sung part of the current line. `#rrggbb`. */
  highlightColor: string;
  /** Width in px of the dark outline around the glyphs, so light text
   *  stays readable on a light desktop. `0` draws none (#814). */
  outlineWidth: number;
  /** Opacity of the panel behind the text, 0–80 %. 0 floats the text on
   *  the desktop with nothing behind it. */
  backgroundOpacity: number;
  /** Show a line's translation under it, when the lyrics carry one. */
  showTranslation: boolean;
  /** Show the next line under the current one, when there is no
   *  translation to show there. Off, the window is a single line (#735). */
  showNextLine: boolean;
  /** Fade the window out while playback is paused or stopped, and back in
   *  when it resumes (#814). */
  hideOnPause: boolean;
  /** A thin bar along the bottom showing how far into the track playback
   *  is. */
  showProgress: boolean;
  /** Fade the window out a few seconds into a track that has no synced
   *  lyrics, instead of leaving its title and artist up. */
  hideTitle: boolean;
  /** Carry a line too long for the window onto more rows, instead of
   *  shrinking it and then cutting it with an ellipsis. */
  wrapLines: boolean;
}

export const FONT_SIZE_MIN = 20;
export const FONT_SIZE_MAX = 72;
export const FONT_WEIGHT_MIN = 100;
export const FONT_WEIGHT_MAX = 900;
export const FONT_WEIGHT_STEP = 100;
export const LETTER_SPACING_MIN = -0.05;
export const LETTER_SPACING_MAX = 0.5;
export const LETTER_SPACING_STEP = 0.01;
export const LINE_HEIGHT_MIN = 1;
export const LINE_HEIGHT_MAX = 2.5;
export const LINE_HEIGHT_STEP = 0.025;
export const BACKGROUND_OPACITY_MAX = 80;
export const OUTLINE_WIDTH_MAX = 6;

export const DEFAULT_DESKTOP_LYRICS_STYLE: DesktopLyricsStyle =
  SETTINGS["ui.desktop_lyrics_style"].defaultValue;

/**
 * The outline, as text shadows rather than `-webkit-text-stroke`. A
 * stroke is centred on the glyph edge, so it eats into thin letters at
 * small sizes and needs `paint-order` to sit behind the fill, which HTML
 * text does not honour everywhere. Shadows only ever add outside the
 * glyph, on every webview WaveFlow ships in.
 *
 * Sixteen copies around a circle, not eight around a square: past a pixel
 * or two the square's corners stood out from the letter as notches and
 * spikes, which is what made a thick outline look wrong (#814).
 */
export function desktopLyricsOutline(width: number): string | undefined {
  if (width <= 0) return undefined;
  const c = "rgba(0,0,0,0.85)";
  const steps = width <= 1 ? 8 : 16;
  const shadows: string[] = [];
  for (let i = 0; i < steps; i++) {
    const angle = (i / steps) * 2 * Math.PI;
    const x = Math.round(width * Math.cos(angle) * 100) / 100;
    const y = Math.round(width * Math.sin(angle) * 100) / 100;
    shadows.push(`${x}px ${y}px 0 ${c}`);
  }
  return shadows.join(", ");
}

/**
 * The line height below which `truncate` cuts into the glyphs: Tailwind's
 * `leading-snug`, which the overlay was drawn with before the line height
 * was a choice. `leading-tight` already lost the bottom of `g`, `y` and
 * `p` (#673).
 */
const CLIP_SAFE_LINE_HEIGHT = 1.375;

/** Size of the row under the current line, relative to that line. */
export const DESKTOP_LYRICS_SECOND_SCALE = 0.62;

/** The weight of the row under the current line: one step lighter, as
 *  semibold was to bold before the weight was a choice. */
export function desktopLyricsSecondWeight(fontWeight: number): number {
  return Math.max(FONT_WEIGHT_MIN, fontWeight - FONT_WEIGHT_STEP);
}

/** A letter of a script whose letters join: Arabic meem. */
const JOINED_LETTER = "\u0645";

let spacesJoined: boolean | undefined;

/**
 * Whether the engine widens a letter of a joined script under a letter
 * spacing. WebKit does, as it widens every glyph; Blink leaves a run of
 * such a script as it is, as CSS Text allows a browser to. Asked once.
 */
function spacesJoinedLetters(): boolean {
  if (spacesJoined === undefined) {
    const probe = document.createElement("span");
    probe.textContent = JOINED_LETTER;
    probe.style.position = "absolute";
    probe.style.visibility = "hidden";
    probe.style.whiteSpace = "nowrap";
    document.body.appendChild(probe);
    const plain = probe.getBoundingClientRect().width;
    probe.style.letterSpacing = "1em";
    spacesJoined = probe.getBoundingClientRect().width > plain;
    probe.remove();
  }
  return spacesJoined;
}

/** `text` cut into what is drawn as one glyph: a letter with its marks,
 *  an emoji sequence. */
function clusters(text: string): string[] {
  if (typeof Intl !== "undefined" && "Segmenter" in Intl) {
    const segmenter = new Intl.Segmenter(undefined, {
      granularity: "grapheme",
    });
    return Array.from(segmenter.segment(text), (s) => s.segment);
  }
  return Array.from(text);
}

/**
 * Whether the glyph at the right end of a line has the letter spacing
 * after it, which is what the balance in {@link desktopLyricsLineStyle}
 * makes up for.
 *
 * An engine that spaces a joined letter spaces every glyph, and the
 * answer is yes. Under the other kind it depends on the glyph, on what
 * stands beside it (the digits and punctuation of a joined run are left
 * alone with it), and on which glyph the line's direction and its mix of
 * scripts put at the right, which is another one again when a word-timed
 * line is laid out one box a word. None of that is worked out here: the
 * line is asked. A copy of it, so that nothing of the line itself moves,
 * is laid out at its full width, where `truncate` hides no glyph; the
 * cluster furthest right is found with no spacing, then measured again
 * with one. Half of that spacing is asked for: a ligature the spacing
 * undoes changes a width too, by less.
 */
function endsSpaced(line: HTMLElement): boolean {
  if (spacesJoinedLetters()) return true;
  const copy = line.cloneNode(true) as HTMLElement;
  copy.style.position = "absolute";
  copy.style.visibility = "hidden";
  copy.style.width = "max-content";
  copy.style.maxWidth = "none";
  copy.style.letterSpacing = "0";
  line.after(copy);
  const range = document.createRange();
  const texts = document.createTreeWalker(copy, NodeFilter.SHOW_TEXT);
  let end: { node: Text; from: number; to: number; width: number } | null =
    null;
  let right = -Infinity;
  for (let node = texts.nextNode(); node; node = texts.nextNode()) {
    const text = node as Text;
    let from = 0;
    for (const cluster of clusters(text.data)) {
      const to = from + cluster.length;
      range.setStart(text, from);
      range.setEnd(text, to);
      const box = range.getBoundingClientRect();
      // No width: nothing is drawn for it, a space the line collapsed.
      if (box.width > 0 && box.right > right) {
        right = box.right;
        end = { node: text, from, to, width: box.width };
      }
      from = to;
    }
  }
  let spaced = true;
  if (end) {
    copy.style.letterSpacing = "1em";
    range.setStart(end.node, end.from);
    range.setEnd(end.node, end.to);
    const em = parseFloat(getComputedStyle(copy).fontSize);
    spaced = range.getBoundingClientRect().width - end.width > em / 2;
  }
  copy.remove();
  return spaced;
}

/** What of the style a line's box is made from. */
type LineStyle = Pick<
  DesktopLyricsStyle,
  "outlineWidth" | "letterSpacing" | "lineHeight"
>;

/**
 * What the chosen style puts on a line of the overlay, the same for both
 * rows and for the preview in Settings. The weight is left to the caller,
 * since the second row is lighter than the first.
 *
 * **Padding.** The line is `truncate` (unless it wraps), which clips at its padding box, and
 * a padding sized only in `em` is thinner than a wide outline at a small
 * font size (3 px at 20 px against up to {@link OUTLINE_WIDTH_MAX}): the
 * shadow would be cut at the sides and along descenders. Whichever is
 * larger wins.
 *
 * **Line height.** One under {@link CLIP_SAFE_LINE_HEIGHT} would bring the
 * cut descenders back, so the missing height is given back as padding,
 * which the clip follows, and taken off again as a negative margin, which
 * the layout follows: the rows sit as close as asked and are drawn whole.
 *
 * **Letter spacing** goes to the right of every glyph, the rightmost one
 * included, which leaves a centred line half of it off its centre. As
 * much again on the left puts it back. A negative spacing pulls the
 * rightmost glyph past its box instead, so there the padding goes on the
 * right: the line is centred the same way, and the spacing only ever
 * adds padding. Taken off a side, it would leave that side thinner than
 * the outline it is there to hold.
 *
 * Left and right, not start and end: WebKit and Blink put the spacing on
 * the right of a glyph whichever way the line reads, so a right-to-left
 * line has it on its start side. Balanced on the logical start, an
 * Arabic or Hebrew line moved twice as far off its centre as with no
 * balance at all.
 *
 * `balanced` is off for the one kind of line that has nothing after its
 * rightmost glyph, which only the line as laid out can tell: a line on
 * screen takes its style from {@link useDesktopLyricsLineStyle}.
 */
export function desktopLyricsLineStyle(
  style: LineStyle,
  balanced = true,
): CSSProperties {
  const block = `max(0.1em, ${style.outlineWidth}px)`;
  const inline = `max(0.15em, ${style.outlineWidth}px)`;
  const tight = Math.max(0, (CLIP_SAFE_LINE_HEIGHT - style.lineHeight) / 2);
  const wider = balanced ? Math.max(0, style.letterSpacing) : 0;
  const closer = balanced ? Math.max(0, -style.letterSpacing) : 0;
  return {
    lineHeight: style.lineHeight,
    letterSpacing:
      style.letterSpacing !== 0 ? `${style.letterSpacing}em` : undefined,
    textShadow: desktopLyricsOutline(style.outlineWidth),
    paddingBlock: tight > 0 ? `calc(${block} + ${tight}em)` : block,
    paddingLeft: wider > 0 ? `calc(${inline} + ${wider}em)` : inline,
    paddingRight: closer > 0 ? `calc(${inline} + ${closer}em)` : inline,
    marginBlock: tight > 0 ? `${-tight}em` : undefined,
  };
}

/**
 * {@link desktopLyricsLineStyle} for a line on screen. Whether the line
 * has a use for the balance is read off the line once it is laid out,
 * before it is painted, and again when `key` says it is another line.
 */
export function useDesktopLyricsLineStyle(
  line: RefObject<HTMLElement | null>,
  style: LineStyle,
  key: string,
): CSSProperties {
  const [balanced, setBalanced] = useState(true);
  const spaced = style.letterSpacing !== 0;
  useLayoutEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- read off the laid-out line
    if (spaced && line.current) setBalanced(endsSpaced(line.current));
  }, [line, spaced, key]);
  return desktopLyricsLineStyle(style, balanced);
}

const KEY = "ui.desktop_lyrics_style";

/** Window event `useProfileSetting` re-reads on, within one webview. */
export const DESKTOP_LYRICS_STYLE_EVENT =
  "waveflow:desktop-lyrics-style-changed";

const HEX = /^#[0-9a-f]{6}$/i;

function clamp(n: unknown, min: number, max: number, fallback: number) {
  return typeof n === "number" && Number.isFinite(n)
    ? Math.min(max, Math.max(min, Math.round(n)))
    : fallback;
}

/** A number kept inside its range and on its slider's steps. Rounded to
 *  three places afterwards: `7 * 0.01` is `0.07000000000000001`. */
function clampStep(
  n: unknown,
  min: number,
  max: number,
  step: number,
  fallback: number,
) {
  if (typeof n !== "number" || !Number.isFinite(n)) return fallback;
  const snapped = Math.round(n / step) * step;
  return Number(Math.min(max, Math.max(min, snapped)).toFixed(3));
}

/** Field by field, so one bad value (a hand-edited row, a future build's
 *  shape) costs that field its default rather than the whole style. */
export function parseStyle(raw: string | null): DesktopLyricsStyle {
  const d = DEFAULT_DESKTOP_LYRICS_STYLE;
  if (raw == null) return d;
  let parsed: Record<string, unknown>;
  try {
    const value: unknown = JSON.parse(raw);
    if (typeof value !== "object" || value === null) return d;
    parsed = value as Record<string, unknown>;
  } catch {
    return d;
  }
  const color = (v: unknown, fallback: string) =>
    typeof v === "string" && HEX.test(v) ? v : fallback;
  const flag = (v: unknown, fallback: boolean) =>
    typeof v === "boolean" ? v : fallback;
  // Before #814 the outline was an on/off `outline` flag; a style saved
  // then keeps its choice, off as no outline and on as the default width.
  const legacyOutline = parsed.outline === false ? 0 : d.outlineWidth;
  return {
    fontSize: clamp(parsed.fontSize, FONT_SIZE_MIN, FONT_SIZE_MAX, d.fontSize),
    fontWeight: clampStep(
      parsed.fontWeight,
      FONT_WEIGHT_MIN,
      FONT_WEIGHT_MAX,
      FONT_WEIGHT_STEP,
      d.fontWeight,
    ),
    letterSpacing: clampStep(
      parsed.letterSpacing,
      LETTER_SPACING_MIN,
      LETTER_SPACING_MAX,
      LETTER_SPACING_STEP,
      d.letterSpacing,
    ),
    lineHeight: clampStep(
      parsed.lineHeight,
      LINE_HEIGHT_MIN,
      LINE_HEIGHT_MAX,
      LINE_HEIGHT_STEP,
      d.lineHeight,
    ),
    textColor: color(parsed.textColor, d.textColor),
    highlightColor: color(parsed.highlightColor, d.highlightColor),
    outlineWidth: clamp(
      parsed.outlineWidth,
      0,
      OUTLINE_WIDTH_MAX,
      legacyOutline,
    ),
    backgroundOpacity: clamp(
      parsed.backgroundOpacity,
      0,
      BACKGROUND_OPACITY_MAX,
      d.backgroundOpacity,
    ),
    showTranslation: flag(parsed.showTranslation, d.showTranslation),
    showNextLine: flag(parsed.showNextLine, d.showNextLine),
    hideOnPause: flag(parsed.hideOnPause, d.hideOnPause),
    showProgress: flag(parsed.showProgress, d.showProgress),
    hideTitle: flag(parsed.hideTitle, d.hideTitle),
    wrapLines: flag(parsed.wrapLines, d.wrapLines),
  };
}

/**
 * Per-profile desktop lyrics style, `profile_setting['ui.desktop_lyrics_style']`.
 * Concurrency, rollback, profile isolation and the cross-window notice
 * all come from [`useProfileSetting`](./useProfileSetting.ts). This hook
 * carried its own copy of that notice until #741 made it general (#743).
 */
export function useDesktopLyricsStyle() {
  const { value, ready, setValue } = useProfileSetting<DesktopLyricsStyle>({
    key: KEY,
    defaultValue: DEFAULT_DESKTOP_LYRICS_STYLE,
    parse: parseStyle,
    serialize: (style) => JSON.stringify(style),
    valueType: "json",
    event: DESKTOP_LYRICS_STYLE_EVENT,
    label: "useDesktopLyricsStyle",
  });

  const update = useCallback(
    (patch: Partial<DesktopLyricsStyle>) => {
      void setValue((previous) => ({ ...previous, ...patch }));
    },
    [setValue],
  );

  const reset = useCallback(() => {
    void setValue(DEFAULT_DESKTOP_LYRICS_STYLE);
  }, [setValue]);

  return { style: value, ready, update, reset };
}
