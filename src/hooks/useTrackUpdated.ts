import { useEffect } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export const TRACK_UPDATED_EVENT = "track:updated";
/** One event for a bulk write that changed many tracks' rows at once. */
export const TRACKS_BULK_UPDATED_EVENT = "track:bulk-updated";

/**
 * Subscribe to the backend's `track:updated` event for the lifetime
 * of the host component. The callback receives the updated track id
 * — most consumers ignore it and just refetch their visible list,
 * but having the id available keeps the door open for targeted
 * row-level refreshes later.
 *
 * A bulk write that changed many tracks at once raises one
 * `track:bulk-updated` instead of one event per track: the callback then
 * receives `null`, and a consumer that refreshes rows by id reads all of
 * its rows again.
 *
 * Wraps the Tauri `listen()` boilerplate (async subscription returns
 * an unlisten that has to be stashed and called on unmount, with the
 * usual cancellation guard against the subscription resolving after
 * the component already tore down).
 */
export function useTrackUpdated(
  callback: (trackId: number | null) => void,
): void {
  useEffect(() => {
    const unlisteners: UnlistenFn[] = [];
    let cancelled = false;
    // Each subscription is kept, or dropped if the host already left, on
    // its own: one that failed must not leave the other running forever.
    const subscribe = <T>(event: string, handler: (payload: T) => void) =>
      listen<T>(event, (e) => handler(e.payload)).then(
        (off) => {
          if (cancelled) off();
          else unlisteners.push(off);
        },
        (err) => console.error("[useTrackUpdated] listen failed", err),
      );
    void subscribe<number>(TRACK_UPDATED_EVENT, (trackId) =>
      callback(trackId),
    );
    // Many tracks at once (a rating copied across every server link):
    // `null`, read as "anything shown may have changed".
    void subscribe<number>(TRACKS_BULK_UPDATED_EVENT, () => callback(null));
    return () => {
      cancelled = true;
      for (const off of unlisteners) off();
    };
  }, [callback]);
}
