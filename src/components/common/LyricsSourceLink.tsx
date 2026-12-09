import { useTranslation } from "react-i18next";
import { ExternalLink } from "lucide-react";
import type { LyricsPayload } from "../../lib/tauri/lyrics";
import { openUrl } from "../../lib/tauri/external";
import { lyricsSourcePage } from "../../lib/lyricsSourcePage";

/**
 * A link to the page the shown lyrics come from, for a provider whose
 * terms ask for one (Megalobiz). Renders nothing for any other lyrics, or
 * when the stored address is not a page on that provider's site.
 *
 * Opened in the system browser through the backend, never in the
 * webview.
 *
 * - `panel`: an icon beside the lyrics panel's source label, which
 *   already names the provider.
 * - `immersive`: the site's name and the icon, under the immersive
 *   view's lyrics, which show no source label of their own.
 */
export function LyricsSourceLink({
  payload,
  variant,
}: {
  payload: LyricsPayload | null | undefined;
  variant: "panel" | "immersive";
}) {
  const { t } = useTranslation();
  const page = lyricsSourcePage(payload);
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
