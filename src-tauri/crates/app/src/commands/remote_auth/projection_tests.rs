use super::*;
use crate::error::{AppError, ShownKind};
use crate::remote::drain::tests::{Bench, First, PROFILE};

async fn account(bench: &Bench) -> String {
    let mut conn = bench.pool.acquire().await.unwrap();
    crate::remote::binding::binding_identity(&mut conn)
        .await
        .unwrap()
        .unwrap()
}

async fn local_playlist(bench: &Bench) {
    sqlx::query("INSERT INTO playlist (id, name, created_at, updated_at) VALUES (10, 'Mix', 1, 1)")
        .execute(&bench.pool)
        .await
        .unwrap();
}

/// A playlist's id means another playlist, or none, in another profile.
#[tokio::test]
async fn another_profile_gets_no_playlist_on_the_server() {
    let bench = Bench::new(First::Accept, &[]).await;
    local_playlist(&bench).await;
    let binding = account(&bench).await;

    let refused = pinned_twin(bench.state, PROFILE + 1, 10, &binding, None).await;

    assert!(matches!(
        refused.map(|_| ()),
        Err(AppError::Shown {
            kind: ShownKind::ReconciliationLinkProfileChanged,
            ..
        })
    ));
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_mutation")
        .fetch_one(&bench.pool)
        .await
        .unwrap();
    assert_eq!(queued, 0);
}

/// Another account's sign-in empties the queue: the playlist did not reach
/// the server, and an empty queue must not be read as if it had.
#[tokio::test]
async fn a_queue_emptied_by_another_account_is_not_a_playlist_sent() {
    let bench = Bench::new(First::Accept, &[]).await;
    local_playlist(&bench).await;
    let binding = account(&bench).await;
    let (pool, twin) = pinned_twin(bench.state, PROFILE, 10, &binding, None)
        .await
        .unwrap();
    let operations = &twin.queued.operations;
    assert_eq!(
        playlist_push(&pool, &binding, operations).await.unwrap(),
        PlaylistPush::Waiting
    );

    bench.sign_in_as_b().await;

    assert!(matches!(
        playlist_push(&pool, &binding, operations).await,
        Err(AppError::Shown {
            kind: ShownKind::RemoteAccountChanged,
            ..
        })
    ));
}

/// A token refreshed during the push can correct the device. The account is
/// the same and so is its queue: saying "failed" of a playlist that arrived
/// would have the user make a second one.
#[tokio::test]
async fn a_device_corrected_during_the_push_is_still_the_same_account() {
    let bench = Bench::new(First::Accept, &[]).await;
    local_playlist(&bench).await;
    let binding = account(&bench).await;
    let (pool, twin) = pinned_twin(bench.state, PROFILE, 10, &binding, None)
        .await
        .unwrap();
    sqlx::query("UPDATE remote_binding SET device_id = 'corrected'")
        .execute(&bench.pool)
        .await
        .unwrap();

    assert_eq!(
        playlist_push(&pool, &binding, &twin.queued.operations)
            .await
            .unwrap(),
        PlaylistPush::Waiting
    );
}

/// The playlist is queued on disk: a read that fails afterwards is no reason to
/// say that it was not created.
#[tokio::test]
async fn a_playlist_queued_is_waiting_when_the_queue_cannot_be_read() {
    let bench = Bench::new(First::Accept, &[]).await;
    local_playlist(&bench).await;
    let binding = account(&bench).await;
    let (pool, twin) = pinned_twin(bench.state, PROFILE, 10, &binding, None)
        .await
        .unwrap();
    pool.close().await;

    assert_eq!(
        playlist_push(&pool, &binding, &twin.queued.operations)
            .await
            .unwrap(),
        PlaylistPush::Waiting
    );
}
