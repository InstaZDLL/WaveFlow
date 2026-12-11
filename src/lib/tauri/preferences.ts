import { invoke } from "./invoke";

import { announceSettingWrite } from "../settingWrites";

export function getMinimizeToTray(): Promise<boolean> {
  return invoke<boolean>("get_minimize_to_tray");
}

export function setMinimizeToTray(enabled: boolean): Promise<void> {
  return announceSettingWrite(
    invoke<void>("set_minimize_to_tray", { enabled }),
  );
}

/** Whether close-to-tray lets the main window's webview go instead of hiding
 *  it (`app_setting['app.release_webview_in_tray']`, off by default). */
export function getReleaseWebviewInTray(): Promise<boolean> {
  return invoke<boolean>("get_release_webview_in_tray");
}

export function setReleaseWebviewInTray(enabled: boolean): Promise<void> {
  return announceSettingWrite(
    invoke<void>("set_release_webview_in_tray", { enabled }),
  );
}

/** Bring the main window to the front, building it again when it was
 *  released to the tray. Resolves once it is on screen, rejects when it
 *  did not come back. */
export function showMainWindow(): Promise<void> {
  return invoke<void>("show_main_window");
}

/** The main page's answer to `main-window:release-ask` (`token`): whether
 *  it holds work a rebuilt page would not have. The webview goes only on
 *  `false`. */
export function answerMainWindowRelease(
  token: number,
  holds: boolean,
): Promise<void> {
  return invoke<void>("main_window_release_answer", { token, holds });
}

export function getAutoStart(): Promise<boolean> {
  return invoke<boolean>("get_auto_start");
}

export function setAutoStart(enabled: boolean): Promise<void> {
  return announceSettingWrite(invoke<void>("set_auto_start", { enabled }));
}

/** UI zoom level. Backend stores it in `app_setting` clamped to
 *  [0.5, 2.0]; the frontend mirrors the same bounds on the Settings
 *  slider and the keyboard-shortcut step, so all writes go through
 *  the same validated path. */
export const UI_ZOOM_MIN = 0.5;
export const UI_ZOOM_MAX = 2.0;
export const UI_ZOOM_STEP = 0.1;

export function getUiZoom(): Promise<number> {
  return invoke<number>("get_ui_zoom");
}

export function setUiZoom(zoom: number): Promise<void> {
  return announceSettingWrite(invoke<void>("set_ui_zoom", { zoom }));
}

/** The version whose "What's new" this installation is past, `null` when
 *  it never recorded one (`app_setting['whats_new.seen_version']`). */
export function getWhatsNewMarker(): Promise<string | null> {
  return invoke<string | null>("get_whats_new_marker");
}

export function setWhatsNewMarker(version: string): Promise<void> {
  return invoke<void>("set_whats_new_marker", { version });
}

/**
 * Who draws the frame around the window (issue #696).
 *
 * `chrome` is the stored choice; `draw` is what this platform resolved it
 * into, which is the only part the interface acts on — `"none"` (the
 * desktop's frame is there), `"titlebar"` (no frame, draw one) or
 * `"overlay"` (macOS: the frame is transparent over our content, so leave
 * the traffic lights room). `adwaita` is the desktop's frame restyled as
 * a libadwaita header bar, so it draws `"none"` too. `options` lists the
 * choices this platform and launch offer — `adwaita` only where GTK draws
 * the frame, its Wayland backend — and `supported` is false where there
 * is nothing to choose, which today means Windows.
 */
export type WindowChrome = "system" | "adwaita" | "app";

export interface WindowChromeState {
  chrome: WindowChrome;
  draw: "none" | "titlebar" | "overlay";
  supported: boolean;
  options: WindowChrome[];
  /** `app` is missing from `options` because this Wayland compositor
   *  draws the frame itself; XWayland (next start) brings it back. */
  app_needs_xwayland: boolean;
}

export function getWindowChrome(): Promise<WindowChromeState> {
  return invoke<WindowChromeState>("get_window_chrome");
}

/** Persists AND applies, in one call: the backend owns both halves so a
 *  stored choice and the window on screen cannot disagree. */
export function setWindowChrome(
  chrome: WindowChrome,
): Promise<WindowChromeState> {
  return announceSettingWrite(
    invoke<WindowChromeState>("set_window_chrome", { chrome }),
  );
}

/** The colour the `adwaita` frame takes: the page's background as
 *  `#rrggbb` (the backend reads dark or light from it). Not a setting --
 *  it follows the theme and the skin -- so no write is announced. */
export function setWindowFrameColors(background: string): Promise<void> {
  return invoke<void>("set_window_frame_colors", { background });
}

/** Broadcast after a successful write so the layout (which draws the bar)
 *  and the Settings card re-read together, the way the zoom pair below
 *  does. */
export const WINDOW_CHROME_EVENT = "waveflow:window-chrome";

/** Window-level event the keyboard shortcut handler dispatches every
 *  time it nudges the zoom, so the Settings card stays in sync
 *  without us having to plumb a context through. */
export const UI_ZOOM_CHANGED_EVENT = "waveflow:ui-zoom-changed";

/** Mini-player window bounds in logical pixels. Persisted as a single
 *  JSON blob so the four fields move as one row — restoring half a
 *  position is worse than restoring none of it. */
export interface MiniPlayerBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export function getMiniPlayerBounds(): Promise<MiniPlayerBounds | null> {
  return invoke<MiniPlayerBounds | null>("get_mini_player_bounds");
}

export function setMiniPlayerBounds(bounds: MiniPlayerBounds): Promise<void> {
  return invoke<void>("set_mini_player_bounds", { bounds });
}

/**
 * Forget the persisted mini-player size + position, so it next opens in
 * the default corner. `resetMiniPlayerBounds` wraps it with the move of an
 * open window.
 */
export function clearMiniPlayerBounds(): Promise<void> {
  return invoke<void>("clear_mini_player_bounds");
}

/**
 * Let a window shown or hidden from the frontend give its memory back, or
 * take it again (Windows only; a no-op elsewhere). Call after the
 * `show()` / `hide()` it follows.
 */
export function syncWebviewMemory(): Promise<void> {
  return invoke<void>("sync_webview_memory");
}

export function getMainWindowBounds(): Promise<MiniPlayerBounds | null> {
  return invoke<MiniPlayerBounds | null>("get_main_window_bounds");
}

export function setMainWindowBounds(bounds: MiniPlayerBounds): Promise<void> {
  return invoke<void>("set_main_window_bounds", { bounds });
}

/**
 * Forget the persisted main-window size + position so the next launch
 * opens at the manifest default. Backs the Settings → Appearance
 * "Reset window position" action.
 */
export function clearMainWindowBounds(): Promise<void> {
  return invoke<void>("clear_main_window_bounds");
}

/** Whether artist and album listings set a leading article aside ("The
 *  Beatles" under B). App-wide; the backend's `NAME` collation reads it. */
export function getSortIgnoreArticles(): Promise<boolean> {
  return invoke<boolean>("get_sort_ignore_articles");
}

export function setSortIgnoreArticles(enabled: boolean): Promise<void> {
  return announceSettingWrite(
    invoke<void>("set_sort_ignore_articles", { enabled }),
  );
}
