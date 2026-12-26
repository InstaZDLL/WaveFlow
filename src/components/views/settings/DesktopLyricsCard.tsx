import { useRef, type CSSProperties, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Lock, MessageSquareQuote, RotateCcw } from "lucide-react";

import { ToggleSwitch } from "../../common/ToggleSwitch";
import { useDesktopLyricsStatus } from "../../../hooks/useDesktopLyricsStatus";
import {
  BACKGROUND_OPACITY_MAX,
  DESKTOP_LYRICS_SECOND_SCALE,
  FONT_SIZE_MAX,
  FONT_SIZE_MIN,
  FONT_WEIGHT_MAX,
  FONT_WEIGHT_MIN,
  FONT_WEIGHT_STEP,
  LETTER_SPACING_MAX,
  LETTER_SPACING_MIN,
  LETTER_SPACING_STEP,
  LINE_HEIGHT_MAX,
  LINE_HEIGHT_MIN,
  LINE_HEIGHT_STEP,
  OUTLINE_WIDTH_MAX,
  desktopLyricsSecondWeight,
  useDesktopLyricsLineStyle,
  useDesktopLyricsStyle,
  type DesktopLyricsStyle,
} from "../../../hooks/useDesktopLyricsStyle";

/** The preview's ceiling, in px: the card is narrower than the overlay,
 *  and past this a large size would show less of the line, not more. */
const PREVIEW_FONT_SIZE_MAX = 40;

/**
 * Settings → Appearance → Desktop lyrics (issue #582): open the floating
 * window, lock it, and choose how its text looks.
 *
 * The lock lives here as well as in the tray and the player bar's "⋯"
 * menu for one reason: a locked window ignores the mouse, so every place
 * that can lock it must be a place that can unlock it.
 */
export function DesktopLyricsCard() {
  const { t } = useTranslation();
  const { status, known, toggleOpen, setLocked } = useDesktopLyricsStatus();
  const { style, ready, update, reset } = useDesktopLyricsStyle();
  const previewSung = t("settings.desktopLyrics.previewSung");
  const previewUnsung = t("settings.desktopLyrics.previewUnsung");
  const previewNext = t("settings.desktopLyrics.previewNext");
  const previewSize = Math.min(style.fontSize, PREVIEW_FONT_SIZE_MAX);
  // Letter spacing is a share of the font size; said as a percentage, the
  // way the background's opacity is.
  const letterSpacingText = `${Math.round(style.letterSpacing * 100)}%`;

  return (
    <section
      aria-label={t("desktopLyrics.title")}
      className="px-4 py-3 space-y-4"
    >
      <div className="flex items-start justify-between gap-3">
        <span className="flex items-start gap-4 min-w-0">
          <MessageSquareQuote
            size={16}
            className="settings-row-icon"
            aria-hidden="true"
          />
          <span className="min-w-0">
            <span className="block text-sm font-medium text-zinc-900 dark:text-white">
              {t("desktopLyrics.title")}
            </span>
            <span className="block text-xs mt-0.5 settings-description">
              {t("settings.desktopLyrics.subtitle")}
            </span>
          </span>
        </span>
        <ToggleSwitch
          enabled={known ? status.open : null}
          onToggle={toggleOpen}
          label={t("desktopLyrics.title")}
        />
      </div>

      <div className="flex items-start justify-between gap-3">
        <span className="flex items-start gap-4 min-w-0">
          <Lock size={16} className="settings-row-icon" aria-hidden="true" />
          <span className="min-w-0">
            <span className="block text-sm font-medium text-zinc-900 dark:text-white">
              {t("desktopLyrics.lock")}
            </span>
            <span className="block text-xs mt-0.5 settings-description">
              {t("desktopLyrics.lockHint")}
            </span>
          </span>
        </span>
        <ToggleSwitch
          enabled={known ? status.locked : null}
          onToggle={() => setLocked(!status.locked)}
          label={t("desktopLyrics.lock")}
          disabled={!status.open}
        />
      </div>

      {status.wayland && (
        <p className="text-xs settings-description">
          {t("settings.desktopLyrics.waylandNote")}
        </p>
      )}

      {/* Preview on a fixed dark ground: the overlay floats over whatever
          is on the desktop, and this is closer to that than the settings
          page's own background would be. */}
      <div
        aria-hidden="true"
        className="rounded-xl bg-zinc-800 bg-[linear-gradient(135deg,#3f3f46,#18181b)] px-4 py-5 text-center overflow-hidden"
      >
        {/* A flex column, as the overlay is: in a block the negative
            margins a tight line spacing puts on the two rows would
            collapse into one, and the rows would sit further apart here
            than in the window. */}
        <div
          className="inline-flex max-w-full flex-col rounded-lg px-3 py-2"
          style={{
            backgroundColor: `rgba(0,0,0,${style.backgroundOpacity / 100})`,
          }}
        >
          <PreviewLine
            look={style}
            text={`${previewSung} ${previewUnsung}`}
            style={{ fontSize: previewSize, fontWeight: style.fontWeight }}
          >
            <span style={{ color: style.highlightColor }}>{previewSung}</span>{" "}
            <span style={{ color: style.textColor }}>{previewUnsung}</span>
          </PreviewLine>
          {/* The row under the line, as the overlay draws it: the line
              spacing is the distance between the two, and one row alone
              would not show it. Shown whenever the overlay can have that
              row, which a translation fills as well as the next line. */}
          {(style.showNextLine || style.showTranslation) && (
            <PreviewLine
              look={style}
              text={previewNext}
              style={{
                fontSize: Math.round(previewSize * DESKTOP_LYRICS_SECOND_SCALE),
                fontWeight: desktopLyricsSecondWeight(style.fontWeight),
                color: style.textColor,
                opacity: 0.85,
              }}
            >
              {previewNext}
            </PreviewLine>
          )}
          {style.showProgress && (
            <div
              className="mt-1.5 h-[3px] w-full overflow-hidden rounded-full"
              style={{ backgroundColor: `${style.textColor}40` }}
            >
              <div
                className="h-full w-2/5 rounded-full"
                style={{ backgroundColor: style.highlightColor }}
              />
            </div>
          )}
        </div>
      </div>

      <fieldset disabled={!ready} className="grid gap-3 @xl:grid-cols-2">
        <legend className="sr-only">
          {t("settings.organization.groups.desktopLyrics")}
        </legend>
        <label className="flex flex-col gap-1 text-sm text-zinc-700 dark:text-zinc-200">
          <span className="flex justify-between">
            {t("settings.desktopLyrics.fontSize")}
            <span className="tabular-nums text-zinc-500">
              {style.fontSize}px
            </span>
          </span>
          <input
            type="range"
            min={FONT_SIZE_MIN}
            max={FONT_SIZE_MAX}
            step={2}
            value={style.fontSize}
            onChange={(e) => update({ fontSize: Number(e.target.value) })}
            className="accent-emerald-500"
          />
        </label>

        <label className="flex flex-col gap-1 text-sm text-zinc-700 dark:text-zinc-200">
          <span className="flex justify-between">
            {t("settings.desktopLyrics.fontWeight")}
            <span className="tabular-nums text-zinc-500">
              {style.fontWeight}
            </span>
          </span>
          <input
            type="range"
            min={FONT_WEIGHT_MIN}
            max={FONT_WEIGHT_MAX}
            step={FONT_WEIGHT_STEP}
            value={style.fontWeight}
            onChange={(e) => update({ fontWeight: Number(e.target.value) })}
            className="accent-emerald-500"
          />
        </label>

        <label className="flex flex-col gap-1 text-sm text-zinc-700 dark:text-zinc-200">
          <span className="flex justify-between">
            {t("settings.desktopLyrics.letterSpacing")}
            <span className="tabular-nums text-zinc-500">
              {letterSpacingText}
            </span>
          </span>
          <input
            type="range"
            min={LETTER_SPACING_MIN}
            max={LETTER_SPACING_MAX}
            step={LETTER_SPACING_STEP}
            value={style.letterSpacing}
            aria-valuetext={letterSpacingText}
            onChange={(e) => update({ letterSpacing: Number(e.target.value) })}
            className="accent-emerald-500"
          />
        </label>

        <label className="flex flex-col gap-1 text-sm text-zinc-700 dark:text-zinc-200">
          <span className="flex justify-between">
            {t("settings.desktopLyrics.lineHeight")}
            <span className="tabular-nums text-zinc-500">
              {style.lineHeight}
            </span>
          </span>
          <input
            type="range"
            min={LINE_HEIGHT_MIN}
            max={LINE_HEIGHT_MAX}
            step={LINE_HEIGHT_STEP}
            value={style.lineHeight}
            onChange={(e) => update({ lineHeight: Number(e.target.value) })}
            className="accent-emerald-500"
          />
        </label>

        <label className="flex items-center justify-between gap-3 text-sm text-zinc-700 dark:text-zinc-200">
          {t("settings.desktopLyrics.textColor")}
          <input
            type="color"
            value={style.textColor}
            onChange={(e) => update({ textColor: e.target.value })}
            className="h-8 w-12 cursor-pointer rounded border border-zinc-200 dark:border-zinc-700 bg-transparent"
          />
        </label>

        <label className="flex items-center justify-between gap-3 text-sm text-zinc-700 dark:text-zinc-200">
          {t("settings.desktopLyrics.highlightColor")}
          <input
            type="color"
            value={style.highlightColor}
            onChange={(e) => update({ highlightColor: e.target.value })}
            className="h-8 w-12 cursor-pointer rounded border border-zinc-200 dark:border-zinc-700 bg-transparent"
          />
        </label>

        <label className="flex flex-col gap-1 text-sm text-zinc-700 dark:text-zinc-200">
          <span className="flex justify-between">
            {t("settings.desktopLyrics.outline")}
            <span className="tabular-nums text-zinc-500">
              {style.outlineWidth === 0
                ? t("settings.desktopLyrics.outlineNone")
                : `${style.outlineWidth}px`}
            </span>
          </span>
          <input
            type="range"
            min={0}
            max={OUTLINE_WIDTH_MAX}
            step={1}
            value={style.outlineWidth}
            onChange={(e) => update({ outlineWidth: Number(e.target.value) })}
            className="accent-emerald-500"
          />
        </label>

        <label className="flex flex-col gap-1 text-sm text-zinc-700 dark:text-zinc-200">
          <span className="flex justify-between">
            {t("settings.desktopLyrics.background")}
            <span className="tabular-nums text-zinc-500">
              {style.backgroundOpacity}%
            </span>
          </span>
          <input
            type="range"
            min={0}
            max={BACKGROUND_OPACITY_MAX}
            step={5}
            value={style.backgroundOpacity}
            onChange={(e) =>
              update({ backgroundOpacity: Number(e.target.value) })
            }
            className="accent-emerald-500"
          />
        </label>

        <div className="flex items-center justify-between gap-3 text-sm text-zinc-700 dark:text-zinc-200">
          <span>{t("settings.desktopLyrics.showTranslation")}</span>
          <ToggleSwitch
            enabled={ready ? style.showTranslation : null}
            onToggle={() => update({ showTranslation: !style.showTranslation })}
            label={t("settings.desktopLyrics.showTranslation")}
          />
        </div>

        <div className="flex items-center justify-between gap-3 text-sm text-zinc-700 dark:text-zinc-200">
          <span>{t("settings.desktopLyrics.showNextLine")}</span>
          <ToggleSwitch
            enabled={ready ? style.showNextLine : null}
            onToggle={() => update({ showNextLine: !style.showNextLine })}
            label={t("settings.desktopLyrics.showNextLine")}
          />
        </div>

        <div className="flex items-center justify-between gap-3 text-sm text-zinc-700 dark:text-zinc-200">
          <span>{t("settings.desktopLyrics.showProgress")}</span>
          <ToggleSwitch
            enabled={ready ? style.showProgress : null}
            onToggle={() => update({ showProgress: !style.showProgress })}
            label={t("settings.desktopLyrics.showProgress")}
          />
        </div>

        <div className="flex items-center justify-between gap-3 text-sm text-zinc-700 dark:text-zinc-200">
          <span>{t("settings.desktopLyrics.hideOnPause")}</span>
          <ToggleSwitch
            enabled={ready ? style.hideOnPause : null}
            onToggle={() => update({ hideOnPause: !style.hideOnPause })}
            label={t("settings.desktopLyrics.hideOnPause")}
          />
        </div>

        <div className="flex items-center justify-between gap-3 text-sm text-zinc-700 dark:text-zinc-200">
          <span>{t("settings.desktopLyrics.hideTitle")}</span>
          <ToggleSwitch
            enabled={ready ? style.hideTitle : null}
            onToggle={() => update({ hideTitle: !style.hideTitle })}
            label={t("settings.desktopLyrics.hideTitle")}
          />
        </div>

        <div className="flex items-center justify-between gap-3 text-sm text-zinc-700 dark:text-zinc-200">
          <span>{t("settings.desktopLyrics.wrapLines")}</span>
          <ToggleSwitch
            enabled={ready ? style.wrapLines : null}
            onToggle={() => update({ wrapLines: !style.wrapLines })}
            label={t("settings.desktopLyrics.wrapLines")}
          />
        </div>
      </fieldset>

      <button
        type="button"
        onClick={reset}
        disabled={!ready}
        className="inline-flex items-center gap-1.5 text-xs font-medium text-zinc-500 hover:text-zinc-800 dark:hover:text-white disabled:opacity-50"
      >
        <RotateCcw size={12} aria-hidden="true" />
        {t("settings.desktopLyrics.reset")}
      </button>
    </section>
  );
}

/** A row of the preview, boxed as the overlay boxes its own: the balance
 *  for the letter spacing is read off the row once it is laid out. */
function PreviewLine({
  look,
  text,
  style,
  children,
}: {
  look: DesktopLyricsStyle;
  text: string;
  style: CSSProperties;
  children: ReactNode;
}) {
  const ref = useRef<HTMLParagraphElement>(null);
  const lineStyle = useDesktopLyricsLineStyle(ref, look, text);
  return (
    <p
      ref={ref}
      className={look.wrapLines ? "max-w-full wrap-anywhere" : "truncate"}
      style={{ ...lineStyle, ...style }}
    >
      {children}
    </p>
  );
}
