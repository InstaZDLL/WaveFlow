//! The scanner, the queue and the cache over a share that answers what the
//! test tells it to. The real migrations and the real `scan_folder_inner`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use sqlx::SqlitePool;
use tokio::sync::Mutex as AsyncMutex;

use super::fs::{Entry, NetError, NetworkFs};
use super::*;
use crate::commands::scan::scan_folder_inner;

/// The registry is process-wide, as in production, so these tests take turns.
static SERIAL: AsyncMutex<()> = AsyncMutex::const_new(());

const UUID: &str = "11111111-aaaa";
/// The profile the bench's sources are of.
const PROFILE: i64 = 1;
const LIBRARY_ROOT: &str = "wfnet://11111111-aaaa/Music";

#[derive(Default)]
struct FakeState {
    files: Mutex<HashMap<String, (Vec<u8>, i64)>>,
    down: AtomicBool,
    /// Every directory lists as empty, a volume the server has not mounted.
    empty: AtomicBool,
    /// A directory this account may not read.
    refused_dir: Mutex<Option<String>>,
    /// A directory its parent names and that then answers not found.
    gone_dir: Mutex<Option<String>>,
    /// The account as a whole is refused.
    bad_password: AtomicBool,
    audio_bytes: AtomicU64,
    image_bytes: AtomicU64,
    /// An image takes its time to arrive, so that readers overlap.
    slow_images: AtomicBool,
}

struct FakeFs(Arc<FakeState>);

impl FakeFs {
    fn check(&self) -> Result<(), NetError> {
        if self.0.down.load(Ordering::Acquire) {
            return Err(NetError::Unreachable("refused".into()));
        }
        Ok(())
    }
}

impl NetworkFs for FakeFs {
    fn probe(&self) -> BoxFuture<'_, Result<(), NetError>> {
        Box::pin(async move {
            self.check()?;
            if self.0.bad_password.load(Ordering::Acquire) {
                return Err(NetError::Auth("wrong password".into()));
            }
            Ok(())
        })
    }

    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<Entry>, NetError>> {
        Box::pin(async move {
            self.check()?;
            if self.0.refused_dir.lock().unwrap().as_deref() == Some(dir) {
                return Err(NetError::Auth("no access here".into()));
            }
            if self.0.gone_dir.lock().unwrap().as_deref() == Some(dir) {
                return Err(NetError::NotFound);
            }
            if self.0.empty.load(Ordering::Acquire) {
                return Ok(Vec::new());
            }
            let prefix = format!("{dir}/");
            let files = self.0.files.lock().unwrap();
            let mut dirs = std::collections::BTreeSet::new();
            let mut out = Vec::new();
            for (path, (bytes, modified_ms)) in files.iter() {
                let Some(rest) = path.strip_prefix(&prefix) else {
                    continue;
                };
                match rest.split_once('/') {
                    Some((sub, _)) => {
                        dirs.insert(sub.to_string());
                    }
                    None => out.push(Entry {
                        name: rest.to_string(),
                        is_dir: false,
                        size: bytes.len() as u64,
                        modified_ms: *modified_ms,
                    }),
                }
            }
            out.extend(dirs.into_iter().map(|name| Entry {
                name,
                is_dir: true,
                size: 0,
                modified_ms: 0,
            }));
            Ok(out)
        })
    }

    fn stat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Entry, NetError>> {
        Box::pin(async move {
            self.check()?;
            let files = self.0.files.lock().unwrap();
            let (bytes, modified_ms) = files.get(path).ok_or(NetError::NotFound)?;
            Ok(Entry {
                name: path.rsplit('/').next().unwrap().to_string(),
                is_dir: false,
                size: bytes.len() as u64,
                modified_ms: *modified_ms,
            })
        })
    }

    fn read_at<'a>(
        &'a self,
        path: &'a str,
        offset: u64,
        len: u64,
    ) -> BoxFuture<'a, Result<Vec<u8>, NetError>> {
        Box::pin(async move {
            self.check()?;
            if path.ends_with(".jpg") && self.0.slow_images.load(Ordering::Acquire) {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            let files = self.0.files.lock().unwrap();
            let (bytes, _) = files.get(path).ok_or(NetError::NotFound)?;
            let start = (offset as usize).min(bytes.len());
            let end = (start + len as usize).min(bytes.len());
            let counter = if path.ends_with(".jpg") {
                &self.0.image_bytes
            } else {
                &self.0.audio_bytes
            };
            counter.fetch_add((end - start) as u64, Ordering::Relaxed);
            Ok(bytes[start..end].to_vec())
        })
    }
}

/// A short valid WAV, big enough for the partial hash to apply.
fn wav(fill: u8) -> Vec<u8> {
    let data_len: u32 = 3 * 1024 * 1024;
    let mut out = Vec::with_capacity(data_len as usize + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&44_100_u32.to_le_bytes());
    out.extend_from_slice(&176_400_u32.to_le_bytes());
    out.extend_from_slice(&4_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.resize(44 + data_len as usize, fill);
    out
}

/// The same WAV with an album and an artist, in a RIFF INFO chunk at its end,
/// so that the scan makes an album of it.
fn album_wav(fill: u8, album: &str) -> Vec<u8> {
    fn info_item(info: &mut Vec<u8>, id: &[u8; 4], text: &str) {
        let mut value = text.as_bytes().to_vec();
        value.push(0);
        info.extend_from_slice(id);
        info.extend_from_slice(&(value.len() as u32).to_le_bytes());
        info.extend_from_slice(&value);
        if value.len() % 2 == 1 {
            info.push(0);
        }
    }

    let mut info = b"INFO".to_vec();
    info_item(&mut info, b"IART", "Artist");
    info_item(&mut info, b"IPRD", album);

    let mut out = wav(fill);
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&(info.len() as u32).to_le_bytes());
    out.extend_from_slice(&info);
    let riff_len = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&riff_len.to_le_bytes());
    out
}

struct Bench {
    pool: SqlitePool,
    state: Arc<FakeState>,
    dir: tempfile::TempDir,
    folder_id: i64,
}

/// A profile database with every migration run.
async fn profile_db(path: &std::path::Path) -> SqlitePool {
    profile_db_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true),
    )
    .await
}

async fn profile_db_with(options: sqlx::sqlite::SqliteConnectOptions) -> SqlitePool {
    let options = waveflow_core::repository::sqlite::collation::register(options);
    let pool = SqlitePool::connect_with(options).await.unwrap();
    sqlx::migrate!("../../migrations/profile")
        .run(&pool)
        .await
        .unwrap();
    pool
}

/// The row a profile keeps for a WebDAV share, under the bench's uuid.
async fn add_source_row(pool: &SqlitePool, name: &str, endpoint: &str) {
    sqlx::query(
        "INSERT INTO network_source (uuid, kind, name, endpoint, created_at)
         VALUES (?, 'webdav', ?, ?, 0)",
    )
    .bind(UUID)
    .bind(name)
    .bind(endpoint)
    .execute(pool)
    .await
    .unwrap();
}

impl Bench {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pool = profile_db(&dir.path().join("profile.db")).await;
        sqlx::query("INSERT INTO library (id, name, created_at, updated_at) VALUES (1, 'l', 0, 0)")
            .execute(&pool)
            .await
            .unwrap();
        let folder_id = sqlx::query("INSERT INTO library_folder (library_id, path) VALUES (1, ?)")
            .bind(LIBRARY_ROOT)
            .execute(&pool)
            .await
            .unwrap()
            .last_insert_rowid();

        std::fs::create_dir_all(dir.path().join("artwork")).unwrap();

        let state = Arc::new(FakeState::default());
        let source = Arc::new(Source {
            uuid: UUID.to_string(),
            name: "NAS".to_string(),
            fs: Box::new(FakeFs(Arc::clone(&state))),
            state: Mutex::new((SourceState::Unknown, None)),
            checking_access: AtomicBool::new(false),
        });
        {
            let mut registry = registry().write().unwrap();
            registry.profile = Some(PROFILE);
            registry.db = Some(db_of(&pool));
            registry.sources = HashMap::from([(UUID.to_string(), source)]);
            registry.cache_dir = Some(dir.path().join("cache"));
            registry.cache_max_bytes = 1024 * 1024 * 1024;
        }
        Self {
            pool,
            state,
            dir,
            folder_id,
        }
    }

    fn put(&self, path: &str, bytes: Vec<u8>, modified_ms: i64) {
        self.state
            .files
            .lock()
            .unwrap()
            .insert(path.to_string(), (bytes, modified_ms));
    }

    async fn scan(&self) -> crate::error::AppResult<crate::commands::scan::ScanSummary> {
        let artwork = self.dir.path().join("artwork");
        scan_folder_inner(&self.pool, &artwork, self.folder_id, None, false).await
    }

    async fn deep_scan(&self) -> crate::error::AppResult<crate::commands::scan::ScanSummary> {
        let artwork = self.dir.path().join("artwork");
        scan_folder_inner(&self.pool, &artwork, self.folder_id, None, true).await
    }

    async fn available(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT file_path FROM track WHERE is_available = 1 ORDER BY file_path")
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    /// The hash and the source of what one album points at.
    async fn cover(&self, album: &str) -> (Option<String>, Option<String>) {
        sqlx::query_as(
            "SELECT aw.hash, al.artwork_source
               FROM album al
               LEFT JOIN artwork aw ON aw.id = al.artwork_id
              WHERE al.title = ?",
        )
        .bind(album)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    fn image_bytes(&self) -> u64 {
        self.state.image_bytes.load(Ordering::Relaxed)
    }
}

fn blake3_of(bytes: &[u8]) -> Option<String> {
    Some(blake3::hash(bytes).to_hex().to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_scan_makes_tracks_and_a_digest_equal_to_a_local_copy() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    let bytes = wav(7);
    bench.put(
        "Music/Rock/AC#DC ? 100%.wav",
        bytes.clone(),
        1_700_000_000_000,
    );
    bench.put("Music/notes.txt", b"not music".to_vec(), 1);
    bench.put("Music/.waveflow/canvas/clip.mp4", wav(9), 1);
    bench.put("Music/Rock/._AC#DC.wav", wav(9), 1);

    let summary = bench.scan().await.unwrap();
    assert_eq!(summary.added, 1, "errors: {}", summary.errors);
    assert_eq!(
        bench.available().await,
        vec!["wfnet://11111111-aaaa/Music/Rock/AC#DC ? 100%.wav"]
    );

    let (hash, size, modified, title): (String, i64, i64, String) =
        sqlx::query_as("SELECT file_hash, file_size, file_modified, title FROM track")
            .fetch_one(&bench.pool)
            .await
            .unwrap();
    let local = bench.dir.path().join("copy.wav");
    std::fs::write(&local, &bytes).unwrap();
    assert_eq!(hash, waveflow_core::scanner::hash_file(&local).unwrap());
    assert_eq!(size, bytes.len() as i64);
    assert_eq!(modified, 1_700_000_000_000);
    assert_eq!(title, "AC#DC ? 100%", "the name, not an encoding of it");

    // The two hash windows, and the tags served from them.
    let read = bench.state.audio_bytes.load(Ordering::Relaxed);
    assert_eq!(read, 2 * 1024 * 1024, "read {read} bytes for a 3 MiB file");
}

/// The minimum length is the scan's, so a share follows it like a folder, and
/// a file kept out costs no request at the next scan.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_too_short_for_the_profile_is_kept_out_of_a_share_too() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    sqlx::query(
        "INSERT INTO profile_setting (key, value, value_type, updated_at)
         VALUES ('library.min_track_duration_s', '30', 'int', 0)",
    )
    .execute(&bench.pool)
    .await
    .unwrap();
    // 3 MiB of 16-bit stereo at 44.1 kHz: under 18 seconds.
    bench.put("Music/jingle.wav", wav(1), 1_700_000_000_000);
    let first = bench.scan().await.unwrap();
    assert_eq!((first.added, first.too_short, first.errors), (0, 1, 0));

    let before = bench.state.audio_bytes.load(Ordering::Relaxed);
    let second = bench.scan().await.unwrap();
    assert_eq!((second.added, second.too_short), (0, 1));
    assert_eq!(bench.state.audio_bytes.load(Ordering::Relaxed), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rescan_that_finds_nothing_changed_reads_no_audio() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1_700_000_000_000);
    bench.scan().await.unwrap();

    let before = bench.state.audio_bytes.load(Ordering::Relaxed);
    let summary = bench.scan().await.unwrap();
    assert_eq!((summary.added, summary.updated, summary.skipped), (0, 0, 1));
    assert_eq!(bench.state.audio_bytes.load(Ordering::Relaxed), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_share_that_does_not_answer_is_not_an_empty_folder() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1);
    bench.put("Music/b.wav", wav(2), 1);
    bench.scan().await.unwrap();
    assert_eq!(bench.available().await.len(), 2);

    bench.state.down.store(true, Ordering::Release);
    assert!(bench.scan().await.is_err());
    assert_eq!(bench.available().await.len(), 2, "nothing swept");
    assert_eq!(
        source(UUID).unwrap().state(),
        SourceState::Unreachable,
        "and the rows can turn grey"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_listing_does_not_hide_a_library() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1);
    bench.scan().await.unwrap();

    bench.state.empty.store(true, Ordering::Release);
    assert!(bench.scan().await.is_err());
    assert_eq!(bench.available().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_gone_from_a_whole_listing_is_gone_and_keeps_its_row() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1);
    bench.put("Music/b.wav", wav(2), 1);
    bench.scan().await.unwrap();

    bench.state.files.lock().unwrap().remove("Music/b.wav");
    let summary = bench.scan().await.unwrap();
    assert_eq!(summary.removed, 1);
    assert_eq!(bench.available().await.len(), 1);
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM track")
        .fetch_one(&bench.pool)
        .await
        .unwrap();
    assert_eq!(rows, 2);
}

/// A system folder on a Windows share: the rest is listed, nothing under the
/// refused folder is swept, and the share is not marked as refusing us.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_the_account_cannot_read_stops_nothing_and_loses_nothing() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1);
    bench.put("Music/private/b.wav", wav(2), 1);
    bench.scan().await.unwrap();
    assert_eq!(bench.available().await.len(), 2);

    *bench.state.refused_dir.lock().unwrap() = Some("Music/private".to_string());
    bench.put("Music/c.wav", wav(3), 1);
    let summary = bench.scan().await.unwrap();
    assert_eq!((summary.added, summary.removed), (1, 0));
    assert_eq!(bench.available().await.len(), 3, "b.wav was not swept");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_ne!(source(UUID).unwrap().state(), SourceState::AuthFailed);
}

/// A folder its parent still names and that answers not found says nothing of
/// its tracks. They go on the scan where the parent stops naming it.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_vanishes_between_two_listings_loses_nothing_yet() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1);
    bench.put("Music/album/b.wav", wav(2), 1);
    bench.scan().await.unwrap();
    assert_eq!(bench.available().await.len(), 2);

    *bench.state.gone_dir.lock().unwrap() = Some("Music/album".to_string());
    let summary = bench.scan().await.unwrap();
    assert_eq!(summary.removed, 0);
    assert_eq!(bench.available().await.len(), 2, "b.wav was not swept");

    *bench.state.gone_dir.lock().unwrap() = None;
    bench
        .state
        .files
        .lock()
        .unwrap()
        .remove("Music/album/b.wav");
    let summary = bench.scan().await.unwrap();
    assert_eq!(summary.removed, 1);
    assert_eq!(bench.available().await.len(), 1);
}

/// Refused at the root is another matter, and only signing in decides.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_sign_in_marks_the_source() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1);
    bench.scan().await.unwrap();

    bench.state.bad_password.store(true, Ordering::Release);
    *bench.state.refused_dir.lock().unwrap() = Some("Music".to_string());
    assert!(bench.scan().await.is_err());
    assert_eq!(bench.available().await.len(), 1, "nothing swept");
    for _ in 0..100 {
        if source(UUID).unwrap().state() == SourceState::AuthFailed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(source(UUID).unwrap().state(), SourceState::AuthFailed);
    assert!(source(UUID).unwrap().is_down());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rating_set_here_survives_the_file_changing_on_the_share() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1_000);
    bench.scan().await.unwrap();
    sqlx::query("UPDATE track SET rating = 204")
        .execute(&bench.pool)
        .await
        .unwrap();

    bench.put("Music/a.wav", wav(2), 90_000);
    let summary = bench.scan().await.unwrap();
    assert_eq!(summary.updated, 1);
    let rating: Option<i64> = sqlx::query_scalar("SELECT rating FROM track")
        .fetch_one(&bench.pool)
        .await
        .unwrap();
    assert_eq!(rating, Some(204));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_queue_steps_over_what_cannot_play_and_ends_when_nothing_can() {
    use crate::queue::{self, RepeatMode};

    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/1.wav", wav(1), 1);
    bench.put("Music/2.wav", wav(2), 1);
    bench.put("Music/3.wav", wav(3), 1);
    bench.scan().await.unwrap();
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM track ORDER BY file_path")
        .fetch_all(&bench.pool)
        .await
        .unwrap();
    queue::fill_queue(
        &bench.pool,
        "album",
        None,
        &ids,
        0,
        false,
        queue::UserQueue::Drop,
    )
    .await
    .unwrap();

    let next = |pool: SqlitePool| async move {
        queue::peek_next(&pool, RepeatMode::Off)
            .await
            .unwrap()
            .map(|t| t.file_path)
    };
    assert_eq!(
        next(bench.pool.clone()).await.as_deref(),
        Some("wfnet://11111111-aaaa/Music/2.wav")
    );

    // Down, with a copy of the third alone: the second is stepped over.
    source(UUID)
        .unwrap()
        .set_state(SourceState::Unreachable, None);
    let third = "wfnet://11111111-aaaa/Music/3.wav";
    let cache = bench.dir.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join(cache::entry_name(third).unwrap()), b"copy").unwrap();
    assert!(is_blocked("wfnet://11111111-aaaa/Music/2.wav"));
    assert!(!is_blocked(third));
    assert_eq!(next(bench.pool.clone()).await.as_deref(), Some(third));

    // No copy left: the queue ends, it does not spin.
    std::fs::remove_file(cache.join(cache::entry_name(third).unwrap())).unwrap();
    assert_eq!(next(bench.pool.clone()).await, None);

    // And what is grey comes from the same answer.
    assert_eq!(blocked_track_ids(&bench.pool).await.unwrap().len(), 3);
    source(UUID).unwrap().set_state(SourceState::Online, None);
    assert!(blocked_track_ids(&bench.pool).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_track_fails_at_the_decoders_open_without_asking_the_share() {
    // #1065: a blocked track the user picks is no longer refused before the
    // decoder; it reaches the decoder's open, which must still answer from
    // memory and with the share's sentence. The share itself is up and holds
    // the file, so an open that asked it would succeed.
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(6), 1);
    let locator = "wfnet://11111111-aaaa/Music/a.wav";
    source(UUID)
        .unwrap()
        .set_state(SourceState::Unreachable, None);
    assert!(is_blocked(locator));

    let opened = tokio::task::spawn_blocking(move || media::open(locator).map(|_| ()))
        .await
        .unwrap();
    let err = opened.expect_err("a share known to be down is not asked");
    assert_eq!(err, UNREACHABLE_MESSAGE);
    assert!(explain_open_failure(std::path::Path::new(locator), err).contains(UNREACHABLE_MESSAGE));
}

#[tokio::test(flavor = "multi_thread")]
async fn playback_keeps_what_it_reads_and_plays_it_without_the_share() {
    use std::io::Read;

    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    let bytes = wav(5);
    bench.put("Music/a.wav", bytes.clone(), 1_700_000_000_000);
    let locator = "wfnet://11111111-aaaa/Music/a.wav";

    let locator_owned = locator.to_string();
    let read_all = move || -> Vec<u8> {
        let mut source = media::open(&locator_owned).unwrap();
        let mut out = Vec::new();
        source.read_to_end(&mut out).unwrap();
        out
    };
    let first = {
        let read_all = read_all.clone();
        tokio::task::spawn_blocking(read_all).await.unwrap()
    };
    assert_eq!(first, bytes);

    // Published once the whole file went through; the transfer ends just
    // after the last read, on its own thread.
    let mut slot = None;
    for _ in 0..100 {
        slot = cache::slot(locator);
        if slot.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let slot = slot.expect("the copy was published");
    assert!(slot.matches(bytes.len() as u64, 1_700_000_000_000));

    bench.state.down.store(true, Ordering::Release);
    source(UUID)
        .unwrap()
        .set_state(SourceState::Unreachable, None);
    let again = tokio::task::spawn_blocking(read_all).await.unwrap();
    assert_eq!(again, bytes);
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_goes_out_in_offline_mode() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1);
    let result = {
        // Reset by drop: a panic here must not leave the next test offline.
        struct Offline;
        impl Drop for Offline {
            fn drop(&mut self) {
                crate::offline::set(false);
            }
        }
        crate::offline::set(true);
        let _offline = Offline;
        bench.scan().await
    };
    assert!(result.is_err());
    assert_eq!(bench.state.audio_bytes.load(Ordering::Relaxed), 0);
}

/// A first scan stopped half way does not read everything again: the one-off
/// passes for rows older than a feature do not run on a share.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_scan_after_a_failed_file_reads_only_what_is_new() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/a.wav", wav(1), 1);
    bench.put("Music/broken.wav", vec![0; 16], 1);
    let first = bench.scan().await.unwrap();
    assert_eq!(first.errors, 1);

    let before = bench.state.audio_bytes.load(Ordering::Relaxed);
    bench.scan().await.unwrap();
    let read = bench.state.audio_bytes.load(Ordering::Relaxed) - before;
    assert!(read <= 16, "read {read} bytes again");
}

/// The fast path skips both tracks, so nothing but the reconciliation can see
/// this, and an unchanged rescan after it reads no image.
#[tokio::test(flavor = "multi_thread")]
async fn a_cover_added_next_to_unchanged_tracks_reaches_the_album() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/Album/1.wav", album_wav(1, "Album"), 1);
    bench.put("Music/Album/2.wav", album_wav(2, "Album"), 1);
    bench.scan().await.unwrap();
    assert_eq!(bench.cover("Album").await, (None, None));
    assert_eq!(bench.image_bytes(), 0, "nothing listed, nothing read");

    let image = b"a cover".to_vec();
    bench.put("Music/Album/cover.jpg", image.clone(), 5);
    let summary = bench.scan().await.unwrap();
    assert_eq!((summary.added, summary.updated, summary.skipped), (0, 0, 2));
    assert_eq!(
        bench.cover("Album").await,
        (blake3_of(&image), Some("folder".to_string()))
    );
    assert_eq!(bench.image_bytes(), image.len() as u64);

    let before = bench.image_bytes();
    bench.scan().await.unwrap();
    assert_eq!(bench.image_bytes(), before, "read it again");
}

/// The scan that first read a sidecar, for a file that carries no picture, says
/// so: the rescan after it does not read the image a second time.
#[tokio::test(flavor = "multi_thread")]
async fn a_rescan_after_a_first_scan_that_took_the_cover_reads_no_image() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    let image = b"a cover".to_vec();
    bench.put("Music/Album/1.wav", album_wav(1, "Album"), 1);
    bench.put("Music/Album/2.wav", album_wav(2, "Album"), 1);
    bench.put("Music/Album/cover.jpg", image.clone(), 5);

    let summary = bench.scan().await.unwrap();
    assert_eq!(summary.added, 2);
    assert_eq!(
        bench.cover("Album").await,
        (blake3_of(&image), Some("folder".to_string()))
    );
    assert_eq!(
        bench.image_bytes(),
        image.len() as u64,
        "once for the directory"
    );

    bench.scan().await.unwrap();
    assert_eq!(bench.image_bytes(), image.len() as u64);
}

/// Tracks of one directory are extracted at once, and each asks for its cover:
/// the ones that find it on its way wait for it rather than fetch it again.
#[tokio::test(flavor = "multi_thread")]
async fn tracks_extracted_at_once_fetch_their_cover_once() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    let image = b"a cover".to_vec();
    for n in 1..=8u8 {
        bench.put(&format!("Music/Album/{n}.wav"), album_wav(n, "Album"), 1);
    }
    bench.put("Music/Album/cover.jpg", image.clone(), 5);
    bench.state.slow_images.store(true, Ordering::Release);

    bench.scan().await.unwrap();
    assert_eq!(bench.image_bytes(), image.len() as u64);
}

/// An album left without a picture while the listing stood still (an undone
/// enrichment clears it this way) takes the sidecar back, for one read: the
/// stamp says the file did not move, not that the album still shows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cover_the_album_lost_comes_back_for_one_read() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    let image = b"a cover".to_vec();
    bench.put("Music/Album/1.wav", album_wav(1, "Album"), 1);
    bench.put("Music/Album/cover.jpg", image.clone(), 5);
    bench.scan().await.unwrap();
    assert_eq!(bench.image_bytes(), image.len() as u64);

    sqlx::query("UPDATE album SET artwork_id = NULL, artwork_source = NULL")
        .execute(&bench.pool)
        .await
        .unwrap();

    bench.scan().await.unwrap();
    assert_eq!(
        bench.cover("Album").await,
        (blake3_of(&image), Some("folder".to_string()))
    );
    assert_eq!(bench.image_bytes(), 2 * image.len() as u64);

    bench.scan().await.unwrap();
    assert_eq!(bench.image_bytes(), 2 * image.len() as u64);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_cover_follows_and_a_deleted_one_changes_nothing() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/Album/1.wav", album_wav(1, "Album"), 1);
    bench.put("Music/Album/cover.jpg", b"first".to_vec(), 5);
    bench.scan().await.unwrap();

    let second = b"the second".to_vec();
    bench.put("Music/Album/cover.jpg", second.clone(), 6);
    bench.scan().await.unwrap();
    assert_eq!(bench.cover("Album").await.0, blake3_of(&second));

    bench
        .state
        .files
        .lock()
        .unwrap()
        .remove("Music/Album/cover.jpg");
    let before = bench.image_bytes();
    bench.scan().await.unwrap();
    assert_eq!(bench.cover("Album").await.0, blake3_of(&second));
    assert_eq!(bench.image_bytes(), before);
}

/// A date that moved over the same bytes costs one read, and then none.
#[tokio::test(flavor = "multi_thread")]
async fn a_cover_touched_on_the_share_is_read_once_and_changes_nothing() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    let image = b"a cover".to_vec();
    bench.put("Music/Album/1.wav", album_wav(1, "Album"), 1);
    bench.put("Music/Album/cover.jpg", image.clone(), 5);
    bench.scan().await.unwrap();

    bench.put("Music/Album/cover.jpg", image.clone(), 6);
    bench.scan().await.unwrap();
    assert_eq!(bench.image_bytes(), 2 * image.len() as u64);

    bench.scan().await.unwrap();
    assert_eq!(bench.image_bytes(), 2 * image.len() as u64);
}

/// A cover the user chose outranks a sidecar, and is not worth a download to
/// find that out.
#[tokio::test(flavor = "multi_thread")]
async fn a_cover_set_by_hand_is_kept_and_no_image_is_read() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/Album/1.wav", album_wav(1, "Album"), 1);
    bench.scan().await.unwrap();
    sqlx::query(
        "INSERT INTO artwork (id, hash, format, source, created_at)
         VALUES (900, 'chosen', 'jpg', 'manual', 0)",
    )
    .execute(&bench.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE album SET artwork_id = 900, artwork_source = 'manual'")
        .execute(&bench.pool)
        .await
        .unwrap();

    bench.put("Music/Album/cover.jpg", b"a cover".to_vec(), 5);
    bench.scan().await.unwrap();
    assert_eq!(
        bench.cover("Album").await,
        (Some("chosen".to_string()), Some("manual".to_string()))
    );
    assert_eq!(bench.image_bytes(), 0);
}

/// A share that stops answering is not a change: nothing is remembered of the
/// failed attempt, so the cover arrives once it answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_scan_that_cannot_list_changes_no_cover_and_a_later_one_takes_it() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/Album/1.wav", album_wav(1, "Album"), 1);
    bench.scan().await.unwrap();

    let image = b"a cover".to_vec();
    bench.put("Music/Album/cover.jpg", image.clone(), 5);
    bench.state.down.store(true, Ordering::Release);
    assert!(bench.scan().await.is_err());
    assert_eq!(bench.cover("Album").await, (None, None));
    assert_eq!(bench.image_bytes(), 0);

    bench.state.down.store(false, Ordering::Release);
    source(UUID).unwrap().set_state(SourceState::Online, None);
    bench.scan().await.unwrap();
    assert_eq!(bench.cover("Album").await.0, blake3_of(&image));
}

/// The first directory decides, read or not: falling back on the next one would
/// make the picture depend on what this walk could read.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_directory_the_walk_could_not_read_leaves_the_album_alone() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/Album/CD1/1.wav", album_wav(1, "Album"), 1);
    bench.put("Music/Album/CD2/2.wav", album_wav(2, "Album"), 1);
    bench.scan().await.unwrap();

    *bench.state.refused_dir.lock().unwrap() = Some("Music/Album/CD1".to_string());
    bench.put("Music/Album/CD2/cover.jpg", b"the second disc".to_vec(), 5);
    bench.scan().await.unwrap();
    assert_eq!(bench.cover("Album").await, (None, None));
    assert_eq!(bench.image_bytes(), 0);

    // Readable again, it has no cover of its own, and a missing sidecar in the
    // first directory is not a reason to look at the second either.
    *bench.state.refused_dir.lock().unwrap() = None;
    bench.scan().await.unwrap();
    assert_eq!(bench.cover("Album").await, (None, None));

    let first = b"the first disc".to_vec();
    bench.put("Music/Album/CD1/cover.jpg", first.clone(), 5);
    bench.scan().await.unwrap();
    assert_eq!(bench.cover("Album").await.0, blake3_of(&first));
}

/// A deep scan is the way to notice a change that kept the file's size and date.
#[tokio::test(flavor = "multi_thread")]
async fn a_deep_scan_reads_a_cover_whose_listing_did_not_move() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/Album/1.wav", album_wav(1, "Album"), 1);
    bench.put("Music/Album/cover.jpg", b"same size 1".to_vec(), 5);
    bench.scan().await.unwrap();

    let image = b"same size 2".to_vec();
    bench.put("Music/Album/cover.jpg", image.clone(), 5);
    bench.scan().await.unwrap();
    assert_ne!(
        bench.cover("Album").await.0,
        blake3_of(&image),
        "a normal rescan goes by the listing"
    );

    bench.deep_scan().await.unwrap();
    assert_eq!(bench.cover("Album").await.0, blake3_of(&image));
}

/// Oversized, it is left out before anything is asked of the share, on every
/// scan: a limit is not a failure to try again.
#[tokio::test(flavor = "multi_thread")]
async fn a_cover_too_large_to_read_is_never_read() {
    let _turn = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/Album/1.wav", album_wav(1, "Album"), 1);
    bench.put("Music/Album/cover.jpg", vec![1; 32 * 1024 * 1024 + 1], 5);
    bench.scan().await.unwrap();
    bench.scan().await.unwrap();
    assert_eq!(bench.cover("Album").await, (None, None));
    assert_eq!(bench.image_bytes(), 0);
}

#[test]
fn a_track_on_a_share_is_never_written() {
    assert!(refuse_if_network("wfnet://abc/a.flac").is_err());
    assert!(refuse_if_network("/music/a.flac").is_ok());
}

/// A music video: an ISO-BMFF file whose track is a moving picture, with the
/// boxes `scanner::clips::has_video_track` walks and nothing more.
fn video_mp4() -> Vec<u8> {
    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }
    let mut hdlr = vec![0u8; 8];
    hdlr.extend_from_slice(b"vide");
    hdlr.extend_from_slice(&[0u8; 12]);
    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend(boxed(b"avc1", &[0u8; 16]));
    let minf = boxed(b"minf", &boxed(b"stbl", &boxed(b"stsd", &stsd)));
    let mut mdia = boxed(b"hdlr", &hdlr);
    mdia.extend(minf);
    let trak = boxed(b"trak", &boxed(b"mdia", &mdia));
    let mut out = boxed(b"ftyp", b"isom\0\0\0\0isommp42");
    out.extend(boxed(b"moov", &trak));
    out
}

const WEBM: &[u8] = &[0x1a, 0x45, 0xdf, 0xa3, 0, 0, 0, 0];

/// What `get_track_clip` asks of the share: the clip of `locator`, on the
/// source the registry holds now, with its grant.
async fn share_clip(
    locator: &str,
) -> Option<(String, waveflow_core::scanner::clips::ClipOrigin, String)> {
    let locator = locator.to_string();
    let source = source(UUID)?;
    tokio::task::spawn_blocking(move || clip::find_clip(source, &locator))
        .await
        .unwrap()
        .map(|found| (found.locator, found.origin, found.grant))
}

/// #1133: a track on a share is offered the clip beside it or in its `Clips`
/// folder, read on the share by the local rule, and only that clip becomes
/// servable, under the grant its lookup made.
#[tokio::test(flavor = "multi_thread")]
async fn a_track_on_a_share_finds_its_clip_there() {
    use waveflow_core::scanner::clips::ClipOrigin;
    let _serial = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/A/Song.flac", wav(1), 1);
    bench.put("Music/A/Other.flac", wav(2), 1);
    let song = "wfnet://11111111-aaaa/Music/A/Song.flac";
    assert_eq!(share_clip(song).await, None);

    // Of two `Clips` folders a case-sensitive share can hold, the one that
    // has the clip, whichever lists first.
    // `Clips` is tried first and lacks it here.
    bench.put("Music/A/Clips/other.mp4", video_mp4(), 1);
    bench.put("Music/A/clips/song.mp4", video_mp4(), 1);
    let in_clips = "wfnet://11111111-aaaa/Music/A/clips/song.mp4";
    let (found, origin, grant) = share_clip(song).await.unwrap();
    assert_eq!((found.as_str(), origin), (in_clips, ClipOrigin::ClipsDir));
    assert!(clip::allowed_source(&grant, in_clips).is_some());
    // A grant serves its own locator and no other.
    assert!(clip::allowed_source(&grant, "wfnet://11111111-aaaa/Music/A/Other.flac").is_none());
    assert!(clip::allowed_source("made-up", in_clips).is_none());

    // Beside the track, the one spelt like it first.
    bench.put("Music/A/song.WEBM", WEBM.to_vec(), 1);
    bench.put("Music/A/Song.webm", WEBM.to_vec(), 1);
    let beside = "wfnet://11111111-aaaa/Music/A/Song.webm";
    let (found, origin, old) = share_clip(song).await.unwrap();
    assert_eq!((found.as_str(), origin), (beside, ClipOrigin::Sibling));

    // Sources loaded again (a profile switch) with one of the same uuid: the
    // address handed out before is refused, and stays refused once the new
    // source's own lookup finds the same clip, under a grant of its own.
    let found_on = clip::allowed_source(&old, beside).unwrap();
    let again = Bench::new().await;
    again.put("Music/A/Song.flac", wav(1), 1);
    again.put("Music/A/Song.webm", WEBM.to_vec(), 1);
    assert!(clip::allowed_source(&old, beside).is_none());
    assert!(!clip::is_current(&found_on));
    let (found, _, new) = share_clip(song).await.unwrap();
    assert_eq!(found, beside);
    assert!(clip::allowed_source(&new, beside).is_some());
    assert!(clip::allowed_source(&old, beside).is_none());
    drop(bench);
}

/// #1143: a profile switch takes the shares of the profile left out in the
/// swap itself, and only the new profile's own reload fills the registry
/// again; not a reload read for the profile left that lands after the swap,
/// and not one that fails. The next profile is an imported copy: a source of
/// the same uuid, on another share.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_switch_leaves_nothing_of_the_last_profiles_shares() {
    let _serial = SERIAL.lock().await;
    let bench = Bench::new().await;
    add_source_row(&bench.pool, "Old NAS", "https://old.invalid/dav").await;
    bench.put("Music/A/Song.flac", wav(1), 1);
    bench.put("Music/A/Song.webm", WEBM.to_vec(), 1);
    let song = "wfnet://11111111-aaaa/Music/A/Song.flac";
    let (beside, _, grant) = share_clip(song).await.unwrap();
    let left = source(UUID).unwrap();

    let next = profile_db(&bench.dir.path().join("next.db")).await;
    add_source_row(&next, "New NAS", "https://new.invalid/dav").await;
    let next_cache = bench.dir.path().join("next-cache");

    // The swap: nothing of the profile left resolves any more.
    profile_changed(Some(PROFILE + 1));
    assert!(source(UUID).is_none());
    assert!(!has_sources());
    assert!(cache_config().is_none());
    assert!(is_blocked(song), "a share with no source reads as down");
    assert!(clip::allowed_source(&grant, &beside).is_none());
    assert!(!clip::is_current(&left));

    // A reload read for the profile left, landing after the swap.
    reload(&bench.pool, bench.dir.path().join("cache"), PROFILE)
        .await
        .unwrap();
    assert!(
        source(UUID).is_none(),
        "the profile left's rows were installed"
    );

    // The new profile's reload fails: still nothing.
    let closed = profile_db(&bench.dir.path().join("closed.db")).await;
    closed.close().await;
    assert!(reload(&closed, next_cache.clone(), PROFILE + 1)
        .await
        .is_err());
    assert!(source(UUID).is_none());
    assert!(cache_config().is_none());

    // Its own reload: its share, under the same uuid, and no grant of before.
    reload(&next, next_cache.clone(), PROFILE + 1)
        .await
        .unwrap();
    let now = source(UUID).unwrap();
    assert_eq!(now.name, "New NAS");
    assert!(!Arc::ptr_eq(&now, &left));
    assert_eq!(cache_config().map(|(dir, _)| dir), Some(next_cache.clone()));
    assert!(clip::allowed_source(&grant, &beside).is_none());

    // A read opened on the profile left, its stat answered before the
    // switch, publishes nothing into the next profile's cache, whose copies
    // are named by the same locators, and reads none of them.
    std::fs::create_dir_all(&next_cache).unwrap();
    let copy = next_cache.join(cache::entry_name(song).unwrap());
    std::fs::write(&copy, b"next").unwrap();
    assert!(cache::slot_for(&left, song).is_none());
    assert!(cache::slot_for(&now, song).is_some());
    // A writer is refused over a copy already there: none, so that the
    // refusal below is the source's.
    std::fs::remove_file(&copy).unwrap();
    assert!(cache::writer(&left, song, 4, 1).is_none());
    assert!(cache::writer(&now, song, 4, 1).is_some());

    // No profile at all: nothing again, and a late reload installs nothing.
    profile_changed(None);
    assert!(!has_sources());
    reload(&next, bench.dir.path().join("late"), PROFILE + 1)
        .await
        .unwrap();
    assert!(!has_sources());
}

/// #1143: a reload of the profile left, started while that profile is still
/// the active one and whose reads are still waiting when the switch comes,
/// installs nothing once they come back. The profile left's database is
/// locked before the reload starts and released only once the next
/// profile's sources are in; the reload is polled once before the switch, so
/// whatever it does before its first read runs under the profile left.
#[tokio::test(flavor = "multi_thread")]
async fn a_reload_held_across_a_profile_switch_installs_nothing() {
    let _serial = SERIAL.lock().await;
    let bench = Bench::new().await;
    // A rollback journal, where an exclusive lock holds readers back.
    let left = profile_db_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(bench.dir.path().join("left.db"))
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete),
    )
    .await;
    add_source_row(&left, "Old NAS", "https://old.invalid/dav").await;
    let next = profile_db(&bench.dir.path().join("next.db")).await;
    add_source_row(&next, "New NAS", "https://new.invalid/dav").await;

    let mut lock = left.acquire().await.unwrap();
    sqlx::query("BEGIN EXCLUSIVE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let mut held = std::pin::pin!(reload(&left, bench.dir.path().join("cache"), PROFILE));
    let first = std::future::poll_fn(|cx| {
        std::task::Poll::Ready(std::future::Future::poll(held.as_mut(), cx))
    })
    .await;
    assert!(first.is_pending(), "the reload read through the lock");

    profile_changed(Some(PROFILE + 1));
    reload(&next, bench.dir.path().join("next-cache"), PROFILE + 1)
        .await
        .unwrap();
    let installed = source(UUID).unwrap();
    assert_eq!(installed.name, "New NAS");

    sqlx::query("COMMIT").execute(&mut *lock).await.unwrap();
    drop(lock);
    held.await.unwrap();
    let after = source(UUID).unwrap();
    assert!(
        Arc::ptr_eq(&after, &installed),
        "the held reload replaced the next profile's sources"
    );
}

/// #1143, the other way round: a walk or a clip lookup holding the database
/// of the profile left, still running once the next profile's sources are
/// in, resolves none of them, even under the same uuid; what it listed would
/// be written into the profile left.
#[tokio::test(flavor = "multi_thread")]
async fn a_lease_of_the_profile_left_reaches_no_share_of_the_next() {
    let _serial = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/A/Song.flac", wav(1), 1);
    assert_eq!(bench.scan().await.unwrap().added, 1);
    assert!(source_for(&bench.pool, UUID).is_some());

    let next = profile_db(&bench.dir.path().join("next.db")).await;
    add_source_row(&next, "New NAS", "https://new.invalid/dav").await;
    profile_changed(Some(PROFILE + 1));
    reload(&next, bench.dir.path().join("next-cache"), PROFILE + 1)
        .await
        .unwrap();
    assert_eq!(
        source_for(&next, UUID).map(|s| s.name.clone()),
        Some("New NAS".to_string())
    );
    assert!(source_for(&bench.pool, UUID).is_none());

    // Refused before any request is made: a request to the next profile's
    // share would fail as unreachable instead.
    let db = db_of(&bench.pool);
    let walked = tokio::task::spawn_blocking(move || {
        super::scan::walk(LIBRARY_ROOT, &db, |_, _| {}, || false).map(|_| ())
    })
    .await
    .unwrap();
    assert!(
        matches!(&walked, Err(NetError::Protocol(m)) if m.contains("not available")),
        "{walked:?}"
    );
    // And the profile left's scan keeps its tracks.
    assert!(bench.scan().await.is_err());
    assert_eq!(
        bench.available().await,
        vec!["wfnet://11111111-aaaa/Music/A/Song.flac"]
    );
}

/// What is named like a video is read before it is offered: an audio `.mp4`
/// or a `.webm` that is no WebM is not a clip, and a share that does not
/// answer offers none.
#[tokio::test(flavor = "multi_thread")]
async fn a_clip_on_a_share_is_checked_and_a_share_down_offers_none() {
    let _serial = SERIAL.lock().await;
    let bench = Bench::new().await;
    bench.put("Music/Song.flac", wav(1), 1);
    bench.put("Music/Song.mp4", wav(2), 1);
    bench.put("Music/Song.webm", b"not a video".to_vec(), 1);
    let song = "wfnet://11111111-aaaa/Music/Song.flac";
    assert_eq!(share_clip(song).await, None);

    bench.put("Music/Clips/Song.mp4", video_mp4(), 1);
    assert!(share_clip(song).await.is_some());
    bench.state.down.store(true, Ordering::Release);
    assert_eq!(share_clip(song).await, None);
}
