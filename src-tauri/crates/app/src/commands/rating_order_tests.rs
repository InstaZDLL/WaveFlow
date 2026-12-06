//! The order of turns, with writes that are only futures: what a turn runs,
//! when, and what it refuses. The registry is shared by every test of the
//! process, so each test rates a profile of its own.

use super::{is_registered, RatingTurn};
use crate::error::AppError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

async fn write(stored: &Mutex<Vec<u8>>, value: u8) -> Result<u8, AppError> {
    stored.lock().unwrap().push(value);
    Ok(value)
}

#[tokio::test]
async fn turns_taken_in_order_both_run() {
    let stored = Mutex::new(Vec::new());
    let first = RatingTurn::claim(9_001, 1);
    let second = RatingTurn::claim(9_001, 1);
    assert_eq!(first.take(|| write(&stored, 1)).await.unwrap(), Some(1));
    assert_eq!(second.take(|| write(&stored, 2)).await.unwrap(), Some(2));
    assert_eq!(*stored.lock().unwrap(), [1, 2]);
}

/// The defect: the rating asked for first finishing last. Its turn sees the
/// later one applied and writes nothing.
#[tokio::test]
async fn an_earlier_turn_after_a_later_one_is_refused() {
    let stored = Mutex::new(Vec::new());
    let first = RatingTurn::claim(9_002, 1);
    let second = RatingTurn::claim(9_002, 1);
    assert_eq!(second.take(|| write(&stored, 2)).await.unwrap(), Some(2));
    assert_eq!(first.take(|| write(&stored, 1)).await.unwrap(), None);
    assert_eq!(*stored.lock().unwrap(), [2]);
}

/// A turn waits for the one running, rather than writing beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turns_of_one_track_run_one_at_a_time() {
    let first = RatingTurn::claim(9_003, 1);
    let second = RatingTurn::claim(9_003, 1);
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
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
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

/// A write that failed was not applied: an earlier turn still runs.
#[tokio::test]
async fn a_failed_turn_does_not_refuse_an_earlier_one() {
    let stored = Mutex::new(Vec::new());
    let first = RatingTurn::claim(9_004, 1);
    let second = RatingTurn::claim(9_004, 1);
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
    let here = RatingTurn::claim(9_005, 1);
    let other_track = RatingTurn::claim(9_005, 2);
    let other_profile = RatingTurn::claim(9_006, 1);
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

/// Nothing is kept for a track once its last turn is over.
#[tokio::test]
async fn the_track_is_forgotten_after_its_last_turn() {
    let first = RatingTurn::claim(9_007, 1);
    let second = RatingTurn::claim(9_007, 1);
    first
        .take(|| async { Ok::<_, AppError>(()) })
        .await
        .unwrap();
    assert!(is_registered(9_007, 1), "a turn is still waiting");
    drop(second);
    assert!(!is_registered(9_007, 1));

    let refused = RatingTurn::claim(9_008, 1);
    let applied = RatingTurn::claim(9_008, 1);
    applied
        .take(|| async { Ok::<_, AppError>(()) })
        .await
        .unwrap();
    assert_eq!(
        refused
            .take(|| async { Ok::<_, AppError>(()) })
            .await
            .unwrap(),
        None
    );
    assert!(!is_registered(9_008, 1));
}

/// The last two turns of a track dropped at the same moment on two threads
/// still leave nothing behind: each used to count the other's reference
/// under the lock, and neither removed the slot.
#[test]
fn two_last_turns_dropped_at_once_leave_nothing_behind() {
    for track in 0..200 {
        let first = RatingTurn::claim(9_009, track);
        let second = RatingTurn::claim(9_009, track);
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
        assert!(!is_registered(9_009, track), "track {track}");
    }
}
