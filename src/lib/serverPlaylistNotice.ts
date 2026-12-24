import type { ServerPlaylistReport } from "./tauri/remoteServer";

/** Window event carrying a {@link ServerPlaylistNotice}. */
export const SERVER_PLAYLIST_EVENT = "waveflow:server-playlist";

/** What became of "Also create on <server>" for one playlist, of the profile
 *  it was created in. */
export type ServerPlaylistNotice = { profileId: number | null } & (
  | { kind: "created"; name: string; report: ServerPlaylistReport }
  /** The local playlist could not be filled, so none was made of it. */
  | { kind: "not_filled"; name: string }
  /** Nothing was created. `error` is what the backend threw, `null` when no
   *  account was signed in to ask. */
  | { kind: "failed"; name: string; error: unknown }
);

/** Tell `ServerPlaylistToast`. */
export function announceServerPlaylist(notice: ServerPlaylistNotice) {
  window.dispatchEvent(
    new CustomEvent<ServerPlaylistNotice>(SERVER_PLAYLIST_EVENT, {
      detail: notice,
    }),
  );
}
