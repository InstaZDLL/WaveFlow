use super::*;

fn present() -> Lifecycle {
    Lifecycle::new()
}

#[test]
fn a_present_window_is_shown_not_rebuilt() {
    let mut l = present();
    assert_eq!(l.show(Instant::now()), ShowAction::ShowExisting);
    assert!(!l.keeps_app_alive());
}

#[test]
fn released_then_shown_rebuilds_once() {
    let mut l = present();
    assert!(l.release(false));
    assert!(l.keeps_app_alive());
    assert!(!l.destroyed(), "nobody asked for the window yet");
    assert!(l.keeps_app_alive());
    assert_eq!(l.show(Instant::now()), ShowAction::Rebuild);
    // A second click while the page loads starts nothing more.
    assert_eq!(l.show(Instant::now()), ShowAction::Wait);
    assert!(l.rebuilt(true).is_some());
    assert!(!l.keeps_app_alive());
    assert_eq!(l.show(Instant::now()), ShowAction::ShowExisting);
}

/// The label is reused only once the old window is gone from Tauri's
/// books: a show that lands before `Destroyed` waits for it.
#[test]
fn a_show_before_destroyed_builds_at_destroyed() {
    let mut l = present();
    assert!(l.release(false));
    assert_eq!(l.show(Instant::now()), ShowAction::Wait);
    assert_eq!(l.show(Instant::now()), ShowAction::Wait);
    assert!(l.destroyed(), "the pending show starts the build");
    assert_eq!(l.show(Instant::now()), ShowAction::Wait);
    assert!(l.rebuilt(true).is_some());
}

#[test]
fn a_failed_rebuild_can_be_tried_again() {
    let mut l = present();
    l.release(false);
    l.destroyed();
    assert_eq!(l.show(Instant::now()), ShowAction::Rebuild);
    assert!(l.rebuilt(false).is_some());
    assert!(l.keeps_app_alive(), "still no window");
    assert_eq!(l.show(Instant::now()), ShowAction::Rebuild);
}

#[test]
fn only_a_present_window_is_released() {
    let mut l = present();
    assert!(l.release(true));
    assert!(!l.release(true), "already on its way out");
    l.destroyed();
    assert!(!l.release(false));
    assert!(!l.destroyed(), "a second Destroyed changes nothing");
}

#[test]
fn the_maximized_state_is_kept_until_the_rebuild_succeeds() {
    let mut l = present();
    l.release(true);
    l.destroyed();
    l.show(Instant::now());
    l.rebuilt(false);
    assert!(l.was_maximized);
    l.show(Instant::now());
    l.rebuilt(true);
    assert!(!l.was_maximized);
}

#[test]
fn the_rebuilt_address_says_it_was_restored() {
    let url = |s: &str| WebviewUrl::App(s.into());
    let app = |u: WebviewUrl| match u {
        WebviewUrl::App(p) => p.to_string_lossy().into_owned(),
        _ => panic!("not an app address"),
    };
    assert_eq!(
        app(restored_url(&url("index.html"))),
        "index.html?restored=1"
    );
    assert_eq!(app(restored_url(&url(""))), "index.html?restored=1");
    assert_eq!(
        app(restored_url(&url("index.html?renderer=software"))),
        "index.html?renderer=software&restored=1"
    );
}

#[test]
fn the_rebuilt_page_does_not_apply_safe_mode_again() {
    let url = |s: &str| WebviewUrl::App(s.into());
    let app = |u: WebviewUrl| match u {
        WebviewUrl::App(p) => p.to_string_lossy().into_owned(),
        _ => panic!("not an app address"),
    };
    assert_eq!(
        app(restored_url(&url("index.html?safe-mode=1"))),
        "index.html?restored=1"
    );
    assert_eq!(
        app(restored_url(&url(
            "index.html?safe-mode=1&renderer=software"
        ))),
        "index.html?renderer=software&restored=1"
    );
}
