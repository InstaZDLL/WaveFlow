//! The minimum length a file needs to enter the library, through the real
//! scan and the real drop, on the migrated schema, with real files.

use super::{scan_folder_inner, Held, MinDuration, ScanSummary};
use crate::drop_import::{apply, leave_short_out, plan, DropImportSummary};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};

/// A mono 8-bit WAV of `seconds` at 8 kHz.
fn wav(seconds: u32, fill: u8) -> Vec<u8> {
    let data_len = seconds * 8_000;
    let mut out = Vec::with_capacity(data_len as usize + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&8_000_u32.to_le_bytes());
    out.extend_from_slice(&8_000_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&8_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.resize(44 + data_len as usize, fill);
    out
}

struct Library {
    dir: tempfile::TempDir,
    pool: SqlitePool,
}

impl Library {
    /// One library holding one folder, `music`, both with the id 1.
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let options = SqliteConnectOptions::new()
            .filename(dir.path().join("data.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::migrate!("../../migrations/profile")
            .run(&pool)
            .await
            .unwrap();
        let root = dir.path().join("music");
        std::fs::create_dir_all(&root).unwrap();
        sqlx::raw_sql(
            "INSERT INTO library (id, name, color_id, icon_id, created_at, updated_at,
                                  hlc_wall, hlc_logical)
             VALUES (1, 'L', 1, 1, 0, 0, 0, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO library_folder (id, library_id, path, last_scanned_at, is_watched)
             VALUES (1, 1, ?, 0, 0)",
        )
        .bind(root.to_string_lossy().to_string())
        .execute(&pool)
        .await
        .unwrap();
        Self { dir, pool }
    }

    fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.dir.path().join("music").join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    async fn min_seconds(&self, seconds: i64) {
        sqlx::query(
            "INSERT INTO profile_setting (key, value, value_type, updated_at)
             VALUES ('library.min_track_duration_s', ?, 'int', 0)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(seconds.to_string())
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn run(&self, deep: bool) -> ScanSummary {
        let artwork = self.dir.path().join("artwork");
        scan_folder_inner(&self.pool, &artwork, 1, None, deep)
            .await
            .expect("scan")
    }

    async fn scan(&self) -> ScanSummary {
        self.run(false).await
    }

    /// The file names of the tracks the library shows.
    async fn shown(&self) -> Vec<String> {
        let paths: Vec<String> =
            sqlx::query_scalar("SELECT file_path FROM track WHERE is_available = 1")
                .fetch_all(&self.pool)
                .await
                .unwrap();
        let mut names: Vec<String> = paths
            .iter()
            .map(|p| {
                Path::new(p)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    async fn row(&self, path: &Path) -> (i64, Option<i64>) {
        sqlx::query_as("SELECT id, rating FROM track WHERE file_path = ?")
            .bind(path.to_string_lossy().to_string())
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_file_enters_until_the_user_asks_otherwise() {
    let library = Library::new().await;
    library.put("jingle.wav", &wav(2, 1));
    let summary = library.scan().await;
    assert_eq!((summary.added, summary.too_short), (1, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_short_file_is_kept_out_and_counted_at_each_scan() {
    let library = Library::new().await;
    library.min_seconds(30).await;
    library.put("song.wav", &wav(30, 1));
    library.put("jingle.wav", &wav(29, 2));

    let first = library.scan().await;
    assert_eq!((first.added, first.too_short, first.errors), (1, 1, 0));
    assert_eq!(library.shown().await, ["song.wav"]);

    let second = library.scan().await;
    assert_eq!((second.added, second.skipped, second.too_short), (0, 1, 1));
    assert_eq!(second.scanned, 2);

    // A lower minimum lets it in at the next scan, as turning it off would.
    library.min_seconds(10).await;
    let third = library.scan().await;
    assert_eq!((third.added, third.too_short), (1, 0));
    assert_eq!(library.shown().await, ["jingle.wav", "song.wav"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_kept_out_is_not_read_again_until_it_changes() {
    let library = Library::new().await;
    library.min_seconds(30).await;
    let jingle = library.put("jingle.wav", &wav(5, 1));
    assert_eq!(library.scan().await.too_short, 1);

    // The same size and date over bytes no reader takes: a scan that opened
    // it would report an error.
    let modified = std::fs::metadata(&jingle).unwrap().modified().unwrap();
    std::fs::write(&jingle, vec![0u8; wav(5, 1).len()]).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&jingle)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let unread = library.scan().await;
    assert_eq!((unread.too_short, unread.errors), (1, 0));
    let deep = library.run(true).await;
    assert_eq!((deep.too_short, deep.errors), (0, 1), "a deep scan reads");

    // Longer now: it is a song like another.
    library.put("jingle.wav", &wav(40, 1));
    let grown = library.scan().await;
    assert_eq!((grown.added, grown.too_short), (1, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_short_track_already_in_the_library_stays() {
    let library = Library::new().await;
    let jingle = library.put("jingle.wav", &wav(5, 1));
    library.scan().await;
    let (id, _) = library.row(&jingle).await;
    sqlx::query("UPDATE track SET rating = 204 WHERE id = ?")
        .bind(id)
        .execute(&library.pool)
        .await
        .unwrap();

    library.min_seconds(30).await;
    let after = library.scan().await;
    assert_eq!((after.skipped, after.removed, after.too_short), (1, 0, 0));

    // Rewritten, still short.
    library.put("jingle.wav", &wav(6, 2));
    let rewritten = library.scan().await;
    assert_eq!((rewritten.updated, rewritten.too_short), (1, 0));

    // Gone, then back.
    std::fs::remove_file(&jingle).unwrap();
    library.put("song.wav", &wav(60, 3));
    assert_eq!(library.scan().await.removed, 1);
    assert_eq!(library.shown().await, ["song.wav"]);
    library.put("jingle.wav", &wav(6, 2));
    assert_eq!(library.scan().await.too_short, 0);
    assert_eq!(library.shown().await, ["jingle.wav", "song.wav"]);

    // Moved: the row follows its file.
    let renamed = jingle.with_file_name("renamed.wav");
    std::fs::rename(&jingle, &renamed).unwrap();
    let moved = library.scan().await;
    assert_eq!((moved.moved, moved.too_short), (1, 0));
    assert_eq!(library.row(&renamed).await, (id, Some(204)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drop_leaves_a_short_file_and_its_lyrics_where_they_were() {
    let library = Library::new().await;
    library.min_seconds(30).await;
    let min = MinDuration::load(&library.pool).await.unwrap();
    let dropped = library.dir.path().join("Downloads").join("Pack");
    std::fs::create_dir_all(&dropped).unwrap();
    std::fs::write(dropped.join("song.wav"), wav(31, 1)).unwrap();
    std::fs::write(dropped.join("jingle.wav"), wav(3, 2)).unwrap();
    std::fs::write(dropped.join("jingle.lrc"), b"[00:00.00]la").unwrap();
    // Lyrics two files of one name share go with the one that is copied.
    // (The length is read from the content, whatever the extension says.)
    std::fs::write(dropped.join("song.flac"), wav(2, 4)).unwrap();
    std::fs::write(dropped.join("song.lrc"), b"[00:00.00]la").unwrap();
    // No reader takes this one: its length is unknown, so it is copied, and
    // the scan has the last word on it.
    std::fs::write(dropped.join("broken.wav"), b"not a wave").unwrap();

    std::fs::write(dropped.join("cover.jpg"), b"the songs' cover").unwrap();
    // A folder with nothing else in it: its cover has no track to show it.
    let rings = dropped.join("Rings");
    std::fs::create_dir_all(rings.join("Scans")).unwrap();
    std::fs::write(rings.join("ring.wav"), wav(2, 3)).unwrap();
    std::fs::write(rings.join("cover.jpg"), b"a cover").unwrap();
    std::fs::write(rings.join("Scans").join("back.jpg"), b"a scan").unwrap();

    let managed = library.dir.path().join("WaveFlow");
    let mut plan = plan(std::slice::from_ref(&dropped), &managed, &[], &|| false);
    assert_eq!(
        leave_short_out(&mut plan, &managed, min, &Held::default(), &|| false),
        3
    );
    let mut summary = DropImportSummary::default();
    for copy in &plan.copies {
        apply(copy, &mut summary);
    }
    assert_eq!((summary.copied, summary.errors), (4, 0));
    let pack = managed.join("Pack");
    assert!(pack.join("song.wav").is_file());
    assert!(pack.join("song.lrc").is_file());
    assert!(!pack.join("song.flac").exists());
    assert!(pack.join("broken.wav").is_file());
    assert!(pack.join("cover.jpg").is_file());
    assert!(!pack.join("jingle.wav").exists());
    assert!(!pack.join("jingle.lrc").exists());
    assert!(!pack.join("Rings").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_short_track_whose_move_cannot_be_followed_still_enters() {
    let library = Library::new().await;
    // Two copies: moved together, either row could be either file, so neither
    // is relinked, and both come back as new tracks.
    let one = library.put("one.wav", &wav(5, 1));
    let two = library.put("two.wav", &wav(5, 1));
    library.scan().await;
    library.min_seconds(30).await;
    std::fs::rename(&one, one.with_file_name("uno.wav")).unwrap();
    std::fs::rename(&two, two.with_file_name("dos.wav")).unwrap();
    let after = library.scan().await;
    assert_eq!((after.moved, after.added, after.too_short), (0, 2, 0));
    assert_eq!(library.shown().await, ["dos.wav", "uno.wav"]);

    // The same when the row holds the editor's digest, over the whole file.
    let dos = one.with_file_name("dos.wav");
    let whole = waveflow_core::scanner::hash_file_full(&dos).unwrap();
    sqlx::query("UPDATE track SET file_hash = ?")
        .bind(whole)
        .execute(&library.pool)
        .await
        .unwrap();
    std::fs::rename(&dos, one.with_file_name("tres.wav")).unwrap();
    std::fs::rename(
        one.with_file_name("uno.wav"),
        one.with_file_name("cuatro.wav"),
    )
    .unwrap();
    let again = library.scan().await;
    assert_eq!((again.moved, again.added, again.too_short), (0, 2, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drop_copies_a_short_file_the_library_knows() {
    let library = Library::new().await;
    // A short track whose file is gone, dropped again from a backup.
    let jingle = library.put("jingle.wav", &wav(5, 1));
    library.scan().await;
    std::fs::remove_file(&jingle).unwrap();
    library.min_seconds(30).await;
    let min = MinDuration::load(&library.pool).await.unwrap();
    let held = Held::load(&library.pool).await.unwrap();

    let backup = library.dir.path().join("Backup");
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(backup.join("jingle.wav"), wav(5, 1)).unwrap();
    std::fs::write(backup.join("other.wav"), wav(5, 2)).unwrap();
    let managed = library.dir.path().join("WaveFlow");
    // Another file took its name last time, so its copy has a number.
    std::fs::create_dir_all(managed.join("Backup")).unwrap();
    std::fs::write(managed.join("Backup").join("ring.wav"), wav(9, 3)).unwrap();
    std::fs::write(managed.join("Backup").join("ring (2).wav"), wav(4, 4)).unwrap();
    std::fs::write(backup.join("ring.wav"), wav(4, 4)).unwrap();

    let mut plan = plan(std::slice::from_ref(&backup), &managed, &[], &|| false);
    assert_eq!(
        leave_short_out(&mut plan, &managed, min, &held, &|| false),
        1
    );
    let mut summary = DropImportSummary::default();
    for copy in &plan.copies {
        apply(copy, &mut summary);
    }
    assert_eq!((summary.copied, summary.already_copied), (1, 1));
    assert!(managed.join("Backup").join("jingle.wav").is_file());
    assert!(!managed.join("Backup").join("other.wav").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn lyrics_two_files_share_are_copied_once() {
    let library = Library::new().await;
    library.min_seconds(30).await;
    let min = MinDuration::load(&library.pool).await.unwrap();
    let dir = library.dir.path().join("Downloads");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("song.wav"), wav(31, 1)).unwrap();
    std::fs::write(dir.join("song.flac"), wav(2, 2)).unwrap();
    std::fs::write(dir.join("song.lrc"), b"[00:00.00]la").unwrap();

    // Dropped as files, not as a folder: both come with the lyrics.
    let managed = library.dir.path().join("WaveFlow");
    let dropped = [dir.join("song.wav"), dir.join("song.flac")];
    let mut plan = plan(&dropped, &managed, &[], &|| false);
    let held = Held::default();
    assert_eq!(
        leave_short_out(&mut plan, &managed, min, &held, &|| false),
        1
    );
    let mut summary = DropImportSummary::default();
    for copy in &plan.copies {
        apply(copy, &mut summary);
    }
    assert_eq!((summary.copied, summary.already_copied), (2, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_kept_out_enters_once_a_copy_of_it_has() {
    let library = Library::new().await;
    library.min_seconds(30).await;
    library.put("jingle.wav", &wav(5, 1));
    library.put("other.wav", &wav(5, 2));
    library.put("ring.wav", &wav(4, 3));
    assert_eq!(library.scan().await.too_short, 3);

    // A copy enters by another folder while the setting is off.
    let elsewhere = library.dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("copy.wav"), wav(5, 1)).unwrap();
    sqlx::query(
        "INSERT INTO library_folder (id, library_id, path, last_scanned_at, is_watched)
         VALUES (2, 1, ?, 0, 0)",
    )
    .bind(elsewhere.to_string_lossy().to_string())
    .execute(&library.pool)
    .await
    .unwrap();
    library.min_seconds(0).await;
    let artwork = library.dir.path().join("artwork");
    let copied = scan_folder_inner(&library.pool, &artwork, 2, None, false)
        .await
        .expect("scan");
    assert_eq!(copied.added, 1);
    library.min_seconds(30).await;

    // Only the file with its bytes enters, not the other of its size.
    let after = library.scan().await;
    assert_eq!((after.added, after.too_short, after.errors), (1, 2, 0));
    assert_eq!(library.shown().await, ["copy.wav", "jingle.wav"]);
    let again = library.scan().await;
    assert_eq!((again.added, again.skipped, again.too_short), (0, 1, 2));
}

/// The server's half of the rule: what an import refuses before the transfer,
/// what it waits for the bytes to decide, and what the scan then makes of it.
#[cfg(feature = "sync_v2")]
#[tokio::test(flavor = "multi_thread")]
async fn a_server_track_too_short_is_imported_when_the_library_knows_its_file() {
    use crate::remote::import::{check_length, holds_the_bytes, LengthCheck};

    let library = Library::new().await;
    let bytes = wav(5, 1);
    let size = bytes.len() as i64;
    let jingle = library.put("jingle.wav", &bytes);
    library.scan().await;
    let (id, _) = library.row(&jingle).await;
    std::fs::remove_file(&jingle).unwrap();
    // A folder that lost every file at once would read as a drive away.
    library.put("song.wav", &wav(60, 3));
    assert_eq!(library.scan().await.removed, 1);

    let check = |duration_ms, size| check_length(&library.pool, duration_ms, size);
    assert!(matches!(
        check(5_000, Some(size)).await.unwrap(),
        LengthCheck::Enters
    ));
    library.min_seconds(30).await;
    for duration_ms in [0, 30_000] {
        assert!(matches!(
            check(duration_ms, Some(1)).await.unwrap(),
            LengthCheck::Enters
        ));
    }
    // No track has this size: nothing to fetch.
    assert!(matches!(
        check(5_000, Some(size + 1)).await.unwrap(),
        LengthCheck::TooShort
    ));
    // A size the catalogue does not know rules nothing out.
    for unknown in [None, Some(0)] {
        assert!(matches!(
            check(5_000, unknown).await.unwrap(),
            LengthCheck::AskTheBytes(_)
        ));
    }

    // The track whose file is gone has it: the bytes decide.
    let part = library.dir.path().join("music").join("0.waveflow-part");
    for (content, known) in [(wav(5, 2), false), (bytes, true)] {
        std::fs::write(&part, &content).unwrap();
        let LengthCheck::AskTheBytes(held) = check(5_000, Some(size)).await.unwrap() else {
            panic!("the bytes must be asked");
        };
        assert_eq!(
            holds_the_bytes(held, &part, content.len() as u64)
                .await
                .unwrap(),
            known
        );
    }

    // Copied under the name the import gives it, it is that track again.
    let imported = library.dir.path().join("music").join("01 - Jingle.wav");
    std::fs::rename(&part, &imported).unwrap();
    let after = library.scan().await;
    assert_eq!((after.moved, after.added, after.too_short), (1, 0, 0));
    assert_eq!(library.row(&imported).await.0, id);
}
