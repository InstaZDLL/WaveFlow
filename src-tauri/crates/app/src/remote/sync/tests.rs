use super::*;
use crate::remote::binding::RemoteIdentity;
use crate::remote::drain::tests::{Bench, First, PROFILE};

// The read half of the same race as the queue's: what A's client fetched
// lands after account B signed in on the profile.

async fn bound(bench: &Bench) -> RemoteBinding {
    let mut conn = bench.pool.acquire().await.unwrap();
    binding::read(&mut conn).await.unwrap().unwrap()
}

/// The binding as a first sync leaves it: bootstrapped, at cursor 0.
async fn bootstrapped(bench: &Bench) {
    let mut conn = bench.pool.acquire().await.unwrap();
    binding::mark_bootstrapped(&mut conn, 0).await.unwrap();
}

/// B's binding as its sign-in wrote it: never bootstrapped, at the start of
/// its journal.
fn assert_untouched(binding: &RemoteBinding) {
    assert!(matches!(
        &binding.identity,
        RemoteIdentity::Waveflow { account_id, cursor: 0, .. } if account_id == "account-b"
    ));
    assert_eq!(binding.bootstrapped_at, None);
}

#[tokio::test]
async fn a_snapshot_fetched_before_another_sign_in_is_not_written() {
    let bench = Bench::new(First::SwitchDuringSync, &[]).await;
    let client = bench.client().await;

    let result = bootstrap(bench.state, PROFILE, &client).await;

    assert!(result.is_err(), "{result:?}");
    assert_untouched(&bound(&bench).await);
}

#[tokio::test]
async fn a_journal_page_fetched_before_another_sign_in_is_not_written() {
    let bench = Bench::new(First::SwitchDuringSync, &[]).await;
    let client = bench.client().await;

    let result = catch_up(bench.state, None, PROFILE, &client, 0).await;

    assert!(result.is_err(), "{result:?}");
    assert_untouched(&bound(&bench).await);
}

/// A `401` on the page whose refresh corrects the device: the page is still
/// the account's, and the cursor moves.
#[tokio::test]
async fn a_page_after_a_refresh_that_corrected_the_device_is_kept() {
    let bench = Bench::new(First::NewDeviceOnRetry, &[]).await;
    bootstrapped(&bench).await;
    let client = bench.client().await;

    let report = catch_up(bench.state, None, PROFILE, &client, 0)
        .await
        .unwrap();

    assert_eq!(report.cursor, 9);
    let binding = bound(&bench).await;
    assert!(matches!(
        &binding.identity,
        RemoteIdentity::Waveflow { account_id, device_id, cursor: 9 }
            if account_id == "account-a" && device_id == "device-a2"
    ));
}

/// The server forgotten and the same account signed in again while a page
/// was out: the identity is the one the client was built from, but the
/// binding is a new one, never bootstrapped. The page is dropped, not applied
/// to the empty projection, and the cursor stays where the sign-in put it.
#[tokio::test]
async fn a_page_asked_before_the_server_was_forgotten_is_not_written() {
    let bench = Bench::new(First::ForgetDuringSync, &[]).await;
    bootstrapped(&bench).await;
    let client = bench.client().await;

    let report = catch_up(bench.state, None, PROFILE, &client, 0)
        .await
        .unwrap();

    assert_eq!(report.cursor, 0);
    let binding = bound(&bench).await;
    assert!(matches!(
        &binding.identity,
        RemoteIdentity::Waveflow { account_id, cursor: 0, .. } if account_id == "account-a"
    ));
    assert_eq!(binding.bootstrapped_at, None);
}
