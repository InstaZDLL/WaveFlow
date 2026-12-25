//! Bootstrap and incremental reads against the journal.
//!
//! ```text
//! BOOTSTRAP  GET /sync/snapshot ──▶ atomic replace ──▶ cursor ──▶ ACK
//! CATCH UP   GET /sync/changes?after=cursor&limit=… ──▶ apply ──▶ cursor ──▶ ACK
//!            while has_more, immediately ask for the next page
//! ```
//!
//! ## Everything here is driven by the durable cursor
//!
//! Not by what arrives, and not by the socket. A page is applied and the
//! cursor advanced **in one transaction**, so a crash between the two is
//! impossible: either the page landed and the position moved, or neither
//! did and the same page is fetched again. Applying a page twice is
//! harmless — every write in [`super::projection`] is an upsert or a
//! delete keyed by identity.
//!
//! ## Recovery is a snapshot, never a repair
//!
//! An event this build does not understand is skipped and the cursor
//! keeps moving. A **known** event that fails to apply means the
//! projection no longer reflects the journal, and the only sound answer
//! is to throw it away and take a fresh snapshot. [`catch_up`] does that
//! once; if the snapshot itself cannot be applied, the error is real and
//! propagates.
//!
//! ## The acknowledgement never blocks anything
//!
//! It feeds observability and future retention, not read authorization.
//! A failing ACK is logged and forgotten — treating it as fatal would
//! stall synchronization over a signal the protocol explicitly says is
//! not a prerequisite.

use crate::{
    error::{AppError, AppResult},
    remote::{
        binding::{self, RemoteBinding},
        client::RemoteClient,
        drain::CreatedPlaylist,
        dto::{SongItem, SyncChange, SyncPage, SyncSnapshot},
        mutation,
        projection::{self, Outcome},
    },
    state::AppState,
};

/// Page size for `/sync/changes`. The server caps it at 500; asking for
/// the maximum keeps a long catch-up to as few round-trips as possible,
/// and a page is applied in one transaction either way.
const PAGE_LIMIT: i64 = 500;

/// How many pages a single catch-up will walk before yielding.
///
/// Not a correctness bound — the loop stops on `has_more` — but a
/// runaway guard: a server that always answered `has_more` with the same
/// cursor would otherwise spin forever holding a lease. Hitting it is
/// logged, never silent.
const MAX_PAGES: usize = 10_000;

/// How many missing tracks to fetch after a catch-up. Metadata is a
/// display concern, so it is filled opportunistically rather than
/// blocking the cursor.
const TRACK_BACKFILL_LIMIT: usize = 200;

/// What a synchronization pass did, for the UI and the logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncReport {
    pub applied: usize,
    pub ignored: usize,
    pub pages: usize,
    pub cursor: i64,
    /// Whether the pass had to fall back to a fresh snapshot.
    pub resnapshotted: bool,
}

/// Bring the projection up to date, bootstrapping first if it has never
/// been.
///
/// The entry point for every trigger: sign-in, app start, the socket
/// wake-up and the periodic pass all call this.
///
/// `app` is told what the push it starts with settled; `None` in a test.
pub async fn sync_now(state: &AppState, app: Option<&tauri::AppHandle>) -> AppResult<SyncReport> {
    // Capture the profile once and build the client for it: an id re-read
    // after the client could name a profile switched to meanwhile, and the
    // pass would write one server's journal into the other's projection.
    let profile_id = state.require_profile_id().await?;
    let Some(client) = RemoteClient::try_build_for(state, profile_id).await? else {
        // Not bound, signed out, or bound to a server with no journal.
        // All three are ordinary states, not failures.
        return Ok(SyncReport::default());
    };

    // Push before pulling, for two reasons. Our own changes then come
    // back in the same pass instead of the next one — and, more
    // importantly, a bootstrap replaces the projection wholesale, so
    // anything still queued should have had its chance to become server
    // state first. A failure here is not fatal: the queue keeps its
    // entries and the read half still runs.
    let mut pushed = crate::remote::drain::DrainReport::default();
    if let Err(error) = crate::remote::drain::drain(state, &mut pushed).await {
        tracing::debug!(%error, "could not push the outbound queue before syncing");
    }
    // Told now: the read below can fail, and nothing would say it later.
    if let Some(app) = app {
        crate::remote::drain::tell_playlists(app, &pushed);
    }

    let binding = read_binding(state, profile_id).await?;

    let report = match binding.bootstrapped_at {
        None => {
            let cursor = bootstrap(state, profile_id, &client).await?;
            SyncReport {
                cursor,
                resnapshotted: true,
                ..Default::default()
            }
        }
        Some(_) => {
            catch_up(
                state,
                app,
                profile_id,
                &client,
                binding.identity.cursor().unwrap_or(0),
            )
            .await?
        }
    };

    // A snapshot names no operation, unlike the journal: a playlist change
    // whose answer was lost is in it and in the queue, and listed twice. Asked
    // again, its answer says what the playlist holds. Until then no position
    // of that list is taken from the page (`mutation::list_in_doubt`).
    if report.resnapshotted {
        let mut pushed = crate::remote::drain::DrainReport::default();
        if let Err(error) = crate::remote::drain::drain(state, &mut pushed).await {
            tracing::debug!(%error, "could not push the outbound queue after a snapshot");
        }
        if let Some(app) = app {
            crate::remote::drain::tell_playlists(app, &pushed);
        }
    }
    Ok(report)
}

async fn read_binding(state: &AppState, profile_id: i64) -> AppResult<RemoteBinding> {
    let pool = state.require_profile_pool_for(Some(profile_id)).await?;
    let mut conn = pool.acquire().await?;
    binding::read(&mut conn)
        .await?
        .ok_or_else(|| AppError::Other("this profile is not bound to a server".into()))
}

/// Replace the whole projection with one writer-consistent snapshot.
///
/// The fetch happens outside the transaction and the write inside it, so
/// a slow download never holds the database open, and the projection is
/// never observable half-replaced.
pub async fn bootstrap(
    state: &AppState,
    profile_id: i64,
    client: &RemoteClient<'_>,
) -> AppResult<i64> {
    let snapshot: SyncSnapshot = client
        .send_json(client.get("/api/v2/sync/snapshot"))
        .await
        .map_err(|failure| AppError::Other(format!("could not fetch the snapshot: {failure}")))?;

    let cursor = snapshot.cursor;
    {
        let pool = state.require_profile_pool_for(Some(profile_id)).await?;
        let mut tx = pool.begin().await?;
        // The snapshot is the account the client was built for: once
        // another signed in, writing it would hand that one this one's
        // library and mark its projection bootstrapped at this journal's
        // cursor.
        if !client.still_bound(&mut tx).await? {
            tx.rollback().await?;
            return Err(account_changed());
        }
        projection::apply_snapshot(&mut tx, &snapshot).await?;
        // Pinned, not `MAX`-ed: a snapshot is authoritative even when its
        // cursor is lower than a position reached before the projection
        // was discarded — which is exactly the recovery case.
        binding::mark_bootstrapped(&mut tx, cursor).await?;
        tx.commit().await?;
    }

    acknowledge(state, profile_id, client, cursor).await;
    Ok(cursor)
}

/// Apply one event of the journal, once the queued change it tells of, if any,
/// has left the queue: what is listed is what the event says with the changes
/// still queued on top.
///
/// Adds to `created` the playlist of ours the event says was created.
pub(super) async fn apply_told(
    conn: &mut sqlx::SqliteConnection,
    change: &SyncChange,
    created: &mut Vec<CreatedPlaylist>,
) -> AppResult<Outcome> {
    created.extend(mutation::settle_told(conn, change).await?);
    projection::apply_change(conn, change).await
}

/// Walk the journal from `after` to its end.
///
/// `app` is told of the playlists of ours it says were created.
pub async fn catch_up(
    state: &AppState,
    app: Option<&tauri::AppHandle>,
    profile_id: i64,
    client: &RemoteClient<'_>,
    after: i64,
) -> AppResult<SyncReport> {
    let mut report = SyncReport {
        cursor: after,
        ..Default::default()
    };

    loop {
        if report.pages >= MAX_PAGES {
            tracing::warn!(
                cursor = report.cursor,
                pages = report.pages,
                "stopping a catch-up that never reported the end of the journal"
            );
            break;
        }

        let page: SyncPage = match client
            .send_json(client.get(&format!(
                "/api/v2/sync/changes?after={}&limit={PAGE_LIMIT}",
                report.cursor
            )))
            .await
        {
            Ok(page) => page,
            // The journal no longer reaches back this far — a future
            // compaction dropped the events between our cursor and the
            // surviving floor. Nothing local can fill that gap, so the
            // projection is discarded and rebuilt from a snapshot.
            //
            // Tested on the *code*, never the status: `409` also carries
            // `conflict`, and mistaking that for this would throw away a
            // perfectly healthy projection over a rejected write.
            Err(failure) if failure.is_cursor_expired() => {
                tracing::info!(
                    cursor = report.cursor,
                    "the journal no longer reaches this cursor; taking a fresh snapshot"
                );
                let cursor = bootstrap(state, profile_id, client).await?;
                return Ok(SyncReport {
                    cursor,
                    resnapshotted: true,
                    pages: report.pages + 1,
                    ..Default::default()
                });
            }
            Err(failure) => {
                return Err(AppError::Other(format!(
                    "could not fetch changes: {failure}"
                )))
            }
        };

        report.pages += 1;
        let has_more = page.has_more;
        let next_cursor = page.next_cursor;

        // A page whose cursor does not move forward cannot make progress:
        // with `has_more` set it would spin to MAX_PAGES, and a cursor that
        // went backwards is a server fault we must not persist. Stop the
        // pass and leave the cursor where it is — the next sync retries
        // from here. The common case (nothing new: an empty tail page with
        // `next_cursor == after`) lands here too and simply ends the walk.
        if next_cursor <= report.cursor {
            if !page.changes.is_empty() || has_more {
                tracing::warn!(
                    cursor = report.cursor,
                    next_cursor,
                    has_more,
                    changes = page.changes.len(),
                    "a journal page did not advance the cursor; stopping the pass"
                );
            }
            break;
        }

        let pool = state.require_profile_pool_for(Some(profile_id)).await?;
        let mut tx = pool.begin().await?;
        // A page of another account's journal, as for the snapshot.
        if !client.still_bound(&mut tx).await? {
            tx.rollback().await?;
            return Err(account_changed());
        }
        // The same identity over another projection: forgetting the server
        // and signing in again to the same account binds it afresh, never
        // bootstrapped and at cursor 0, and a page read from the old cursor
        // would land on an empty projection. The page applies only where it
        // was asked from; otherwise the pass ends here and the next one takes
        // the snapshot the new binding needs.
        let here = binding::read(&mut tx).await?;
        let asked_from_here = here.as_ref().is_some_and(|here| {
            here.bootstrapped_at.is_some() && here.identity.cursor() == Some(report.cursor)
        });
        if !asked_from_here {
            tx.rollback().await?;
            return Ok(report);
        }

        let mut failed = false;
        let mut created = Vec::new();
        for change in &page.changes {
            match apply_told(&mut tx, change, &mut created).await {
                Ok(Outcome::Applied) => report.applied += 1,
                Ok(Outcome::Ignored) => report.ignored += 1,
                Err(error) => {
                    // A known event we could not apply. The projection can
                    // no longer be trusted, so nothing from this page is
                    // kept and the cursor does not move.
                    tracing::warn!(
                        cursor = change.cursor,
                        entity = ?change.entity_type,
                        action = ?change.action,
                        error = %error,
                        "a known event could not be applied; taking a fresh snapshot"
                    );
                    failed = true;
                    break;
                }
            }
        }

        if failed {
            tx.rollback().await?;
            let cursor = bootstrap(state, profile_id, client).await?;
            return Ok(SyncReport {
                cursor,
                resnapshotted: true,
                pages: report.pages,
                ..Default::default()
            });
        }

        // The page and the cursor commit together. A crash here either
        // keeps both or loses both, so the same page is simply fetched
        // again — and re-applying it is harmless.
        binding::advance_cursor(&mut tx, next_cursor).await?;
        tx.commit().await?;
        report.cursor = next_cursor;
        if let Some(app) = app {
            crate::remote::drain::tell_created(app, &created);
        }

        if !has_more {
            break;
        }
    }

    acknowledge(state, profile_id, client, report.cursor).await;
    backfill_missing_tracks(state, profile_id, client).await;
    Ok(report)
}

fn account_changed() -> AppError {
    AppError::shown(
        crate::error::ShownKind::RemoteAccountChanged,
        "another server account signed in: the sync stopped",
    )
}

/// Tell the server how far this device has got.
///
/// Deliberately infallible from the caller's point of view: a failed ACK
/// is an observability gap, never a reason to stop synchronizing.
async fn acknowledge(state: &AppState, profile_id: i64, client: &RemoteClient<'_>, cursor: i64) {
    let Ok(binding) = read_binding(state, profile_id).await else {
        return;
    };
    let Some(device_id) = binding.identity.device_id() else {
        return;
    };

    // A plain request, not a `mutate`: the acknowledgement is not a
    // journalled mutation, so it carries no operation identifier. Minting
    // a fresh one on every pass would be worse than useless — it would
    // suggest an idempotency the endpoint does not implement.
    let outcome = client
        .send_ok(
            client
                .request(reqwest::Method::PUT, "/api/v2/sync/ack")
                .json(&serde_json::json!({ "device_id": device_id, "cursor": cursor })),
        )
        .await;

    if let Err(failure) = outcome {
        // A `422` here confounds two causes: a cursor beyond the user's
        // latest event, and a device the server does not know or has
        // revoked. The second is far more likely and far more
        // consequential — a revoked device fails every *mutation* too —
        // so the log names it first. (The server side hit this exact
        // confusion while testing: an empty device id reads as a bad
        // cursor.)
        if failure.status == Some(422) {
            // The device id is deliberately not logged — the message points
            // at the device without emitting its raw identifier.
            tracing::warn!(
                %failure,
                cursor,
                "the server refused this acknowledgement; check the device is still \
                 registered before suspecting the cursor"
            );
        } else {
            tracing::debug!(%failure, cursor, "acknowledgement failed; continuing anyway");
        }
    }
}

/// Fetch metadata for identifiers the journal referenced but never
/// described.
///
/// Best-effort by design. The projection is already correct without it —
/// ordering and identity are stored — and a failure here costs a
/// placeholder row, not a wrong one.
async fn backfill_missing_tracks(state: &AppState, profile_id: i64, client: &RemoteClient<'_>) {
    let missing = {
        let Ok(pool) = state.require_profile_pool_for(Some(profile_id)).await else {
            return;
        };
        let Ok(mut conn) = pool.acquire().await else {
            return;
        };
        let mut ids = match projection::missing_track_ids(&mut conn).await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::debug!(%error, "could not list tracks awaiting metadata");
                return;
            }
        };
        // Also re-fetch tracks cached before the server exposed `artist_id`
        // so the artist becomes clickable without a full re-snapshot. Dedup
        // against the fully-missing set — a track can be in both.
        match projection::tracks_missing_artist_id(&mut conn).await {
            Ok(stale) => {
                let known: std::collections::HashSet<&str> =
                    ids.iter().map(String::as_str).collect();
                let extra: Vec<String> = stale
                    .into_iter()
                    .filter(|id| !known.contains(id.as_str()))
                    .collect();
                ids.extend(extra);
            }
            Err(error) => {
                tracing::debug!(%error, "could not list tracks missing artist_id");
            }
        }
        ids
    };
    if missing.is_empty() {
        return;
    }

    let total = missing.len();
    let mut fetched = Vec::new();
    for id in missing.into_iter().take(TRACK_BACKFILL_LIMIT) {
        // Like a track the account cannot see: it stays a placeholder.
        let Ok(segment) = super::client::segment(&id) else {
            continue;
        };
        match client
            .send_json::<SongItem>(client.get(&format!("/api/v2/tracks/{segment}")))
            .await
        {
            Ok(song) => fetched.push(song),
            // A track the account can no longer see is not an error: it
            // stays a placeholder, which is the honest rendering.
            Err(failure) => tracing::debug!(%failure, track = %id, "track metadata unavailable"),
        }
    }

    if total > TRACK_BACKFILL_LIMIT {
        tracing::info!(
            total,
            fetched = fetched.len(),
            "more tracks await metadata than one pass fetches; the rest follow next pass"
        );
    }

    let Ok(pool) = state.require_profile_pool_for(Some(profile_id)).await else {
        return;
    };
    let Ok(mut tx) = pool.begin().await else {
        return;
    };
    // Tracks fetched for another account than the one bound now.
    if !matches!(client.still_bound(&mut tx).await, Ok(true)) {
        return;
    }
    for song in &fetched {
        if let Err(error) = projection::cache_song(&mut tx, song).await {
            // Skip the one song we could not cache rather than abandoning
            // the whole batch before commit — the others are valid, and
            // this one stays a placeholder until the next pass, which is
            // the honest rendering.
            tracing::debug!(%error, track = %song.id, "could not cache track metadata; skipping");
        }
    }
    let _ = tx.commit().await;
}

#[cfg(test)]
mod tests;
