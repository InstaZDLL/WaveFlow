use super::*;
use crate::audio::state::SharedPlayback;

/// A load of a new intent, claimed by its producer, sent and accepted by the
/// decoder.
fn load(shared: &SharedPlayback) -> u64 {
    let intent = LoadIntent::claim(shared).get();
    assert!(shared.try_claim_load(intent));
    shared.mark_load_published(intent);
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

    assert!(shared.try_claim_load(next), "Next claims its track");
    shared.mark_load_published(next);

    assert!(overtaken_since_end(&shared, loaded));
    assert!(
        shared.try_claim_load(end),
        "the intent alone would have let it through"
    );
}

/// The start of a queue claimed before the track ended and replaced the
/// queue, and sends its first track after the end (its ticket on the way):
/// the end does not move the queue past the track the user picked.
#[test]
fn an_end_after_a_queue_was_replaced_and_before_its_send_moves_nothing() {
    let shared = SharedPlayback::new();
    let loaded = load(&shared);
    let started = LoadIntent::claim(&shared).get();
    assert!(shared.try_claim_load(started));
    shared.mark_load_published(started);
    let end = LoadIntent::claim(&shared).get();

    assert!(overtaken_since_end(&shared, loaded));
    assert!(
        shared.try_claim_load(end),
        "the intent alone would have let it through"
    );
}

/// A step that claimed and gave up (its cursor write failed, the database
/// busy) replaced nothing: the end of the track still playing advances, once
/// the database answers again.
#[test]
fn an_end_after_a_step_that_gave_up_still_advances() {
    let shared = SharedPlayback::new();
    let loaded = load(&shared);
    let gave_up = LoadIntent::claim(&shared).get();
    assert!(shared.try_claim_load(gave_up));
    let end = LoadIntent::claim(&shared).get();

    assert!(!overtaken_since_end(&shared, loaded));
    assert!(shared.try_claim_load(end));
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
