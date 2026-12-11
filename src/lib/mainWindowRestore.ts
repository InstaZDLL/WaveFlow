/**
 * The main window's page coming back after its webview was let go in the
 * tray (`main_window.rs`, "Free memory in the background").
 *
 * The backend builds the window again with `restored=1` on its address.
 * Nothing in this page survives the webview, so what is worth putting back
 * is written as it changes — the navigation history and the library's last
 * tab, a few hundred bytes on each visit — to `localStorage`, which outlives
 * the webview, and read back only on such a load: an ordinary launch still
 * opens on Home. Written only while the setting is on, and removed when it
 * is off, so nothing is kept for a page that will never be rebuilt.
 */

const SNAPSHOT_KEY = "waveflow.mainWindow.navigation";

/** This page is a rebuilt main window, not a launch. */
export const IS_RESTORED_WINDOW =
  typeof window !== "undefined" &&
  new URLSearchParams(window.location.search).has("restored");

/** What a rebuilt page comes back to. `profileId` is the profile the
 *  navigation belongs to: under another one its ids name nothing. */
export interface MainWindowSnapshot<Nav, Tab> {
  profileId: number | null;
  nav: Nav;
  lastLibraryTab: Tab;
}

/** Keep what a rebuilt page comes back to. */
export function rememberMainWindow<Nav, Tab>(
  snapshot: MainWindowSnapshot<Nav, Tab>,
): void {
  try {
    window.localStorage.setItem(SNAPSHOT_KEY, JSON.stringify(snapshot));
  } catch {
    // Storage full or refused: the rebuilt page opens on Home.
  }
}

/** Drop it: the setting is off, so no page will be rebuilt from it. */
export function forgetMainWindow(): void {
  try {
    window.localStorage.removeItem(SNAPSHOT_KEY);
  } catch {
    // Nothing to drop.
  }
}

/** What the released page last had, on a rebuilt page only; `null` at
 *  launch or when what is stored does not pass the checks. */
export function restoredMainWindow<Nav, Tab>(
  isNav: (value: unknown) => value is Nav,
  isTab: (value: unknown) => value is Tab,
): MainWindowSnapshot<Nav, Tab> | null {
  if (!IS_RESTORED_WINDOW) return null;
  try {
    const raw = window.localStorage.getItem(SNAPSHOT_KEY);
    if (raw == null) return null;
    const value: unknown = JSON.parse(raw);
    if (typeof value !== "object" || value === null) return null;
    const { profileId, nav, lastLibraryTab } = value as {
      profileId?: unknown;
      nav?: unknown;
      lastLibraryTab?: unknown;
    };
    if (profileId !== null && typeof profileId !== "number") return null;
    if (!isNav(nav) || !isTab(lastLibraryTab)) return null;
    return { profileId, nav, lastLibraryTab };
  } catch {
    return null;
  }
}
