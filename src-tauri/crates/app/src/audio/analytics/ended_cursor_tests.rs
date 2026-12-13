use super::*;
use crate::audio::state::SharedPlayback;

/// A track playing under the load of intent `loaded`, which ends: the
/// intent its auto-advance claims, and the newest load it saw published.
fn ended(shared: &SharedPlayback, loaded: u64) -> (u64, u64) {
    assert!(shared.try_claim_load(loaded));
    let end = LoadIntent::claim(shared).get();
    (end, shared.newest_load_intent.load(Ordering::Acquire))
}

/// The race of a step that waits for its ticket: Next claims its intent, the
/// track ends and claims a newer one, Next then publishes. The end, whose
/// claim would still pass, must not move the queue a second time.
#[test]
fn an_end_overtaken_by_a_step_waiting_for_its_ticket_moves_nothing() {
    let shared = SharedPlayback::new();
    let loaded = LoadIntent::claim(&shared).get();
    let next = LoadIntent::claim(&shared).get();
    let (end, published) = ended(&shared, loaded);
    assert!(end > next);

    assert!(shared.try_claim_load(next), "Next publishes its track");

    assert!(overtaken_since_end(&shared, published));
    assert!(
        shared.try_claim_load(end),
        "the intent alone would have let it through"
    );
}

/// `[A, A, B]`, or A replayed: what Next publishes is the same track, but a
/// new load, and the end of the first does not skip it.
#[test]
fn the_same_track_loaded_again_is_not_taken_for_the_one_that_ended() {
    let shared = SharedPlayback::new();
    let loaded = LoadIntent::claim(&shared).get();
    let again = LoadIntent::claim(&shared).get();
    let (_, published) = ended(&shared, loaded);

    assert!(shared.try_claim_load(again));

    assert!(overtaken_since_end(&shared, published));
}

/// A row removed under the cursor (MPD's `delete` of the track playing)
/// moves the cursor and loads nothing: the end still advances, as before.
#[test]
fn an_end_with_no_load_since_still_advances() {
    let shared = SharedPlayback::new();
    let loaded = LoadIntent::claim(&shared).get();
    let (end, published) = ended(&shared, loaded);

    assert!(!overtaken_since_end(&shared, published));
    assert!(shared.try_claim_load(end));
}
