use super::*;
use crate::remote::drain::tests::{Bench, PROFILE};
use std::sync::{Arc, Mutex};

/// Held by every test that runs a sweep or asks one to stop: [`CANCEL`] is
/// the process's, and the tests run side by side.
static SLOT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[test]
fn an_extension_is_matched_the_way_the_scanner_matches_it() {
    assert_eq!(extension_of("/m/a.FLAC"), "flac");
    assert_eq!(extension_of("/m/a"), "");
    assert!(waveflow_core::scanner::AUDIO_EXTENSIONS.contains(&extension_of("/m/a.Mp3").as_str()));
}

#[test]
fn a_cancel_does_not_survive_the_run_that_saw_it() {
    let _slot = SLOT.blocking_lock();
    let guard = RunGuard::claim().expect("the slot is free");
    request_cancel();
    assert!(cancelled());
    // A second sweep cannot start while this one holds the slot, which is
    // what keeps one run from clearing the other's stop request.
    assert!(RunGuard::claim().is_none());
    drop(guard);
    assert!(!cancelled(), "a cancel must not poison the next sweep");
    assert!(RunGuard::claim().is_some(), "the slot must be free again");
}

/// The real migrator against a real database, so the columns are the ones
/// that ship rather than a fixture's idea of them.
async fn pool() -> sqlx::SqlitePool {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    let options = SqliteConnectOptions::from_str(":memory:")
        .unwrap()
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    pool
}

/// The survey's per-candidate read, run against the shipped schema.
///
/// It asked `track` for `artist_display`, a column no migration has ever
/// created — the name is `primary_artist` — so the sweep died on its first
/// candidate and the whole upload feature was unreachable. Nothing could
/// catch it before it ran: `sqlx::query` is the unchecked form, so neither
/// `cargo check` nor clippy reads the string, and no test in this module
/// touched a database.
///
/// And `primary_artist` is a rowid into `artist`, not a name: reading it
/// as text would have labelled every candidate with a number. The join is
/// what this asserts, against the shipped schema rather than a fixture's
/// idea of it.
#[tokio::test]
async fn the_survey_reads_a_name_not_an_artist_rowid() {
    let pool = pool().await;
    // One statement per call: batched through `raw_sql`, a row can land
    // before the row it references exists and the foreign key refuses it.
    for statement in [
        "INSERT INTO library (id, name, color_id, icon_id, created_at, updated_at,
                                  hlc_wall, hlc_logical)
             VALUES (1, 'L', 1, 1, 0, 0, 0, 0)",
        "INSERT INTO artist (id, name, canonical_name) VALUES (7, 'NAYEON', 'nayeon')",
        "INSERT INTO track (id, library_id, file_path, file_hash, file_size, file_modified,
                                title, primary_artist, duration_ms, added_at, is_available,
                                hlc_wall, hlc_logical, rating_hlc_wall, rating_hlc_logical)
             VALUES (1, 1, '/m/a.flac', 'h', 1, 0, 'T', 7, 1000, 0, 1, 0, 0, 0, 0)",
    ] {
        sqlx::raw_sql(statement).execute(&pool).await.unwrap();
    }

    let row = sqlx::query(
        "SELECT t.title AS title, ar.name AS artist_name
               FROM track t
               LEFT JOIN artist ar ON ar.id = t.primary_artist
              WHERE t.id = ?",
    )
    .bind(1_i64)
    .fetch_optional(&pool)
    .await
    .expect("the survey's read must run against the shipped schema")
    .expect("the seeded track");
    assert_eq!(row.try_get::<String, _>("title").unwrap(), "T");
    assert_eq!(
        row.try_get::<Option<String>, _>("artist_name").unwrap(),
        Some("NAYEON".into()),
        "the candidate is labelled with a name, not a rowid",
    );
}

/// A server that answers an offer what its script says, the last answer
/// standing for every offer after it, and takes the bytes of the files it
/// accepts.
struct Uploads {
    verdicts: Vec<&'static str>,
    offers: Mutex<Vec<serde_json::Value>>,
    /// Every other request, by method and path.
    others: Mutex<Vec<String>>,
    /// The digest of each file it took, by the identifier it gave it.
    tracks: Mutex<HashMap<String, String>>,
    /// The profile whose binding changes while a commit is out, and the column
    /// that does.
    rebound: Mutex<Option<(sqlx::SqlitePool, &'static str)>>,
    /// Whether it can say what it knows of one of those.
    mute: std::sync::atomic::AtomicBool,
}

async fn uploads(
    axum::extract::State(server): axum::extract::State<Arc<Uploads>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let path = request.uri().path().to_owned();
    let called = format!("{} {path}", request.method());
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap();
    if called == "POST /api/v2/libraries/lib/uploads" {
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let offer = body["offers"][0].clone();
        let mut offers = server.offers.lock().unwrap();
        let verdict = server.verdicts[offers.len().min(server.verdicts.len() - 1)];
        offers.push(offer.clone());
        if verdict == "http_500" {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        return axum::Json(serde_json::json!({ "verdicts": [{
            "full_hash": offer["full_hash"],
            "decision": verdict,
            "track_id": (verdict == "present").then_some("remote-present"),
            "session": (verdict == "accepted").then(|| serde_json::json!({
                "session_id": offer["full_hash"],
                "next_chunk": 0,
                "received_bytes": 0,
                "chunk_bytes": 1024,
                "expires_at": 0,
            })),
        }] }))
        .into_response();
    }
    if let Some(id) = path.strip_prefix("/api/v2/tracks/") {
        let known = server.tracks.lock().unwrap().get(id).cloned();
        return match known {
            Some(full_hash) if !server.mute.load(std::sync::atomic::Ordering::Relaxed) => {
                axum::Json(serde_json::json!({
                    "id": id, "title": "Title", "full_hash": full_hash,
                }))
                .into_response()
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        };
    }
    server.others.lock().unwrap().push(called);
    let mut parts = path.trim_start_matches("/api/v2/uploads/").split('/');
    let hash = parts.next().unwrap().to_owned();
    if parts.next() == Some("commit") {
        let id = format!("remote-{}", &hash[..8]);
        server
            .tracks
            .lock()
            .unwrap()
            .insert(id.clone(), hash.clone());
        let rebound = server.rebound.lock().unwrap().take();
        if let Some((pool, column)) = rebound {
            let change = format!("UPDATE remote_binding SET {column} = 'another'");
            sqlx::query(sqlx::AssertSqlSafe(change))
                .execute(&pool)
                .await
                .unwrap();
        }
        return axum::Json(serde_json::json!({
            "track_id": id,
            "full_hash": hash,
        }))
        .into_response();
    }
    axum::Json(serde_json::json!({
        "session_id": hash,
        "next_chunk": 1,
        "received_bytes": body.len(),
        "chunk_bytes": 1024,
        "expires_at": 0,
    }))
    .into_response()
}

/// A profile signed in to that server, with one short file per id in `ids`,
/// each with bytes of its own.
async fn bench(verdicts: &[&'static str], ids: &[i64]) -> (Bench, Arc<Uploads>, tempfile::TempDir) {
    let server = Arc::new(Uploads {
        verdicts: verdicts.to_vec(),
        offers: Mutex::default(),
        others: Mutex::default(),
        tracks: Mutex::default(),
        rebound: Mutex::default(),
        mute: std::sync::atomic::AtomicBool::new(false),
    });
    let router = axum::Router::new()
        .fallback(uploads)
        .with_state(Arc::clone(&server));
    let bench = Bench::on(router).await;
    let music = tempfile::tempdir().unwrap();
    sqlx::query("INSERT INTO library (id, name, created_at, updated_at) VALUES (1, 'L', 0, 0)")
        .execute(&bench.pool)
        .await
        .unwrap();
    for id in ids {
        add_file(&bench.pool, music.path(), *id, &format!("bytes of {id}")).await;
    }
    (bench, server, music)
}

async fn add_file(pool: &sqlx::SqlitePool, folder: &std::path::Path, id: i64, bytes: &str) {
    let path = folder.join(format!("private-name-{id}.flac"));
    std::fs::write(&path, bytes).unwrap();
    sqlx::query(
        "INSERT INTO track (id, library_id, file_path, file_hash, file_size, file_modified,
                            title, duration_ms, added_at, is_available)
         VALUES (?, 1, ?, ?, ?, 0, 'Private title', 0, 0, 1)",
    )
    .bind(id)
    .bind(path.to_string_lossy().as_ref())
    .bind(format!("scan-{id}"))
    .bind(bytes.len() as i64)
    .execute(pool)
    .await
    .unwrap();
}

/// Run a sweep over `ids`, and hand back what it did and every report it made.
async fn run(bench: &Bench, ids: &[i64]) -> (Swept, Vec<UploadProgress>) {
    let reports = Mutex::new(Vec::new());
    let mut swept = Swept::default();
    sweep(
        bench.state,
        &bench.pool,
        PROFILE,
        "lib",
        ids,
        &|progress| reports.lock().unwrap().push(progress),
        &mut swept,
    )
    .await
    .unwrap();
    (swept, reports.into_inner().unwrap())
}

/// A closed library is closed for every file: one question settles it.
#[tokio::test]
async fn a_closed_library_is_asked_once() {
    let _slot = SLOT.lock().await;
    let ids: Vec<i64> = (1..=34).collect();
    let (bench, server, _music) = bench(&["library_closed"], &ids).await;

    let (swept, reports) = run(&bench, &ids).await;

    assert_eq!(server.offers.lock().unwrap().len(), 1);
    let outcome = &swept.outcome;
    assert!(outcome.uploaded.is_empty());
    assert_eq!(outcome.skipped.len(), 1);
    assert_eq!(outcome.skipped[0].reason, UploadRefusal::LibraryClosed);
    assert_eq!(outcome.unasked, 33);
    assert!(!outcome.cancelled, "the user stopped nothing");
    let last = reports.last().unwrap();
    assert_eq!(
        (last.uploaded, last.present, last.refused, last.tracks),
        (0, 0, 1, 34),
        "a refusal is not counted among what went"
    );
    assert!(reports.iter().all(|report| report.sending.is_none()));

    let lines = refusal_lines(&swept);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("LibraryClosed"), "{}", lines[0]);
    assert!(lines[0].contains("33 more not offered"), "{}", lines[0]);
    assert!(lines[0].contains("local tracks [1]"), "{}", lines[0]);
}

/// Closed while a sweep is running: what went stays counted as sent.
#[tokio::test]
async fn a_library_closed_midway_keeps_what_was_sent() {
    let _slot = SLOT.lock().await;
    let (bench, server, _music) = bench(&["accepted", "library_closed"], &[1, 2, 3]).await;

    let (swept, reports) = run(&bench, &[1, 2, 3]).await;

    assert_eq!(server.offers.lock().unwrap().len(), 2);
    assert_eq!(
        server.others.lock().unwrap().len(),
        2,
        "a fragment, a commit"
    );
    assert_eq!(swept.outcome.uploaded.len(), 1);
    assert_eq!(swept.outcome.uploaded[0].track_id, 1);
    assert_eq!((swept.outcome.skipped.len(), swept.outcome.unasked), (1, 1));
    let sending = reports[0].sending.as_ref().unwrap();
    assert_eq!((sending.track_id, sending.sent), (1, sending.total));
}

/// Every other verdict is about one file, or can be: the next is still asked.
#[tokio::test]
async fn a_verdict_about_one_file_does_not_stop_the_others() {
    let _slot = SLOT.lock().await;
    for (verdict, reason) in [
        ("unsupported_format", UploadRefusal::UnsupportedFormat),
        ("too_large", UploadRefusal::TooLarge),
        ("quota_exceeded", UploadRefusal::QuotaExceeded),
        ("too_many_sessions", UploadRefusal::TooManySessions),
        ("a_verdict_from_later", UploadRefusal::UnknownVerdict),
    ] {
        let (bench, server, _music) = bench(&[verdict, "accepted"], &[1, 2]).await;

        let (swept, _) = run(&bench, &[1, 2]).await;

        assert_eq!(server.offers.lock().unwrap().len(), 2, "{verdict}");
        assert_eq!(swept.outcome.skipped[0].reason, reason);
        assert_eq!(swept.outcome.uploaded.len(), 1, "{verdict}");
        assert_eq!(swept.outcome.unasked, 0);
    }
}

/// What the log says of a sweep: one line per reason, the local ids, and
/// nothing that names a file, an address or an account.
#[tokio::test]
async fn the_log_names_reasons_and_tracks_and_nothing_private() {
    let _slot = SLOT.lock().await;
    let (bench, _server, music) = bench(
        &["too_large", "too_large", "http_500", "http_500", "so\non"],
        &[1, 2, 3, 4, 5, 6],
    )
    .await;
    std::fs::remove_file(music.path().join("private-name-6.flac")).unwrap();

    let (swept, _) = run(&bench, &[1, 2, 3, 4, 5, 6]).await;
    let lines = refusal_lines(&swept);

    assert_eq!(lines.len(), 4, "{lines:#?}");
    assert!(lines[0].contains("2 track(s) not sent, TooLarge"));
    assert!(lines[0].contains("local tracks [1, 2]"));
    assert!(lines[1].contains("2 track(s) not sent, Failed"));
    assert!(lines[1].contains("local tracks [3, 4]"));
    assert!(lines[2].contains("UnknownVerdict (so on); local tracks [5]"));
    assert!(lines[3].contains("the file could not be read"));
    let said = lines.join("\n");
    for private in [
        "private-name",
        "Private title",
        "http://",
        "127.0.0.1",
        "wfa_",
        music.path().to_str().unwrap(),
    ] {
        assert!(!said.contains(private), "{private} in {said}");
    }
}

/// Many tracks refused alike make a few lines, not one each.
#[test]
fn a_long_refusal_is_cut_into_lines_of_a_hundred() {
    let mut swept = Swept::default();
    for track_id in 1..=250 {
        swept.outcome.skipped.push(SkippedUpload {
            track_id,
            reason: UploadRefusal::QuotaExceeded,
        });
    }
    // Already there is not a refusal.
    swept.outcome.skipped.push(SkippedUpload {
        track_id: 251,
        reason: UploadRefusal::Present,
    });
    let lines = refusal_lines(&swept);
    assert_eq!(lines.len(), 3);
    assert!(lines.iter().all(|line| line.contains("250 track(s)")));
    assert!(lines[2].ends_with("250]"));
}

/// Deleted on the server, its row kept by a favourite: the file is offered
/// again, not taken for one the server has.
#[tokio::test]
async fn a_file_the_server_deleted_is_offered_again() {
    let _slot = SLOT.lock().await;
    let (bench, _server, _music) = bench(&["accepted"], &[1]).await;
    sqlx::query("DELETE FROM remote_library")
        .execute(&bench.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO remote_library (remote_id, name, mirrored_at) VALUES ('a', 'A', 200)")
        .execute(&bench.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO remote_track (remote_id, title, size, full_hash, cached_at, in_catalogue)
         VALUES ('r1', 'T', 10, ?, 100, 0)",
    )
    .bind(blake3::hash(b"bytes of 1").to_hex().to_string())
    .execute(&bench.pool)
    .await
    .unwrap();

    let gone = plan(&bench.pool, &|_| {}).await.unwrap();
    sqlx::query("UPDATE remote_track SET in_catalogue = 1")
        .execute(&bench.pool)
        .await
        .unwrap();
    let there = plan(&bench.pool, &|_| {}).await.unwrap();

    assert_eq!((gone.linked_offline, gone.candidates.len()), (0, 1));
    assert_eq!((there.linked_offline, there.candidates.len()), (1, 0));
}

/// Two local copies of one file, one of them linked: the other is on the
/// server and is not linked, whatever the number of surveys.
#[tokio::test]
async fn a_second_local_copy_is_not_counted_as_linked() {
    let _slot = SLOT.lock().await;
    let (bench, _server, music) = bench(&["accepted"], &[1]).await;
    add_file(&bench.pool, music.path(), 2, "bytes of 1").await;
    add_file(&bench.pool, music.path(), 3, "bytes of 3").await;
    sqlx::query(
        "INSERT INTO remote_track (remote_id, title, size, full_hash, cached_at)
         VALUES ('r1', 'T', 10, ?, 1)",
    )
    .bind(blake3::hash(b"bytes of 1").to_hex().to_string())
    .execute(&bench.pool)
    .await
    .unwrap();

    let first = plan(&bench.pool, &|_| {}).await.unwrap();
    let again = plan(&bench.pool, &|_| {}).await.unwrap();

    assert_eq!((first.linked_offline, first.duplicates), (1, 1));
    assert_eq!((again.linked_offline, again.duplicates), (0, 1));
    for plan in [first, again] {
        assert_eq!(plan.candidates.len(), 1);
        assert_eq!(plan.candidates[0].track_id, 3);
    }
}

/// The tracks a local playlist's copy to the server would be stopped by.
async fn blocked_in_a_copy(bench: &Bench, ids: &[i64]) -> usize {
    sqlx::query(
        "INSERT OR IGNORE INTO playlist (id, name, created_at, updated_at) VALUES (1, 'P', 0, 0)",
    )
    .execute(&bench.pool)
    .await
    .unwrap();
    for id in ids {
        sqlx::query(
            "INSERT OR IGNORE INTO playlist_track (playlist_id, track_id, position, added_at)
             VALUES (1, ?, ?, 0)",
        )
        .bind(id)
        .bind(id)
        .execute(&bench.pool)
        .await
        .unwrap();
    }
    crate::remote::reconciliation::preview_playlist_conversion(
        &bench.pool,
        "local_to_server",
        "1",
        None,
    )
    .await
    .unwrap()
    .blocked_tracks
}

/// An upload, then a playlist's preview, with no copy of the catalogue in
/// between: the server never tells this device of its own uploads.
#[tokio::test]
async fn what_was_uploaded_can_go_in_a_playlist_at_once() {
    let _slot = SLOT.lock().await;
    let ids = [1, 2, 3];
    let (bench, _server, _music) = bench(&["accepted"], &ids).await;
    assert_eq!(blocked_in_a_copy(&bench, &ids).await, 3);

    let (swept, _) = run(&bench, &ids).await;

    assert_eq!(swept.outcome.uploaded.len(), 3);
    assert_eq!(swept.outcome.unlisted, 0);
    assert_eq!(blocked_in_a_copy(&bench, &ids).await, 0);
    let listed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM remote_track WHERE in_catalogue = 1")
            .fetch_one(&bench.pool)
            .await
            .unwrap();
    assert_eq!(listed, 3);
}

/// Reading the track back can fail when sending it did not.
#[tokio::test]
async fn an_upload_that_cannot_be_read_back_is_still_an_upload() {
    let _slot = SLOT.lock().await;
    let (bench, server, _music) = bench(&["accepted"], &[1, 2]).await;
    server
        .mute
        .store(true, std::sync::atomic::Ordering::Relaxed);

    let (swept, _) = run(&bench, &[1, 2]).await;

    assert_eq!(swept.outcome.uploaded.len(), 2);
    assert!(swept.outcome.skipped.is_empty());
    assert_eq!(swept.outcome.unlisted, 2);
    assert!(swept.unlisted_cause.is_some());
}

/// Another account signs in while the last request of an upload is out. What
/// the server answered names a track of the first one: nothing of it is written
/// for the second, neither a link nor a line of the catalogue.
#[tokio::test]
async fn an_upload_is_read_back_for_the_account_it_was_sent_to() {
    let _slot = SLOT.lock().await;
    // A device corrected by another client's refresh is still the same account.
    for (column, listed) in [("account_id", 0), ("device_id", 1)] {
        let (bench, server, _music) = bench(&["accepted"], &[1]).await;
        *server.rebound.lock().unwrap() = Some((bench.pool.clone(), column));

        let (swept, _) = run(&bench, &[1]).await;

        assert_eq!(swept.outcome.uploaded.len(), 1);
        assert_eq!(swept.outcome.unlisted, 1 - listed as usize);
        let written: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM remote_track), (SELECT count(*) FROM remote_track_link)",
        )
        .fetch_one(&bench.pool)
        .await
        .unwrap();
        assert_eq!(written, (listed, listed));
    }
}

/// The client was built for the account that has just been replaced: what it
/// reads is that one's track, and the copy is the new one's.
#[tokio::test]
async fn a_track_read_for_another_account_is_not_copied() {
    let (bench, server, _music) = bench(&["accepted"], &[]).await;
    server
        .tracks
        .lock()
        .unwrap()
        .insert("theirs".into(), "00".repeat(32));
    let client = bench.client().await;
    sqlx::query("UPDATE remote_binding SET account_id = 'account-b'")
        .execute(&bench.pool)
        .await
        .unwrap();

    let read = crate::remote::mirror::mirror_track(&client, &bench.pool, "theirs").await;

    assert!(matches!(
        read,
        Err(AppError::Shown {
            kind: crate::error::ShownKind::RemoteAccountChanged,
            ..
        })
    ));
    let copied: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_track")
        .fetch_one(&bench.pool)
        .await
        .unwrap();
    assert_eq!(copied, 0);
}
