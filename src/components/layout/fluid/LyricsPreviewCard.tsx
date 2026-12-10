import { ArrowUpRight } from "lucide-react";
import { useTranslation } from "react-i18next";
import { usePlayer } from "../../../hooks/usePlayer";
import { useTrackLyrics } from "../../../hooks/useTrackLyrics";
import { LyricsSourceLink } from "../../common/LyricsSourceLink";

/** How many lines the card shows: the one being sung and its neighbours. */
const PREVIEW_LINES = 3;

/**
 * A glimpse of the lyrics in the Details tab of the Fluid panel: the
 * line being sung with the one before and the one after, or the first
 * lines of an unsynced text, on a quiet card that opens the Lyrics tab.
 * Mounted only inside that tab, so the second fetch path the hook opens
 * exists only there, and the hook's own cache answers it.
 *
 * Lyrics whose provider asks for a link back to its page (Megalobiz) get
 * it under the card, as a control of its own: the card is one button, and
 * a button inside a button is neither valid nor reachable by keyboard.
 */
export function LyricsPreviewCard({ onOpen }: { onOpen: () => void }) {
  const { t } = useTranslation();
  const { currentTrack } = usePlayer();
  const {
    payload,
    error,
    lrcLines,
    isSynced,
    activeIndex,
    radioPlainText,
    isRadio,
  } = useTrackLyrics();

  let lines: { text: string; active: boolean }[] = [];
  if (isSynced && lrcLines.length > 0) {
    // Around the active line, or the opening lines before the first one.
    const start =
      activeIndex < 0
        ? 0
        : Math.max(
            0,
            Math.min(activeIndex - 1, lrcLines.length - PREVIEW_LINES),
          );
    lines = lrcLines
      .slice(start, start + PREVIEW_LINES)
      .map((line, i) => ({
        text: line.text,
        active: start + i === activeIndex,
      }))
      .filter((l) => l.text.trim() !== "");
  } else {
    const text = isRadio ? radioPlainText : payload?.content;
    if (text) {
      lines = text
        .split(/\r?\n/)
        .map((l) => l.trim())
        .filter(Boolean)
        .slice(0, PREVIEW_LINES)
        .map((l) => ({ text: l, active: false }));
    }
  }
  if (lines.length === 0) return null;

  return (
    <>
      <button
        type="button"
        onClick={onOpen}
        className="fe-panel__lyrics block w-full text-start"
      >
        <p className="fe-label mb-2">{t("lyrics.title")}</p>
        {lines.map((line, i) => (
          // Each line in its own direction, so an Arabic line starts at the
          // right and `truncate` cuts its end, not its start.
          <p
            key={i}
            dir="auto"
            className={`truncate text-start text-[0.9375rem] leading-relaxed ${
              line.active ? "fe-ink font-[540]" : "fe-ink-3"
            }`}
          >
            {line.text}
          </p>
        ))}
        <span className="fe-link mt-3 inline-flex items-center gap-1 text-[0.8125rem]">
          {t("nowPlaying.fluid.openLyrics")}
          <ArrowUpRight size={13} strokeWidth={2} />
        </span>
      </button>
      <div className="mt-2 flex justify-end empty:hidden">
        <LyricsSourceLink
          payload={payload}
          trackId={currentTrack?.id}
          error={error}
          variant="card"
        />
      </div>
    </>
  );
}
