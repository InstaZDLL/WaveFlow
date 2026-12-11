/**
 * The main window's page coming back after its webview was let go in the
 * tray (`main_window.rs`, "Free memory in the background").
 *
 * The backend builds the window again with `restored=1` on its address.
 * Nothing in this page survives the webview, so what is worth putting back
 * is written as it changes — the navigation history, a few hundred bytes
 * on each visit — to `localStorage`, which outlives the webview, and read
 * back only on such a load: an ordinary launch still opens on Home.
 */

const NAVIGATION_KEY = "waveflow.mainWindow.navigation";

/** This page is a rebuilt main window, not a launch. */
export const IS_RESTORED_WINDOW =
  typeof window !== "undefined" &&
  new URLSearchParams(window.location.search).has("restored");

/** Keep the navigation for a rebuilt page to come back to. */
export function rememberNavigation(state: unknown): void {
  try {
    window.localStorage.setItem(NAVIGATION_KEY, JSON.stringify(state));
  } catch {
    // Storage full or refused: the rebuilt page opens on Home.
  }
}

/** The navigation the released page last had, on a rebuilt page only;
 *  `null` at launch or when what is stored does not pass `isValid`. */
export function restoredNavigation<T>(
  isValid: (value: unknown) => value is T,
): T | null {
  if (!IS_RESTORED_WINDOW) return null;
  try {
    const raw = window.localStorage.getItem(NAVIGATION_KEY);
    if (raw == null) return null;
    const value: unknown = JSON.parse(raw);
    return isValid(value) ? value : null;
  } catch {
    return null;
  }
}
