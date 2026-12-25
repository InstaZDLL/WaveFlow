//! Keeping the mirror current between sweeps, from the server's own feed.
//!
//! ## The change the sweep structurally cannot see
//!
//! [`mirror`](super::mirror) skips an album whose `song_count` still matches,
//! and that is what makes a second walk cheap. It is also a blind spot with a
//! precise shape: a **correction** does not move the count. Somebody retitles
//! a track through `PATCH /tracks/{id}`, the album's count is unchanged, the
//! album is skipped, and the mirror keeps showing the old title until some
//! unrelated change forces a re-fetch. `GET /libraries/{id}/events` is what
//! sees those, so this module is not a faster sweep — it covers a class of
//! change the sweep was never able to report.
//!
//! ## And the one the reconciliation depends on
//!
//! A track upsert carries `full_hash`. Nothing else tells a client that a file
//! was retagged **outside** the API: the track keeps its identifier while its
//! bytes move, so an `exact_full_hash` link built on the old bytes stays
//! `confirmed` while being wrong. Reading the feed is what lets that link be
//! marked `stale` — RFC-006 named this feed for exactly that reason.
//!
//! ## Why a refused cursor is not an error
//!
//! The server purges old events and keeps a watermark of what it cut. A cursor
//! below it has missed events, and rather than hand back the surviving tail —
//! which would look like a successful catch-up while silently skipping the gap
//! — the server refuses. The answer is to make the sweep re-read what we
//! missed, which is what this application did before this module existed. So
//! the failure mode is "no faster than before", never "wrong".
//!
//! Two things that took a correction to get right. Re-reading means
//! invalidating the **albums** (`remote_album.mirrored_at`), not the library's
//! sweep date: freshness is decided per album against `song_count`, and the
//! events we missed are corrections, which leave `song_count` alone. And the
//! refusal has to be *remembered* — the server exposes no watermark, so there
//! is no cursor to adopt after the re-walk, and a feed merely forgotten would
//! be asked from zero on the next pass, refused again, and invalidate the
//! mirror again. Marked unreachable instead, until the mirror is emptied.
//!
//! **The refusal arrives as `conflict`, not `cursor_expired`.** The sync
//! journal uses the second code for the same situation; this feed maps its
//! refusal through `ServiceError::Conflict` and answers the first. Reaching
//! for [`RemoteFailure::is_cursor_expired`] here would never match, and the
//! pass would treat a permanent refusal as a passing error and retry it
//! forever.
//!
//! [`RemoteFailure::is_cursor_expired`]: super::client::RemoteFailure::is_cursor_expired

use serde::Deserialize;
use sqlx::SqlitePool;

use crate::{
    error::{AppError, AppResult},
    remote::{
        client::{FailureKind, RemoteClient, RemoteFailure},
        mirror, projection,
    },
};

/// What can end one library's pass.
///
/// The two are kept apart because only one of them is a verdict about the
/// cursor. Folding a SQLite failure into a [`RemoteFailure`] would let a
/// local write error be read as a server refusal, and answered by throwing
/// away the mirror.
#[derive(Debug)]
enum PassError {
    Remote(RemoteFailure),
    Local(AppError),
}

impl std::fmt::Display for PassError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PassError::Remote(failure) => write!(f, "{failure}"),
            PassError::Local(error) => write!(f, "{error}"),
        }
    }
}

impl From<RemoteFailure> for PassError {
    fn from(failure: RemoteFailure) -> Self {
        PassError::Remote(failure)
    }
}

impl From<AppError> for PassError {
    fn from(error: AppError) -> Self {
        PassError::Local(error)
    }
}

impl From<sqlx::Error> for PassError {
    fn from(error: sqlx::Error) -> Self {
        PassError::Local(error.into())
    }
}

/// Events asked for per request. The server caps pages itself; this only
/// bounds how much one round trip carries.
const PAGE: i64 = 500;

/// Pages read per library in one pass.
///
/// A bound rather than a policy: the pass runs again, and a device returning
/// after a long absence should not hold a profile lease across an entire
/// history. What it does not read stays behind its cursor and is read next
/// time.
const MAX_PAGES: usize = 20;

#[derive(Debug, Deserialize)]
struct EventPage {
    events: Vec<LibraryEvent>,
    has_more: bool,
}

/// One fact from a library's feed.
///
/// Only `id` and the discriminants are required: a field the server adds later
/// must not make a whole page undecodable.
#[derive(Debug, Deserialize)]
struct LibraryEvent {
    cursor: i64,
    entity_type: String,
    entity_id: String,
    action: String,
    #[serde(default)]
    payload: serde_json::Value,
    /// The device that asked for the change, when a client did. Absent when a
    /// scan wrote it.
    #[serde(default)]
    origin_device_id: Option<String>,
}

/// What one pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventsReport {
    /// Events read and acted on.
    pub applied: usize,
    /// Events skipped because this device is what caused them.
    pub skipped_own: usize,
    /// Reconciliation links marked stale because the server's bytes moved.
    pub unlinked: usize,
    /// Events that can never be applied and were stepped over. The
    /// ordinary cause is benign: a track deleted between the upsert and
    /// this device reading about it.
    pub skipped_permanent: usize,
    /// Libraries whose cursor the server refused, and which now wait for a
    /// full sweep.
    pub restarted: usize,
}

/// Read every mirrored library's feed and apply what it reports.
///
/// Libraries that have never been swept are skipped: they have no mirror to
/// keep current, and replaying their history would duplicate the walk that is
/// about to run anyway.
pub async fn catch_up(client: &RemoteClient<'_>, pool: &SqlitePool) -> AppResult<EventsReport> {
    let mut report = EventsReport::default();
    // Swept libraries whose feed is still worth asking for. One marked
    // unreachable is skipped rather than retried: asking again would be
    // refused again, and the refusal costs a full re-walk. Emptying the
    // mirror clears the mark, which is the way back.
    let libraries: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT remote_id, events_cursor FROM remote_library
          WHERE mirrored_at IS NOT NULL
            AND (events_cursor IS NULL OR events_cursor >= 0)",
    )
    .fetch_all(pool)
    .await?;

    for (library_id, cursor) in libraries {
        // A library swept before this feed was ever read starts at 0. That
        // replays the whole retained history, which is safe — every apply
        // below is an upsert or a delete keyed by identity — and on a server
        // that has purged, it is refused and falls back to the sweep.
        match catch_up_library(client, pool, &library_id, cursor.unwrap_or(0), &mut report).await {
            Ok(()) => {}
            Err(PassError::Remote(failure)) if is_cursor_refused(&failure) => {
                forget_cursor(pool, &library_id).await?;
                report.restarted += 1;
            }
            Err(error) => {
                // One library's feed being unreachable says nothing about the
                // next one's, and none of this is load-bearing: the sweep
                // still runs. Logged rather than propagated so a single
                // failure cannot cost the whole pass.
                tracing::debug!(
                    library = %library_id,
                    %error,
                    "could not read a library's change feed"
                );
            }
        }
    }
    Ok(report)
}

/// A refusal that will never succeed on retry, however long we wait.
///
/// The feed answers `conflict` where the sync journal answers
/// `cursor_expired`, so this reads the code the *server* sends rather than the
/// one the situation resembles.
fn is_cursor_refused(failure: &RemoteFailure) -> bool {
    failure.is_conflict() || failure.is_cursor_expired()
}

/// Cursor value meaning "this feed is out of reach from the beginning".
///
/// Not `NULL`, which means "never read one". The two need telling apart or
/// the pass loops: a refused cursor would be forgotten, the next pass would
/// ask from 0 again, be refused again, and invalidate the mirror again —
/// paying for a full re-walk on every pass, forever.
const CURSOR_UNREACHABLE: i64 = -1;

/// Give up on a feed the server will not serve us, after making the sweep
/// actually re-read what we missed.
///
/// **Invalidating the albums is the part that does the work**, and the first
/// version of this got it wrong: freshness lives in `remote_album.mirrored_at`
/// against `song_count` ([`known_albums`]), so clearing the *library's* sweep
/// date changed nothing about which albums the walk fetches. The events we
/// missed are corrections, and a correction leaves `song_count` alone — so the
/// walk would skip precisely the albums that needed re-reading.
///
/// `library_id IS NULL` is included deliberately. The column is nullable, and
/// an album we cannot attribute to a library is one we cannot prove is
/// unaffected; re-walking it costs a request, while skipping it would leave
/// wrong metadata in place with nothing left to correct it.
///
/// The library's own sweep date is left alone: it is what the interface shows
/// as "last copied", and this library *has* been copied. The albums beneath it
/// are what became stale.
///
/// [`known_albums`]: super::mirror
async fn forget_cursor(pool: &SqlitePool, library_id: &str) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE remote_album SET mirrored_at = NULL
          WHERE library_id = ? OR library_id IS NULL",
    )
    .bind(library_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE remote_library SET events_cursor = ? WHERE remote_id = ?")
        .bind(CURSOR_UNREACHABLE)
        .bind(library_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn catch_up_library(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    library_id: &str,
    from: i64,
    report: &mut EventsReport,
) -> Result<(), PassError> {
    let mut cursor = from;
    for _ in 0..MAX_PAGES {
        let path = format!(
            "/api/v2/libraries/{}/events?after={cursor}&limit={PAGE}",
            super::client::segment(library_id).map_err(RemoteFailure::from)?
        );
        let page: EventPage = client.send_json(client.get(&path)).await?;
        if page.events.is_empty() {
            break;
        }
        for event in &page.events {
            // One at a time, and the cursor advances only behind an event
            // this pass is done with -- applied, or proven unappliable.
            match apply(client, pool, event, report).await {
                Ok(()) => {}
                // Permanent means it cannot succeed however long we wait, and
                // the commonest shape is ordinary: an upsert whose track was
                // deleted before this device read the feed answers 404 when
                // re-fetched. Stopping there would wedge the cursor on that
                // event for every pass from now on, so the feed would never
                // advance again. Skipped and counted, the way the outbound
                // drain marks an entry failed and moves on.
                Err(PassError::Remote(failure)) if failure.kind == FailureKind::Permanent => {
                    tracing::warn!(
                        library = %library_id,
                        cursor = event.cursor,
                        %failure,
                        "skipping a feed event that can never be applied"
                    );
                    report.skipped_permanent += 1;
                }
                // Transient, or a local write that failed. Both may work next
                // time, so the rest of the page waits rather than being
                // skipped: the cursor is the only record of what was read, so
                // a gap in it is a gap nothing can detect afterwards.
                Err(error) => {
                    tracing::debug!(
                        library = %library_id,
                        cursor = event.cursor,
                        %error,
                        "stopping a feed pass on the event that failed"
                    );
                    break;
                }
            }
            cursor = event.cursor;
        }
        save_cursor(pool, library_id, cursor).await?;
        if !page.has_more || cursor < page.events[page.events.len() - 1].cursor {
            // Either the server has nothing more, or an event failed and the
            // loop above stopped short of the page's end. Asking for another
            // page in the second case would read past what was applied.
            break;
        }
    }
    // Told after the writes, and only about what was written. The server uses
    // it to decide what it may purge, so claiming a cursor whose events were
    // not applied would authorise it to delete events this device still needs.
    acknowledge(client, library_id, cursor).await;
    Ok(())
}

async fn save_cursor(pool: &SqlitePool, library_id: &str, cursor: i64) -> AppResult<()> {
    // Never lowered. Two passes racing would otherwise let the slower one
    // rewind the faster one's position and replay events it already applied.
    sqlx::query(
        "UPDATE remote_library
            SET events_cursor = MAX(COALESCE(events_cursor, 0), ?)
          WHERE remote_id = ?",
    )
    .bind(cursor)
    .bind(library_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Tell the server how far this device has read.
///
/// Best-effort on purpose: the acknowledgement only informs the server's
/// retention policy. Failing to send it costs the server some disk, and costs
/// this device nothing — so it must never fail a pass whose writes already
/// committed.
async fn acknowledge(client: &RemoteClient<'_>, library_id: &str, cursor: i64) {
    let Some(device_id) = client.device_id() else {
        // A binding with no device identifier cannot acknowledge: the server
        // records the position per device, and there is no device to record.
        return;
    };
    let Ok(library) = super::client::segment(library_id) else {
        return;
    };
    let path = format!("/api/v2/libraries/{library}/events/ack");
    let request = client
        .request(reqwest::Method::PUT, &path)
        .json(&serde_json::json!({ "device_id": device_id, "cursor": cursor }));
    if let Err(failure) = client.send_ok(request).await {
        tracing::debug!(library = %library_id, cursor, %failure, "could not acknowledge a feed");
    }
}

/// Whether an event puts back a track whose row [`mirror::forget_track`] kept.
async fn brings_back(pool: &SqlitePool, event: &LibraryEvent) -> AppResult<bool> {
    if (event.entity_type.as_str(), event.action.as_str()) != ("track", "upsert") {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM remote_track WHERE remote_id = ? AND cached_at = 0)",
    )
    .bind(&event.entity_id)
    .fetch_one(pool)
    .await?)
}

/// Act on one event.
async fn apply(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    event: &LibraryEvent,
    report: &mut EventsReport,
) -> Result<(), PassError> {
    // Our own writes come back through the feed, and the drain has already
    // applied them from the reply — which is the better source, since it is
    // the state the server settled on rather than a notification that it
    // changed. Skipping them also stops an upload from arriving as a track
    // this device just discovered. Not one that brings back a track the feed
    // deleted before it: the reply was applied then, and the deletion since.
    let own = event.origin_device_id.is_some() && event.origin_device_id == client.device_id();
    if own && !brings_back(pool, event).await? {
        report.skipped_own += 1;
        return Ok(());
    }

    match (event.entity_type.as_str(), event.action.as_str()) {
        ("track", "upsert") => {
            // The payload carries `full_hash` and nothing else, so the row
            // itself has to be re-read. Compared *before* the fetch: the point
            // is whether the bytes moved since the link was proved, and the
            // fetch cannot change that answer.
            let unlinked = mark_link_stale(pool, &event.entity_id, hash_of(&event.payload)).await?;
            report.unlinked += usize::from(unlinked);

            let path = format!(
                "/api/v2/tracks/{}",
                super::client::segment(&event.entity_id).map_err(RemoteFailure::from)?
            );
            let song: super::dto::SongItem = client.send_json(client.get(&path)).await?;
            let mut conn = pool.acquire().await?;
            projection::cache_song(&mut conn, &song).await?;
            report.applied += 1;
        }
        ("track", "delete") => {
            let mut tx = pool.begin().await?;
            mirror::forget_track(&mut tx, &event.entity_id).await?;
            tx.commit().await?;
            report.applied += 1;
        }
        ("album", _) => {
            // Nothing is fetched here. An album event means the walk's
            // freshness check can no longer be trusted for it, and the cheapest
            // truthful answer is to say so and let the walk re-read it — the
            // same invalidation the mirror does when a count changes.
            sqlx::query("UPDATE remote_album SET mirrored_at = NULL WHERE remote_id = ?")
                .bind(&event.entity_id)
                .execute(pool)
                .await?;
            report.applied += 1;
        }
        _ => {
            // `artist` is in the feed's vocabulary but nothing emits it today,
            // and an action this build does not know is a server that grew a
            // verb. Counting it as applied is correct: the cursor moves past
            // it, and a client that stalled on every unrecognised event would
            // stop reading the feed the first time the server learnt a new
            // word.
            report.applied += 1;
        }
    }
    Ok(())
}

/// The `full_hash` a track upsert carries, if it carries one.
fn hash_of(payload: &serde_json::Value) -> Option<&str> {
    payload.get("full_hash").and_then(serde_json::Value::as_str)
}

/// Mark the reconciliation link stale when the server's bytes have moved.
///
/// A link proved by an exact hash is a claim about **bytes**, and a retag
/// outside the API changes them while the track keeps its identifier. Left
/// alone the link stays `confirmed` and goes on asserting that a local file
/// and a server track are the same file when they are no longer.
///
/// The digest is kept in the same transaction. The track is read again only
/// after, and that read may fail: until one succeeds, the row would hold the
/// old digest, which is the link's proof, and a copy would take the server for
/// still holding the bytes it has just said it replaced. Only a digest that is
/// not the proof is kept so: a feed is read from the past, and an old event
/// must not bring back a proof the track read since has contradicted.
///
/// Only ever downgrades. A hash that matches proves the link is still good,
/// but a link marked stale for some other reason is not re-confirmed here:
/// this event says the bytes agree, not that everything else does.
async fn mark_link_stale(
    pool: &SqlitePool,
    remote_track_id: &str,
    full_hash: Option<&str>,
) -> AppResult<bool> {
    let Some(full_hash) = full_hash else {
        return Ok(false);
    };
    let mut tx = pool.begin().await?;
    let affected = sqlx::query(
        "UPDATE remote_track_link
            SET status = 'stale'
          WHERE remote_track_id = ?
            AND status = 'confirmed'
            AND verified_full_hash IS NOT NULL
            AND verified_full_hash != ?",
    )
    .bind(remote_track_id)
    .bind(full_hash)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query(
        "UPDATE remote_track
            SET full_hash = ?1
          WHERE remote_id = ?2
            AND EXISTS (SELECT 1 FROM remote_track_link l
                         WHERE l.remote_track_id = ?2
                           AND lower(l.verified_full_hash) != lower(?1))",
    )
    .bind(full_hash)
    .bind(remote_track_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(affected > 0)
}

#[cfg(test)]
mod tests;
