//! Mirroring the server's catalogue into the projection (RFC-005).
//!
//! [`projection`](super::projection) writes what the server's *user data*
//! references: the snapshot carries full song objects for playlists and the
//! queue, `sync/changes` carries bare identifiers, and a track the account
//! never touched is never mentioned by either. That is why the remote source
//! can only show playlists — nothing local knows the catalogue exists.
//!
//! Browsing both sources from one library needs that catalogue **in SQL**.
//! Merging a local table with a paginated HTTP endpoint cannot be sorted,
//! filtered or virtualised as a single list: the sort order of page 3 depends
//! on rows the server has not sent yet. So the catalogue is walked once and
//! mirrored, and every listing afterwards is a query over local tables.
//!
//! ## Why the walk goes album by album
//!
//! `GET /api/v2/libraries/{id}/tracks` enumerates everything, but answers with
//! `TrackRecord` — no `album_id`, no track or disc number, no year. Grouping
//! by album name and ordering a disc would both be guesswork. `GET
//! /api/v2/albums/{id}` answers with full `SongItem`s, the same shape the
//! snapshot uses, so walking albums reuses [`projection::cache_song`] verbatim
//! and yields rows indistinguishable from projected ones.
//!
//! The sweep still runs, for two things the album walk cannot see: a track
//! that belongs to no album, and a track the server has since deleted.
//!
//! ## What makes it incremental
//!
//! `AlbumItem::song_count` is the server's own count of the album's available
//! tracks. An album whose mirrored count already matches is skipped without
//! being fetched, so a second walk over an unchanged library costs one request
//! per 200 albums instead of one per album.
//!
//! ## A side effect worth naming
//!
//! `SongItem` carries `full_hash`, and [`projection::cache_song`] already
//! stores it. Mirroring the catalogue therefore lands the server's content
//! fingerprint for every track it has — which is exactly the input
//! [`reconciliation`](super::reconciliation) needs, obtained without asking
//! for it.

use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicU8, Ordering},
};

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter};

use waveflow_core::metadata::name_match::normalize_name;

use crate::{
    error::{AppError, AppResult},
    remote::{client::RemoteClient, dto::SongItem},
    state::AppState,
};

/// Albums per page of the listing. Well under the server's ceiling of 500:
/// an `AlbumItem` carries its credited artists, genres and disc titles, so a
/// full page is a large response for a listing we only read six fields from.
const ALBUM_PAGE: i64 = 200;
/// Tracks per page of the sweep. These rows are lean, so the ceiling is fine.
const TRACK_PAGE: i64 = 500;

const PHASE_IDLE: u8 = 0;
const PHASE_RUNNING: u8 = 1;
const PHASE_CANCELLED: u8 = 2;

static MIRROR_PHASE: AtomicU8 = AtomicU8::new(PHASE_IDLE);

/// Resets [`MIRROR_PHASE`] on every exit path — early return, `?`, panic — so
/// a failed walk cannot wedge the feature for the rest of the session.
struct PhaseGuard;

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        MIRROR_PHASE.store(PHASE_IDLE, Ordering::SeqCst);
    }
}

/// Ask an in-flight walk to stop. Unlike the reconciliation scan, stopping
/// here is always safe and always honoured: every album committed so far is a
/// complete album, and the next walk resumes from what is missing. Idempotent.
pub fn request_cancel() -> bool {
    match MIRROR_PHASE.compare_exchange(
        PHASE_RUNNING,
        PHASE_CANCELLED,
        Ordering::SeqCst,
        Ordering::SeqCst,
    ) {
        Ok(_) => true,
        // Already cancelled (double click) — idempotently still "cancelled".
        Err(PHASE_CANCELLED) => true,
        // Nothing is running.
        Err(_) => false,
    }
}

fn cancelled() -> bool {
    MIRROR_PHASE.load(Ordering::SeqCst) == PHASE_CANCELLED
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Every projection table that can point at a track. A mirrored row is only
/// deletable once none of them does — otherwise dropping the mirror would
/// leave a playlist unable to render its own titles.
///
/// A macro rather than a `const` so the two statements below can be built
/// with `concat!` and stay `&'static str`: sqlx refuses a runtime-formatted
/// query outright, and the alternative — spelling the predicate out twice —
/// is how a table gets added to one copy and forgotten in the other.
macro_rules! unreferenced {
    () => {
        "remote_id NOT IN (SELECT track_remote_id FROM remote_playlist_track)
         AND remote_id NOT IN (SELECT track_remote_id FROM remote_queue_track)
         AND remote_id NOT IN (SELECT track_remote_id FROM remote_history)
         AND remote_id NOT IN (SELECT track_remote_id FROM remote_share_track)
         AND remote_id NOT IN (SELECT entity_id FROM remote_favorite WHERE entity_type = 'track')
         AND remote_id NOT IN (SELECT entity_id FROM remote_rating   WHERE entity_type = 'track')"
    };
}

/// Delete one vanished mirrored row, if nothing else points at it.
///
/// A link counts here, and not when the whole mirror goes: a linked track with
/// no row passes for one sent since the last copy, which is what the row kept
/// out of the catalogue denies (`reconciliation::SERVER_HAS_IT`). The link is
/// left alone, since the server also announces as deleted a track whose file it
/// merely misses, and one that comes back takes its row again.
const DELETE_VANISHED: &str = concat!(
    "DELETE FROM remote_track WHERE remote_id = ?
        AND remote_id NOT IN (SELECT remote_track_id FROM remote_track_link)
        AND ",
    unreferenced!()
);

/// Delete the whole mirror, keeping every row something else points at.
const DELETE_MIRROR: &str = concat!(
    "DELETE FROM remote_track WHERE in_catalogue = 1 AND ",
    unreferenced!()
);

/// Drop one track from the catalogue, keeping the row if anything still
/// points at it.
///
/// Shared with [`super::events`] rather than restated there: "nothing else
/// references it" is the same fact in both places, and the macro above exists
/// precisely so it is written once. Answers whether the row itself went, which
/// is not the same question as whether the track left the catalogue — a track
/// a playlist still holds does the second without the first.
pub(super) async fn forget_track(
    conn: &mut sqlx::SqliteConnection,
    remote_id: &str,
) -> AppResult<bool> {
    // Cleared first: it is what makes the row stop counting as catalogue,
    // whether or not the delete below can fire. Its date goes with it: a row
    // read since the last whole copy otherwise passes for a track the copy has
    // not seen yet, until the next one, and 0 says it was deleted even where
    // no copy vouches for an absence (`reconciliation::SERVER_HAS_ROW`).
    sqlx::query("UPDATE remote_track SET in_catalogue = 0, cached_at = 0 WHERE remote_id = ?")
        .bind(remote_id)
        .execute(&mut *conn)
        .await?;
    let deleted = sqlx::query(DELETE_VANISHED)
        .bind(remote_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    Ok(deleted > 0)
}

/// What one walk did. Every count is of work actually performed, so a report
/// of all zeros on a populated server means "nothing had changed", not
/// "nothing was found".
#[derive(Debug, Clone, Default, Serialize)]
pub struct MirrorReport {
    /// Albums the server listed.
    pub albums_seen: i64,
    /// Albums fetched, i.e. those whose track count had changed.
    pub albums_walked: i64,
    /// Artists the server listed, mirrored for their pictures.
    pub artists_seen: i64,
    /// Tracks written, counting an album's tracks once per walk.
    pub tracks_mirrored: i64,
    /// Tracks that belong to no album and were fetched one by one.
    pub orphans_mirrored: i64,
    /// Mirrored rows dropped because the server no longer lists them.
    pub removed: i64,
    /// Libraries swept.
    pub libraries: i64,
    /// Events read from the servers change feeds and acted on. These cover
    /// what the walk cannot see on its own: a correction leaves an albums
    /// track count untouched, so the walk skips it.
    pub feed_applied: i64,
    /// Reconciliation links marked stale because the feed reported the
    /// servers bytes had moved under an unchanged identifier.
    pub feed_unlinked: i64,
    /// Stopped early on request. The mirror is consistent either way.
    pub cancelled: bool,
    /// Another walk already owned the slot; nothing here ran.
    pub already_running: bool,
}

/// Progress for the UI. `total` is 0 while a phase is still counting.
#[derive(Debug, Clone, Serialize)]
struct MirrorProgress {
    phase: &'static str,
    done: i64,
    total: i64,
}

fn emit(
    app: &AppHandle,
    task: Option<&crate::tasks::TaskHandle>,
    phase: &'static str,
    done: i64,
    total: i64,
) {
    // Progress is decoration: a listener that has gone away must not turn a
    // successful walk into an error.
    let _ = app.emit(
        "remote:mirror-progress",
        MirrorProgress { phase, done, total },
    );
    // And the same count into the status bar (#601), which otherwise
    // shows the longest operation in the app as a label that never
    // moves. `total` stays whatever the caller has -- `0` while the
    // server has not said how many pages there are, which the registry
    // documents as the honest answer rather than a guess.
    if let Some(task) = task {
        task.progress(done.max(0) as u64, total.max(0) as u64);
    }
}

/// One library the account can see.
#[derive(Debug, Clone, Deserialize)]
struct LibraryAccessDto {
    id: String,
    name: String,
}

/// The six fields the mirror keeps out of a listed album. Everything else an
/// `AlbumItem` carries — credited artists, genres, release types, play counts
/// — is either derivable from the tracks or is user data the projection
/// already owns.
#[derive(Debug, Clone, Deserialize)]
struct AlbumListItem {
    id: String,
    #[serde(default)]
    library_id: Option<String>,
    title: String,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    artist_id: Option<String>,
    #[serde(default)]
    artwork_hash: Option<String>,
    #[serde(default)]
    year: Option<i64>,
    #[serde(default)]
    is_compilation: bool,
    #[serde(default)]
    sort_name: Option<String>,
    #[serde(default)]
    song_count: i64,
    #[serde(default)]
    duration_ms: i64,
    #[serde(default)]
    created_at: Option<i64>,
}

/// The four fields the mirror keeps out of a listed artist. The counts a grid
/// shows are derived from the albums and tracks already mirrored rather than
/// stored: a stored count is a second truth that goes stale the moment an
/// album is walked.
#[derive(Debug, Clone, Deserialize)]
struct ArtistListItem {
    id: String,
    #[serde(default)]
    library_id: Option<String>,
    name: String,
    #[serde(default)]
    artwork_hash: Option<String>,
    #[serde(default)]
    sort_name: Option<String>,
}

/// An album with its songs, as `GET /api/v2/albums/{id}` answers.
#[derive(Debug, Clone, Deserialize)]
struct AlbumDetailDto {
    #[serde(default)]
    songs: Vec<SongItem>,
}

/// The lean row the library sweep answers with. Only the identifier and the
/// availability flag matter: the rich metadata came from the album walk.
#[derive(Debug, Clone, Deserialize)]
struct TrackRecordDto {
    id: String,
    #[serde(default = "available_by_default")]
    available: bool,
}

/// A server that omits the flag is one that has no notion of unavailability,
/// and every track it lists is playable. Defaulting to `false` would empty the
/// mirror against such a server.
fn available_by_default() -> bool {
    true
}

/// Walk the server's catalogue into the projection, emitting
/// `remote:mirror-progress` and honouring [`request_cancel`].
pub async fn mirror_catalogue(state: &AppState, app: AppHandle) -> AppResult<MirrorReport> {
    if crate::offline::is_offline() {
        return Err(AppError::shown(
            crate::error::ShownKind::Offline,
            "offline mode is enabled",
        ));
    }
    // Claim the slot atomically: a second walk would interleave its progress
    // and its cancel state with the first one's.
    if MIRROR_PHASE
        .compare_exchange(
            PHASE_IDLE,
            PHASE_RUNNING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_err()
    {
        return Ok(MirrorReport {
            already_running: true,
            ..MirrorReport::default()
        });
    }
    let _guard = PhaseGuard;

    // Announced *after* the slot is claimed, so a second call that bails
    // with `already_running` does not put a second row in the status bar
    // for one walk (#601). Total unknown until the server has been asked
    // how many pages there are.
    let task = crate::tasks::start(
        &app,
        crate::tasks::TaskKind::CatalogueMirror,
        0,
        crate::tasks::cancel_fn(|| {
            request_cancel();
        }),
    );

    // Pin the session and the pool to one profile for the whole walk: a
    // profile switch mid-walk must not read one profile's credentials and
    // write into another's projection.
    let profile_id = state.require_profile_id().await?;
    let client = RemoteClient::try_build_for(state, profile_id)
        .await?
        .ok_or_else(|| AppError::Other("not signed in to a remote server".into()))?;
    let pool = state.require_profile_pool_for(Some(profile_id)).await?;

    let mut report = MirrorReport::default();

    let libraries = fetch_libraries(&client).await?;
    report.libraries = libraries.len() as i64;
    store_libraries(&pool, &libraries).await?;

    // Before the walk, not after: the feed's answer is a set of
    // invalidations — an album whose `mirrored_at` it cleared, a library
    // whose cursor the server refused — and the walk below is what acts on
    // them. Reading the feed afterwards would leave every one of them for the
    // *next* walk.
    //
    // Its failures are already swallowed per library: the feed is an
    // optimisation over a sweep that still runs, so it must never be what
    // stops one.
    // Never fatal. The feed is an optimisation over a sweep that still
    // runs, so a failure here -- unreachable server, or a local write that
    // did not commit -- must cost freshness and not the whole walk. Per
    // library it is already swallowed inside `catch_up`; this covers the
    // parts around that loop, which `?` would otherwise propagate.
    let feed = super::events::catch_up(&client, &pool)
        .await
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "could not read the change feeds; walking anyway");
            super::events::EventsReport::default()
        });
    if feed.applied > 0 || feed.restarted > 0 {
        tracing::info!(
            applied = feed.applied,
            own = feed.skipped_own,
            unlinked = feed.unlinked,
            restarted = feed.restarted,
            "applied the servers change feed before walking"
        );
    }
    report.feed_applied = feed.applied as i64;
    report.feed_unlinked = feed.unlinked as i64;

    // Artists first: one request per page, nothing to fetch per row, and the
    // album walk that follows is the long one.
    walk_artists(&client, &pool, &app, task.as_ref(), &mut report).await?;
    if cancelled() {
        report.cancelled = true;
        return Ok(report);
    }

    walk_albums(&client, &pool, &app, task.as_ref(), &mut report).await?;
    if cancelled() {
        report.cancelled = true;
        return Ok(report);
    }

    // The sweep is what decides a track has vanished, and it decides it by
    // absence. With no library to sweep there is no absence to read — an empty
    // list would purge the catalogue that was just walked in. A server that
    // answers with none is one this account cannot browse, not one whose
    // catalogue is empty.
    if !libraries.is_empty() {
        sweep_libraries(&client, &pool, &app, task.as_ref(), &libraries, &mut report).await?;
    }
    report.cancelled = cancelled();
    Ok(report)
}

async fn fetch_libraries(client: &RemoteClient<'_>) -> AppResult<Vec<LibraryAccessDto>> {
    client
        .send_json::<Vec<LibraryAccessDto>>(client.get("/api/v2/libraries"))
        .await
        // Keep the whole failure: a 401 here means the session lapsed, which
        // the caller must tell apart from "this server has no libraries".
        .map_err(|err| AppError::Other(format!("library list failed: {err}")))
}

async fn store_libraries(pool: &SqlitePool, libraries: &[LibraryAccessDto]) -> AppResult<()> {
    // Same reading as the sweep guard in `mirror_catalogue`: an empty answer
    // means this account cannot browse anything, not that the server holds
    // nothing. Deleting on it would throw away every sweep date and leave a
    // mirror that can no longer see its own libraries.
    if libraries.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for library in libraries {
        // `mirrored_at` is deliberately absent from the update: a rename must
        // not read as a library that was never swept.
        sqlx::query(
            "INSERT INTO remote_library (remote_id, name) VALUES (?, ?)
             ON CONFLICT(remote_id) DO UPDATE SET name = excluded.name",
        )
        .bind(&library.id)
        .bind(&library.name)
        .execute(&mut *tx)
        .await?;
    }
    // A library the account lost access to would otherwise keep its row and its
    // sweep date forever, making a mirror that can no longer see it look
    // complete. Its tracks are dropped by the sweep, which stops listing them.
    let keep: HashSet<&str> = libraries.iter().map(|l| l.id.as_str()).collect();
    let known: Vec<String> = sqlx::query_scalar("SELECT remote_id FROM remote_library")
        .fetch_all(&mut *tx)
        .await?;
    for id in known.iter().filter(|id| !keep.contains(id.as_str())) {
        sqlx::query("DELETE FROM remote_library WHERE remote_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// What is already mirrored for one album, as far as freshness is concerned.
#[derive(Debug, Clone, Copy)]
struct MirroredAlbum {
    song_count: i64,
    /// `false` while `mirrored_at` is NULL — listed, but its tracks never
    /// fetched. That is the state an interrupted walk leaves behind.
    walked: bool,
}

/// `true` when the album needs no fetch: already walked, and the server still
/// reports the same number of available tracks.
fn is_fresh(known: Option<&MirroredAlbum>, listed: &AlbumListItem) -> bool {
    matches!(known, Some(state) if state.walked && state.song_count == listed.song_count)
}

/// Everything the mirror knows about albums, read once for the whole walk.
///
/// Deciding freshness per album would cost a query per album, which on a
/// second walk over an unchanged library *is* the whole cost — every other
/// step is skipped. One read up front makes the repeat walk a listing and
/// nothing else.
async fn known_albums(pool: &SqlitePool) -> AppResult<HashMap<String, MirroredAlbum>> {
    let rows: Vec<(String, i64, Option<i64>)> =
        sqlx::query_as("SELECT remote_id, song_count, mirrored_at FROM remote_album")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, song_count, mirrored_at)| {
            (
                id,
                MirroredAlbum {
                    song_count,
                    walked: mirrored_at.is_some(),
                },
            )
        })
        .collect())
}

/// Freshness straight from the database. Production reads [`known_albums`]
/// once and answers from memory; this exists so a test asserts against the
/// stored rows rather than against the cache built from them.
#[cfg(test)]
async fn album_is_fresh(pool: &SqlitePool, album: &AlbumListItem) -> AppResult<bool> {
    Ok(is_fresh(known_albums(pool).await?.get(&album.id), album))
}

/// Page the album listing, fetching only the albums whose track count no
/// longer matches what is mirrored.
async fn walk_albums(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    app: &AppHandle,
    task: Option<&crate::tasks::TaskHandle>,
    report: &mut MirrorReport,
) -> AppResult<()> {
    let known = known_albums(pool).await?;
    let mut offset = 0i64;
    let mut processed = 0i64;
    loop {
        if cancelled() {
            return Ok(());
        }
        let page: Vec<AlbumListItem> = client
            .send_json(
                client
                    .request(reqwest::Method::GET, "/api/v2/albums")
                    .query(&[
                        ("offset", offset.to_string()),
                        ("limit", ALBUM_PAGE.to_string()),
                    ]),
            )
            .await
            .map_err(|err| AppError::Other(format!("album listing failed: {err}")))?;
        if page.is_empty() {
            return Ok(());
        }
        report.albums_seen += page.len() as i64;

        // Freshness is read from `known`, which predates the upsert below —
        // the upsert overwrites `song_count` with the server's new value, and
        // asking afterwards would compare the answer with itself.
        let stale: Vec<&AlbumListItem> = page
            .iter()
            .filter(|album| !is_fresh(known.get(&album.id), album))
            .collect();

        // One transaction for the page rather than one per album: on a repeat
        // walk these upserts are the only writes, and paying an fsync each
        // would make the cheap path the slow one.
        let mut tx = pool.begin().await?;
        for album in &page {
            upsert_album(&mut tx, album).await?;
        }
        tx.commit().await?;

        for album in stale {
            if cancelled() {
                return Ok(());
            }
            let walked = walk_one_album(client, pool, &album.id).await?;
            report.albums_walked += 1;
            report.tracks_mirrored += walked;
        }
        // Advance by the page, once the page is done: the count the card shows
        // is albums accounted for, and every album of the page now is.
        processed += page.len() as i64;
        emit(app, task, "albums", processed, 0);

        // A short page is the last page. Asking for one more would cost a
        // round-trip to be told the same thing.
        if (page.len() as i64) < ALBUM_PAGE {
            return Ok(());
        }
        offset += ALBUM_PAGE;
    }
}

/// Page the artist listing and mirror it.
///
/// Unlike the album walk there is nothing to fetch per artist: the listing
/// already carries everything the grid needs, the picture included. So this is
/// one request per page and no second round, and it is not incremental for the
/// same reason — there is no per-artist cost to save.
async fn walk_artists(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    app: &AppHandle,
    task: Option<&crate::tasks::TaskHandle>,
    report: &mut MirrorReport,
) -> AppResult<()> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut offset = 0i64;
    loop {
        if cancelled() {
            return Ok(());
        }
        let page: Vec<ArtistListItem> = client
            .send_json(
                client
                    .request(reqwest::Method::GET, "/api/v2/artists")
                    .query(&[
                        ("offset", offset.to_string()),
                        ("limit", ALBUM_PAGE.to_string()),
                    ]),
            )
            .await
            .map_err(|err| AppError::Other(format!("artist listing failed: {err}")))?;
        if page.is_empty() {
            break;
        }

        let mut tx = pool.begin().await?;
        for artist in &page {
            upsert_artist(&mut tx, artist).await?;
            seen.insert(artist.id.clone());
        }
        tx.commit().await?;

        report.artists_seen += page.len() as i64;
        emit(app, task, "artists", report.artists_seen, 0);

        if (page.len() as i64) < ALBUM_PAGE {
            break;
        }
        offset += ALBUM_PAGE;
    }

    // Same rule as the track sweep, and for the same reason: absence is what
    // says an artist is gone, and an empty listing is no evidence at all.
    if !cancelled() && !seen.is_empty() {
        let known: Vec<String> = sqlx::query_scalar("SELECT remote_id FROM remote_artist")
            .fetch_all(pool)
            .await?;
        let mut tx = pool.begin().await?;
        for id in known.iter().filter(|id| !seen.contains(*id)) {
            sqlx::query("DELETE FROM remote_artist WHERE remote_id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

async fn upsert_artist(
    conn: &mut sqlx::SqliteConnection,
    artist: &ArtistListItem,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO remote_artist
            (remote_id, library_id, name, artwork_hash, sort_name, sort_key, mirrored_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(remote_id) DO UPDATE SET
            library_id   = excluded.library_id,
            name         = excluded.name,
            artwork_hash = excluded.artwork_hash,
            sort_name    = excluded.sort_name,
            sort_key     = excluded.sort_key,
            mirrored_at  = excluded.mirrored_at",
    )
    .bind(&artist.id)
    .bind(artist.library_id.as_deref())
    .bind(&artist.name)
    .bind(artist.artwork_hash.as_deref())
    .bind(artist.sort_name.as_deref())
    // The tagged sort form is the input when the server has one — that is what
    // a sort tag is for — and the normaliser turns it into a comparison key.
    .bind(normalize_name(
        artist.sort_name.as_deref().unwrap_or(&artist.name),
    ))
    .bind(now_ms())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn upsert_album(conn: &mut sqlx::SqliteConnection, album: &AlbumListItem) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO remote_album
            (remote_id, library_id, title, artist, artist_id, artwork_hash, year,
             is_compilation, sort_name, sort_title, sort_artist, song_count,
             duration_ms, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(remote_id) DO UPDATE SET
            library_id     = excluded.library_id,
            title          = excluded.title,
            artist         = excluded.artist,
            artist_id      = excluded.artist_id,
            artwork_hash   = excluded.artwork_hash,
            year           = excluded.year,
            is_compilation = excluded.is_compilation,
            sort_name      = excluded.sort_name,
            sort_title     = excluded.sort_title,
            sort_artist    = excluded.sort_artist,
            song_count     = excluded.song_count,
            duration_ms    = excluded.duration_ms,
            created_at     = excluded.created_at,
            -- A changed count invalidates the walk, and must do so in the same
            -- statement that records the new count. Writing the count while
            -- keeping the old stamp is how an album interrupted between this
            -- upsert and its fetch would read as fresh forever, and never
            -- receive the tracks it just gained.
            mirrored_at    = CASE
                                WHEN excluded.song_count = remote_album.song_count
                                THEN remote_album.mirrored_at
                                ELSE NULL
                             END",
    )
    .bind(&album.id)
    .bind(album.library_id.as_deref())
    .bind(&album.title)
    .bind(album.artist.as_deref())
    .bind(album.artist_id.as_deref())
    .bind(album.artwork_hash.as_deref())
    .bind(album.year)
    .bind(i64::from(album.is_compilation))
    .bind(album.sort_name.as_deref())
    // The keys the unified listing sorts on. Computed here, with the very
    // normaliser the local half's `canonical_*` columns went through, because
    // SQLite cannot fold a diacritic and a list that sorts "Björk" apart from
    // "bjork" splits one artist in two. The server's own `sort_name` is a
    // tagged display form ("Beatles, The"), not a comparison key, so it is
    // preferred as the *input* and normalised rather than used as-is.
    .bind(normalize_name(
        album.sort_name.as_deref().unwrap_or(&album.title),
    ))
    .bind(album.artist.as_deref().map(normalize_name))
    .bind(album.song_count.max(0))
    .bind(album.duration_ms.max(0))
    .bind(album.created_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Fetch one album and cache its songs. The `mirrored_at` stamp is set in the
/// same transaction as the tracks: an album marked walked whose tracks were
/// not committed would be skipped by every later walk.
async fn walk_one_album(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    album_id: &str,
) -> AppResult<i64> {
    let detail: AlbumDetailDto = client
        .send_json(client.get(&format!(
            "/api/v2/albums/{}",
            super::client::segment(album_id)?
        )))
        .await
        .map_err(|err| AppError::Other(format!("album fetch failed: {err}")))?;

    let mut tx = pool.begin().await?;
    for song in &detail.songs {
        crate::remote::projection::cache_song(&mut tx, song).await?;
        mark_in_catalogue(&mut tx, &song.id).await?;
    }
    sqlx::query("UPDATE remote_album SET mirrored_at = ? WHERE remote_id = ?")
        .bind(now_ms())
        .bind(album_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(detail.songs.len() as i64)
}

async fn mark_in_catalogue(conn: &mut sqlx::SqliteConnection, remote_id: &str) -> AppResult<()> {
    sqlx::query("UPDATE remote_track SET in_catalogue = 1 WHERE remote_id = ?")
        .bind(remote_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Sweep every library for the two things the album walk cannot see: tracks
/// that belong to no album, and mirrored rows the server has dropped.
async fn sweep_libraries(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    app: &AppHandle,
    task: Option<&crate::tasks::TaskHandle>,
    libraries: &[LibraryAccessDto],
    report: &mut MirrorReport,
) -> AppResult<()> {
    let mut seen: HashSet<String> = HashSet::new();
    let sweep_started = now_ms();
    for library in libraries {
        // When the listing started, not ended: a track uploaded while it runs
        // may be on none of its pages, and must read as newer than the copy.
        let started = now_ms();
        let mut offset = 0i64;
        loop {
            if cancelled() {
                return Ok(());
            }
            let page: Vec<TrackRecordDto> = client
                .send_json(
                    client
                        .request(
                            reqwest::Method::GET,
                            &format!(
                                "/api/v2/libraries/{}/tracks",
                                super::client::segment(&library.id)?
                            ),
                        )
                        .query(&[
                            ("offset", offset.to_string()),
                            ("limit", TRACK_PAGE.to_string()),
                        ]),
                )
                .await
                .map_err(|err| AppError::Other(format!("library sweep failed: {err}")))?;
            if page.is_empty() {
                break;
            }
            // An unavailable track is one the server can list but not serve.
            // Mirroring it would put a row in the library that cannot play.
            for record in page.iter().filter(|record| record.available) {
                seen.insert(record.id.clone());
            }
            emit(app, task, "sweep", seen.len() as i64, 0);
            if (page.len() as i64) < TRACK_PAGE {
                break;
            }
            offset += TRACK_PAGE;
        }
        sqlx::query("UPDATE remote_library SET mirrored_at = ? WHERE remote_id = ?")
            .bind(started)
            .bind(&library.id)
            .execute(pool)
            .await?;
    }
    if cancelled() {
        return Ok(());
    }

    report.orphans_mirrored += fetch_missing(client, pool, &seen).await?;
    report.removed += drop_vanished(pool, &seen, sweep_started).await?;
    Ok(())
}

/// Fetch, one by one, the tracks the sweep listed and the album walk never
/// wrote, and those it wrote before this build read their clip ([`to_fetch`]).
/// On a tidy library this is empty; it exists for the singles that belong to
/// no album.
async fn fetch_missing(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    seen: &HashSet<String>,
) -> AppResult<i64> {
    let mut fetched = 0i64;
    for id in to_fetch(pool, seen).await? {
        if cancelled() {
            break;
        }
        mirror_track(client, pool, &id).await?;
        fetched += 1;
    }
    Ok(fetched)
}

/// Read one track from the server and write it into the copy.
///
/// Written only while the profile is still bound to the account the track was
/// read for: once another signed in, the copy is that one's.
pub(super) async fn mirror_track(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    remote_id: &str,
) -> AppResult<()> {
    let song: SongItem = client
        .send_json(client.get(&format!(
            "/api/v2/tracks/{}",
            super::client::segment(remote_id)?
        )))
        .await
        .map_err(|err| AppError::Other(format!("track fetch failed: {err}")))?;
    // Read before it is written: the lock first, or a write meeting another
    // one fails at once instead of waiting.
    let mut tx = crate::db::lock_waiters::begin_write(pool).await?;
    if !client.same_account(&mut tx).await? {
        return Err(AppError::shown(
            crate::error::ShownKind::RemoteAccountChanged,
            "another server account signed in: the track was not copied",
        ));
    }
    crate::remote::projection::cache_song(&mut tx, &song).await?;
    mark_in_catalogue(&mut tx, &song.id).await?;
    tx.commit().await?;
    Ok(())
}

/// The tracks [`fetch_missing`] reads from the server, once it has flagged
/// the listed rows it already holds.
///
/// A held row is normally not read again: a track the projection already
/// cached for a playlist needs its flag set, not a round-trip, since it is the
/// same row and its metadata came from the same server. The exception is a row
/// that has never been told whether it has a music video (`has_clip IS NULL`)
/// while the server is known to tell (another row says it). Such a row was
/// cached before this build read the field, and nothing else would ever fill
/// it: the album walk re-reads only albums, and a single that belongs to none
/// is held, so it was never fetched again. Read once, it says `0` or `1` and
/// leaves the set. The condition on the server is what keeps that once: a
/// server older than the field leaves every row NULL, and would otherwise have
/// each single fetched again at every sweep.
///
/// A row kept for a track that had left (`cached_at = 0`, [`forget_track`]) is
/// read again too: the track is back, perhaps with other bytes, and only a
/// read dates its row again.
///
/// A row to read is flagged by [`mirror_track`], with what it read: flagged
/// here, one whose read then fails would count as there with the digest of the
/// file that left.
async fn to_fetch(pool: &SqlitePool, seen: &HashSet<String>) -> AppResult<Vec<String>> {
    // Every row we hold, whatever its origin.
    let held: HashSet<String> = sqlx::query_scalar("SELECT remote_id FROM remote_track")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let unread: HashSet<String> = sqlx::query_scalar(
        "SELECT remote_id FROM remote_track
          WHERE cached_at = 0
             OR (has_clip IS NULL
                 AND EXISTS (SELECT 1 FROM remote_track WHERE has_clip IS NOT NULL))",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();

    let mut tx = pool.begin().await?;
    for id in seen.intersection(&held).filter(|id| !unread.contains(*id)) {
        mark_in_catalogue(&mut tx, id).await?;
    }
    tx.commit().await?;

    Ok(seen
        .iter()
        .filter(|id| !held.contains(*id) || unread.contains(*id))
        .cloned()
        .collect())
}

/// Drop mirrored rows the sweep did not list. Only rows the mirror owns are
/// touched, and only those nothing else points at: a track a playlist still
/// references keeps its row, it merely stops being part of the catalogue.
///
/// Nor one read since the sweep `started`: a track uploaded meanwhile may be
/// on none of the pages listed, which says nothing about whether it exists.
async fn drop_vanished(pool: &SqlitePool, seen: &HashSet<String>, started: i64) -> AppResult<i64> {
    let mirrored: Vec<String> = sqlx::query_scalar(
        "SELECT remote_id FROM remote_track WHERE in_catalogue = 1 AND cached_at < ?",
    )
    .bind(started)
    .fetch_all(pool)
    .await?;

    let mut removed = 0i64;
    let mut tx = pool.begin().await?;
    for id in mirrored.iter().filter(|id| !seen.contains(*id)) {
        // Clear the flag first: it is what makes the row stop counting as
        // catalogue, whether or not the delete below can fire, and the date
        // with it, as in [`forget_track`].
        // Unless it was read since the list above, which no lock covered.
        let left = sqlx::query(
            "UPDATE remote_track SET in_catalogue = 0, cached_at = 0
              WHERE remote_id = ? AND cached_at < ?",
        )
        .bind(id)
        .bind(started)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if left == 0 {
            continue;
        }
        // Count the deletions, not the visits: a track a playlist still
        // references leaves the catalogue but stays in the table, and
        // reporting it as removed would overstate what the purge did.
        removed += sqlx::query(DELETE_VANISHED)
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected() as i64;
    }
    tx.commit().await?;
    Ok(removed)
}

/// What the mirror currently holds, for the settings card.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CatalogueStats {
    pub albums: i64,
    /// Albums whose tracks have been walked.
    pub albums_mirrored: i64,
    pub tracks: i64,
    pub artists: i64,
    pub libraries: i64,
    /// When the least recently swept library was swept. `None` until every
    /// library has been swept at least once — a partial mirror must not
    /// report a date that suggests it is complete.
    pub mirrored_at: Option<i64>,
}

pub async fn stats(pool: &SqlitePool) -> AppResult<CatalogueStats> {
    let (albums, albums_mirrored): (i64, i64) = sqlx::query_as(
        "SELECT count(*), coalesce(sum(mirrored_at IS NOT NULL), 0) FROM remote_album",
    )
    .fetch_one(pool)
    .await?;
    let tracks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM remote_track WHERE in_catalogue = 1")
            .fetch_one(pool)
            .await?;
    let artists: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_artist")
        .fetch_one(pool)
        .await?;
    let (libraries, pending): (i64, i64) = sqlx::query_as(
        "SELECT count(*), coalesce(sum(mirrored_at IS NULL), 0) FROM remote_library",
    )
    .fetch_one(pool)
    .await?;
    let mirrored_at: Option<i64> = if libraries > 0 && pending == 0 {
        sqlx::query_scalar("SELECT min(mirrored_at) FROM remote_library")
            .fetch_one(pool)
            .await?
    } else {
        None
    };

    Ok(CatalogueStats {
        albums,
        albums_mirrored,
        tracks,
        artists,
        libraries,
        mirrored_at,
    })
}

/// Drop the mirror, keeping every row the user data still needs. Recovery for
/// a mirror that went wrong, and the honest way to free the space.
pub async fn clear(pool: &SqlitePool) -> AppResult<()> {
    // Take the same slot a walk takes. A walk writes rows and stamps albums
    // while this deletes them, so overlapping the two leaves a catalogue whose
    // albums are gone and whose tracks are still flagged as belonging to them.
    // Refusing is honest and the collision is a stray click, not a workflow.
    if MIRROR_PHASE
        .compare_exchange(
            PHASE_IDLE,
            PHASE_RUNNING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_err()
    {
        return Err(AppError::Other(
            "a catalogue copy is running; stop it first".into(),
        ));
    }
    let _guard = PhaseGuard;

    let mut tx = pool.begin().await?;
    // Same order as `drop_vanished`: delete what nothing else points at, then
    // unflag whatever survived because something does.
    sqlx::query(DELETE_MIRROR).execute(&mut *tx).await?;
    sqlx::query("UPDATE remote_track SET in_catalogue = 0 WHERE in_catalogue = 1")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM remote_album")
        .execute(&mut *tx)
        .await?;
    // In the same transaction as the albums: a purge that leaves the artists
    // behind leaves a catalogue that is half there, and the artist grid would
    // still list rows whose albums are gone.
    sqlx::query("DELETE FROM remote_artist")
        .execute(&mut *tx)
        .await?;
    // The feed cursor goes with the sweep date. The catalogue it described is
    // gone, so a position in that feed describes nothing — and clearing it is
    // also the way back for a library whose feed was marked unreachable, since
    // emptying the mirror is the one gesture that makes asking from zero
    // meaningful again.
    sqlx::query("UPDATE remote_library SET mirrored_at = NULL, events_cursor = NULL")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests;
