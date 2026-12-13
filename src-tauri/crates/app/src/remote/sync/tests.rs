use super::*;
use crate::remote::binding::RemoteIdentity;
use crate::remote::drain::tests::{Bench, First, PROFILE};

// The read half of the same race as the queue's: what A's client fetched
// lands after account B signed in on the profile.

async fn bound(bench: &Bench) -> RemoteBinding {
    let mut conn = bench.pool.acquire().await.unwrap();
    binding::read(&mut conn).await.unwrap().unwrap()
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

    let result = catch_up(bench.state, PROFILE, &client, 0).await;

    assert!(result.is_err(), "{result:?}");
    assert_untouched(&bound(&bench).await);
}
