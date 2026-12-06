import { invoke } from "./invoke";

/** Why the last WaveSync session ended. */
export type WaveSyncEndReason =
  | "ended"
  | "left"
  | "hostEnded"
  | "hostLeft"
  | "removed"
  | "refused"
  | "incompatible"
  | "full"
  | "offline"
  | "profileChanged"
  | "diverged"
  | "handedOver";

export interface WaveSyncParticipant {
  id: number;
  name: string;
  host: boolean;
  me: boolean;
  state: "listening" | "buffering" | "notFollowing" | "away";
}

export interface WaveSyncEntry {
  id: string;
  title: string;
  artists: string[];
  album: string | null;
  durationMs: number;
  ownerId: number;
  ownerName: string | null;
  mine: boolean;
  /** The library track, for this machine's own entries. */
  trackId: number | null;
  state: "played" | "current" | "upcoming" | "ownerAway";
  /** Whether the guests can hear it (not a track on a share, not DSD). */
  streamable: boolean;
  /**
   * The cover this machine shows for it: its own library's, or the one the
   * entry's owner sent, checked and written by the backend. `null` until it
   * comes, and for a track without one.
   */
  cover: string | null;
}

/** What the backend says about the session (`wavesync:changed`). */
export interface WaveSyncView {
  /** Higher for a later state: the store keeps the highest it saw. */
  revision: number;
  status: "idle" | "waiting" | "active";
  role: "host" | "guest" | null;
  endedReason: WaveSyncEndReason | null;
  sessionName: string | null;
  me: number | null;
  code: string | null;
  fingerprint: string | null;
  invitation: string | null;
  participants: WaveSyncParticipant[];
  queue: WaveSyncEntry[];
  pending: { request: number; name: string }[];
  approval: boolean;
  wrongCodes: number;
  startedAtMs: number | null;
  everJoined: boolean;
  /** Whether every guest may play, pause, seek and skip for everyone. */
  everyoneControlsPlayback: boolean;
  /** A guest's: the connection to the host dropped and is being made again. */
  reconnecting: boolean;
  /** The host's: the guest it offered the session to, while the offer waits. */
  offeredTo: number | null;
  /** The host's: the guest the last offer went to, when it did not take it. */
  handOverFailed: string | null;
  /** A guest's: the host offers it the session, or it is getting ready to host. */
  handOver: "offered" | "preparing" | null;
}

/** An error the backend sent about a guest's control (`wavesync:notice`). */
export interface WaveSyncNoticeError {
  kind: string;
  message: string;
  params: Record<string, string>;
}

export const WAVESYNC_NOTICE_EVENT = "wavesync:notice";

/** A guest's tracks reached the shared queue (`wavesync:added`). */
export interface WaveSyncAdded {
  added: number;
  /** Tracks that cannot be shared: on a network share, DSD, too large. */
  skipped: number;
}

export const WAVESYNC_ADDED_EVENT = "wavesync:added";

export interface WaveSyncDiscovered {
  name: string;
  host: string;
  address: string;
  fingerprint: string | null;
}

export const WAVESYNC_CHANGED_EVENT = "wavesync:changed";

export function wavesyncGetView(): Promise<WaveSyncView> {
  return invoke<WaveSyncView>("wavesync_get_view");
}

export function wavesyncStart(
  name: string,
  displayName: string,
  approval: boolean,
): Promise<WaveSyncView> {
  return invoke<WaveSyncView>("wavesync_start", {
    name,
    displayName,
    approval,
  });
}

export function wavesyncDiscover(): Promise<WaveSyncDiscovered[]> {
  return invoke<WaveSyncDiscovered[]>("wavesync_discover");
}

export function wavesyncJoin(
  target: string,
  fingerprint: string | null,
  code: string | null,
  displayName: string,
): Promise<WaveSyncView> {
  return invoke<WaveSyncView>("wavesync_join", {
    target,
    fingerprint,
    code,
    displayName,
  });
}

export function wavesyncLeave(): Promise<void> {
  return invoke<void>("wavesync_leave");
}

export function wavesyncDismiss(): Promise<void> {
  return invoke<void>("wavesync_dismiss");
}

export function wavesyncApprove(
  request: number,
  accept: boolean,
): Promise<void> {
  return invoke<void>("wavesync_approve", { request, accept });
}

export function wavesyncNewCode(): Promise<void> {
  return invoke<void>("wavesync_new_code");
}

export function wavesyncRemoveParticipant(participant: number): Promise<void> {
  return invoke<void>("wavesync_remove_participant", { participant });
}

/** The host's switch: every guest may control the playback, or only the host. */
export function wavesyncSetRights(
  everyoneControlsPlayback: boolean,
): Promise<void> {
  return invoke<void>("wavesync_set_rights", { everyoneControlsPlayback });
}

/** Take a guest's track out: one's own on a guest, any guest's on the host. */
export function wavesyncRemove(entry: string): Promise<void> {
  return invoke<void>("wavesync_remove", { entry });
}

/** Play an entry of the shared queue: the host's own queue row, on the host. */
export function wavesyncPlayEntry(entry: string): Promise<void> {
  return invoke<void>("wavesync_play_entry", { entry });
}

/** The host offers the session to a guest, who has 30 s to take it. */
export function wavesyncOfferHandOver(participant: number): Promise<void> {
  return invoke<void>("wavesync_offer_hand_over", { participant });
}

/** A guest's answer to the host's offer to host the session. */
export function wavesyncAnswerHandOver(accept: boolean): Promise<void> {
  return invoke<void>("wavesync_answer_hand_over", { accept });
}

/** Forget, on the host, that the last offer was not taken. */
export function wavesyncDismissHandOver(): Promise<void> {
  return invoke<void>("wavesync_dismiss_hand_over");
}
