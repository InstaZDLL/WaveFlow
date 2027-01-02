import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { Minimize2, Music, VolumeX } from "lucide-react";

import { usePlayer } from "../../hooks/usePlayer";
import { requestBackToAudio, useOpenClip } from "../../lib/clipPlayer";
import { ClipVideo } from "./ClipVideo";
import { PlaybackControls } from "./PlaybackControls";
import { ProgressBar } from "./ProgressBar";

/**
 * A music video enlarged (#1073): over the whole immersive view, theater
 * mode included, with WaveFlow's progress and transport over the video —
 * the same controls as the player bar, which are the clip's while it is
 * shown. Shrinking it goes back to the hero's frame when the view shows
 * the clip beside the track's lyrics (`onShrink`); otherwise it closes the
 * immersive view, and the clip goes on in the now-playing panel
 * (`ClipHost` decides where it shows).
 */
export function ClipStage({
  onShrink,
}: {
  /** What Shrink does instead of closing the immersive view: going back to
   *  the hero's frame, beside the lyrics, when the view has them. */
  onShrink?: () => void;
} = {}) {
  const { t } = useTranslation();
  const clip = useOpenClip();
  const { closeImmersive, outputMode } = usePlayer();
  const firstButton = useRef<HTMLButtonElement>(null);
  const session = clip?.session ?? null;
  // The view under the clip turns inert, and whatever had the focus there
  // loses it: it goes to the clip's first control instead.
  useEffect(() => {
    if (session !== null) firstButton.current?.focus({ preventScroll: true });
  }, [session]);
  if (!clip) return null;

  const exclusive = outputMode === "exclusive" || outputMode === "dop";

  return (
    <div
      aria-label={t("clip.label", { title: clip.title })}
      role="region"
      className="absolute inset-0 z-20 bg-black text-white"
    >
      <ClipVideo className="h-full w-full" />

      <div
        data-theater-chrome
        // A scrim: the title is white over colours nobody can know ahead.
        className="absolute top-0 inset-x-0 flex items-start justify-between gap-4 bg-linear-to-b from-black/70 to-transparent px-8 pt-6 pb-12 pointer-events-none *:pointer-events-auto"
      >
        <div className="flex items-center gap-2">
          <button
            ref={firstButton}
            type="button"
            onClick={() => requestBackToAudio("user")}
            className="flex items-center gap-2 rounded-full bg-black/50 px-4 py-2.5 text-sm font-medium backdrop-blur-sm transition-colors hover:bg-black/70"
          >
            <Music size={18} />
            {t("clip.switchToAudio")}
          </button>
          <button
            type="button"
            onClick={onShrink ?? closeImmersive}
            aria-label={t("clip.shrink")}
            title={t("clip.shrink")}
            className="rounded-full bg-black/50 p-2.5 backdrop-blur-sm transition-colors hover:bg-black/70"
          >
            <Minimize2 size={18} />
          </button>
        </div>
        <div className="min-w-0 text-end">
          <p className="truncate text-sm font-semibold">{clip.title}</p>
          {clip.artist && (
            <p className="truncate text-xs text-white/70">{clip.artist}</p>
          )}
        </div>
      </div>

      <div
        data-theater-chrome
        // Keep the timestamps and transport legible even over a white frame.
        className="absolute bottom-0 inset-x-0 flex flex-col gap-2 bg-linear-to-t from-black/80 from-65% to-transparent px-8 pt-12 pb-6"
      >
        {exclusive && (
          <div
            role="status"
            className="mx-auto flex w-fit items-center gap-2 rounded-full bg-black/70 px-4 py-2 text-xs text-white/90"
          >
            <VolumeX size={14} />
            {t("clip.exclusiveNoSound")}
          </div>
        )}
        <ProgressBar />
        <div className="flex justify-center">
          <PlaybackControls />
        </div>
      </div>
    </div>
  );
}
