//! Letting the main window's webview go while it sits in the tray, and
//! building it again when the user comes back.
//!
//! Hidden to the tray, the main window keeps its whole webview resident:
//! on Windows its renderer and, when it is the only webview, WebView2's
//! browser and GPU processes, hundreds of megabytes for a page nobody
//! sees. `webview_memory` trims what WebView2 lets it trim; this goes
//! further and destroys the window outright. Playback lives in the Rust
//! engine and never notices: the engine, the queue, the media controls,
//! the tray, scrobbling and the sleep timer all run without a page.
//!
//! Opt-in (`app.release_webview_in_tray`, off by default), and only on
//! close-to-tray: the window is hidden as before, then destroyed once its
//! page has said it holds nothing a rebuilt one would not have (see
//! [Asking the page](#asking-the-page)).
//! Every way back — the tray, a second launch, the mini-player, a file
//! opened from the system — goes through [`show`], which shows the window
//! when there is one and builds it again from its `tauri.conf.json`
//! declaration when there is not.
//!
//! ## The same label, after `Destroyed`
//!
//! The new window takes the label `main` again, so the capability, every
//! `get_webview_window("main")` and the frontend's role detection keep
//! working unchanged. That is safe only once the old window is gone from
//! Tauri's books: `AppManager::on_window_close` removes the entry *by
//! label*, so an old window whose `Destroyed` lands after the new one is
//! registered takes the new one's entry, listeners and channel queue with
//! it (Tauri 2.13, `manager/mod.rs`). The mini-player hit exactly that
//! when it was destroyed and re-created under one label in quick
//! succession. Tauri runs `on_window_close` before the window's own event
//! handlers, so by the time [`on_destroyed`] runs the old entry is gone; a
//! [`show`] that arrives before that only asks for the window, and
//! [`on_destroyed`] builds it.
//!
//! ## Asking the page
//!
//! Some work lives only in the page: the tag workshop's edits not yet
//! applied, a music video whose sound is the page's. A flag the page sends
//! when it starts holding some arrives after the render that made it, and a
//! close can land in between. So the close does not read a flag: it hides
//! the window and asks the page ([`ask_release`], the `main-window:release-ask`
//! event, with a token), and the page answers from what it holds at that
//! moment (`main_window_release_answer`). Only an answer of nothing, to the
//! ask still pending, destroys the window; a page that holds something, or
//! does not answer, keeps it hidden, and a [`show`] in between withdraws the
//! ask.
//!
//! ## Not quitting
//!
//! Tao asks to exit when the last window is destroyed
//! (`RunEvent::ExitRequested` with no code). While the main window is
//! released, or on its way out or back, [`keeps_app_alive`] says so and the
//! run loop refuses. The tray's Quit calls `AppHandle::exit`, which carries
//! a code and is never refused. `WindowEvent::Destroyed` only shuts the
//! engine down once the `QuitGate` is armed, which this close never does.
//!
//! ## Coming back
//!
//! The window is built hidden, with `restored=1` on its address so the page
//! puts back the view it showed (`AppLayout`), and revealed once the page
//! says it has rendered — the splash handoff's own signal — or after
//! [`READY_WAIT`]. No splash: the bounds and frame are put back before the
//! window shows, as at launch, and a window that was maximized is
//! maximized again. The time from the request to the reveal is logged.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::webview_memory;

/// The main window's label, declared in `tauri.conf.json`.
pub const LABEL: &str = "main";

/// How long a rebuilt window waits for its page before it is shown anyway.
/// A cold WebView2 start measured well under this; the cap only keeps a
/// page that never signals from leaving the user with nothing.
const READY_WAIT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// A window exists, on screen or hidden.
    Present,
    /// The close went through; its `Destroyed` has not arrived yet.
    Releasing,
    /// No window.
    Released,
    /// A window is being built and has not been revealed yet.
    Rebuilding,
}

/// What [`show`] should do.
#[derive(Debug, PartialEq, Eq)]
enum ShowAction {
    /// Show the window that exists.
    ShowExisting,
    /// Build the window again.
    Rebuild,
    /// Nothing now: a build is under way, or will start at `Destroyed`.
    Wait,
}

/// The window's lifecycle. Every transition happens under one lock, so a
/// `show` racing a `Destroyed` starts exactly one build.
#[derive(Debug)]
struct Lifecycle {
    phase: Phase,
    /// The ask the page has not answered yet: its token, and whether the
    /// window was maximized when it was closed.
    asking: Option<(u64, bool)>,
    /// The last token handed out.
    asks: u64,
    /// A `show` arrived while the old window was still going away.
    show_when_gone: bool,
    /// The window was maximized when it was released.
    was_maximized: bool,
    /// When the build was asked for, for the log line.
    requested_at: Option<Instant>,
}

impl Lifecycle {
    const fn new() -> Self {
        Self {
            phase: Phase::Present,
            asking: None,
            asks: 0,
            show_when_gone: false,
            was_maximized: false,
            requested_at: None,
        }
    }

    /// The window was closed to the tray and hidden: the token to ask the
    /// page with, or `None` when the window is not the one this lifecycle
    /// tracks as present. A later ask replaces an earlier one.
    fn ask(&mut self, maximized: bool) -> Option<u64> {
        if self.phase != Phase::Present {
            return None;
        }
        self.asks += 1;
        self.asking = Some((self.asks, maximized));
        Some(self.asks)
    }

    /// The page answered `token` with nothing it holds: `true` when that is
    /// the ask still pending, and the window goes.
    fn release(&mut self, token: u64) -> bool {
        let Some((pending, maximized)) = self.asking else {
            return false;
        };
        if pending != token || self.phase != Phase::Present {
            return false;
        }
        self.asking = None;
        self.phase = Phase::Releasing;
        self.show_when_gone = false;
        self.was_maximized = maximized;
        true
    }

    /// The old window is gone. `true` when a build should start now.
    fn destroyed(&mut self) -> bool {
        if self.phase != Phase::Releasing {
            return false;
        }
        if std::mem::take(&mut self.show_when_gone) {
            self.phase = Phase::Rebuilding;
            true
        } else {
            self.phase = Phase::Released;
            false
        }
    }

    /// The window could not be destroyed: it is still there, hidden.
    /// `true` when a show asked for while it was going is to be honoured
    /// now, on the window still there.
    fn release_failed(&mut self) -> bool {
        if self.phase != Phase::Releasing {
            return false;
        }
        self.phase = Phase::Present;
        self.requested_at = None;
        std::mem::take(&mut self.show_when_gone)
    }

    fn show(&mut self, now: Instant) -> ShowAction {
        match self.phase {
            Phase::Present => {
                // Back on screen: whatever the page answers now, it stays.
                self.asking = None;
                ShowAction::ShowExisting
            }
            Phase::Releasing => {
                self.show_when_gone = true;
                self.requested_at.get_or_insert(now);
                ShowAction::Wait
            }
            Phase::Released => {
                self.phase = Phase::Rebuilding;
                self.requested_at = Some(now);
                ShowAction::Rebuild
            }
            Phase::Rebuilding => ShowAction::Wait,
        }
    }

    /// The build ended: revealed (`true`), or failed and nothing exists.
    fn rebuilt(&mut self, ok: bool) -> Option<Instant> {
        if self.phase != Phase::Rebuilding {
            return None;
        }
        self.phase = if ok { Phase::Present } else { Phase::Released };
        if ok {
            self.was_maximized = false;
        }
        self.requested_at.take()
    }

    fn keeps_app_alive(&self) -> bool {
        self.phase != Phase::Present
    }
}

static LIFECYCLE: Mutex<Lifecycle> = Mutex::new(Lifecycle::new());

/// The page of the window being built signalled it has rendered.
static READY: Mutex<Option<tokio::sync::oneshot::Sender<()>>> = Mutex::new(None);

fn lifecycle() -> std::sync::MutexGuard<'static, Lifecycle> {
    LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The page's question: the token to answer with.
pub const RELEASE_ASK_EVENT: &str = "main-window:release-ask";

/// Close-to-tray, with the webview to let go: the window is already hidden;
/// ask its page whether it holds anything a rebuilt one would not have.
pub fn ask_release(window: &tauri::Window) {
    use tauri::Emitter;
    let maximized = window.is_maximized().unwrap_or(false);
    let Some(token) = lifecycle().ask(maximized) else {
        return;
    };
    if let Err(err) = window.app_handle().emit_to(LABEL, RELEASE_ASK_EVENT, token) {
        // No answer will come: the window stays hidden, as without the
        // setting.
        tracing::warn!(%err, "main window: could not ask the page, kept hidden");
    }
}

/// The page's answer to [`ask_release`]: the window goes only when it holds
/// nothing and `token` is the ask still pending.
pub fn answer_release(app: &AppHandle, token: u64, holds: bool) {
    if holds {
        tracing::info!("main window: kept hidden, its page holds work");
        return;
    }
    let Some(window) = app.get_webview_window(LABEL) else {
        return;
    };
    if !lifecycle().release(token) {
        return;
    }
    if let Err(err) = window.destroy() {
        tracing::warn!(%err, "main window: could not let it go, kept hidden");
        // A show that came in meanwhile waited for the window to be gone;
        // it is still there, so it is shown now.
        let show_now = lifecycle().release_failed();
        if show_now {
            show(app);
        }
        return;
    }
    tracing::info!("main window: released to the tray, webview let go");
}

/// `WindowEvent::Destroyed` of the main window, outside a quit.
pub fn on_destroyed(app: &AppHandle) {
    // Out of sight now, for the theater view's display hold; and the
    // memory bookkeeping forgets the window, so the rebuilt page loads at
    // the normal level like the first one did.
    crate::power::set_window_seen(false);
    // The theater view's display hold is the page's, which gives it back
    // when the view closes; a page destroyed with the view open never does,
    // and the rebuilt one starts with it closed.
    crate::power::set_display_held(false);
    webview_memory::forget(LABEL);
    if lifecycle().destroyed() {
        spawn_rebuild(app);
    }
}

/// Whether the run loop must refuse an exit asked for because the last
/// window went away.
pub fn keeps_app_alive() -> bool {
    lifecycle().keeps_app_alive()
}

/// Bring the main window to the front, building it again if it was
/// released.
pub fn show(app: &AppHandle) {
    let action = lifecycle().show(Instant::now());
    match action {
        ShowAction::ShowExisting => {
            if let Some(window) = app.get_webview_window(LABEL) {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
                webview_memory::sync(&window);
            }
        }
        ShowAction::Rebuild => spawn_rebuild(app),
        ShowAction::Wait => {}
    }
}

/// [`show`], then wait until the window is on screen, for a caller that
/// hides itself in its place (the mini-player): `false` when it is not
/// within the rebuild's own wait and a margin, the rebuild having failed.
pub async fn show_and_wait(app: &AppHandle) -> bool {
    show(app);
    let give_up = Instant::now() + READY_WAIT + Duration::from_secs(3);
    loop {
        let visible = app
            .get_webview_window(LABEL)
            .is_some_and(|window| window.is_visible().unwrap_or(false));
        if visible && !lifecycle().keeps_app_alive() {
            return true;
        }
        if Instant::now() >= give_up {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The frontend signalled its first render. Only a window being rebuilt is
/// waiting for it; the launch's own handoff has its rendezvous in
/// `commands::ready`.
pub fn page_ready() {
    if let Some(tx) = READY.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = tx.send(());
    }
}

fn spawn_rebuild(app: &AppHandle) {
    let app = app.clone();
    // Off the event loop's thread: building a webview window from inside
    // one of its handlers deadlocks on Windows.
    tauri::async_runtime::spawn(async move {
        let ok = rebuild(&app).await;
        let mut lifecycle = lifecycle();
        let maximize = ok && lifecycle.was_maximized;
        let requested_at = lifecycle.rebuilt(ok);
        drop(lifecycle);
        if maximize {
            if let Some(window) = app.get_webview_window(LABEL) {
                let _ = window.maximize();
            }
        }
        if ok {
            tracing::info!(
                elapsed_ms = requested_at.map(|t| t.elapsed().as_millis()),
                "main window: rebuilt and shown"
            );
        } else {
            // Released again: the next way back (the tray, a second
            // launch) builds it anew.
            tracing::warn!("main window: rebuild failed, the next request tries again");
        }
    });
}

async fn rebuild(app: &AppHandle) -> bool {
    let (tx, rx) = tokio::sync::oneshot::channel();
    *READY.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

    let Some(mut config) = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == LABEL)
        .cloned()
    else {
        tracing::error!("main window: no declaration to rebuild it from");
        return false;
    };
    // Hidden until the page has rendered, as at launch.
    config.visible = false;
    config.url = restored_url(&config.url);

    let built = WebviewWindowBuilder::from_config(app, &config).and_then(|b| b.build());
    if let Err(err) = built {
        tracing::error!(%err, "main window: rebuild failed");
        READY.lock().unwrap_or_else(|e| e.into_inner()).take();
        return false;
    }

    // The thumbnail toolbar subclasses the window, which is a new one.
    #[cfg(target_os = "windows")]
    crate::taskbar_buttons::attach_to_main(app);

    if tokio::time::timeout(READY_WAIT, rx).await.is_err() {
        tracing::warn!("main window: no ready signal from the rebuilt page, showing it anyway");
    }
    // Bounds and frame first, then the reveal, as at the end of the splash.
    // A few tries, as there: the window is shown or nothing is.
    for attempt in 0..5 {
        if crate::startup::restore_bounds_and_reveal(app.clone()).await {
            return true;
        }
        tracing::warn!(attempt, "main window: reveal failed, retrying");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // A window that exists but will not show is still a window: count it as
    // present so the next request shows it rather than building another.
    app.get_webview_window(LABEL).is_some()
}

/// The declared address, with `restored=1` added to its query and the
/// launch's `safe-mode=1` taken out: the page applies safe mode by writing
/// Studio over the profile's skin, which a skin chosen since the launch must
/// not lose. The other parameters (`renderer=software`) still hold for the
/// process and are kept.
fn restored_url(url: &WebviewUrl) -> WebviewUrl {
    match url {
        WebviewUrl::App(path) => {
            let path = path.to_string_lossy();
            let (file, query) = path.split_once('?').unwrap_or((path.as_ref(), ""));
            let file = if file.is_empty() { "index.html" } else { file };
            let mut params: Vec<&str> = query
                .split('&')
                .filter(|param| !param.is_empty() && *param != "safe-mode=1")
                .collect();
            params.push("restored=1");
            WebviewUrl::App(format!("{file}?{}", params.join("&")).into())
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests;
