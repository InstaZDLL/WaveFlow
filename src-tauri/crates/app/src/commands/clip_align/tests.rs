use super::*;

fn stopped(slot: &Slot<'_>) -> bool {
    slot.cancelled()
}

#[test]
fn a_cancel_stops_its_own_request_only() {
    let jobs = ClipAlignJobs::default();
    let first = jobs.slot(1);
    let second = jobs.slot(2);
    jobs.cancel(1);
    assert!(stopped(&first));
    assert!(!stopped(&second));
}

#[test]
fn a_newer_request_does_not_stop_an_older_one() {
    let jobs = ClipAlignJobs::default();
    let older = jobs.slot(7);
    let _newer = jobs.slot(8);
    assert!(!stopped(&older));
}

#[test]
fn a_cancel_that_arrives_first_stops_its_request_when_it_comes() {
    let jobs = ClipAlignJobs::default();
    jobs.cancel(3);
    let other = jobs.slot(4);
    let late = jobs.slot(3);
    assert!(stopped(&late));
    assert!(!stopped(&other));
    // Used once: the same id asked again later is not born stopped.
    drop(late);
    assert!(!stopped(&jobs.slot(3)));
}

#[test]
fn a_finished_request_leaves_nothing_to_cancel() {
    let jobs = ClipAlignJobs::default();
    drop(jobs.slot(5));
    assert!(jobs
        .running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .flags
        .is_empty());
    // A cancel for it now waits for a request that will not come, and is
    // forgotten once enough others have been kept.
    for id in 100..100 + EARLY_CANCELS as u32 + 1 {
        jobs.cancel(id);
    }
    jobs.cancel(5);
    let running = jobs.running.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(running.cancelled_early.len(), EARLY_CANCELS);
    assert!(!running.cancelled_early.contains(&100));
}
