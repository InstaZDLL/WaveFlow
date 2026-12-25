import type { TFunction } from "i18next";
import { readSortMemory } from "../hooks/useSortMemory";
import { BackendError } from "./tauri/invoke";
import { exportPlaylistM3u, listPlaylistTracks } from "./tauri/playlist";
import type { Track } from "./tauri/track";

/**
 * Sort modes for the playlist track list. "custom" preserves the
 * user-curated drag-and-drop order stored as `playlist_track.position` —
 * any other mode is a display-only client-side sort that doesn't touch
 * the DB. Switching back to "custom" restores the persisted order
 * verbatim, Spotify-style.
 *
 * What leaves the app (a copy on the server, an M3U) leaves in the order
 * shown, so the rule is here and not in the page: its collation is the
 * webview's, and a second one in the backend would disagree on accents,
 * digits and ties. The backend takes the ids in order and checks them
 * against the playlist (`playlist_order.rs`).
 */
export type PlaylistSortMode =
  | "custom"
  | "title"
  | "artist"
  | "album"
  | "added_at"
  | "duration_ms"
  | "filename";

export const PLAYLIST_SORT_MODES: ReadonlyArray<PlaylistSortMode> = [
  "custom",
  "title",
  "artist",
  "album",
  "added_at",
  "duration_ms",
  "filename",
];

/** Where `useSortMemory` keeps a local playlist's sort. */
export function playlistSortContext(playlistId: number): string {
  return `playlist:${playlistId}`;
}

/** The mode a remembered sort stands for among those a playlist offers:
 *  an unknown one, or one its source cannot back, is the stored order. */
export function playlistSortMode(
  remembered: string | undefined,
  offered: ReadonlyArray<PlaylistSortMode> = PLAYLIST_SORT_MODES,
): PlaylistSortMode {
  return offered.find((mode) => mode === remembered) ?? "custom";
}

export function playlistSortLabel(mode: PlaylistSortMode, t: TFunction) {
  switch (mode) {
    case "custom":
      return t("sort.customOrder");
    case "title":
      return t("sort.title");
    case "artist":
      return t("sort.artist");
    case "album":
      return t("sort.album");
    case "added_at":
      return t("sort.recentlyAdded");
    case "duration_ms":
      return t("sort.duration");
    case "filename":
      return t("sort.filename");
  }
}

/** Cross-platform basename — handles both Windows (`\`) and POSIX
 *  (`/`) separators since profiles can ship libraries scanned on
 *  either OS, and an imported `.waveflow` archive may cross
 *  platforms. */
function basename(path: string): string {
  const slash = path.lastIndexOf("/");
  const back = path.lastIndexOf("\\");
  return path.slice(Math.max(slash, back) + 1);
}

/**
 * `tracks`, in their stored order, under `mode`. "custom" preserves the
 * stored order verbatim; every other mode is a stable JS sort by the
 * relevant field. The comparator picks an axis-appropriate direction
 * (alphabetical for title/artist/album, most-recent-first for added_at,
 * longest-first for duration) so the dropdown stays single-axis — the
 * screen we mirror (Spotify) doesn't expose a direction toggle either.
 */
export function sortPlaylistTracks<T extends Track>(
  tracks: T[],
  mode: PlaylistSortMode,
): T[] {
  if (mode === "custom") return tracks;
  const collator = new Intl.Collator(undefined, {
    numeric: true,
    sensitivity: "base",
  });
  const sorted = [...tracks];
  switch (mode) {
    case "title":
      sorted.sort((a, b) => collator.compare(a.title, b.title));
      break;
    case "artist":
      sorted.sort((a, b) =>
        collator.compare(a.artist_name ?? "", b.artist_name ?? ""),
      );
      break;
    case "album":
      sorted.sort((a, b) =>
        collator.compare(a.album_title ?? "", b.album_title ?? ""),
      );
      break;
    case "added_at":
      sorted.sort((a, b) => (b.added_at ?? 0) - (a.added_at ?? 0));
      break;
    case "duration_ms":
      sorted.sort((a, b) => (b.duration_ms ?? 0) - (a.duration_ms ?? 0));
      break;
    case "filename":
      // Numeric collator gives a natural order on "1 …", "2 …",
      // "10 …" filenames — the most common manual-numbering scheme
      // (matches Explorer / Finder behaviour). Sorted on the basename
      // only so users grouping by parent folder still see filename
      // order, not full-path lexicographic order.
      sorted.sort((a, b) =>
        collator.compare(basename(a.file_path), basename(b.file_path)),
      );
      break;
  }
  return sorted;
}

/** The sort a local playlist's page opens with, for what copies or exports
 *  it from anywhere else. One that cannot be read is the stored order, as on
 *  the page. */
export async function readPlaylistSortMode(
  playlistId: number,
): Promise<PlaylistSortMode> {
  const remembered = await readSortMemory(playlistSortContext(playlistId));
  return playlistSortMode(remembered?.orderBy);
}

/** Whether the backend refused an order because the playlist gained or lost
 *  a track since it was read. */
export function isPlaylistChanged(err: unknown): boolean {
  return err instanceof BackendError && err.kind === "playlist_changed";
}

/** Whether the backend refused a copy that would no longer be the one its
 *  preview showed. */
export function isPlaylistPreviewChanged(err: unknown): boolean {
  return err instanceof BackendError && err.kind === "playlist_preview_changed";
}

/**
 * Run `write` with the ids of a local playlist's tracks in the order `mode`
 * shows them, `null` for the stored order, which the backend reads itself.
 * A playlist that changed between the two (a scan, another window) is read
 * again, once.
 */
export async function inShownOrder<T>(
  playlistId: number,
  mode: PlaylistSortMode,
  write: (order: number[] | null) => Promise<T>,
): Promise<T> {
  if (mode === "custom") return write(null);
  const order = async () =>
    sortPlaylistTracks(await listPlaylistTracks(playlistId), mode).map(
      (track) => track.id,
    );
  try {
    return await write(await order());
  } catch (err) {
    if (!isPlaylistChanged(err)) throw err;
    return write(await order());
  }
}

/** Write a local playlist out as an M3U, in the order `mode` shows it. */
export function exportPlaylistAsShown(
  playlistId: number,
  mode: PlaylistSortMode,
  destPath: string,
): Promise<void> {
  return inShownOrder(playlistId, mode, (order) =>
    exportPlaylistM3u(playlistId, destPath, order),
  );
}

/** The title of the dialog that asks where to export to, which is where the
 *  order can still be reconsidered. */
export function exportDialogTitle(mode: PlaylistSortMode, t: TFunction) {
  return `${t("playlistView.export.dialogTitle")} · ${t("playlistView.order", {
    order: playlistSortLabel(mode, t),
  })}`;
}
