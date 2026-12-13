//! Where a library track plays from, by its link's preference.
//!
//! The registry of tickets is process-wide and the tests run in parallel, so
//! each test plays its own server track under its own profile id: none can
//! find a ticket, or a failed mint, another one left.

use std::cell::Cell;
use std::str::FromStr;

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use super::*;

const URL: &str = "http://server.test/api/v2/stream/ticket";

/// The real profile migrations, as the runtime pool has them: a trimmed
/// schema would drop the CHECK on `playback_preference`.
async fn pool() -> SqlitePool {
    let opts = SqliteConnectOptions::from_str(":memory:")
        .unwrap()
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO library (id, name, created_at, updated_at) VALUES (1, 'Test', 0, 0)")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// A library track at `path`, linked to `remote_id` with this status and
/// preference.
async fn linked(pool: &SqlitePool, path: &str, remote_id: &str, status: &str, preference: &str) {
    sqlx::query(
        "INSERT INTO track
            (id, library_id, file_path, file_hash, file_size, file_modified,
             title, duration_ms, added_at, is_available)
         VALUES (1, 1, ?, 'scan', 1, 0, 'Song', 1000, 0, 1)",
    )
    .bind(path)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO remote_track (remote_id, title, size, full_hash, cached_at)
         VALUES (?, 'Song', 1, ?, 0)",
    )
    .bind(remote_id)
    .bind("0".repeat(64))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO remote_track_link
            (local_track_id, remote_track_id, method, verified_full_hash,
             status, playback_preference, confirmed_at, verified_at)
         VALUES (1, ?, 'exact_full_hash', ?, ?, ?, 0, 0)",
    )
    .bind(remote_id)
    .bind("0".repeat(64))
    .bind(status)
    .bind(preference)
    .execute(pool)
    .await
    .unwrap();
}

/// [`resolve`], minting the ticket with `mint` when it is not in hand: what
/// a load that holds no lock does (`commands::player::play_path`).
async fn play_path<M, F>(
    pool: &SqlitePool,
    profile_id: i64,
    track_id: i64,
    file_path: &str,
    mint: M,
) -> PathBuf
where
    M: FnOnce(String) -> F,
    F: Future<Output = Option<String>>,
{
    match resolve(pool, profile_id, track_id, file_path).await {
        Resolution::Ready(path) => path,
        Resolution::Pending(pending) => pending.mint(mint).await,
    }
}

/// A file that is there, as the case the defect was about.
fn present_file() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.flac");
    std::fs::write(&path, b"audio").unwrap();
    let path = path.to_string_lossy().into_owned();
    (dir, path)
}

/// Play track 1, counting the mints asked; `answer` is what each returns.
async fn play(
    pool: &SqlitePool,
    profile_id: i64,
    path: &str,
    mints: &Cell<u32>,
    answer: Option<&str>,
) -> PathBuf {
    play_path(pool, profile_id, 1, path, |_| async move {
        mints.set(mints.get() + 1);
        answer.map(str::to_owned)
    })
    .await
}

#[tokio::test]
async fn server_first_plays_the_server_even_with_the_file_there() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "sf-present", "confirmed", "server_first").await;
    let mints = Cell::new(0);

    let played = play(&pool, 9101, &path, &mints, Some(URL)).await;

    let expected = locator(9101, "sf-present").unwrap();
    assert_eq!(played, PathBuf::from(&expected));
    assert_eq!(mints.get(), 1);
    assert_eq!(
        registry()
            .routes
            .get(&expected)
            .map(|route| route.url.clone()),
        Some(URL.to_owned()),
        "the opener finds the ticket under the locator"
    );
    // The ticket in hand is used again: no second request.
    let again = play(&pool, 9101, &path, &mints, Some(URL)).await;
    assert_eq!(again, PathBuf::from(&expected));
    assert_eq!(mints.get(), 1);
}

#[tokio::test]
async fn local_first_plays_the_file_and_asks_nothing() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "lf", "confirmed", "local_first").await;
    let mints = Cell::new(0);

    let played = play(&pool, 9102, &path, &mints, Some(URL)).await;

    assert_eq!(played, PathBuf::from(&path));
    assert_eq!(mints.get(), 0);
}

#[tokio::test]
async fn offline_plays_the_file_and_asks_nothing() {
    let _offline = crate::offline::scoped_to_this_thread(true);
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "sf-offline", "confirmed", "server_first").await;
    let mints = Cell::new(0);

    let played = play(&pool, 9103, &path, &mints, Some(URL)).await;

    assert_eq!(played, PathBuf::from(&path));
    assert_eq!(mints.get(), 0);
}

#[tokio::test]
async fn a_stale_link_plays_the_file() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "sf-stale", "stale", "server_first").await;
    let mints = Cell::new(0);

    let played = play(&pool, 9104, &path, &mints, Some(URL)).await;

    assert_eq!(played, PathBuf::from(&path));
    assert_eq!(mints.get(), 0);
}

#[tokio::test]
async fn an_unlinked_track_plays_the_file() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    sqlx::query(
        "INSERT INTO track
            (id, library_id, file_path, file_hash, file_size, file_modified,
             title, duration_ms, added_at, is_available)
         VALUES (1, 1, ?, 'scan', 1, 0, 'Song', 1000, 0, 1)",
    )
    .bind(&path)
    .execute(&pool)
    .await
    .unwrap();
    let mints = Cell::new(0);

    let played = play(&pool, 9105, &path, &mints, Some(URL)).await;

    assert_eq!(played, PathBuf::from(&path));
    assert_eq!(mints.get(), 0);
}

/// A server that hands out no ticket is not reachable: the file plays, and
/// for the next minute it is not asked again.
#[tokio::test]
async fn a_failed_mint_plays_the_file_and_is_not_retried_at_once() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "sf-down", "confirmed", "server_first").await;
    let mints = Cell::new(0);

    let played = play(&pool, 9106, &path, &mints, None).await;
    assert_eq!(played, PathBuf::from(&path));
    assert_eq!(mints.get(), 1);

    let again = play(&pool, 9106, &path, &mints, Some(URL)).await;
    assert_eq!(again, PathBuf::from(&path));
    assert_eq!(mints.get(), 1, "no second request inside the minute");
    assert!(
        matches!(
            resolve(&pool, 9106, 1, &path).await,
            Resolution::Ready(p) if p.as_path() == std::path::Path::new(&path)
        ),
        "the next track is offered from its file meanwhile"
    );
    assert!(recheck(&pool, 9106, 1, &path).await.is_none());
}

/// Offline mode switched on while the ticket was on its way: the file.
#[tokio::test]
async fn offline_during_the_mint_plays_the_file() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "sf-flip", "confirmed", "server_first").await;

    let played = play_path(&pool, 9107, 1, &path, |_| async {
        crate::offline::flip_on_this_thread(true);
        Some(URL.to_owned())
    })
    .await;

    assert_eq!(played, PathBuf::from(&path));
}

/// The next track is offered without the network: not until its ticket is
/// minted, then under it.
#[tokio::test]
async fn the_next_track_waits_for_its_ticket() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "sf-next", "confirmed", "server_first").await;

    let Resolution::Pending(pending) = resolve(&pool, 9108, 1, &path).await else {
        panic!("a ticket is still to mint");
    };
    let expected = PathBuf::from(locator(9108, "sf-next").unwrap());
    assert_eq!(
        pending.mint(|_| async { Some(URL.to_owned()) }).await,
        expected
    );
    assert!(matches!(
        resolve(&pool, 9108, 1, &path).await,
        Resolution::Ready(p) if p == expected
    ));
    // Asked again before the transition, even with a ticket in hand.
    assert!(recheck(&pool, 9108, 1, &path).await.is_some());
}

/// A DSD file has its own decoder, which a stream never reaches.
#[tokio::test]
async fn a_dsd_file_plays_from_its_file() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.dsf");
    std::fs::write(&path, b"dsd").unwrap();
    let path = path.to_string_lossy().into_owned();
    linked(&pool, &path, "sf-dsd", "confirmed", "server_first").await;
    let mints = Cell::new(0);

    let played = play(&pool, 9109, &path, &mints, Some(URL)).await;

    assert_eq!(played, PathBuf::from(&path));
    assert_eq!(mints.get(), 0);
}

#[test]
fn a_locator_holds_no_identifier_that_climbs_out() {
    assert_eq!(
        locator(3, "abc-123").as_deref(),
        Some("wfnet://waveflow-server/3/abc-123")
    );
    assert_eq!(locator(3, ".."), None);
    assert_eq!(locator(3, "a\\b"), None);
}

#[test]
fn the_opener_refuses_a_locator_it_minted_nothing_for() {
    let err = open("wfnet://waveflow-server/9110/never-minted")
        .err()
        .unwrap();
    assert!(err.contains("no stream ticket"), "{err}");
}

/// A stream that does not open the first time after a load chose it — the
/// server went away since the ticket — opens the file, and the profile's
/// files play for the next minute. Plain tests: the opener is blocking.
#[test]
fn a_first_open_that_fails_plays_the_file() {
    let (_dir, path) = present_file();
    let locator = locator(9111, "sf-gone").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        "http://127.0.0.1:9/api/v2/stream/ticket".into(),
        9111,
        PathBuf::from(&path),
    );

    assert!(open(&locator).is_ok(), "the file opens instead");
    assert!(registry().is_unreachable(9111, Instant::now()));
}

/// Once the stream has opened, an open again that fails (an output rebuild,
/// a read that failed) is the track's failure, not a switch to the file.
#[test]
fn a_reopen_that_fails_is_not_handed_to_the_file() {
    let (_dir, path) = present_file();
    let locator = locator(9112, "sf-reopen").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        "http://127.0.0.1:9/api/v2/stream/ticket".into(),
        9112,
        PathBuf::from(&path),
    );
    registry().routes.get_mut(&locator).unwrap().opened = true;

    assert!(open(&locator).is_err());
    assert!(registry().is_unreachable(9112, Instant::now()));
}
