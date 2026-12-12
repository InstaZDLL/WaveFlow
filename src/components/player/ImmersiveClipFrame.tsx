import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { Maximize2, Music, VolumeX } from "lucide-react";

import { usePlayer } from "../../hooks/usePlayer";
import { requestBackToAudio, useClipState } from "../../lib/clipPlayer";
import { ClipVideo } from "./ClipVideo";

/** The cover's height budget in the hero (see `ImmersiveNowPlaying`): the
 *  clip's frame keeps it, so the title and the transport under it still fit
 *  the column, and takes the width its shape asks for. */
const HEIGHT_CAP = "min(42vh, 24rem)";
const STACKED_HEIGHT_CAP =
  "min(42vh, 24rem, max(6rem, calc(100cqh - 26.5rem)))";
/** Width over height until the video says: a music video is landscape far
 *  more often than not. */
const DEFAULT_ASPECT = 16 / 9;

/**
 * The music video in the immersive view's hero, where the cover is
 * otherwise, beside the lyrics that follow it: a frame of the clip's own
 * shape, as tall as the cover would be. The title, the progress (the
 * clip's) and the transport stay under it; the buttons go back to the
 * audio, or enlarge the clip over the whole view (`ClipStage`).
 *
 * The `<video>` is the session's, adopted into this frame's slot
 * (`ClipVideo`), so enlarging the clip and coming back keeps its playback.
 */
export function ImmersiveClipFrame({
  stacked,
  onEnlarge,
  focusEnlarge = false,
}: {
  /** The panel is docked below: the column is a size container. */
  stacked: boolean;
  onEnlarge: () => void;
  /** Coming back from the enlarged clip, whose Shrink button had the
   *  focus and is gone: the focus goes to Enlarge, where it came from.
   *  It goes there too when the control that had it went with the cover
   *  (the clapperboard, opening the clip from the keyboard). */
  focusEnlarge?: boolean;
}) {
  const { t } = useTranslation();
  const enlargeRef = useRef<HTMLButtonElement>(null);
  // At mount only: a frame that stays does not pull the focus back, and
  // focus that is still somewhere is left there.
  const focusAtMount = useRef(focusEnlarge);
  useEffect(() => {
    const lost =
      document.activeElement === null ||
      document.activeElement === document.body;
    if (focusAtMount.current || lost) enlargeRef.current?.focus();
  }, []);
  const { outputMode } = usePlayer();
  const { aspect, failed } = useClipState();
  const ratio = aspect && aspect > 0 ? aspect : DEFAULT_ASPECT;
  const cap = stacked ? STACKED_HEIGHT_CAP : HEIGHT_CAP;
  const exclusive = outputMode === "exclusive" || outputMode === "dop";

  return (
    <div
      className="relative shrink-0 overflow-hidden rounded-2xl bg-black shadow-2xl"
      style={{
        aspectRatio: ratio,
        width: `min(100%, calc(${cap} * ${ratio}))`,
      }}
    >
      <ClipVideo className="h-full w-full" />
      <div
        data-theater-chrome
        className="absolute end-3 top-3 z-10 flex items-center gap-2"
      >
        <button
          type="button"
          onClick={() => requestBackToAudio("user")}
          aria-label={t("clip.switchToAudio")}
          title={t("clip.switchToAudio")}
          className="rounded-full bg-black/55 p-2 text-white/85 backdrop-blur-sm transition-colors hover:text-white"
        >
          <Music size={16} />
        </button>
        <button
          ref={enlargeRef}
          type="button"
          onClick={onEnlarge}
          aria-label={t("clip.expand")}
          title={t("clip.expand")}
          className="rounded-full bg-black/55 p-2 text-white/85 backdrop-blur-sm transition-colors hover:text-white"
        >
          <Maximize2 size={16} />
        </button>
      </div>
      {/* The engine keeps an exclusive device while paused, so the webview
          has no way to it: said here, where the clip plays. */}
      {exclusive && !failed && (
        <div
          role="status"
          className="pointer-events-none absolute inset-x-3 bottom-3 flex items-center justify-center gap-1.5 rounded-full bg-black/70 px-3 py-1.5 text-center text-xs text-white/90"
        >
          <VolumeX size={14} className="shrink-0" />
          {t("clip.exclusiveNoSound")}
        </div>
      )}
    </div>
  );
}
