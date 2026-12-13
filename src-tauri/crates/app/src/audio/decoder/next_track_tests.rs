use super::control::{judge_next, NextVerdict};

#[test]
fn a_different_track_replaces_the_one_prepared() {
    assert_eq!(
        judge_next(1, 5, 1, false, Some(2), true),
        NextVerdict::Replace
    );
    // Nothing prepared yet: the first answer, or one after a clear.
    assert_eq!(judge_next(1, 5, 1, false, None, true), NextVerdict::Replace);
}

#[test]
fn the_same_track_keeps_its_stream() {
    assert_eq!(judge_next(1, 2, 1, false, Some(2), true), NextVerdict::Keep);
}

/// Prepared for a track that has since been replaced (a load, or the
/// hand-off itself): never set up as the next of the track playing now.
#[test]
fn a_next_prepared_for_another_track_is_dropped() {
    assert_eq!(judge_next(1, 5, 2, false, None, true), NextVerdict::Drop);
    assert_eq!(judge_next(1, 5, 2, false, Some(3), true), NextVerdict::Drop);
}

/// The fade has started: the track fading in is the next one.
#[test]
fn once_the_fade_has_started_nothing_changes() {
    assert_eq!(judge_next(1, 5, 1, true, Some(2), true), NextVerdict::Drop);
    assert_eq!(judge_next(1, 2, 1, true, Some(2), true), NextVerdict::Drop);
}

/// The same track offered from another path (its library file, where its
/// server copy was prepared before offline mode) is another stream.
#[test]
fn the_same_track_from_another_path_replaces_its_stream() {
    assert_eq!(
        judge_next(1, 2, 1, false, Some(2), false),
        NextVerdict::Replace
    );
    // Not once its fade has started.
    assert_eq!(judge_next(1, 2, 1, true, Some(2), false), NextVerdict::Drop);
}
