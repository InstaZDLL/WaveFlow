import { invoke } from "./invoke";

/** The event the backend sends on every change of the sleep timer. */
export const SLEEP_TIMER_EVENT = "sleep-timer:changed";

/** The sleep timer as `sleep_timer.rs` reports it. `fading`: the deadline
 *  passed and the volume is on its way down to the pause. */
export type BackendSleepTimerStatus =
  | { kind: "off" }
  | { kind: "duration"; remainingMs: number; totalMs: number }
  | { kind: "end-of-track" }
  | { kind: "fading" };

export function sleepTimerGet(): Promise<BackendSleepTimerStatus> {
  return invoke<BackendSleepTimerStatus>("sleep_timer_get");
}

/** Fade out and pause in `minutes`. Replaces whatever was armed. */
export function sleepTimerSetDuration(minutes: number): Promise<void> {
  return invoke<void>("sleep_timer_set_duration", { minutes });
}

/** Pause when the current track ends. Replaces whatever was armed. */
export function sleepTimerSetEndOfTrack(): Promise<void> {
  return invoke<void>("sleep_timer_set_end_of_track");
}

/** Disarm; a fade under way stops and the volume comes back. */
export function sleepTimerCancel(): Promise<void> {
  return invoke<void>("sleep_timer_cancel");
}
