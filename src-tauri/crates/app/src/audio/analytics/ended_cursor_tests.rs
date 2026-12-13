use super::*;
use crate::audio::state::SharedPlayback;

/// A load of a new intent, claimed by its producer and accepted by the
/// decoder.
fn load(shared: &SharedPlayback) -> u64 {
    let intent = LoadIntent::claim(shared).get();
    assert!(shared.try_claim_load(intent));
    intent
}

/// The race of a step that waits for its ticket: Next claims its intent, the
/// track ends and claims a newer one, Next then publishes. The end, whose
/// claim would still pass, must not move the queue a second time.
#[test]
fn an_end_overtaken_by_a_step_waiting_for_its_ticket_moves_nothing() {
    let shared = SharedPlayback::new();
    let loaded = load(&shared);
    let next = LoadIntent::claim(&shared).get();
    let end = LoadIntent::claim(&shared).get();
    assert!(end > next);

    assert!(shared.try_claim_load(next), "Next publishes its track");

    assert!(overtaken_since_end(&shared, loaded));
    assert!(
        shared.try_claim_load(end),
        "the intent alone would have let it through"
    );
}

/// A step that claimed before the track ended and publishes after (the start
/// of a queue minting its first ticket, Next writing the cursor): the end
/// does not move the queue past what the step put there.
#[test]
fn an_end_after_a_step_claimed_and_before_it_published_moves_nothing() {
    let shared = SharedPlayback::new();
    let loaded = load(&shared);
    assert!(shared.try_claim_load(LoadIntent::claim(&shared).get()));
    let end = LoadIntent::claim(&shared).get();

    assert!(overtaken_since_end(&shared, loaded));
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
    let loaded = load(&shared);
    let _again = load(&shared);

    assert!(overtaken_since_end(&shared, loaded));
}

/// A row removed under the cursor (MPD's `delete` of the track playing)
/// moves the cursor and loads nothing, and a gapless or crossfade hand-off
/// moves it under the load it started from: the end still advances.
#[test]
fn an_end_with_no_load_since_still_advances() {
    let shared = SharedPlayback::new();
    let loaded = load(&shared);
    let end = LoadIntent::claim(&shared).get();

    assert!(!overtaken_since_end(&shared, loaded));
    assert!(shared.try_claim_load(end));
}
