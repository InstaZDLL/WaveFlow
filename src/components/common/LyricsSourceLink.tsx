import { useTranslation } from "react-i18next";
import { ExternalLink } from "lucide-react";
import type { LyricsPayload } from "../../lib/tauri/lyrics";
import { openUrl } from "../../lib/tauri/external";
import { shownLyricsSourcePage } from "../../lib/lyricsSourcePage";

/**
 * A link to the page the shown lyrics come from, for a provider whose
 * terms ask for one (Megalobiz). Renders nothing for any other lyrics, or
 * when the stored address is not a page on that provider's site.
 *
 * Opened in the system browser through the backend, never in the
 * webview.
 *
 * Only for the playing track's own lyrics, loaded without error: a payload
 * kept from the previous track (while the next loads, or after its load
 * failed) links nothing, so the link never opens another song's page.
 *
 * - `panel`: an icon beside the lyrics panel's source label, which
 *   already names the provider.
 * - `immersive`: the site's name and the icon, under the immersive
 *   view's lyrics, which show no source label of their own.
 * - `card`: the site's name and the icon in the Fluid layout's link
 *   style, beside the lyrics preview card of the Now Playing panel. A
 *   sibling of the card, never inside it: the card is a button already.
 * - `mini`: an icon in a corner of the mini-player's lyrics, which has no
 *   room for a label.
 * - `dialog`: the site's name and the icon, under the preview of the
 *   lyrics share dialog, in its muted text.
 */
export function LyricsSourceLink({
  payload,
  trackId,
  error,
  variant,
}: {
  payload: LyricsPayload | null | undefined;
  /** The track playing, which the payload must belong to. */
  trackId: number | null | undefined;
  /** The last load's error: the payload still held is not what is shown. */
  error: string | null | undefined;
  variant: "panel" | "immersive" | "card" | "mini" | "dialog";
}) {
  const { t } = useTranslation();
  const page = shownLyricsSourcePage(payload, trackId, error);
  if (!page) return null;
  const label = t("lyrics.source.openPage", { site: page.site });
  const open = () =>
    void openUrl(page.url).catch((err) =>
      console.warn("[LyricsSourceLink] open failed", err),
    );

  if (variant === "panel") {
    return (
      <button
        type="button"
        onClick={open}
        aria-label={label}
        title={label}
        className="shrink-0 p-1 rounded hover:bg-zinc-100 dark:hover:bg-zinc-800 hover:text-zinc-700 dark:hover:text-zinc-200 transition-colors"
      >
        <ExternalLink size={12} aria-hidden="true" />
      </button>
    );
  }
  if (variant === "mini") {
    return (
      <button
        type="button"
        onClick={open}
        aria-label={label}
        title={label}
        className="shrink-0 p-1 rounded-full bg-black/40 text-white/60 hover:text-white transition-colors focus:outline-none focus-visible:ring-1 focus-visible:ring-white/70"
      >
        <ExternalLink size={11} aria-hidden="true" />
      </button>
    );
  }
  if (variant === "dialog") {
    return (
      <button
        type="button"
        onClick={open}
        title={label}
        className="inline-flex items-center gap-1.5 rounded text-xs text-zinc-500 transition-colors hover:text-zinc-800 focus:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500/60 dark:text-zinc-400 dark:hover:text-zinc-200"
      >
        {label}
        <ExternalLink size={12} aria-hidden="true" />
      </button>
    );
  }
  if (variant === "card") {
    return (
      <button
        type="button"
        onClick={open}
        title={label}
        className="fe-link inline-flex items-center gap-1 text-[0.8125rem]"
      >
        {label}
        <ExternalLink size={12} strokeWidth={2} aria-hidden="true" />
      </button>
    );
  }
  return (
    <button
      type="button"
      onClick={open}
      title={label}
      className="inline-flex items-center gap-1.5 text-xs text-white/45 hover:text-white/80 transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-white/70 rounded"
    >
      {label}
      <ExternalLink size={12} aria-hidden="true" />
    </button>
  );
}
