//! The order of turns, with writes that are only futures: what a turn runs,
//! when, and what it refuses. The registry is shared by every test of the
//! process, so each test rates a profile of its own.

use super::{applied_at, forget_idle_at, is_idle, RatingTurn, LINGER_FOR_TESTS};
use crate::error::AppError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

async fn write(stored: &Mutex<Vec<u8>>, value: u8) -> Result<u8, AppError> {
    stored.lock().unwrap().push(value);
    Ok(value)
}

#[tokio::test]
async fn ratings_applied_in_the_order_asked_both_run() {
    let stored = Mutex::new(Vec::new());
    let first = RatingTurn::claim(9_001, 1, 1.0);
    let second = RatingTurn::claim(9_001, 1, 2.0);
    assert_eq!(first.take(|| write(&stored, 1)).await.unwrap(), Some(1));
    assert_eq!(second.take(|| write(&stored, 2)).await.unwrap(), Some(2));
    assert_eq!(*stored.lock().unwrap(), [1, 2]);
}

/// The defect: the rating asked for first finishing last. Its turn sees the
/// later one applied and writes nothing.
#[tokio::test]
async fn a_rating_asked_before_one_applied_is_refused() {
    let stored = Mutex::new(Vec::new());
    let first = RatingTurn::claim(9_002, 1, 1.0);
    let second = RatingTurn::claim(9_002, 1, 2.0);
    assert_eq!(second.take(|| write(&stored, 2)).await.unwrap(), Some(2));
    assert_eq!(first.take(|| write(&stored, 1)).await.unwrap(), None);
    assert_eq!(*stored.lock().unwrap(), [2]);
}

/// What the review found in the first version, which ordered ratings by
/// their turns: the command called first can resume second and take its
/// turn second. Its stamp still says it is the older rating.
#[tokio::test]
async fn the_stamp_orders_ratings_not_the_turns() {
    let stored = Mutex::new(Vec::new());
    let later = RatingTurn::claim(9_010, 1, 2.0);
    assert_eq!(later.take(|| write(&stored, 2)).await.unwrap(), Some(2));
    let earlier = RatingTurn::claim(9_010, 1, 1.0);
    assert_eq!(earlier.take(|| write(&stored, 1)).await.unwrap(), None);
    assert_eq!(*stored.lock().unwrap(), [2]);

    // Both turns taken, the newer one taken first and run first.
    let later = RatingTurn::claim(9_011, 1, 2.0);
    let earlier = RatingTurn::claim(9_011, 1, 1.0);
    assert_eq!(later.take(|| write(&stored, 4)).await.unwrap(), Some(4));
    assert_eq!(earlier.take(|| write(&stored, 3)).await.unwrap(), None);
    assert_eq!(*stored.lock().unwrap(), [2, 4]);
}

/// Two ratings with the same stamp cannot be told apart: both are applied,
/// rather than one dropped for a tie.
#[tokio::test]
async fn ratings_with_the_same_stamp_are_both_applied() {
    let stored = Mutex::new(Vec::new());
    let one = RatingTurn::claim(9_012, 1, 5.0);
    let other = RatingTurn::claim(9_012, 1, 5.0);
    assert_eq!(other.take(|| write(&stored, 2)).await.unwrap(), Some(2));
    assert_eq!(one.take(|| write(&stored, 1)).await.unwrap(), Some(1));
}

/// A turn waits for the one running, rather than writing beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turns_of_one_track_run_one_at_a_time() {
    let first = RatingTurn::claim(9_003, 1, 1.0);
    let second = RatingTurn::claim(9_003, 1, 2.0);
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let (started, has_started) = tokio::sync::oneshot::channel::<()>();
    let first_done = Arc::new(AtomicBool::new(false));

    let done = Arc::clone(&first_done);
    let running = tokio::spawn(async move {
        first
            .take(|| async move {
                started.send(()).unwrap();
                released.await.unwrap();
                done.store(true, Ordering::SeqCst);
                Ok::<_, AppError>(())
            })
            .await
    });
    has_started.await.unwrap();

    let done = Arc::clone(&first_done);
    let waiting = tokio::spawn(async move {
        second
            .take(|| async move { Ok::<_, AppError>(done.load(Ordering::SeqCst)) })
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !waiting.is_finished(),
        "the second turn ran beside the first"
    );

    release.send(()).unwrap();
    running.await.unwrap().unwrap();
    assert_eq!(
        waiting.await.unwrap().unwrap(),
        Some(true),
        "the second turn ran after the first had finished"
    );
}

/// A write that failed was not applied: an older rating still runs.
#[tokio::test]
async fn a_failed_rating_does_not_refuse_an_older_one() {
    let stored = Mutex::new(Vec::new());
    let first = RatingTurn::claim(9_004, 1, 1.0);
    let second = RatingTurn::claim(9_004, 1, 2.0);
    let failed = second
        .take(|| async { Err::<u8, _>(AppError::Other("disk".into())) })
        .await;
    assert!(failed.is_err());
    assert_eq!(first.take(|| write(&stored, 1)).await.unwrap(), Some(1));
    assert_eq!(*stored.lock().unwrap(), [1]);
}

/// Another track, or the same id in another profile's database, is another
/// order.
#[tokio::test]
async fn other_tracks_and_other_profiles_keep_their_own_order() {
    let stored = Mutex::new(Vec::new());
    let here = RatingTurn::claim(9_005, 1, 1.0);
    let other_track = RatingTurn::claim(9_005, 2, 2.0);
    let other_profile = RatingTurn::claim(9_006, 1, 3.0);
    assert_eq!(
        other_track.take(|| write(&stored, 2)).await.unwrap(),
        Some(2)
    );
    assert_eq!(
        other_profile.take(|| write(&stored, 3)).await.unwrap(),
        Some(3)
    );
    assert_eq!(here.take(|| write(&stored, 1)).await.unwrap(), Some(1));
}

/// Once its last turn is over, a track keeps the stamp of its last rating
/// for a while, so an older rating that arrives only then is refused; then
/// it is forgotten.
#[tokio::test]
async fn a_track_keeps_its_last_stamp_for_a_while_after_its_turns() {
    let applied = RatingTurn::claim(9_007, 1, 2.0);
    let waiting = RatingTurn::claim(9_007, 1, 3.0);
    applied
        .take(|| async { Ok::<_, AppError>(()) })
        .await
        .unwrap();
    assert_eq!(is_idle(9_007, 1), Some(false), "a turn is still held");
    drop(waiting);
    assert_eq!(is_idle(9_007, 1), Some(true));

    let applied_when = applied_at(9_007, 1).expect("a rating was applied");
    let late = RatingTurn::claim(9_007, 1, 1.0);
    assert_eq!(
        late.take(|| async { Ok::<_, AppError>(()) }).await.unwrap(),
        None,
        "the stamp outlived the turns"
    );
    // The time it is kept runs from the rating applied, not from the last
    // turn: refusing ratings does not keep a stamp alive.
    assert_eq!(applied_at(9_007, 1), Some(applied_when));

    forget_idle_at(9_007, 1, Instant::now());
    assert_eq!(is_idle(9_007, 1), Some(true), "not before its time");
    forget_idle_at(
        9_007,
        1,
        Instant::now() + LINGER_FOR_TESTS + Duration::from_secs(1),
    );
    assert_eq!(is_idle(9_007, 1), None);
}

/// A track with nothing applied is forgotten with its last turn.
#[tokio::test]
async fn a_track_with_nothing_applied_is_forgotten_with_its_last_turn() {
    let refused = RatingTurn::claim(9_008, 1, 1.0);
    let failed = RatingTurn::claim(9_008, 1, 2.0);
    let _ = failed
        .take(|| async { Err::<(), _>(AppError::Other("disk".into())) })
        .await;
    assert_eq!(is_idle(9_008, 1), Some(false));
    drop(refused);
    assert_eq!(is_idle(9_008, 1), None);
}

/// The last two turns of a track dropped at the same moment on two threads
/// still leave nothing behind: each used to count the other's reference
/// under the lock, and neither removed the track.
#[test]
fn two_last_turns_dropped_at_once_leave_nothing_behind() {
    for track in 0..200 {
        let first = RatingTurn::claim(9_009, track, 1.0);
        let second = RatingTurn::claim(9_009, track, 2.0);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let threads = [first, second].map(|turn| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                drop(turn);
            })
        });
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(is_idle(9_009, track), None, "track {track}");
    }
}
