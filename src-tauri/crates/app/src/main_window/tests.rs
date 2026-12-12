use super::*;

fn present() -> Lifecycle {
    Lifecycle::new()
}

/// Closed to the tray, and the page answered that it holds nothing.
fn close_and_release(l: &mut Lifecycle, maximized: bool) -> bool {
    match l.ask(maximized) {
        Some(token) => l.release(token),
        None => false,
    }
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
    assert!(close_and_release(&mut l, false));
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
    assert!(close_and_release(&mut l, false));
    assert_eq!(l.show(Instant::now()), ShowAction::Wait);
    assert_eq!(l.show(Instant::now()), ShowAction::Wait);
    assert!(l.destroyed(), "the pending show starts the build");
    assert_eq!(l.show(Instant::now()), ShowAction::Wait);
    assert!(l.rebuilt(true).is_some());
}

#[test]
fn a_failed_rebuild_can_be_tried_again() {
    let mut l = present();
    close_and_release(&mut l, false);
    l.destroyed();
    assert_eq!(l.show(Instant::now()), ShowAction::Rebuild);
    assert!(l.rebuilt(false).is_some());
    assert!(l.keeps_app_alive(), "still no window");
    assert_eq!(l.show(Instant::now()), ShowAction::Rebuild);
}

#[test]
fn only_a_present_window_is_released() {
    let mut l = present();
    assert!(close_and_release(&mut l, true));
    assert!(!close_and_release(&mut l, true), "already on its way out");
    l.destroyed();
    assert!(!close_and_release(&mut l, false));
    assert!(!l.destroyed(), "a second Destroyed changes nothing");
}

/// The page holds what it holds when it answers, not what it had said
/// before: nothing goes until it answers, and a window shown again in
/// between stays whatever the answer.
#[test]
fn the_window_goes_only_on_the_answer_to_the_pending_ask() {
    let mut l = present();
    let first = l.ask(false).unwrap();
    assert!(!l.keeps_app_alive(), "hidden, still there");
    let second = l.ask(false).unwrap();
    assert!(!l.release(first), "a later close replaced that ask");
    assert_eq!(l.show(Instant::now()), ShowAction::ShowExisting);
    assert!(!l.release(second), "shown again before the answer");
    let third = l.ask(true).unwrap();
    assert!(l.release(third));
    assert!(l.was_maximized);
    assert!(!l.release(third), "answered once");
}

#[test]
fn a_window_that_could_not_be_destroyed_is_still_present() {
    let mut l = present();
    assert!(close_and_release(&mut l, false));
    assert!(!l.release_failed(), "nothing asked to see it");
    assert!(!l.keeps_app_alive());
    assert_eq!(l.show(Instant::now()), ShowAction::ShowExisting);
}

/// A show asked for while the window was going waits for it to be gone;
/// when it could not go, that show is honoured on the window still there,
/// once.
#[test]
fn a_show_waiting_on_a_release_that_failed_is_honoured() {
    let mut l = present();
    assert!(close_and_release(&mut l, false));
    assert_eq!(l.show(Instant::now()), ShowAction::Wait);
    assert!(l.release_failed(), "the waiting show goes ahead");
    assert!(!l.release_failed(), "once");
    assert_eq!(l.show(Instant::now()), ShowAction::ShowExisting);
}

#[test]
fn the_maximized_state_is_kept_until_the_rebuild_succeeds() {
    let mut l = present();
    close_and_release(&mut l, true);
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
