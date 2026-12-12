import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Share2, Download, Copy, Loader2, Check, Quote } from "lucide-react";
import type { Track } from "../../lib/tauri/track";
import {
  useLyricsShare,
  type LyricsShareSource,
} from "../../hooks/useLyricsShare";
import { useShareImage } from "../../hooks/useShareImage";
import { renderNowPlayingCard } from "../../lib/nowPlayingCard";

interface ImmersiveShareButtonProps {
  track: Track;
  /** The lyric's lines as the view shows them (`shareableLyricLines`);
   *  the menu offers an excerpt card when one of them holds text. */
  lyricLines: string[];
  /** The line playing, selected first in the excerpt picker. */
  activeLyricIndex: number;
  /** The lyrics those lines come from, for the link to their page. */
  lyricsSource: LyricsShareSource;
}

/**
 * Share-as-PNG control for the immersive view top bar. Renders a
 * Now-Playing card off the current track and either saves it via the
 * native dialog or copies it to the clipboard. Self-contained (owns its
 * open/sharing state) so the orchestrator's top bar stays declarative.
 *
 * The save / copy flow is `useShareImage`, shared with the playlist and
 * artist headers. With lyrics on screen, a third entry opens the excerpt
 * picker (`useLyricsShare`), the lyrics panel's own.
 */
export function ImmersiveShareButton({
  track,
  lyricLines,
  activeLyricIndex,
  lyricsSource,
}: ImmersiveShareButtonProps) {
  const { t } = useTranslation();
  const [shareOpen, setShareOpen] = useState(false);
  const lyricsShare = useLyricsShare();
  const hasLyrics = lyricLines.some((line) => line.trim() !== "");
  const {
    state: sharing,
    save,
    copy,
  } = useShareImage(
    () =>
      renderNowPlayingCard(track, {
        labels: {
          nowPlaying: t("nowPlaying.share.eyebrow"),
          footer: t("nowPlaying.share.footer", { app: "WaveFlow" }),
        },
      }),
    track.title,
  );
  return (
    <div className="relative">
      <button
        type="button"
        onClick={() => setShareOpen((s) => !s)}
        disabled={sharing === "saving" || sharing === "copying"}
        aria-label={t("nowPlaying.share.open")}
        className="p-2.5 rounded-full bg-white/10 hover:bg-white/20 transition-colors disabled:opacity-50"
      >
        {sharing === "saving" || sharing === "copying" ? (
          <Loader2 size={22} className="animate-spin" />
        ) : sharing === "done" ? (
          <Check size={22} />
        ) : (
          <Share2 size={22} />
        )}
      </button>
      {shareOpen && (
        <div className="absolute end-0 top-full mt-2 min-w-56 rounded-2xl bg-zinc-900/95 backdrop-blur-md border border-white/10 shadow-2xl overflow-hidden z-10">
          <button
            type="button"
            onClick={async () => {
              setShareOpen(false);
              await save();
            }}
            className="w-full px-4 py-3 flex items-center gap-3 hover:bg-white/10 transition-colors text-sm"
          >
            <Download size={16} className="opacity-70" />
            {t("nowPlaying.share.save")}
          </button>
          <button
            type="button"
            onClick={async () => {
              setShareOpen(false);
              await copy();
            }}
            className="w-full px-4 py-3 flex items-center gap-3 hover:bg-white/10 transition-colors text-sm border-t border-white/5"
          >
            <Copy size={16} className="opacity-70" />
            {t("nowPlaying.share.copy")}
          </button>
          {hasLyrics && (
            <button
              type="button"
              onClick={() => {
                setShareOpen(false);
                lyricsShare.open(
                  track,
                  lyricLines,
                  activeLyricIndex,
                  lyricsSource,
                );
              }}
              className="w-full px-4 py-3 flex items-center gap-3 hover:bg-white/10 transition-colors text-sm border-t border-white/5"
            >
              <Quote size={16} className="opacity-70" />
              {t("lyrics.share.open")}
            </button>
          )}
        </div>
      )}
      {lyricsShare.render()}
    </div>
  );
}
