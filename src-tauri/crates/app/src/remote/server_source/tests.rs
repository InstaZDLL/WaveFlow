//! Where a library track plays from, by its link's preference.
//!
//! The registry of tickets is process-wide and the tests run in parallel, so
//! each test plays its own server track under its own profile id: none can
//! find a ticket, or a failed mint, another one left.

use std::cell::Cell;
use std::io::Write;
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
    // Bound to a WaveFlow server: without one, no ticket is asked for.
    sqlx::query(
        "INSERT INTO remote_binding
            (id, server_url, flavour, account_id, device_id, cursor, created_at, updated_at)
         VALUES (1, 'https://music.test', 'waveflow', 'account', 'device', 0, 0, 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

/// Leave a ticket for `profile_id`'s server, and note it as out of reach: for
/// a test outside this module that looks at what a sign-in forgets.
pub(crate) fn remember(profile_id: i64) {
    let mut registry = registry();
    registry.routes.insert(
        format!("ticket-of-{profile_id}"),
        Route {
            url: URL.into(),
            minted: Instant::now(),
            profile_id,
            file: LibraryFile {
                path: PathBuf::new(),
                proved_at: None,
            },
            preference: TranscodePreference::OFF,
            cache: None,
        },
    );
    registry.unreachable.insert(profile_id, Instant::now());
}

/// Whether what [`remember`] left is still there: the ticket, and the server
/// out of reach.
pub(crate) fn remembered(profile_id: i64) -> (bool, bool) {
    let registry = registry();
    (
        registry
            .routes
            .values()
            .any(|route| route.profile_id == profile_id),
        registry.is_unreachable(profile_id, Instant::now()),
    )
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
         VALUES (?, 'Song', 1, ?, 1)",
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
    F: Future<Output = Option<Minted>>,
{
    match resolve(pool, profile_id, track_id, file_path).await {
        Resolution::Ready(path) => path,
        Resolution::Pending(pending) => pending.mint(mint).await,
    }
}

/// Serializes the tests that read the fetch's process-wide state (its
/// generation, the active profile) with every switch of profile another test
/// makes ([`super::profile_changed`] takes it too).
pub(super) fn fetch_state_guard() -> std::sync::MutexGuard<'static, ()> {
    static GATE: Mutex<()> = Mutex::new(());
    GATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// For a test that opens a locator: no switch of profile told, so that
/// [`open`] does not take another test's active profile for a switch.
fn no_profile_told() -> std::sync::MutexGuard<'static, ()> {
    let serial = fetch_state_guard();
    ACTIVE_PROFILE.store(NOT_TOLD, Ordering::Release);
    serial
}

/// The library file at `path`, its bytes proved the server's after any
/// write a test makes.
fn local(path: impl Into<PathBuf>) -> LibraryFile {
    LibraryFile {
        path: path.into(),
        proved_at: Some(i64::MAX),
    }
}

/// The account `profile_id` is under now.
fn account_of(profile_id: i64) -> Account {
    registry().account(profile_id)
}

/// A ticket for `url`, its bytes kept nowhere.
fn minted(url: &str) -> Minted {
    Minted {
        url: url.to_owned(),
        cache: None,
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
        answer.map(minted)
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

    let expected = locator(9101, 0, "sf-present").unwrap();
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
    assert!(
        matches!(
            resolve_next(&pool, 9106, 1, &path).await,
            Resolution::Ready(p) if p.as_path() == std::path::Path::new(&path)
        ),
        "and offered for a transition from its file"
    );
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
        Some(minted(URL))
    })
    .await;

    assert_eq!(played, PathBuf::from(&path));
}

/// A load streams under a ticket in hand; a transition, which the decoder
/// opens with a second of audio queued, waits for the whole copy on disk.
#[tokio::test]
async fn the_next_track_waits_for_its_whole_copy() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    let cache_dir = tempfile::tempdir().unwrap();
    linked(&pool, &path, "sf-next", "confirmed", "server_first").await;

    let Resolution::Pending(pending) = resolve_next(&pool, 9108, 1, &path).await else {
        panic!("a ticket is still to mint");
    };
    let expected = PathBuf::from(locator(9108, 0, "sf-next").unwrap());
    let target = CacheTarget::new(cache_dir.path().to_path_buf(), "sf-next.flac".into());
    let cache = target.clone();
    assert_eq!(
        pending
            .mint(|_| async move {
                Some(Minted {
                    url: URL.to_owned(),
                    cache: Some(cache),
                })
            })
            .await,
        expected
    );
    assert!(matches!(
        resolve(&pool, 9108, 1, &path).await,
        Resolution::Ready(p) if p == expected
    ));
    let Resolution::Pending(pending) = resolve_next(&pool, 9108, 1, &path).await else {
        panic!("not offered for a transition before its copy is whole");
    };
    // The ticket in hand is used again by the fetch: no second request.
    let mints = Cell::new(0);
    let again = pending
        .mint(|_| async {
            mints.set(1);
            None
        })
        .await;
    assert_eq!(again, expected);
    assert_eq!(mints.get(), 0);

    // Offered as the copy itself: the decoder opens a file, never the
    // network, even if the copy were gone by then.
    let copy = target.dir.join(&target.name);
    std::fs::write(&copy, b"audio").unwrap();
    assert!(matches!(
        resolve_next(&pool, 9108, 1, &path).await,
        Resolution::Ready(p) if p == copy
    ));
    // A load still goes by the locator, which a rebuild reopens.
    assert!(matches!(
        resolve(&pool, 9108, 1, &path).await,
        Resolution::Ready(p) if p == expected
    ));
}

/// A mint that fails while another ask for the same track got its ticket
/// (a step and the next track's fetch) leaves that ticket in place: the
/// locator handed out with it must still open, and the server answered.
#[tokio::test]
async fn a_failed_mint_keeps_the_ticket_another_ask_got_meanwhile() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "sf-race", "confirmed", "server_first").await;
    let expected = locator(9117, 0, "sf-race").unwrap();
    let Resolution::Pending(pending) = resolve(&pool, 9117, 1, &path).await else {
        panic!("a ticket is still to mint");
    };

    let played = pending
        .mint(|_| async {
            keep(
                &mut registry(),
                expected.clone(),
                minted(URL),
                9117,
                local(&path),
                TranscodePreference::OFF,
            );
            None
        })
        .await;

    assert_eq!(played, PathBuf::from(&expected));
    assert!(registry().routes.contains_key(&expected));
    assert!(!registry().is_unreachable(9117, Instant::now()));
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
        locator(3, 0, "abc-123").as_deref(),
        Some("wfnet://waveflow-server/3/0/abc-123")
    );
    assert_eq!(locator(3, 0, ".."), None);
    assert_eq!(locator(3, 0, "a\\b"), None);
}

#[test]
fn the_opener_refuses_a_locator_it_minted_nothing_for() {
    let err = open("wfnet://waveflow-server/9110/never-minted")
        .err()
        .unwrap();
    assert!(err.contains("no stream ticket"), "{err}");
}

/// A stream that does not open — the server went away since the ticket, at
/// a load or at an output rebuild's re-open — opens the file, and the
/// profile's files play for the next minute. Plain tests: the opener blocks.
#[test]
fn a_stream_that_does_not_open_plays_the_file() {
    let (_dir, path) = present_file();
    let locator = locator(9111, 0, "sf-gone").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        minted("http://127.0.0.1:9/api/v2/stream/ticket"),
        9111,
        local(&path),
        TranscodePreference::OFF,
    );

    // Asked on this thread, whatever another test sets the switch to.
    let _online = crate::offline::scoped_to_this_thread(false);
    let _serial = no_profile_told();
    let mut opened = open(&locator).expect("the file opens instead");
    let mut read = Vec::new();
    opened.read_to_end(&mut read).unwrap();
    assert_eq!(read, b"audio");
    assert!(registry().is_unreachable(9111, Instant::now()));
    // The ticket that did not open is not kept for its half hour.
    assert!(!registry().routes.contains_key(&locator));
}

/// A whole copy opens without asking the server: what the decoder opens for
/// a transition, with a second of audio queued.
#[test]
fn a_whole_copy_opens_without_the_network() {
    let (_dir, path) = present_file();
    let cache_dir = tempfile::tempdir().unwrap();
    std::fs::write(cache_dir.path().join("copy.flac"), b"copied").unwrap();
    let locator = locator(9112, 0, "sf-copied").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        Minted {
            url: "http://127.0.0.1:9/api/v2/stream/ticket".into(),
            cache: Some(CacheTarget::new(
                cache_dir.path().to_path_buf(),
                "copy.flac".into(),
            )),
        },
        9112,
        local(&path),
        TranscodePreference::OFF,
    );

    let _serial = no_profile_told();
    let mut opened = open(&locator).unwrap();
    let mut read = Vec::new();
    opened.read_to_end(&mut read).unwrap();
    assert_eq!(read, b"copied");
    assert!(!registry().is_unreachable(9112, Instant::now()));
}

/// The bytes of a track, as a file and a server would hold them.
fn track_bytes() -> Vec<u8> {
    (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect()
}

fn file_holding(bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.flac");
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

/// A server stream that stops answering once it has handed `fails_at` bytes.
struct Breaks {
    data: Vec<u8>,
    len: u64,
    pos: u64,
    fails_at: u64,
}

impl Read for Breaks {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.fails_at {
            return Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset"));
        }
        let end = (self.pos + buf.len() as u64)
            .min(self.fails_at)
            .min(self.data.len() as u64);
        let n = (end - self.pos) as usize;
        buf[..n].copy_from_slice(&self.data[self.pos as usize..end as usize]);
        self.pos = end;
        Ok(n)
    }
}

impl Seek for Breaks {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if self.pos >= self.fails_at {
            return Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset"));
        }
        let SeekFrom::Start(at) = to else {
            unreachable!("the tests seek from the start");
        };
        self.pos = at;
        Ok(at)
    }
}

impl MediaSource for Breaks {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

fn read_all(source: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match source.read(&mut buf)? {
            0 => return Ok(out),
            n => out.extend_from_slice(&buf[..n]),
        }
    }
}

/// A stream that opens, plays, then fails carries on in the file at the
/// byte it had reached: what the decoder reads is the track, whole, with no
/// byte skipped or read twice.
#[test]
fn a_stream_that_fails_while_playing_carries_on_in_the_file_where_it_was() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let stream = Breaks {
        data: bytes.clone(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: 30_001,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, Some(local(path)), declared, 9113, account_of(9113));

    let read = read_all(&mut source).unwrap();

    assert!(source.in_file());
    assert_eq!(read.len(), bytes.len());
    assert!(read == bytes, "the file takes over at the byte reached");
    assert!(registry().is_unreachable(9113, Instant::now()));
}

/// A seek the stream can no longer make lands in the file, at the place
/// asked for.
#[test]
fn a_seek_after_the_stream_failed_lands_in_the_file() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let stream = Breaks {
        data: bytes.clone(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: 10_000,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, Some(local(path)), declared, 9114, account_of(9114));
    let mut head = vec![0u8; 10_000];
    source.read_exact(&mut head).unwrap();
    assert!(!source.in_file());

    assert_eq!(source.seek(SeekFrom::Start(60_000)).unwrap(), 60_000);
    let mut part = vec![0u8; 100];
    source.read_exact(&mut part).unwrap();

    assert!(source.in_file());
    assert_eq!(part, bytes[60_000..60_100]);
}

/// A transcoded stream holds other bytes than the file: its failure is the
/// track's failed read, never a switch to bytes from another codec; the
/// server is still taken as out of reach for the next loads.
#[test]
fn a_transcoded_stream_is_not_handed_to_the_file() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let stream = Breaks {
        data: bytes[..40_000].to_vec(),
        len: 40_000,
        pos: 0,
        fails_at: 20_000,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, Some(local(path)), declared, 9116, account_of(9116));

    assert!(read_all(&mut source).is_err());
    assert!(!source.in_file());
    assert!(registry().is_unreachable(9116, Instant::now()));
}

/// A stream that declared its length but takes no ranges: it cannot seek,
/// yet its length is known, and a failure carries on in the file.
struct NoRanges(Breaks);

impl Read for NoRanges {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for NoRanges {
    fn seek(&mut self, _to: SeekFrom) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

impl MediaSource for NoRanges {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// A response with a length and no ranges: the file is checked against the
/// length it declared, and takes over; the stream still says it cannot seek.
#[test]
fn a_stream_without_ranges_carries_on_in_the_file_by_its_declared_length() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let stream = NoRanges(Breaks {
        data: bytes.clone(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: 30_001,
    });
    let declared = Some(bytes.len() as u64);
    let mut source = Fallback::new(stream, Some(local(path)), declared, 9129, account_of(9129));
    assert!(!source.is_seekable());

    let read = read_all(&mut source).unwrap();

    assert!(source.in_file());
    assert!(read == bytes);
}

/// A transcode as long as the file by chance is still not the file's bytes:
/// only a stream of the original is carried on in it.
#[test]
fn a_transcode_as_long_as_the_file_is_not_handed_to_it() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let stream = Breaks {
        data: bytes.iter().map(|b| b ^ 0x5a).collect(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: 20_000,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, None, declared, 9118, account_of(9118));

    assert!(read_all(&mut source).is_err());
    assert!(!source.in_file());
}

/// A file the link proved, then written again (replaced by another of the
/// same length): the stream is not carried on in it, whose bytes may no
/// longer be the server's.
#[test]
fn a_file_written_since_its_proof_is_not_handed_the_stream() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let stream = Breaks {
        data: bytes.clone(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: 20_000,
    };
    let proved_before_the_write = LibraryFile {
        path,
        proved_at: Some(0),
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(
        stream,
        Some(proved_before_the_write),
        declared,
        9120,
        account_of(9120),
    );

    assert!(read_all(&mut source).is_err());
    assert!(!source.in_file());
}

/// A link made by MusicBrainz identifier proves no bytes: no carrying on.
#[test]
fn a_link_that_proves_no_bytes_is_not_handed_the_stream() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let stream = Breaks {
        data: bytes.clone(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: 20_000,
    };
    let unproved = LibraryFile {
        path,
        proved_at: None,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, Some(unproved), declared, 9121, account_of(9121));

    assert!(read_all(&mut source).is_err());
    assert!(!source.in_file());
}

/// A short stereo WAV the decoder's own open reads.
fn write_wav(path: &std::path::Path) {
    let (rate, frames, channels) = (44_100_u32, 4_410_u32, 2_u16);
    let data_len = frames * u32::from(channels) * 2;
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * u32::from(channels) * 2).to_le_bytes());
    bytes.extend((channels * 2).to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    bytes.resize(bytes.len() + data_len as usize, 0);
    std::fs::write(path, bytes).unwrap();
}

/// What the decoder opens for `path`, a load or a next track: the stream,
/// or the library file a server-first path stands for when it does not open.
fn decoder_opens(path: &std::path::Path) -> Result<Option<PathBuf>, String> {
    // The opener the app installs at start, so that a locator reaches
    // [`open`] as it does in playback.
    waveflow_core::playback::stream::set_network_opener(Box::new(crate::netlib::media::open));
    crate::audio::decoder::open_or_its_file(path, |path| {
        waveflow_core::playback::stream::ActiveStream::open(
            path,
            1,
            100,
            "library".into(),
            None,
            crate::audio::replay_gain::TrackGain::default(),
            0,
            false,
        )
    })
    .map(|stream| stream.source_path)
}

/// A library track's WAV, linked `server_first` to `remote_id`.
async fn linked_wav(pool: &SqlitePool, remote_id: &str) -> (tempfile::TempDir, PathBuf, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.wav");
    write_wav(&path);
    let text = path.to_string_lossy().into_owned();
    linked(pool, &text, remote_id, "confirmed", "server_first").await;
    (dir, path, text)
}

/// An output rebuild opens the load again by its locator after the ticket
/// went (evicted by newer ones, or dropped by a mint that failed): the
/// library file plays, never `Idle`.
#[tokio::test]
async fn a_rebuild_after_the_ticket_went_plays_the_file() {
    let pool = pool().await;
    let (_dir, file, text) = linked_wav(&pool, "sf-evicted").await;
    let handed = play_path(&pool, 9122, 1, &text, |_| async {
        Some(minted("http://127.0.0.1:9/api/v2/stream/ticket"))
    })
    .await;
    assert!(network_locator::is_locator_path(&handed));

    // The ticket evicted, as `MAX_ROUTES` newer ones would.
    registry().routes.remove(handed.to_str().unwrap());

    assert_eq!(decoder_opens(&handed).unwrap(), Some(file));
}

/// A stream that broke mid-track where it could not be carried on at the same
/// byte (a transcode): the decoder opens the library file anew and carries on
/// at the time it reached, and stops reading the server.
#[tokio::test]
async fn a_broken_transcode_carries_on_in_the_file_at_the_time_reached() {
    let pool = pool().await;
    let (_dir, file, text) = linked_wav(&pool, "sf-broken").await;
    let handed = play_path(&pool, 9128, 1, &text, |_| async {
        Some(minted(
            "http://127.0.0.1:9/api/v2/stream/ticket?transcode=opus",
        ))
    })
    .await;
    assert!(network_locator::is_locator_path(&handed));
    // The stream as the decoder held it: what it reads is the server's.
    let mut playing = waveflow_core::playback::stream::ActiveStream::open(
        &file,
        1,
        100,
        "library".into(),
        None,
        crate::audio::replay_gain::TrackGain::default(),
        0,
        false,
    )
    .unwrap();
    playing.source_path = Some(handed.clone());

    let (carried, landed) =
        crate::audio::decoder::library_file_in_place(&playing, 0, 50).expect("the file plays on");

    assert_eq!(carried.source_path, Some(file));
    assert_eq!(carried.track_id, 1);
    // In the packet that holds the place asked for: not the start of the
    // file, which a seek that did nothing would leave it at.
    assert!((1..=50).contains(&landed), "landed at {landed} ms");
    // A path that stands for nothing is left to the decoder's own retries.
    playing.source_path = Some(PathBuf::from(&text));
    assert!(crate::audio::decoder::library_file_in_place(&playing, 0, 50).is_none());
}

/// A transition took the next track's copy; the cache is cleared, then the
/// output rebuilds and opens that copy's path again: the library file plays.
#[tokio::test]
async fn a_rebuild_after_the_cache_was_cleared_plays_the_file() {
    let pool = pool().await;
    let (_dir, file, text) = linked_wav(&pool, "sf-cleared").await;
    let cache_dir = tempfile::tempdir().unwrap();
    let target = CacheTarget::new(cache_dir.path().to_path_buf(), "sf-cleared.wav".into());
    let Resolution::Pending(pending) = resolve_next(&pool, 9123, 1, &text).await else {
        panic!("a ticket is still to mint");
    };
    let cache = target.clone();
    pending
        .mint(|_| async move {
            Some(Minted {
                url: "http://127.0.0.1:9/api/v2/stream/ticket".into(),
                cache: Some(cache),
            })
        })
        .await;
    std::fs::copy(&file, target.dir.join(&target.name)).unwrap();
    let Resolution::Ready(copy) = resolve_next(&pool, 9123, 1, &text).await else {
        panic!("offered once its copy is whole");
    };
    assert_eq!(decoder_opens(&copy).unwrap(), Some(copy.clone()));

    std::fs::remove_file(&copy).unwrap();

    assert_eq!(decoder_opens(&copy).unwrap(), Some(file));
}

/// A copy that is whole but does not decode is removed, and the library file
/// plays instead; the next play does not find the copy again.
#[tokio::test]
async fn a_copy_that_does_not_decode_is_dropped_for_the_file() {
    let pool = pool().await;
    let (_dir, file, text) = linked_wav(&pool, "sf-corrupt").await;
    let cache_dir = tempfile::tempdir().unwrap();
    let copy = cache_dir.path().join("sf-corrupt.wav");
    std::fs::write(&copy, b"not audio at all").unwrap();
    let cache = CacheTarget::new(cache_dir.path().to_path_buf(), "sf-corrupt.wav".into());
    let handed = play_path(&pool, 9124, 1, &text, |_| async move {
        Some(Minted {
            url: "http://127.0.0.1:9/api/v2/stream/ticket".into(),
            cache: Some(cache),
        })
    })
    .await;

    let _serial = no_profile_told();
    assert_eq!(decoder_opens(&handed).unwrap(), Some(file));
    assert!(!copy.exists());
}

/// A ticket minted under another transcode than the one asked for now is not
/// used again: the load mints its own.
#[tokio::test]
async fn a_changed_transcode_mints_a_new_ticket() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "sf-pref", "confirmed", "server_first").await;
    let mints = Cell::new(0);
    play(&pool, 9125, &path, &mints, Some(URL)).await;
    play(&pool, 9125, &path, &mints, Some(URL)).await;
    assert_eq!(mints.get(), 1, "the same transcode uses its ticket again");

    sqlx::query(
        "INSERT INTO profile_setting (key, value, value_type, updated_at)
         VALUES ('remote.transcode.format', 'opus', 'string', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    play(&pool, 9125, &path, &mints, Some(URL)).await;

    assert_eq!(mints.get(), 2);
}

/// The server forgotten: a locator already handed to the decoder (an output
/// rebuild's) opens the library file, and the track plays its file from then
/// on, asking no ticket.
#[tokio::test]
async fn a_forgotten_server_is_asked_nothing_again() {
    let pool = pool().await;
    let (_dir, file, text) = linked_wav(&pool, "sf-forgotten").await;
    let handed = play_path(&pool, 9126, 1, &text, |_| async { Some(minted(URL)) }).await;
    assert!(network_locator::is_locator_path(&handed));

    sqlx::query("DELETE FROM remote_binding")
        .execute(&pool)
        .await
        .unwrap();
    account_left(9126);

    assert!(open(handed.to_str().unwrap()).is_err());
    assert_eq!(decoder_opens(&handed).unwrap(), Some(file.clone()));
    let mints = Cell::new(0);
    let played = play_path(&pool, 9126, 1, &text, |_| async {
        mints.set(mints.get() + 1);
        Some(minted(URL))
    })
    .await;
    assert_eq!(played, file);
    assert_eq!(mints.get(), 0);
}

/// A ticket minted while the account left is the account left's: not kept,
/// the file plays.
#[tokio::test]
async fn a_ticket_minted_as_the_account_left_is_not_kept() {
    let pool = pool().await;
    let (_dir, path) = present_file();
    linked(&pool, &path, "sf-switched", "confirmed", "server_first").await;

    let played = play_path(&pool, 9127, 1, &path, |_| async {
        account_left(9127);
        Some(minted(URL))
    })
    .await;

    assert_eq!(played, PathBuf::from(&path));
    assert!(!registry()
        .routes
        .contains_key(&locator(9127, 0, "sf-switched").unwrap()));
}

/// A queue with nothing next stops the copy on its way, unless a newer ask
/// overtook the one that found nothing: the newer one decides.
#[test]
fn a_copy_no_longer_wanted_stops() {
    let _serial = fetch_state_guard();
    let running = Arc::new(AtomicBool::new(false));
    *current_fetch().lock().unwrap() =
        Some(("running".into(), "copy".into(), Arc::clone(&running)));

    let overtaken = begin_fetch();
    let _latest = begin_fetch();
    no_fetch_wanted(overtaken);
    assert!(!running.load(Ordering::Acquire));

    let latest = begin_fetch();
    no_fetch_wanted(latest);
    assert!(running.load(Ordering::Acquire));
    *current_fetch().lock().unwrap() = None;
}

/// A server on this machine that answers one GET with `body`.
fn serve_once(body: Vec<u8>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => request.extend_from_slice(&buf[..n]),
            }
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n\
             Content-Type: audio/flac\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&body);
    });
    format!("http://{addr}/api/v2/stream/ticket")
}

/// The fetch keeps the whole stream in the cache, where the opener then
/// finds it; an ask overtaken by a newer one, still minting meanwhile,
/// starts nothing. One test: the asks are counted process-wide.
#[test]
fn a_fetch_keeps_the_whole_stream() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(b"audio");
    let cache_dir = tempfile::tempdir().unwrap();
    let locator = locator(9115, 0, "sf-fetch").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        Minted {
            url: serve_once(bytes.clone()),
            cache: Some(CacheTarget::new(
                cache_dir.path().to_path_buf(),
                "fetched.flac".into(),
            )),
        },
        9115,
        local(path),
        TranscodePreference::OFF,
    );

    let _serial = fetch_state_guard();
    ACTIVE_PROFILE.store(9115, Ordering::Release);
    let overtaken = begin_fetch();
    let latest = begin_fetch();
    assert!(!fetch(&locator, overtaken, |_| None));
    assert!(!cache_dir.path().join("fetched.flac").exists());

    // A switch to another profile: the ask begun before it starts nothing.
    ACTIVE_PROFILE.store(9119, Ordering::Release);
    assert!(!fetch(&locator, latest, |_| None));
    assert!(!cache_dir.path().join("fetched.flac").exists());

    ACTIVE_PROFILE.store(9115, Ordering::Release);
    assert!(fetch(&locator, latest, |_| None));
    assert!(std::fs::read(cache_dir.path().join("fetched.flac")).unwrap() == bytes);
    let mut opened = open(&locator).unwrap();
    assert!(read_all(&mut opened).unwrap() == bytes);
}

/// The user clears the stream cache while a ticket is still fresh: the next
/// fetch under that ticket still keeps its copy, rather than downloading it
/// for nothing for the half hour the ticket is reused.
#[test]
fn a_fetch_after_the_cache_was_cleared_keeps_its_copy() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(b"audio");
    let cache_dir = tempfile::tempdir().unwrap();
    let locator = locator(9130, 0, "sf-refill").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        Minted {
            url: serve_once(bytes.clone()),
            cache: Some(CacheTarget::new(
                cache_dir.path().to_path_buf(),
                "refill.flac".into(),
            )),
        },
        9130,
        local(path),
        TranscodePreference::OFF,
    );

    stream_cache::clear(cache_dir.path()).unwrap();

    let _serial = fetch_state_guard();
    ACTIVE_PROFILE.store(9130, Ordering::Release);
    let asked = begin_fetch();
    assert!(fetch(&locator, asked, |_| None));
    assert!(std::fs::read(cache_dir.path().join("refill.flac")).unwrap() == bytes);
}

/// The account a stream was opened under leaves while it plays (the server
/// forgotten, another account signed in): the stream reads no more from the
/// server and carries on in the file at the byte reached; the server that
/// left is not taken as out of reach.
#[test]
fn a_stream_whose_account_left_carries_on_in_the_file() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let stream = Breaks {
        data: bytes.clone(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: u64::MAX,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, Some(local(path)), declared, 9131, account_of(9131));
    let mut head = vec![0u8; 10_000];
    source.read_exact(&mut head).unwrap();
    assert!(!source.in_file());

    account_left(9131);
    let mut read = head;
    read.extend(read_all(&mut source).unwrap());

    assert!(source.in_file());
    assert!(read == bytes);
    assert!(!registry().is_unreachable(9131, Instant::now()));
}

/// An account that leaves takes its server's minute out of reach with it,
/// and a reader of that account that fails afterwards does not bring it back.
#[test]
fn an_account_that_leaves_takes_its_delay_with_it() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let before = account_epoch(9132);
    mark_unreachable(9132, before);
    assert!(registry().is_unreachable(9132, Instant::now()));

    account_left(9132);
    assert!(!registry().is_unreachable(9132, Instant::now()));
    mark_unreachable(9132, before);
    assert!(!registry().is_unreachable(9132, Instant::now()));
}

/// A stream offline mode refused (a seek or a read asked of the server
/// after the switch) says nothing of the server: the next load asks it.
#[test]
fn an_offline_refusal_does_not_take_the_server_for_out_of_reach() {
    let _offline = crate::offline::scoped_to_this_thread(true);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let stream = Breaks {
        data: bytes.clone(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: 10_000,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, Some(local(path)), declared, 9133, account_of(9133));

    assert!(read_all(&mut source).unwrap() == bytes);
    assert!(!registry().is_unreachable(9133, Instant::now()));
}

/// A copy that does not decode is the one removed, not the one a ticket
/// minted since (another transcode) has put in the route.
#[test]
fn only_the_copy_that_was_opened_is_removed() {
    let (_dir, path) = present_file();
    let cache_dir = tempfile::tempdir().unwrap();
    std::fs::write(cache_dir.path().join("opened.flac"), b"broken").unwrap();
    std::fs::write(cache_dir.path().join("other.flac"), b"other").unwrap();
    let locator = locator(9134, 0, "sf-two-copies").unwrap();
    let kept = |registry: &mut Registry, name: &str| {
        keep(
            registry,
            locator.clone(),
            Minted {
                url: "http://127.0.0.1:9/api/v2/stream/ticket".into(),
                cache: Some(CacheTarget::new(
                    cache_dir.path().to_path_buf(),
                    name.into(),
                )),
            },
            9134,
            local(&path),
            TranscodePreference::OFF,
        );
    };
    kept(&mut registry(), "opened.flac");
    stand_in(
        &mut registry(),
        PathBuf::from(&locator),
        Path::new(&path),
        9134,
    );
    {
        let _serial = no_profile_told();
        open(&locator).unwrap();
    }
    kept(&mut registry(), "other.flac");

    assert_eq!(open_failed(Path::new(&locator)), Some(PathBuf::from(&path)));
    assert!(!cache_dir.path().join("opened.flac").exists());
    assert!(cache_dir.path().join("other.flac").exists());
}

/// A fetch of the same track under another ticket fills another copy: the
/// one running stops, and this one starts.
#[test]
fn a_fetch_of_another_copy_of_the_track_stops_the_running_one() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(b"audio");
    let cache_dir = tempfile::tempdir().unwrap();
    let locator = locator(9135, 0, "sf-other-copy").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        Minted {
            url: serve_once(bytes.clone()),
            cache: Some(CacheTarget::new(
                cache_dir.path().to_path_buf(),
                "new.flac".into(),
            )),
        },
        9135,
        local(path),
        TranscodePreference::OFF,
    );

    let _serial = fetch_state_guard();
    ACTIVE_PROFILE.store(9135, Ordering::Release);
    let running = Arc::new(AtomicBool::new(false));
    *current_fetch().lock().unwrap() =
        Some((locator.clone(), "old.flac".into(), Arc::clone(&running)));
    let asked = begin_fetch();

    assert!(fetch(&locator, asked, |_| None));
    assert!(running.load(Ordering::Acquire));
    assert!(std::fs::read(cache_dir.path().join("new.flac")).unwrap() == bytes);
}

/// A load published after a switch of profile, of the profile left, does not
/// open that profile's server under the new one.
#[test]
fn a_locator_of_another_profile_does_not_open() {
    let locator = locator(9136, 0, "sf-other-profile").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        minted("http://127.0.0.1:9/api/v2/stream/ticket"),
        9136,
        local("/nowhere/song.flac"),
        TranscodePreference::OFF,
    );
    let _serial = fetch_state_guard();
    ACTIVE_PROFILE.store(9137, Ordering::Release);

    assert!(open(&locator).is_err());
    ACTIVE_PROFILE.store(NOT_TOLD, Ordering::Release);
}

/// A locator re-opened within the minute its server is out of reach (an
/// output rebuild after the stream broke) opens its file without asking.
#[test]
fn a_server_out_of_reach_is_not_asked_again_at_a_reopen() {
    let (_dir, path) = present_file();
    let locator = locator(9138, 0, "sf-reopen").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        minted(&serve_once(b"server".to_vec())),
        9138,
        local(&path),
        TranscodePreference::OFF,
    );
    mark_unreachable(9138, account_epoch(9138));

    let _serial = no_profile_told();
    let mut opened = open(&locator).unwrap();
    assert!(read_all(&mut opened).unwrap() == b"audio");
}

/// An open that fails before any copy is reached does not take the copy an
/// earlier open read for the one that failed.
#[test]
fn a_failed_open_does_not_remove_an_earlier_copy() {
    let (_dir, path) = present_file();
    let cache_dir = tempfile::tempdir().unwrap();
    std::fs::write(cache_dir.path().join("good.flac"), b"good").unwrap();
    let locator = locator(9139, 0, "sf-earlier").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        Minted {
            url: "http://127.0.0.1:9/api/v2/stream/ticket".into(),
            cache: Some(CacheTarget::new(
                cache_dir.path().to_path_buf(),
                "good.flac".into(),
            )),
        },
        9139,
        local(&path),
        TranscodePreference::OFF,
    );
    stand_in(
        &mut registry(),
        PathBuf::from(&locator),
        Path::new(&path),
        9139,
    );
    {
        let _serial = no_profile_told();
        open(&locator).unwrap();
    }
    registry().routes.remove(&locator);

    {
        let _serial = no_profile_told();
        assert!(open(&locator).is_err());
    }
    assert_eq!(open_failed(Path::new(&locator)), Some(PathBuf::from(&path)));
    assert!(cache_dir.path().join("good.flac").exists());
}

/// The account leaves while the stream's request is on its way: the stream
/// built from the answer, under the account read before the open, reads
/// nothing from the server and carries on in the file from its first byte.
#[test]
fn an_account_that_left_during_the_open_is_seen_at_the_first_read() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let before = account_of(9140);
    account_left(9140);
    let stream = Breaks {
        data: vec![0; bytes.len()],
        len: bytes.len() as u64,
        pos: 0,
        fails_at: u64::MAX,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, Some(local(path)), declared, 9140, before);

    assert!(read_all(&mut source).unwrap() == bytes);
    assert!(source.in_file());
}

/// A ticket that failed is dropped; one minted since for the same track is
/// another ticket and stays.
#[test]
fn only_the_ticket_that_failed_is_dropped() {
    let locator = locator(9141, 0, "sf-expired").unwrap();
    let kept = |url: &str| {
        keep(
            &mut registry(),
            locator.clone(),
            minted(url),
            9141,
            local("/nowhere/song.flac"),
            TranscodePreference::OFF,
        );
    };
    kept("http://127.0.0.1:9/api/v2/stream/newer");
    drop_ticket(&locator, "http://127.0.0.1:9/api/v2/stream/expired");
    assert!(registry().routes.contains_key(&locator));

    drop_ticket(&locator, "http://127.0.0.1:9/api/v2/stream/newer");
    assert!(!registry().routes.contains_key(&locator));
}

/// A locator handed under an account that left names that account: the next
/// account's ticket for the same identifier is another locator's, and the
/// old one, opened again by an output rebuild, opens the file it stood for.
#[test]
fn a_locator_of_an_account_that_left_opens_its_own_file() {
    let (_dir, path) = present_file();
    let before = account_epoch(9142);
    let old = locator(9142, before, "sf-same-id").unwrap();
    keep(
        &mut registry(),
        old.clone(),
        minted("http://127.0.0.1:9/api/v2/stream/old"),
        9142,
        local(&path),
        TranscodePreference::OFF,
    );
    stand_in(&mut registry(), PathBuf::from(&old), Path::new(&path), 9142);

    account_left(9142);
    let new = locator(9142, account_epoch(9142), "sf-same-id").unwrap();
    assert_ne!(old, new);
    keep(
        &mut registry(),
        new,
        minted("http://127.0.0.1:9/api/v2/stream/new"),
        9142,
        local("/another/song.flac"),
        TranscodePreference::OFF,
    );

    {
        let _serial = no_profile_told();
        assert!(open(&old).is_err());
    }
    assert_eq!(open_failed(Path::new(&old)), Some(PathBuf::from(&path)));
}

/// A copy handed for a transition stands for its library file, and is the
/// account's it was handed under: once that account has left, the decoder is
/// told so and plays the file.
#[test]
fn a_copy_handed_under_an_account_that_left_is_told_apart() {
    let copy = PathBuf::from("/cache/9143/sf-prepared.flac");
    let file = Path::new("/music/prepared.flac");
    stand_in(&mut registry(), copy.clone(), file, 9143);

    assert!(!handed_under_an_account_that_left(&copy));
    assert_eq!(library_file_of(&copy).as_deref(), Some(file));

    let before = account_changes();
    account_left(9143);
    assert_ne!(account_changes(), before);
    assert!(handed_under_an_account_that_left(&copy));
    // A path handed for nothing is nobody's.
    assert!(!handed_under_an_account_that_left(file));
}

/// A whole copy opened for a locator is read under the same check of the
/// account as the stream: the account leaves, and the rest comes from the
/// library file, at the byte reached.
#[test]
fn a_copy_read_under_an_account_that_left_carries_on_in_the_file() {
    let _online = crate::offline::scoped_to_this_thread(false);
    let (_dir, path) = file_holding(b"library-bytes");
    let cache_dir = tempfile::tempdir().unwrap();
    std::fs::write(cache_dir.path().join("copy.flac"), b"servers-bytes").unwrap();
    let locator = locator(9144, account_epoch(9144), "sf-copy-left").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        Minted {
            url: "http://127.0.0.1:9/api/v2/stream/ticket".into(),
            cache: Some(CacheTarget::new(
                cache_dir.path().to_path_buf(),
                "copy.flac".into(),
            )),
        },
        9144,
        local(path),
        TranscodePreference::OFF,
    );
    let mut opened = {
        let _serial = no_profile_told();
        open(&locator).unwrap()
    };
    let mut head = [0u8; 4];
    opened.read_exact(&mut head).unwrap();
    assert_eq!(&head, b"serv");

    account_left(9144);

    assert!(read_all(&mut opened).unwrap() == b"ary-bytes");
    // A copy says nothing of its server.
    assert!(!registry().is_unreachable(9144, Instant::now()));
}

/// A read of the server that fails mid-track drops the ticket it read under,
/// as an open that fails does; one minted since for the same track stays.
#[test]
fn a_read_that_fails_drops_its_ticket() {
    let _online = crate::offline::scoped_to_this_thread(false);
    const URL: &str = "http://127.0.0.1:9/api/v2/stream/failing";
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let locator = locator(9145, 0, "sf-read-fails").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        minted(URL),
        9145,
        local(&path),
        TranscodePreference::OFF,
    );
    let stream = Breaks {
        data: bytes.clone(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: 10_000,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, Some(local(&path)), declared, 9145, account_of(9145))
        .under_ticket(locator.clone(), URL.into());

    assert!(read_all(&mut source).unwrap() == bytes);
    assert!(!registry().routes.contains_key(&locator));
}

/// Offline mode switched on while a server stream plays: its next read asks
/// the server nothing and comes from the file; the server is not taken as
/// out of reach, and its ticket is kept for when the network is back.
#[test]
fn offline_mode_switched_on_mid_track_carries_on_in_the_file() {
    let _online = crate::offline::scoped_to_this_thread(false);
    const URL: &str = "http://127.0.0.1:9/api/v2/stream/offline";
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let locator = locator(9146, 0, "sf-goes-offline").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        minted(URL),
        9146,
        local(&path),
        TranscodePreference::OFF,
    );
    let stream = Breaks {
        data: vec![0; bytes.len()],
        len: bytes.len() as u64,
        pos: 0,
        fails_at: u64::MAX,
    };
    let declared = Some(stream.len);
    let mut source = Fallback::new(stream, Some(local(&path)), declared, 9146, account_of(9146))
        .under_ticket(locator.clone(), URL.into());
    let mut head = vec![0u8; 10_000];
    source.read_exact(&mut head).unwrap();
    assert!(!source.in_file());

    crate::offline::flip_on_this_thread(true);
    let rest = read_all(&mut source).unwrap();

    assert!(source.in_file());
    assert!(rest == bytes[10_000..]);
    assert!(!registry().is_unreachable(9146, Instant::now()));
    assert!(registry().routes.contains_key(&locator));
}

/// A Stop lets go of a server read that hangs; the request gives up later,
/// on the stream's own thread, and its read fails there. That was the
/// user's doing, not the server's: its ticket stays, and the server is not
/// taken as out of reach.
#[test]
fn a_read_that_fails_after_it_was_let_go_of_says_nothing_of_the_server() {
    let _online = crate::offline::scoped_to_this_thread(false);
    const URL: &str = "http://127.0.0.1:9/api/v2/stream/let-go";
    let bytes = track_bytes();
    let (_dir, path) = file_holding(&bytes);
    let locator = locator(9147, 0, "sf-let-go").unwrap();
    keep(
        &mut registry(),
        locator.clone(),
        minted(URL),
        9147,
        local(&path),
        TranscodePreference::OFF,
    );
    let stream = Breaks {
        data: bytes.clone(),
        len: bytes.len() as u64,
        pos: 0,
        fails_at: 10_000,
    };
    let declared = Some(stream.len);
    let guard = Arc::new(ReadGuard::default());
    let mut source = Fallback::new(stream, Some(local(&path)), declared, 9147, account_of(9147))
        .under_ticket(locator.clone(), URL.into())
        .let_go_by(Arc::clone(&guard));
    let mut head = vec![0u8; 10_000];
    source.read_exact(&mut head).unwrap();

    guard.release();
    let mut next = [0u8; 16];
    let _ = source.read(&mut next);

    assert!(!registry().is_unreachable(9147, Instant::now()));
    assert!(registry().routes.contains_key(&locator));
}
