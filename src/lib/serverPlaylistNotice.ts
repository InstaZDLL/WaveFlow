import type {
  OvertakenPlaylist,
  ServerPlaylistReport,
} from "./tauri/remoteServer";

/** Window event carrying a {@link ServerPlaylistNotice}. */
export const SERVER_PLAYLIST_EVENT = "waveflow:server-playlist";

/** What became of "Also create on <server>", or of a change queued for a
 *  server playlist, for one playlist of the profile it belongs to. */
export type ServerPlaylistNotice =
  | OvertakenNotice
  | ({ profileId: number | null } & (
      | { kind: "created"; name: string; report: ServerPlaylistReport }
      /** The local playlist could not be filled, so none was made of it. */
      | { kind: "not_filled"; name: string }
      /** Nothing was created. `error` is what the backend threw, `null` when no
       *  account was signed in to ask. */
      | { kind: "failed"; name: string; error: unknown }
    ));

/** Another device changed the playlist first: a removal or a move made here
 *  was dropped. */
type OvertakenNotice = { kind: "overtaken" } & OvertakenPlaylist;

/** Tell `ServerPlaylistToast`. */
export function announceServerPlaylist(notice: ServerPlaylistNotice) {
  window.dispatchEvent(
    new CustomEvent<ServerPlaylistNotice>(SERVER_PLAYLIST_EVENT, {
      detail: notice,
    }),
  );
}
