import { useSyncExternalStore } from "react";
import { listen } from "@tauri-apps/api/event";

import i18n from "../i18n";
import {
  WAVESYNC_ADDED_EVENT,
  WAVESYNC_CHANGED_EVENT,
  WAVESYNC_NOTICE_EVENT,
  wavesyncGetView,
  type WaveSyncAdded,
  type WaveSyncNoticeError,
  type WaveSyncView,
} from "../lib/tauri/wavesync";

/**
 * WaveSync's state for every component, from one subscription: the view the
 * backend emits after each change, whether the start / join dialog is open,
 * and the last notice (a guest's tracks added to the shared queue, a control
 * the host turned down, a track a guest tried to start on its own) for the
 * toast.
 *
 * A module-level store rather than a context: the menu entry, the track
 * context menu, the panel and the toast sit far apart in the tree, and the
 * backend is the source of truth anyway.
 */
interface Store {
  view: WaveSyncView | null;
  dialogOpen: boolean;
  notice: { key: number; text: string } | null;
}

let store: Store = { view: null, dialogOpen: false, notice: null };
const listeners = new Set<() => void>();
let started = false;
let noticeKey = 0;

function set(next: Partial<Store>) {
  store = { ...store, ...next };
  listeners.forEach((l) => l());
}

/** Take `view` unless one of a later state is already shown: two events,
 * or the first read and an event, may arrive in either order. */
function take(view: WaveSyncView) {
  if (store.view && store.view.revision >= view.revision) return;
  set({ view });
}

function start() {
  if (started) return;
  started = true;
  // Listening before the first read: an event sent between the two would
  // otherwise be lost, `listen` replaying nothing from before it was set.
  const listening = listen<WaveSyncView>(WAVESYNC_CHANGED_EVENT, (event) => {
    take(event.payload);
  });
  // Said by the backend, since a media key or the tray has nowhere to show
  // why a guest's control was turned down.
  // A guest's Add to queue / Play next: the gesture's own toast says what
  // went in; this says what could not be shared.
  void listen<WaveSyncAdded>(WAVESYNC_ADDED_EVENT, (event) => {
    const { added, skipped } = event.payload;
    if (skipped === 0) return;
    showWaveSyncNotice(
      i18n.t("wavesync.notice.addedSkipped", { count: added, skipped }),
    );
  });
  void listen<WaveSyncNoticeError>(WAVESYNC_NOTICE_EVENT, (event) => {
    const { kind, message, params } = event.payload;
    showWaveSyncNotice(
      i18n.t(`errors.${kind}`, { ...params, defaultValue: message }),
    );
  });
  listening
    .catch((err) => console.error("[wavesync] listen", err))
    .then(() => wavesyncGetView())
    .then(take)
    .catch((err) => console.error("[wavesync] view", err));
}

function subscribe(listener: () => void) {
  start();
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useWaveSync(): Store {
  return useSyncExternalStore(
    subscribe,
    () => store,
    () => store,
  );
}

/** Whether this machine follows a host: its player is the host's. */
export function wavesyncFollowing(view: WaveSyncView | null): boolean {
  return view?.role === "guest" && view.status === "active";
}

/** Whether a session runs here (hosted, joined, or waiting to be let in). */
export function wavesyncActive(view: WaveSyncView | null): boolean {
  return view != null && view.status !== "idle";
}

export function openWaveSyncDialog() {
  set({ dialogOpen: true });
}

export function closeWaveSyncDialog() {
  set({ dialogOpen: false });
}

export function showWaveSyncNotice(text: string) {
  noticeKey += 1;
  set({ notice: { key: noticeKey, text } });
}

export function clearWaveSyncNotice() {
  set({ notice: null });
}
