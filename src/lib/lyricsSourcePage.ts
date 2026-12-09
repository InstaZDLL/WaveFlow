import type { LyricsPayload } from "./tauri/lyrics";

/**
 * Sites whose lyrics come with a page to link back to, by the host the
 * page may name. Megalobiz's API terms ask for a link to the sheet's page
 * wherever its lyrics are shown; it answers with the bare host, and the
 * `www.` one is what the site was served from until it moved.
 */
const PAGE_HOSTS = new Map<string, string>([
  ["megalobiz.com", "Megalobiz"],
  ["www.megalobiz.com", "Megalobiz"],
]);

export interface LyricsSourcePage {
  url: string;
  /** The site's name, as shown: a brand, never translated. */
  site: string;
}

/**
 * The page these lyrics come from, when there is one worth opening.
 *
 * The address came from a third-party API through the cache, so it is
 * parsed here again rather than trusted: only an `https` page on one of
 * the hosts above, with no credentials and no port, gives a link. The
 * backend checks the same before storing it; a row from anywhere else (a
 * restored backup, a hand-edited database) still gets no link.
 */
export function lyricsSourcePage(
  payload: LyricsPayload | null | undefined,
): LyricsSourcePage | null {
  const raw = payload?.source_url;
  if (!raw) return null;
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  const site = PAGE_HOSTS.get(url.hostname);
  if (
    url.protocol !== "https:" ||
    !site ||
    url.port !== "" ||
    url.username !== "" ||
    url.password !== ""
  ) {
    return null;
  }
  return { url: url.href, site };
}

/**
 * The page to link beside the lyrics on screen: the playing track's own,
 * loaded without error. A library track keeps the previous track's
 * payload while the next one loads, and still after that load fails; its
 * page is the previous song's, not the one playing.
 */
export function shownLyricsSourcePage(
  payload: LyricsPayload | null | undefined,
  trackId: number | null | undefined,
  error: string | null | undefined,
): LyricsSourcePage | null {
  if (payload == null || trackId == null || payload.track_id !== trackId) {
    return null;
  }
  return error ? null : lyricsSourcePage(payload);
}
