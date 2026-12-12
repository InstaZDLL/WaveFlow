import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";

import {
  sleepTimerCancel,
  sleepTimerGet,
  sleepTimerSetDuration,
  sleepTimerSetEndOfTrack,
  SLEEP_TIMER_EVENT,
  type BackendSleepTimerStatus,
} from "../lib/tauri/sleepTimer";

/**
 * The sleep timer, as the player bar shows it.
 *
 * The timer itself is the backend's (`sleep_timer.rs`): the deadline, the
 * 5 s fade, the pause and the volume put back all run there, so they keep
 * running when this page does not — the main window's webview is let go
 * in the tray when the user asks for it. This hook reads the status once,
 * follows `sleep-timer:changed`, and counts a duration down locally
 * between two events so the badge ticks every second.
 *
 * Two modes:
 *   - **Duration**: "stop in N minutes".
 *   - **End of track**: the engine pauses when the current track ends
 *     instead of advancing.
 *
 * Volatile by design — a restart forgets it.
 */

export type SleepTimerStatus =
  | { kind: "off" }
  | { kind: "duration"; remainingMs: number; totalMs: number }
  | { kind: "end-of-track" };

interface UseSleepTimerResult {
  status: SleepTimerStatus;
  /** Schedule a duration-based timer in minutes. Replaces any active timer. */
  setDurationMinutes: (minutes: number) => void;
  /** Arm the "stop after current track" mode. */
  setEndOfTrack: () => void;
  /** Cancel any active timer; a fade under way stops. */
  cancel: () => void;
}

/** Where a duration ends, on this page's clock, and how long it was. */
type Countdown = { deadline: number; totalMs: number } | null;

export function useSleepTimer(): UseSleepTimerResult {
  const [status, setStatus] = useState<SleepTimerStatus>({ kind: "off" });
  const countdownRef = useRef<Countdown>(null);
  // Counted per reply so an older read landing after an event is dropped.
  const revisionRef = useRef(0);

  const adopt = useCallback((next: BackendSleepTimerStatus) => {
    revisionRef.current += 1;
    switch (next.kind) {
      case "duration":
        countdownRef.current = {
          deadline: Date.now() + next.remainingMs,
          totalMs: next.totalMs,
        };
        setStatus({
          kind: "duration",
          remainingMs: next.remainingMs,
          totalMs: next.totalMs,
        });
        return;
      case "fading": {
        // The deadline passed: the badge stays at zero until the pause.
        const totalMs = countdownRef.current?.totalMs ?? 1;
        countdownRef.current = null;
        setStatus({ kind: "duration", remainingMs: 0, totalMs });
        return;
      }
      case "end-of-track":
        countdownRef.current = null;
        setStatus({ kind: "end-of-track" });
        return;
      default:
        countdownRef.current = null;
        setStatus({ kind: "off" });
    }
  }, []);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    // Subscribed first, then read: a change made between the two is
    // either in the read or in an event, never lost.
    void listen<BackendSleepTimerStatus>(SLEEP_TIMER_EVENT, (event) => {
      adopt(event.payload);
    })
      .then((off) => {
        if (disposed) {
          off();
          return;
        }
        unlisten = off;
        const readRevision = revisionRef.current;
        return sleepTimerGet().then((current) => {
          if (!disposed && revisionRef.current === readRevision) {
            adopt(current);
          }
        });
      })
      .catch((err) => console.error("[SleepTimer] read failed", err));
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [adopt]);

  // The badge's second hand. The backend keeps the real deadline.
  const ticking = status.kind === "duration" && status.remainingMs > 0;
  useEffect(() => {
    if (!ticking) return;
    const handle = window.setInterval(() => {
      const countdown = countdownRef.current;
      if (!countdown) return;
      setStatus({
        kind: "duration",
        remainingMs: Math.max(0, countdown.deadline - Date.now()),
        totalMs: countdown.totalMs,
      });
    }, 1_000);
    return () => window.clearInterval(handle);
  }, [ticking]);

  const setDurationMinutes = useCallback((minutes: number) => {
    void sleepTimerSetDuration(minutes).catch((err) =>
      console.error("[SleepTimer] set duration failed", err),
    );
  }, []);

  const setEndOfTrack = useCallback(() => {
    void sleepTimerSetEndOfTrack().catch((err) =>
      console.error("[SleepTimer] arm end of track failed", err),
    );
  }, []);

  const cancel = useCallback(() => {
    void sleepTimerCancel().catch((err) =>
      console.error("[SleepTimer] cancel failed", err),
    );
  }, []);

  return { status, setDurationMinutes, setEndOfTrack, cancel };
}
