use super::playlists::convert_playlist_with;
use super::*;
use crate::error::ShownKind;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::fs;
use std::str::FromStr;
use std::sync::{Arc, Barrier};

/// Serializes the tests that mutate the process-global `RECONCILE_PHASE`, so
/// cargo's parallel runner can't interleave them. A tokio mutex (not `std`)
/// because these tests hold it across `.await`. Tests on the non-cancellable
/// path never read the phase and so don't need it.
static PHASE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Arbitration of the cancel-vs-commit race the phase machine exists for.
#[tokio::test]
async fn cancel_and_commit_transitions_are_mutually_exclusive() {
    let _serial = PHASE_TEST_LOCK.lock().await;
    // Barrier-synchronised race: `request_cancel` (STAGING → CANCELLED) and
    // the pre-commit transition (STAGING → COMMITTING) released at the same
    // instant. Exactly one must win each round — never both (a persist while
    // `request_cancel` also reported success) and never neither.
    for _ in 0..20_000 {
        RECONCILE_PHASE.store(PHASE_STAGING, Ordering::SeqCst);
        let barrier = Arc::new(Barrier::new(2));

        let cancel_barrier = Arc::clone(&barrier);
        let cancel = std::thread::spawn(move || {
            cancel_barrier.wait();
            request_cancel()
        });
        let commit_barrier = Arc::clone(&barrier);
        let commit = std::thread::spawn(move || {
            commit_barrier.wait();
            RECONCILE_PHASE
                .compare_exchange(
                    PHASE_STAGING,
                    PHASE_COMMITTING,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok()
        });

        let cancelled = cancel.join().unwrap();
        let committed = commit.join().unwrap();
        assert!(
            cancelled ^ committed,
            "exactly one of cancel/commit must win (cancelled={cancelled}, committed={committed})"
        );
    }

    // Once committing, or when idle, a cancel is too late / a no-op and must
    // report the authoritative `false`.
    RECONCILE_PHASE.store(PHASE_COMMITTING, Ordering::SeqCst);
    assert!(
        !request_cancel(),
        "cancel after commit started must be rejected"
    );
    RECONCILE_PHASE.store(PHASE_IDLE, Ordering::SeqCst);
    assert!(
        !request_cancel(),
        "cancel with nothing running must be rejected"
    );
}

/// A cancel latched while the scan is still staging stops the hashing loop
/// before any file is read and persists nothing — exercised with no
/// `AppHandle`, via the explicit `cancellable` flag.
#[tokio::test]
async fn cancel_during_hashing_persists_nothing() {
    let _serial = PHASE_TEST_LOCK.lock().await;
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.flac");
    fs::write(&path, b"same bytes").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"same bytes", "Remote").await;

    RECONCILE_PHASE.store(PHASE_CANCELLED, Ordering::SeqCst);
    let report = discover_inner(&pool, None, true).await.unwrap();
    assert!(report.cancelled);
    assert_eq!(report.auto_linked, 0);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_track_link")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "a cancelled hash must not persist any link");
    RECONCILE_PHASE.store(PHASE_IDLE, Ordering::SeqCst);
}

/// The empty-remote early return is a terminal point too: a cancel that
/// raced it must be reported as cancelled, not as a plain empty result.
#[tokio::test]
async fn cancel_with_empty_remote_reports_cancelled() {
    let _serial = PHASE_TEST_LOCK.lock().await;
    // `pool()` leaves `remote_track` empty, so `discover_inner` takes the
    // early return without hashing or reconciling.
    let pool = pool().await;
    RECONCILE_PHASE.store(PHASE_CANCELLED, Ordering::SeqCst);
    let report = discover_inner(&pool, None, true).await.unwrap();
    assert!(
        report.cancelled,
        "a cancel racing the empty-remote path is reported"
    );
    RECONCILE_PHASE.store(PHASE_IDLE, Ordering::SeqCst);
}

/// The sweep answers from the shared digest cache instead of reading the
/// file again — which is what makes RFC-006's completeness frontier mean
/// "examined" rather than "examined by whichever pass ran last".
///
/// Proved by deleting the file after seeding the cache: a sweep that still
/// finds the digest cannot have read it.
#[tokio::test]
async fn the_sweep_reads_the_cache_rather_than_the_file() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.flac");
    fs::write(&path, b"same bytes").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"same bytes", "Remote").await;

    let locals = load_local_candidates(&pool).await.unwrap();
    let ids: Vec<i64> = locals.iter().map(|track| track.id).collect();
    let scan = hash_local_tracks(locals, HashMap::new(), None, None, 0, false);
    assert_eq!(scan.computed.len(), 1, "the first sweep reads the file");
    super::super::hashing::remember(&pool, &scan.computed)
        .await
        .unwrap();

    fs::remove_file(&path).unwrap();
    let known = super::super::hashing::cached_digests(&pool, &ids)
        .await
        .unwrap();
    let locals = load_local_candidates(&pool).await.unwrap();
    let second = hash_local_tracks(locals, known, None, None, 0, false);
    assert_eq!(
        second.hashed.len(),
        1,
        "the file is gone, the digest is not"
    );
    assert_eq!(second.unreadable, 0);
    assert!(
        second.computed.is_empty(),
        "nothing was read, so nothing is new to file"
    );
}

/// A cancel that lands after hashing finished, while `reconcile` is staging
/// its writes, loses the pre-commit `STAGING → COMMITTING` transition and
/// rolls the transaction back before commit, so no link row is written.
#[tokio::test]
async fn cancel_during_reconcile_rolls_back_before_commit() {
    let _serial = PHASE_TEST_LOCK.lock().await;
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.flac");
    fs::write(&path, b"same bytes").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"same bytes", "Remote").await;

    // Hash to completion on the non-cancellable path (never reads the phase),
    // so the cancel below can only be caught by reconcile's pre-commit CAS.
    let locals = load_local_candidates(&pool).await.unwrap();
    let scan = hash_local_tracks(locals, HashMap::new(), None, None, 0, false);
    assert_eq!(scan.hashed.len(), 1);
    let remotes = load_remote_tracks(&pool).await.unwrap();

    RECONCILE_PHASE.store(PHASE_CANCELLED, Ordering::SeqCst);
    let report = reconcile(&pool, scan.hashed, scan.unreadable, remotes, true)
        .await
        .unwrap();
    assert!(report.cancelled);
    assert_eq!(report.auto_linked, 0);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_track_link")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        rows, 0,
        "a cancel during reconcile must roll back before commit"
    );
    RECONCILE_PHASE.store(PHASE_IDLE, Ordering::SeqCst);
}

/// Every link, as the details list's "all" scope pages them.
async fn links(pool: &SqlitePool) -> Vec<bulk::LinkRow> {
    link_page(pool, LinkScope::All, "", 0, 500)
        .await
        .unwrap()
        .rows
}

/// Build the fixture from the REAL compiled-in profile migrations rather
/// than a hand-rolled subset. A trimmed schema drops CHECK constraints,
/// NOT NULL columns and the HLC quartet the migrator adds, so a green test
/// on a fake schema proves nothing about production (cf. the DB-test
/// fidelity rule). `foreign_keys(true)` mirrors the runtime pool, and a
/// single connection keeps the `:memory:` database shared across queries.
pub(super) async fn pool() -> SqlitePool {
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
    // Every `track` row FKs `library(id)`, so seed one library up front.
    sqlx::query("INSERT INTO library (id, name, created_at, updated_at) VALUES (1, 'Test', 0, 0)")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

async fn insert_local(pool: &SqlitePool, id: i64, path: &Path, title: &str) {
    sqlx::query(
        "INSERT INTO track
                (id, library_id, file_path, file_hash, file_size, file_modified,
                 title, duration_ms, added_at, is_available)
             VALUES (?, 1, ?, ?, ?, 0, ?, 0, 0, 1)",
    )
    .bind(id)
    .bind(path.to_string_lossy().as_ref())
    // A distinct partial-scan digest per row; deliberately never equal to
    // the full-file BLAKE3 the reconciler compares on.
    .bind(format!("localscan-{id}"))
    .bind(fs::metadata(path).unwrap().len() as i64)
    .bind(title)
    .execute(pool)
    .await
    .unwrap();
}

async fn insert_remote(pool: &SqlitePool, id: &str, bytes: &[u8], title: &str) {
    let hash = blake3::hash(bytes).to_hex().to_string();
    sqlx::query(
        "INSERT INTO remote_track (remote_id, title, size, full_hash, cached_at)
             VALUES (?, ?, ?, ?, 1)",
    )
    .bind(id)
    .bind(title)
    .bind(bytes.len() as i64)
    .bind(hash)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn unique_exact_content_is_linked_automatically() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.flac");
    fs::write(&path, b"identical audio bytes").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"identical audio bytes", "Remote").await;

    let report = discover(&pool).await.unwrap();
    assert_eq!(report.auto_linked, 1);
    assert!(report.candidates.is_empty());
    let links = links(&pool).await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].local_track_id, 1);
    assert_eq!(links[0].remote_track_id, "remote-1");
    assert_eq!(links[0].playback_preference, "local_first");
}

#[tokio::test]
async fn equal_size_with_different_content_never_links() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.mp3");
    fs::write(&path, b"aaaa").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"bbbb", "Remote").await;

    let report = discover(&pool).await.unwrap();
    assert_eq!(report.hashed_local_tracks, 1);
    assert_eq!(report.auto_linked, 0);
    assert!(report.candidates.is_empty());
    assert!(links(&pool).await.is_empty());
}

#[tokio::test]
async fn user_data_copies_only_on_explicit_directional_actions() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.flac");
    fs::write(&path, b"same bytes").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"same bytes", "Remote").await;
    assert_eq!(discover(&pool).await.unwrap().auto_linked, 1);
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_mutation")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(queued, 0, "linking must not copy user data");

    sqlx::raw_sql(
        "INSERT INTO liked_track (track_id, liked_at) VALUES (1, 10);
             UPDATE track SET rating = 204 WHERE id = 1;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let link = links(&pool).await.remove(0);
    assert!(link.local_favorite);
    assert!(!link.remote_favorite);
    assert_eq!(link.local_rating, Some(204));
    assert_eq!(link.remote_rating, None);
    assert_eq!((link.local_stars, link.remote_stars), (4, 0));

    copy_favorite(&pool, 1, "local_to_server").await.unwrap();
    copy_rating(&pool, 1, "local_to_server").await.unwrap();
    let remote_rating: i64 = sqlx::query_scalar(
        "SELECT rating FROM remote_rating WHERE entity_type = 'track' AND entity_id = 'remote-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(remote_rating, 4);

    sqlx::query("DELETE FROM liked_track WHERE track_id = 1")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE track SET rating = NULL WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    // The local heart moved, and the caller is told so it can broadcast it.
    assert_eq!(
        copy_favorite(&pool, 1, "server_to_local").await.unwrap(),
        Some(true)
    );
    // Copied again, nothing local moves: nothing to broadcast.
    assert_eq!(
        copy_favorite(&pool, 1, "server_to_local").await.unwrap(),
        None
    );
    copy_rating(&pool, 1, "server_to_local").await.unwrap();
    let local: (i64, i64) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM liked_track WHERE track_id = 1), rating FROM track WHERE id = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(local, (1, 204));
}

#[tokio::test]
async fn duplicate_content_requires_confirmation() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.wav");
    let second = dir.path().join("second.wav");
    fs::write(&first, b"same").unwrap();
    fs::write(&second, b"same").unwrap();
    insert_local(&pool, 1, &first, "First").await;
    insert_local(&pool, 2, &second, "Second").await;
    insert_remote(&pool, "remote-1", b"same", "Remote").await;

    let report = discover(&pool).await.unwrap();
    assert_eq!(report.auto_linked, 0);
    assert_eq!(report.candidates.len(), 1);
    assert_eq!(report.candidates[0].local_tracks.len(), 2);

    confirm_exact(&pool, 2, "remote-1").await.unwrap();
    let links = links(&pool).await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].local_track_id, 2);
}

#[tokio::test]
async fn duplicate_remote_copies_never_auto_link() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.flac");
    fs::write(&path, b"same").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"same", "First remote").await;
    insert_remote(&pool, "remote-2", b"same", "Second remote").await;

    let report = discover(&pool).await.unwrap();
    assert_eq!(report.auto_linked, 0);
    assert_eq!(report.candidates.len(), 1);
    assert_eq!(report.candidates[0].remote_tracks.len(), 2);
    assert!(links(&pool).await.is_empty());
}

#[tokio::test]
async fn rejection_hides_the_same_proof() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.aac");
    let second = dir.path().join("second.aac");
    fs::write(&first, b"same").unwrap();
    fs::write(&second, b"same").unwrap();
    insert_local(&pool, 1, &first, "First").await;
    insert_local(&pool, 2, &second, "Second").await;
    insert_remote(&pool, "remote-1", b"same", "Remote").await;

    reject_exact(&pool, 1, "remote-1").await.unwrap();
    reject_exact(&pool, 2, "remote-1").await.unwrap();
    let report = discover(&pool).await.unwrap();
    assert_eq!(report.rejected_pairs, 2);
    assert!(report.candidates.is_empty());
    assert!(links(&pool).await.is_empty());
}

#[tokio::test]
async fn changed_bytes_mark_a_confirmed_link_stale() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.ogg");
    fs::write(&path, b"aaaa").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"aaaa", "Remote").await;
    assert_eq!(discover(&pool).await.unwrap().auto_linked, 1);

    fs::write(&path, b"bbbb").unwrap();
    let report = discover(&pool).await.unwrap();
    assert_eq!(report.stale_links, 1);
    assert_eq!(links(&pool).await[0].status, "stale");
}

/// A linked track is re-read even when the digest cache holds an entry that
/// still looks valid.
///
/// The sweep discovers *and* re-verifies, and only the first may be served
/// from the cache. `track.file_modified` moves when a scan re-reads a file,
/// not when the file changes, so a track edited outside WaveFlow keeps its
/// `(size, mtime)` — and with them a cached digest describing bytes that
/// are gone. Serving a re-verification from that is how a stale link would
/// never be caught.
#[tokio::test]
async fn a_linked_track_is_re_read_even_when_cached() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.ogg");
    fs::write(&path, b"aaaa").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"aaaa", "Remote").await;
    assert_eq!(discover(&pool).await.unwrap().auto_linked, 1);

    // The cache now holds the digest of "aaaa" against (4, 0). Rewriting to
    // the same length leaves both unchanged, so the entry still reads as
    // valid — and the link must go stale regardless.
    fs::write(&path, b"bbbb").unwrap();
    let cached = super::super::hashing::cached_digests(&pool, &[1])
        .await
        .unwrap();
    assert!(
        cached.contains_key(&1),
        "the fixture must leave a still-valid entry, or this proves nothing"
    );

    let report = discover(&pool).await.unwrap();
    assert_eq!(report.stale_links, 1);
}

#[tokio::test]
async fn a_path_move_keeps_and_reverifies_the_link() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("before.flac");
    let moved = dir.path().join("after.flac");
    fs::write(&first, b"same bytes").unwrap();
    insert_local(&pool, 1, &first, "Local").await;
    insert_remote(&pool, "remote-1", b"same bytes", "Remote").await;
    assert_eq!(discover(&pool).await.unwrap().auto_linked, 1);

    fs::rename(&first, &moved).unwrap();
    sqlx::query("UPDATE track SET file_path = ? WHERE id = 1")
        .bind(moved.to_string_lossy().as_ref())
        .execute(&pool)
        .await
        .unwrap();
    let report = discover(&pool).await.unwrap();
    assert_eq!(report.verified_links, 1);
    assert_eq!(links(&pool).await[0].status, "confirmed");
}

#[tokio::test]
async fn playback_uses_only_confirmed_available_local_first_links() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.flac");
    fs::write(&path, b"same bytes").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    sqlx::query("UPDATE track SET duration_ms = 12_345 WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    insert_remote(&pool, "remote-1", b"same bytes", "Remote").await;
    assert_eq!(discover(&pool).await.unwrap().auto_linked, 1);

    let selected = preferred_local_playback(&pool, "remote-1")
        .await
        .unwrap()
        .expect("confirmed local-first link selected");
    assert_eq!(selected.track_id, 1);
    assert_eq!(selected.path, path);
    assert_eq!(selected.duration_ms, 12_345);

    set_playback_preference(&pool, 1, "server_first")
        .await
        .unwrap();
    assert!(preferred_local_playback(&pool, "remote-1")
        .await
        .unwrap()
        .is_none());

    set_playback_preference(&pool, 1, "local_first")
        .await
        .unwrap();
    sqlx::query("UPDATE track SET is_available = 0 WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    assert!(preferred_local_playback(&pool, "remote-1")
        .await
        .unwrap()
        .is_none());

    sqlx::query("UPDATE track SET is_available = 1 WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    fs::remove_file(&path).unwrap();
    assert!(preferred_local_playback(&pool, "remote-1")
        .await
        .unwrap()
        .is_none());

    fs::write(&path, b"same bytes").unwrap();
    sqlx::query("UPDATE remote_track_link SET status = 'stale' WHERE local_track_id = 1")
        .execute(&pool)
        .await
        .unwrap();
    assert!(preferred_local_playback(&pool, "remote-1")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn the_clip_looks_beside_a_confirmed_local_file_whatever_the_sound_prefers() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.flac");
    fs::write(&path, b"same bytes").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"same bytes", "Remote").await;
    assert!(linked_local_file(&pool, "remote-1")
        .await
        .unwrap()
        .is_none());
    assert_eq!(discover(&pool).await.unwrap().auto_linked, 1);

    assert_eq!(
        linked_local_file(&pool, "remote-1").await.unwrap(),
        Some(path.clone())
    );
    // The sound from the server, the clip still from the disk.
    set_playback_preference(&pool, 1, "server_first")
        .await
        .unwrap();
    assert_eq!(
        linked_local_file(&pool, "remote-1").await.unwrap(),
        Some(path.clone())
    );

    // A guess, an unavailable row or a file gone: nothing to look beside.
    sqlx::query("UPDATE remote_track_link SET status = 'stale' WHERE local_track_id = 1")
        .execute(&pool)
        .await
        .unwrap();
    assert!(linked_local_file(&pool, "remote-1")
        .await
        .unwrap()
        .is_none());
    sqlx::query("UPDATE remote_track_link SET status = 'confirmed' WHERE local_track_id = 1")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE track SET is_available = 0 WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    assert!(linked_local_file(&pool, "remote-1")
        .await
        .unwrap()
        .is_none());
    sqlx::query("UPDATE track SET is_available = 1 WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    fs::remove_file(&path).unwrap();
    assert!(linked_local_file(&pool, "remote-1")
        .await
        .unwrap()
        .is_none());
}

/// A copy confirmed on the preview read just before it.
async fn confirm(
    pool: &SqlitePool,
    direction: &str,
    source_id: &str,
    order: Option<&[i64]>,
) -> AppResult<PlaylistConversionResult> {
    let preview = preview_playlist_conversion(pool, direction, source_id, order).await?;
    convert_playlist(pool, direction, source_id, order, &preview.fingerprint).await
}

/// Write a file of the same size at a date of its own, which two writes in one
/// tick of the disk's clock would not have.
fn rewrite(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
        .unwrap();
}

fn is_shown<T>(result: AppResult<T>, expected: ShownKind) -> bool {
    matches!(result, Err(AppError::Shown { kind, .. }) if kind == expected)
}

#[tokio::test]
async fn local_playlist_conversion_blocks_until_every_track_is_linked() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.flac");
    let second = dir.path().join("second.mp3");
    fs::write(&first, b"first bytes").unwrap();
    fs::write(&second, b"second bytes").unwrap();
    insert_local(&pool, 1, &first, "First").await;
    insert_local(&pool, 2, &second, "Second").await;
    insert_remote(&pool, "remote-1", b"first bytes", "First remote").await;
    assert_eq!(discover(&pool).await.unwrap().auto_linked, 1);
    sqlx::raw_sql(
        "INSERT INTO playlist (id, name, created_at, updated_at) VALUES (10, 'Local mix', 1, 1);
             INSERT INTO playlist_track (playlist_id, track_id, position, added_at)
                 VALUES (10, 1, 0, 1), (10, 2, 1, 1);",
    )
    .execute(&pool)
    .await
    .unwrap();

    let blocked = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();
    assert!(!blocked.can_convert);
    assert_eq!(blocked.convertible_tracks, 1);
    assert_eq!(blocked.items[1].status, "unlinked_or_ambiguous");
    assert!(confirm(&pool, "local_to_server", "10", None).await.is_err());

    fs::write(&first, b"other bytes").unwrap();
    assert_eq!(discover(&pool).await.unwrap().stale_links, 1);
    let retagged = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();
    assert!(!retagged.can_convert, "the other track has no link");
    assert_eq!(retagged.convertible_tracks, 1);
    assert_eq!(retagged.items[0].status, "local_changed");

    fs::write(&first, b"first bytes").unwrap();
    assert_eq!(discover(&pool).await.unwrap().stale_links, 0);

    insert_remote(&pool, "remote-2", b"second bytes", "Second remote").await;
    assert_eq!(discover(&pool).await.unwrap().auto_linked, 1);

    sqlx::query("UPDATE track SET is_available = 0 WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    let unavailable = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();
    // The server's copy is the one its playlist plays.
    assert!(unavailable.can_convert);
    assert_eq!(unavailable.items[0].status, "file_unreadable");
    sqlx::query("UPDATE track SET is_available = 1 WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();

    let ready = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();
    assert!(ready.can_convert);

    let raced = convert_playlist_with(
        &pool,
        "local_to_server",
        "10",
        None,
        &ready.fingerprint,
        async { rewrite(&first, b"other bytes") },
    )
    .await;
    assert!(is_shown(raced, ShownKind::PlaylistPreviewChanged));
    let rolled_back: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_playlist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rolled_back, 0, "the raced destination must roll back");
    fs::write(&first, b"first bytes").unwrap();

    let result = confirm(&pool, "local_to_server", "10", None).await.unwrap();
    assert_eq!(result.converted_tracks, 2);
    let copied: Vec<String> = sqlx::query_scalar(
        "SELECT track_remote_id FROM remote_playlist_track
              WHERE playlist_remote_id = ? ORDER BY position",
    )
    .bind(&result.destination_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(copied, vec!["remote-1", "remote-2"]);
    let mutations: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_mutation")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(mutations, 1);
}

#[tokio::test]
async fn server_playlist_conversion_preserves_order_and_rejects_duplicates() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.wav");
    let second = dir.path().join("second.aac");
    fs::write(&first, b"first bytes").unwrap();
    fs::write(&second, b"second bytes").unwrap();
    insert_local(&pool, 1, &first, "First").await;
    insert_local(&pool, 2, &second, "Second").await;
    insert_remote(&pool, "remote-1", b"first bytes", "First remote").await;
    insert_remote(&pool, "remote-2", b"second bytes", "Second remote").await;
    assert_eq!(discover(&pool).await.unwrap().auto_linked, 2);
    sqlx::raw_sql(
        "INSERT INTO remote_playlist (remote_id, name) VALUES ('valid', 'Server mix');
             INSERT INTO remote_playlist_track VALUES
                 ('valid', 0, 'remote-2'), ('valid', 1, 'remote-1');
             INSERT INTO remote_playlist (remote_id, name) VALUES ('duplicate', 'Duplicate mix');
             INSERT INTO remote_playlist_track VALUES
                 ('duplicate', 0, 'remote-1'), ('duplicate', 1, 'remote-1');",
    )
    .execute(&pool)
    .await
    .unwrap();

    let duplicate = preview_playlist_conversion(&pool, "server_to_local", "duplicate", None)
        .await
        .unwrap();
    assert!(!duplicate.can_convert);
    assert_eq!(duplicate.items[1].status, "duplicate");

    fs::write(&first, b"other bytes").unwrap();
    let changed_without_discover =
        preview_playlist_conversion(&pool, "server_to_local", "valid", None)
            .await
            .unwrap();
    assert!(changed_without_discover.can_convert);
    assert_eq!(changed_without_discover.items[1].status, "local_changed");
    fs::write(&first, b"first bytes").unwrap();

    sqlx::query("UPDATE track SET is_available = 0 WHERE id = 2")
        .execute(&pool)
        .await
        .unwrap();
    let unavailable = preview_playlist_conversion(&pool, "server_to_local", "valid", None)
        .await
        .unwrap();
    assert!(!unavailable.can_convert);
    assert_eq!(unavailable.items[0].status, "file_missing");
    assert!(confirm(&pool, "server_to_local", "valid", None)
        .await
        .is_err());
    let local_playlists: i64 = sqlx::query_scalar("SELECT count(*) FROM playlist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(local_playlists, 0, "a blocked copy must remain atomic");
    sqlx::query("UPDATE track SET is_available = 1 WHERE id = 2")
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query("DELETE FROM remote_track WHERE remote_id = 'remote-1'")
        .execute(&pool)
        .await
        .unwrap();
    let inaccessible = preview_playlist_conversion(&pool, "server_to_local", "valid", None)
        .await
        .unwrap();
    assert!(!inaccessible.can_convert);
    assert_eq!(inaccessible.items[1].status, "server_gone");
    insert_remote(&pool, "remote-1", b"first bytes", "First remote").await;

    // A removal the snapshot may hold already: the list lacks one too many.
    sqlx::query(
        "INSERT INTO remote_mutation (operation_id, kind, payload, created_at)
         VALUES ('op', 'update_playlist', ?, 0)",
    )
    .bind(
        serde_json::to_string(&crate::remote::mutation::Mutation::UpdatePlaylist {
            playlist_id: "valid".into(),
            name: None,
            comment: None,
            public: None,
            add: Vec::new(),
            remove_indexes: vec![0],
            clear_comment: false,
        })
        .unwrap(),
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO remote_binding
            (id, server_url, flavour, account_id, device_id, bootstrapped_at, created_at, updated_at)
         VALUES (1, 'https://server', 'waveflow', 'account', 'device', 1, 0, 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        confirm(&pool, "server_to_local", "valid", None).await,
        Err(AppError::Shown {
            kind: ShownKind::PlaylistChanged,
            ..
        })
    ));
    sqlx::query("DELETE FROM remote_mutation")
        .execute(&pool)
        .await
        .unwrap();
    let ready = preview_playlist_conversion(&pool, "server_to_local", "valid", None)
        .await
        .unwrap();
    let raced = convert_playlist_with(
        &pool,
        "server_to_local",
        "valid",
        None,
        &ready.fingerprint,
        async { rewrite(&first, b"other bytes") },
    )
    .await;
    assert!(is_shown(raced, ShownKind::PlaylistPreviewChanged));
    let rolled_back: i64 = sqlx::query_scalar("SELECT count(*) FROM playlist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rolled_back, 0, "the raced destination must roll back");
    fs::write(&first, b"first bytes").unwrap();

    let result = confirm(&pool, "server_to_local", "valid", None)
        .await
        .unwrap();
    let playlist_id = result.destination_id.parse::<i64>().unwrap();
    let copied: Vec<i64> = sqlx::query_scalar(
        "SELECT track_id FROM playlist_track WHERE playlist_id = ? ORDER BY position",
    )
    .bind(playlist_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(copied, vec![2, 1]);
}

/// A profile bound to `account`, with a playlist of `tracks` in that order:
/// each a local id and the status of its link to `remote-<id>`, `None` for a
/// track that has none. No file is behind any of them: none is to be read.
async fn seed_playlist(pool: &SqlitePool, tracks: &[(i64, Option<&str>)]) {
    sqlx::raw_sql(
        "INSERT INTO remote_binding
                (id, server_url, flavour, account_id, device_id, cursor, created_at, updated_at)
             VALUES (1, 'https://music.test', 'waveflow', 'account', 'device', 0, 0, 0);
         INSERT INTO playlist (id, name, created_at, updated_at) VALUES (10, 'Local mix', 1, 1);",
    )
    .execute(pool)
    .await
    .unwrap();
    for (position, (id, status)) in tracks.iter().enumerate() {
        sqlx::query(
            "INSERT INTO track
                    (id, library_id, file_path, file_hash, file_size, file_modified,
                     title, duration_ms, added_at, is_available)
                 VALUES (?, 1, ?, ?, 10, 0, 'Same title', 0, 0, 1)",
        )
        .bind(id)
        .bind(format!("/nowhere/{id}.flac"))
        .bind(format!("scan-{id}"))
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO playlist_track (playlist_id, track_id, position, added_at)
                 VALUES (10, ?, ?, 1)",
        )
        .bind(id)
        .bind(position as i64)
        .execute(pool)
        .await
        .unwrap();
        // The server has a track by the same title for every one of them:
        // what is not linked is never matched by its name.
        sqlx::query(
            "INSERT INTO remote_track (remote_id, title, size, full_hash, cached_at, in_catalogue)
                 VALUES (?, 'Same title', 10, ?, 1, 1)",
        )
        .bind(format!("remote-{id}"))
        .bind(format!("{id:064x}"))
        .execute(pool)
        .await
        .unwrap();
        if let Some(status) = status {
            sqlx::query(
                "INSERT INTO remote_track_link
                        (local_track_id, remote_track_id, method, verified_full_hash,
                         status, playback_preference, confirmed_at, verified_at)
                     VALUES (?, ?, 'exact_full_hash', ?, ?, 'local_first', 100, 100)",
            )
            .bind(id)
            .bind(format!("remote-{id}"))
            .bind(format!("{id:064x}"))
            .bind(status)
            .execute(pool)
            .await
            .unwrap();
        }
    }
}

async fn account(pool: &SqlitePool) -> String {
    let mut conn = pool.acquire().await.unwrap();
    crate::remote::binding::binding_identity(&mut conn)
        .await
        .unwrap()
        .unwrap()
}

/// The server playlist a twin left in the projection.
async fn twin_tracks(pool: &SqlitePool, twin: &ServerTwin) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT track_remote_id FROM remote_playlist_track
          WHERE playlist_remote_id = ? ORDER BY position",
    )
    .bind(&twin.queued.local_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_twin_names_every_track_whose_link_holds_in_the_local_order() {
    let pool = pool().await;
    seed_playlist(
        &pool,
        &[
            (3, Some("confirmed")),
            (1, None),
            (4, Some("stale")),
            (2, Some("confirmed")),
            (6, Some("stale")),
            (5, Some("confirmed")),
        ],
    )
    .await;
    // The server's file of 4 changed; of 6, only the local one did, by a
    // rating for example.
    sqlx::query("UPDATE remote_track SET full_hash = ? WHERE remote_id = 'remote-4'")
        .bind(format!("{:0>64}", "beef"))
        .execute(&pool)
        .await
        .unwrap();
    // A drive not plugged in: the server's copy is what its playlist plays.
    sqlx::query("UPDATE track SET is_available = 0 WHERE id = 5")
        .execute(&pool)
        .await
        .unwrap();

    let twin = create_server_twin(&pool, 10, &account(&pool).await, None)
        .await
        .unwrap();

    assert_eq!((twin.added, twin.missing), (4, 2));
    assert_eq!(
        twin_tracks(&pool, &twin).await,
        ["remote-3", "remote-2", "remote-6", "remote-5"]
    );
    let (name, queued): (String, i64) = sqlx::query_as(
        "SELECT (SELECT name FROM remote_playlist), (SELECT count(*) FROM remote_mutation)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((name.as_str(), queued), ("Local mix", 1));
}

#[tokio::test]
async fn an_empty_playlist_has_an_empty_twin() {
    let pool = pool().await;
    seed_playlist(&pool, &[]).await;

    let twin = create_server_twin(&pool, 10, &account(&pool).await, None)
        .await
        .unwrap();

    assert_eq!((twin.added, twin.missing), (0, 0));
    assert!(twin_tracks(&pool, &twin).await.is_empty());
    assert_eq!(twin.queued.operations.len(), 1, "it is still created");
}

/// A link outlives a track deleted on the server, and naming that track would
/// have the whole playlist refused. One sent since the last copy of the
/// catalogue is in no copy either, and is there.
#[tokio::test]
async fn a_twin_leaves_out_a_track_gone_from_the_server_but_not_one_just_sent() {
    let pool = pool().await;
    seed_playlist(
        &pool,
        &[
            (1, Some("confirmed")),
            (2, Some("confirmed")),
            (3, Some("confirmed")),
            (4, Some("confirmed")),
        ],
    )
    .await;
    // 2 deleted there, 3 deleted there but still named by a playlist, 4 sent
    // after the walk.
    for statement in [
        "DELETE FROM remote_track WHERE remote_id IN ('remote-2', 'remote-4')",
        "UPDATE remote_track SET in_catalogue = 0 WHERE remote_id = 'remote-3'",
        // Matched again since, against the row a playlist keeps.
        "UPDATE remote_track_link SET verified_at = 300 WHERE local_track_id = 3",
        "UPDATE remote_track_link SET verified_at = 300 WHERE local_track_id = 4",
        "INSERT INTO remote_library (remote_id, name, mirrored_at) VALUES ('a', 'A', 200)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    let bound = account(&pool).await;

    let twin = create_server_twin(&pool, 10, &bound, None).await.unwrap();
    assert_eq!((twin.added, twin.missing), (2, 2));
    assert_eq!(twin_tracks(&pool, &twin).await, ["remote-1", "remote-4"]);

    // With a library never copied, no absence is known to be one.
    sqlx::query("INSERT INTO remote_library (remote_id, name) VALUES ('b', 'B')")
        .execute(&pool)
        .await
        .unwrap();
    let twin = create_server_twin(&pool, 10, &bound, None).await.unwrap();
    assert_eq!((twin.added, twin.missing), (4, 0));
}

#[tokio::test]
async fn no_twin_is_created_on_another_account() {
    let pool = pool().await;
    seed_playlist(&pool, &[(1, Some("confirmed"))]).await;
    let ticked = account(&pool).await;
    sqlx::query("UPDATE remote_binding SET account_id = 'another' WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();

    let refused = create_server_twin(&pool, 10, &ticked, None).await;

    assert!(matches!(
        refused,
        Err(AppError::Shown {
            kind: crate::error::ShownKind::RemoteAccountChanged,
            ..
        })
    ));
    let written: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM remote_playlist) + (SELECT count(*) FROM remote_mutation)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(written, 0);
}

/// A playlist of three linked tracks with their files, stored 3, 1, 2.
async fn linked_playlist(pool: &SqlitePool, dir: &Path) {
    for id in [1, 2, 3] {
        let path = dir.join(format!("{id}.flac"));
        fs::write(&path, format!("bytes of {id}")).unwrap();
        insert_local(pool, id, &path, "Same title").await;
        insert_remote(
            pool,
            &format!("remote-{id}"),
            format!("bytes of {id}").as_bytes(),
            "Same title",
        )
        .await;
    }
    assert_eq!(discover(pool).await.unwrap().auto_linked, 3);
    sqlx::raw_sql(
        "INSERT INTO playlist (id, name, created_at, updated_at) VALUES (10, 'Local mix', 1, 1);
         INSERT INTO playlist_track (playlist_id, track_id, position, added_at)
             VALUES (10, 3, 0, 1), (10, 1, 1, 1), (10, 2, 2, 1);",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn strings(pool: &SqlitePool, sql: &'static str) -> Vec<String> {
    sqlx::query_scalar(sql).fetch_all(pool).await.unwrap()
}

/// What is confirmed is what was previewed: the order travels with it, and
/// the local playlist's own is left alone.
#[tokio::test]
async fn a_copy_follows_the_previewed_order_and_keeps_the_stored_one() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    linked_playlist(&pool, dir.path()).await;
    let shown = [2, 3, 1];

    let preview = preview_playlist_conversion(&pool, "local_to_server", "10", Some(&shown))
        .await
        .unwrap();
    assert!(preview.can_convert);
    let previewed: Vec<i64> = preview
        .items
        .iter()
        .filter_map(|item| item.local_track_id)
        .collect();
    assert_eq!(previewed, shown);
    confirm(&pool, "local_to_server", "10", Some(&previewed))
        .await
        .unwrap();

    assert_eq!(
        strings(
            &pool,
            "SELECT track_remote_id FROM remote_playlist_track ORDER BY position"
        )
        .await,
        ["remote-2", "remote-3", "remote-1"]
    );
    assert_eq!(
        strings(
            &pool,
            "SELECT CAST(track_id AS TEXT) FROM playlist_track ORDER BY position"
        )
        .await,
        ["3", "1", "2"]
    );
}

/// A track taken out, or put in, between the preview and the confirmation.
#[tokio::test]
async fn a_copy_in_an_order_the_playlist_outgrew_writes_nothing() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    linked_playlist(&pool, dir.path()).await;

    for stale in [&[2, 1][..], &[2, 3, 1, 4]] {
        for refused in [
            preview_playlist_conversion(&pool, "local_to_server", "10", Some(stale))
                .await
                .map(|_| ()),
            confirm(&pool, "local_to_server", "10", Some(stale))
                .await
                .map(|_| ()),
        ] {
            assert!(matches!(
                refused,
                Err(crate::error::AppError::Shown {
                    kind: crate::error::ShownKind::PlaylistChanged,
                    ..
                })
            ));
        }
    }
    assert!(strings(&pool, "SELECT remote_id FROM remote_playlist")
        .await
        .is_empty());
    assert!(strings(&pool, "SELECT operation_id FROM remote_mutation")
        .await
        .is_empty());
}

#[tokio::test]
async fn a_twin_follows_the_shown_order() {
    let pool = pool().await;
    seed_playlist(
        &pool,
        &[
            (3, Some("confirmed")),
            (1, Some("confirmed")),
            (4, None),
            (2, Some("confirmed")),
        ],
    )
    .await;

    let twin = create_server_twin(&pool, 10, &account(&pool).await, Some(&[1, 2, 4, 3]))
        .await
        .unwrap();

    assert_eq!((twin.added, twin.missing), (3, 1));
    assert_eq!(
        twin_tracks(&pool, &twin).await,
        ["remote-1", "remote-2", "remote-3"]
    );
}

/// Rating a track writes the rating into its file, and correcting a tag does
/// the same: neither may keep its playlist from being copied.
#[tokio::test]
async fn a_linked_track_rated_or_retagged_since_is_copied_and_named() {
    for swept in [false, true] {
        let pool = pool().await;
        let dir = tempfile::tempdir().unwrap();
        linked_playlist(&pool, dir.path()).await;
        fs::write(dir.path().join("1.flac"), "bytes of 1, rated").unwrap();
        fs::write(dir.path().join("2.flac"), "BYTES of 2").unwrap();
        if swept {
            assert_eq!(discover(&pool).await.unwrap().stale_links, 2);
        }
        sqlx::raw_sql(
            "INSERT INTO remote_playlist (remote_id, name) VALUES ('there', 'Server mix');
             INSERT INTO remote_playlist_track VALUES
                 ('there', 0, 'remote-3'), ('there', 1, 'remote-1'), ('there', 2, 'remote-2');",
        )
        .execute(&pool)
        .await
        .unwrap();
        let before = links(&pool).await;

        for (direction, source) in [("local_to_server", "10"), ("server_to_local", "there")] {
            let preview = preview_playlist_conversion(&pool, direction, source, None)
                .await
                .unwrap();
            let statuses: Vec<&str> = preview.items.iter().map(|i| i.status.as_str()).collect();
            assert_eq!(statuses, ["confirmed", "local_changed", "local_changed"]);
            assert!(preview.can_convert && preview.blocked_tracks == 0);
            let copied = convert_playlist(&pool, direction, source, None, &preview.fingerprint)
                .await
                .unwrap();
            assert_eq!(copied.converted_tracks, 3);
        }

        assert_eq!(
            strings(
                &pool,
                "SELECT track_remote_id FROM remote_playlist_track
                  WHERE playlist_remote_id != 'there' ORDER BY position"
            )
            .await,
            ["remote-3", "remote-1", "remote-2"]
        );
        assert_eq!(
            strings(
                &pool,
                "SELECT CAST(track_id AS TEXT) FROM playlist_track
                  WHERE playlist_id != 10 ORDER BY position"
            )
            .await,
            ["3", "1", "2"]
        );
        assert_eq!(links(&pool).await, before, "a copy proves no link again");
    }
}

/// The user confirms what they were told: a file changed after the preview
/// was not named in it.
#[tokio::test]
async fn a_track_that_changed_since_the_preview_is_shown_before_it_is_copied() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    linked_playlist(&pool, dir.path()).await;
    let shown = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();
    fs::write(dir.path().join("1.flac"), "bytes of 1, rated").unwrap();

    let refused = convert_playlist(&pool, "local_to_server", "10", None, &shown.fingerprint).await;

    assert!(is_shown(refused, ShownKind::PlaylistPreviewChanged));
    assert!(strings(&pool, "SELECT operation_id FROM remote_mutation")
        .await
        .is_empty());
    assert!(confirm(&pool, "local_to_server", "10", None).await.is_ok());
}

#[tokio::test]
async fn a_link_the_server_no_longer_holds_still_blocks_the_copy() {
    let gone = [
        // Deleted there.
        (
            "DELETE FROM remote_track WHERE remote_id = 'remote-1'",
            "server_gone",
        ),
        // Deleted there, its row kept because a favourite or a playlist names
        // it.
        (
            "INSERT INTO remote_library (remote_id, name, mirrored_at) VALUES ('a', 'A', 200);
             UPDATE remote_track SET in_catalogue = remote_id != 'remote-1'",
            "server_gone",
        ),
        // Another file under the same identifier.
        (
            "UPDATE remote_track SET full_hash = replace(printf('%064d', 7), '7', 'a')
              WHERE remote_id = 'remote-1'",
            "stale",
        ),
        (
            "DELETE FROM remote_track_link WHERE local_track_id = 1",
            "unlinked_or_ambiguous",
        ),
    ];
    for (change, status) in gone {
        let pool = pool().await;
        let dir = tempfile::tempdir().unwrap();
        linked_playlist(&pool, dir.path()).await;
        sqlx::raw_sql(
            "INSERT INTO remote_playlist (remote_id, name) VALUES ('there', 'Server mix');
             INSERT INTO remote_playlist_track VALUES
                 ('there', 0, 'remote-3'), ('there', 1, 'remote-1'), ('there', 2, 'remote-2');",
        )
        .execute(&pool)
        .await
        .unwrap();
        // A changed local file excuses nothing on the server's side.
        fs::write(dir.path().join("1.flac"), "bytes of 1, rated").unwrap();
        sqlx::raw_sql(change).execute(&pool).await.unwrap();

        for (direction, source) in [("local_to_server", "10"), ("server_to_local", "there")] {
            let preview = preview_playlist_conversion(&pool, direction, source, None)
                .await
                .unwrap();

            assert_eq!(preview.items[1].status, status, "{direction}");
            assert!(!preview.can_convert && preview.blocked_tracks == 1);
            assert!(confirm(&pool, direction, source, None).await.is_err());
            assert!(is_shown(
                copy_rating(&pool, 1, direction).await,
                ShownKind::ReconciliationLinkBroken
            ));
        }
        assert!(strings(&pool, "SELECT operation_id FROM remote_mutation")
            .await
            .is_empty());
        assert_eq!(
            strings(&pool, "SELECT name FROM playlist").await,
            ["Local mix"]
        );
    }
}

/// A file that cannot be read now names the same song, and the playlist says
/// so rather than calling it changed.
#[tokio::test]
async fn an_unreadable_local_file_does_not_block_the_copy() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    linked_playlist(&pool, dir.path()).await;
    fs::remove_file(dir.path().join("1.flac")).unwrap();

    let preview = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();

    assert_eq!(preview.items[1].status, "file_unreadable");
    assert!(confirm(&pool, "local_to_server", "10", None).await.is_ok());
}

/// The rating is what changed the file, before a *Find matches* saw it or
/// after.
#[tokio::test]
async fn a_rating_and_a_heart_cross_a_link_whose_local_file_changed() {
    for swept in [false, true] {
        let pool = pool().await;
        let dir = tempfile::tempdir().unwrap();
        linked_playlist(&pool, dir.path()).await;
        fs::write(dir.path().join("1.flac"), "bytes of 1, rated").unwrap();
        sqlx::raw_sql(
            "UPDATE track SET rating = 255 WHERE id = 1;
             INSERT INTO liked_track (track_id, liked_at) VALUES (1, 10);",
        )
        .execute(&pool)
        .await
        .unwrap();
        if swept {
            assert_eq!(discover(&pool).await.unwrap().stale_links, 1);
        }

        copy_rating(&pool, 1, "local_to_server").await.unwrap();
        copy_favorite(&pool, 1, "local_to_server").await.unwrap();

        let there = links(&pool).await.remove(0);
        assert_eq!((there.remote_stars, there.remote_favorite), (5, true));

        // The server's own file moved: nothing says they are one song.
        sqlx::query("UPDATE remote_track SET full_hash = ? WHERE remote_id = 'remote-1'")
            .bind("a".repeat(64))
            .execute(&pool)
            .await
            .unwrap();
        for direction in ["local_to_server", "server_to_local"] {
            assert!(is_shown(
                copy_rating(&pool, 1, direction).await,
                ShownKind::ReconciliationLinkBroken
            ));
            assert!(is_shown(
                copy_favorite(&pool, 1, direction).await,
                ShownKind::ReconciliationLinkBroken
            ));
        }
    }
}

/// Copying a playlist and a rating over a changed file leaves everything that
/// needs the two files to be the same bytes as it was.
#[tokio::test]
async fn a_changed_file_is_never_played_for_the_servers_nor_the_other_way() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    linked_playlist(&pool, dir.path()).await;
    sqlx::raw_sql(
        "INSERT INTO remote_binding
                (id, server_url, flavour, account_id, device_id, cursor, created_at, updated_at)
             VALUES (1, 'https://music.test', 'waveflow', 'account', 'device', 0, 0, 0);
         UPDATE remote_track_link SET playback_preference = 'server_first'
          WHERE local_track_id = 1;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let before = server_first_remote_track(&pool, 1).await.unwrap();
    assert!(before.is_some());
    fs::write(dir.path().join("1.flac"), "bytes of 1, rated").unwrap();

    confirm(&pool, "local_to_server", "10", None).await.unwrap();
    copy_rating(&pool, 1, "local_to_server").await.unwrap();
    // The proof keeps its date, which is what keeps the file from carrying on
    // for the stream at the same byte.
    assert_eq!(server_first_remote_track(&pool, 1).await.unwrap(), before);

    assert_eq!(discover(&pool).await.unwrap().stale_links, 1);
    confirm(&pool, "local_to_server", "10", None).await.unwrap();
    copy_rating(&pool, 1, "local_to_server").await.unwrap();
    assert_eq!(server_first_remote_track(&pool, 1).await.unwrap(), None);
    assert_eq!(linked_remote_track(&pool, 1).await.unwrap(), None);
    assert_eq!(linked_local_file(&pool, "remote-1").await.unwrap(), None);
    set_playback_preference(&pool, 1, "local_first")
        .await
        .unwrap();
    assert_eq!(
        preferred_local_playback(&pool, "remote-1").await.unwrap(),
        None
    );
}

/// A profile database on disk with the pool the app opens on it, and a
/// playlist of three linked tracks: what another writer needs to exist beside
/// a conversion.
async fn shared_playlist(dir: &Path) -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .after_connect(|conn, _meta| Box::pin(crate::db::lock_waiters::install(conn)))
        .connect_with(
            SqliteConnectOptions::new()
                .filename(dir.join("data.db"))
                .create_if_missing(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                .foreign_keys(true),
        )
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
    linked_playlist(&pool, dir).await;
    pool
}

/// A listen or a heart written while the files are read is no reason to refuse
/// the copy, nor for the copy to fail on a snapshot it took before.
#[tokio::test]
async fn another_writer_commits_while_a_conversion_reads_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let pool = shared_playlist(dir.path()).await;
    let ready = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();

    let result = convert_playlist_with(
        &pool,
        "local_to_server",
        "10",
        None,
        &ready.fingerprint,
        async {
            sqlx::query("INSERT INTO liked_track (track_id, liked_at) VALUES (1, 1)")
                .execute(&pool)
                .await
                .unwrap();
        },
    )
    .await
    .unwrap();

    assert_eq!(result.converted_tracks, 3);
}

/// One that touches the playlist meanwhile does refuse it, by name.
#[tokio::test]
async fn a_track_removed_while_a_conversion_reads_its_files_refuses_it() {
    let dir = tempfile::tempdir().unwrap();
    let pool = shared_playlist(dir.path()).await;
    let ready = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();

    let refused = convert_playlist_with(
        &pool,
        "local_to_server",
        "10",
        None,
        &ready.fingerprint,
        async {
            sqlx::query("DELETE FROM playlist_track WHERE track_id = 2")
                .execute(&pool)
                .await
                .unwrap();
        },
    )
    .await;

    assert!(is_shown(refused, ShownKind::PlaylistPreviewChanged));
    assert!(strings(&pool, "SELECT name FROM remote_playlist")
        .await
        .is_empty());
}

/// With the test above, whose other writer gets the lock once the files are
/// read, what says the lock is never held over a read: no file is opened after
/// that point, so one swapped there under the same size and date goes unseen.
#[tokio::test]
async fn a_conversion_reads_no_file_once_it_asks_for_the_write_lock() {
    let dir = tempfile::tempdir().unwrap();
    let pool = shared_playlist(dir.path()).await;
    let ready = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();
    let path = dir.path().join("1.flac");
    let date = fs::metadata(&path).unwrap().modified().unwrap();

    let result = convert_playlist_with(
        &pool,
        "local_to_server",
        "10",
        None,
        &ready.fingerprint,
        async {
            rewrite(&path, b"BYTES OF 1");
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(date)
                .unwrap();
        },
    )
    .await
    .unwrap();
    assert_eq!(result.converted_tracks, 3, "the bytes were not read again");

    let again = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();
    assert_ne!(
        again.fingerprint, ready.fingerprint,
        "a preview does see them"
    );
}

/// The feed deletes a track only its link names, a link proved after the last
/// whole copy: it must not pass for a track just sent. The copy that would have
/// settled it may not have reached its end, and another library may never have
/// had one.
#[tokio::test]
async fn a_twin_leaves_out_a_track_the_feed_has_just_deleted() {
    for library in [
        "INSERT INTO remote_library (remote_id, name, mirrored_at) VALUES ('a', 'A', 50)",
        "INSERT INTO remote_library (remote_id, name) VALUES ('a', 'A')",
    ] {
        let pool = pool().await;
        seed_playlist(&pool, &[(1, Some("confirmed")), (2, Some("confirmed"))]).await;
        sqlx::query(library).execute(&pool).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        crate::remote::mirror::forget_track(&mut conn, "remote-2")
            .await
            .unwrap();
        drop(conn);

        let twin = create_server_twin(&pool, 10, &account(&pool).await, None)
            .await
            .unwrap();

        assert_eq!(twin_tracks(&pool, &twin).await, ["remote-1"]);
        assert_eq!(
            strings(
                &pool,
                "SELECT status || ' ' || verified_at FROM remote_track_link"
            )
            .await,
            ["confirmed 100", "confirmed 100"],
            "a track that comes back finds its link as it was"
        );
    }
}

/// A row a playlist or a favourite keeps after the server deleted its track is
/// not a track to match with: alone it links nothing, and beside a living one
/// it leaves nothing to choose.
#[tokio::test]
async fn a_track_gone_from_the_server_is_matched_with_nothing() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    for (id, bytes) in [(1, &b"alone"[..]), (2, &b"beside another"[..])] {
        let path = dir.path().join(format!("{id}.flac"));
        fs::write(&path, bytes).unwrap();
        insert_local(&pool, id, &path, "Same title").await;
        insert_remote(&pool, &format!("gone-{id}"), bytes, "Same title").await;
    }
    insert_remote(&pool, "living-2", b"beside another", "Same title").await;
    sqlx::raw_sql(
        "UPDATE remote_track SET in_catalogue = 1 WHERE remote_id = 'living-2';
         INSERT INTO remote_library (remote_id, name, mirrored_at) VALUES ('a', 'A', 200);",
    )
    .execute(&pool)
    .await
    .unwrap();

    let report = discover(&pool).await.unwrap();

    assert_eq!((report.auto_linked, report.candidates.len()), (1, 0));
    assert_eq!(
        strings(&pool, "SELECT remote_track_id FROM remote_track_link").await,
        ["living-2"]
    );

    // A link already made is still checked against it.
    sqlx::query("UPDATE remote_track SET in_catalogue = 0")
        .execute(&pool)
        .await
        .unwrap();
    rewrite(&dir.path().join("2.flac"), b"BESIDE ANOTHER");
    assert_eq!(discover(&pool).await.unwrap().stale_links, 1);
}

/// The library is hashed for minutes between the reading of the server's
/// tracks and the links: one deleted meanwhile is linked to nothing.
#[tokio::test]
async fn a_track_deleted_during_the_hashing_is_not_linked() {
    let pool = pool().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.flac");
    fs::write(&path, b"same bytes").unwrap();
    insert_local(&pool, 1, &path, "Local").await;
    insert_remote(&pool, "remote-1", b"same bytes", "Remote").await;
    // Its row stays for the favourite.
    sqlx::query(
        "INSERT INTO remote_favorite (entity_type, entity_id, starred_at)
             VALUES ('track', 'remote-1', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let remotes = load_remote_tracks(&pool).await.unwrap();
    let locals = load_local_candidates(&pool).await.unwrap();
    let scan = hash_local_tracks(locals, HashMap::new(), None, None, 0, false);
    let mut conn = pool.acquire().await.unwrap();
    crate::remote::mirror::forget_track(&mut conn, "remote-1")
        .await
        .unwrap();
    drop(conn);

    let report = reconcile(&pool, scan.hashed, scan.unreadable, remotes, false)
        .await
        .unwrap();

    assert_eq!((report.auto_linked, report.candidates.len()), (0, 0));
    assert!(confirm_exact(&pool, 1, "remote-1").await.is_err());
    assert!(links(&pool).await.is_empty());
}

/// The playlist goes to the account it was confirmed for, or nowhere.
#[tokio::test]
async fn another_account_signed_in_while_a_conversion_reads_refuses_it() {
    let dir = tempfile::tempdir().unwrap();
    let pool = shared_playlist(dir.path()).await;
    sqlx::query(
        "INSERT INTO remote_binding
            (id, server_url, flavour, account_id, device_id, cursor, created_at, updated_at)
         VALUES (1, 'https://music.test', 'waveflow', 'account', 'device', 0, 0, 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let ready = preview_playlist_conversion(&pool, "local_to_server", "10", None)
        .await
        .unwrap();

    let refused = convert_playlist_with(
        &pool,
        "local_to_server",
        "10",
        None,
        &ready.fingerprint,
        async {
            sqlx::query("UPDATE remote_binding SET account_id = 'another'")
                .execute(&pool)
                .await
                .unwrap();
        },
    )
    .await;

    assert!(is_shown(refused, ShownKind::RemoteAccountChanged));
    assert!(strings(&pool, "SELECT name FROM remote_playlist")
        .await
        .is_empty());
}
