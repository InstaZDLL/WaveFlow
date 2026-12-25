//! Pushing the outbound queue to the server.
//!
//! Walks [`super::mutation`] entries in order and turns each into the
//! business call it stands for, stamped with its operation identifier so
//! a lost response can be re-sent without applying the change twice.
//!
//! ## Why the pass stops on a transient failure
//!
//! Order is load-bearing: an edit must never overtake the creation it
//! depends on. So the first entry that might still succeed ends the
//! pass, and everything behind it waits for the next one. A *permanent*
//! failure cannot succeed however long we wait, so that entry is marked
//! and the drain moves on — otherwise one bad request would deadlock
//! every later change behind it, forever.

use std::collections::HashSet;

use sqlx::{Sqlite, Transaction};

use crate::{
    error::{AppError, AppResult},
    offline,
    remote::{
        client::{FailureKind, RemoteClient, RemoteFailure},
        mutation::{self, Mutation, QueuedMutation, Standing},
        projection,
    },
    state::{AppState, ProfilePool},
};

/// Entries attempted per pass. A bound rather than a policy: the loop
/// runs again as soon as it finishes, and a cap keeps one pass from
/// holding a profile lease across thousands of round-trips.
const BATCH: i64 = 100;

/// One pass at a time, process-wide.
///
/// [`spawn`] is edge-triggered — every local gesture fires one — so two
/// quick edits start two passes, and each reads the queue before the
/// other has removed anything from it. That was survivable while a
/// reply carried nothing: the operation identifier makes the server
/// treat the second send as a replay.
///
/// It stopped being survivable once a reply began writing back. Save A,
/// save B, and two passes race; B's reply can land before A's, after
/// which A's reply overwrites the projection with values the user has
/// already replaced. The queue is FIFO precisely so an edit cannot
/// overtake what it depends on, and running two passes at once is what
/// takes that guarantee away.
///
/// A lock rather than a version check on each mutation: ordering is the
/// property the queue already promises, so restoring it is cheaper and
/// less to get wrong than teaching every reply to recognise a newer
/// sibling. Waiting rather than skipping, so a pass started for B still
/// runs after A's — with `try_lock`, B's wake-up would be dropped and B
/// would wait for the next unrelated gesture.
static PASS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Names the `clear` array accepts, spelled once.
///
/// A name the server does not recognize is **rejected with 422** rather
/// than ignored — deliberately, so a client asking to clear `expiresAt`
/// hears that nothing happened instead of being told all is well. That
/// makes these three strings load-bearing, and worth having in exactly
/// one place rather than inline at each call site.
pub(super) const FIELD_COMMENT: &str = "comment";
const FIELD_DESCRIPTION: &str = "description";
const FIELD_EXPIRES_AT: &str = "expires_at";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DrainReport {
    pub sent: usize,
    /// Entries that can never succeed and were marked as such.
    pub failed: usize,
    /// `true` when the pass stopped early on something retryable.
    pub stopped_early: bool,
    /// `true` when the queue read stopped at a row this build cannot read
    /// (set aside as failed): entries may still wait behind it.
    pub interrupted: bool,
    /// `true` when a playlist reached the server, was refused something there
    /// or holds something else than what was listed: what the interface says of
    /// it is out of date.
    pub playlists_settled: bool,
    /// The pass read as many entries as one takes: more may wait.
    pub full: bool,
    /// The playlists the server created, under the identifiers it gave them.
    pub created: Vec<CreatedPlaylist>,
}

/// A placeholder the server's identifier has replaced everywhere: a page open
/// on it has to follow.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CreatedPlaylist {
    pub placeholder: String,
    pub id: String,
}

/// Tell the interface what a push settled about playlists, if anything. The
/// server says nothing of a change it refused, so no sync would.
///
/// Told of a pass that ended on an error too: what it settled before is no
/// longer in the queue, so no later one would say it.
pub(super) fn tell_playlists(handle: &tauri::AppHandle, report: &DrainReport) {
    use tauri::Emitter;
    if report.playlists_settled {
        let _ = handle.emit("remote:playlists-settled", &report.created);
    }
}

/// [`tell_playlists`], for creations the journal told of.
pub(super) fn tell_created(handle: &tauri::AppHandle, created: &[CreatedPlaylist]) {
    use tauri::Emitter;
    if !created.is_empty() {
        let _ = handle.emit("remote:playlists-settled", created);
    }
}

/// What a creation's reply carries that we must keep.
///
/// For a playlist that is only the identifier. For a share it is the
/// identifier **and the URL**, which the journal never carries and which
/// cannot be derived locally — the creation response is the only moment
/// this device can ever learn it.
#[derive(Debug, serde::Deserialize)]
struct Created {
    id: String,
    #[serde(default)]
    url: Option<String>,
    /// What a playlist holds. A share's answer names its tracks otherwise,
    /// and none of them is kept.
    #[serde(default)]
    songs: Option<Vec<Listed>>,
}

/// A playlist as the answer to a change of it, or a read of it, tells it.
#[derive(Debug, serde::Deserialize)]
struct Answered {
    songs: Vec<Listed>,
}

/// One track of a playlist, of which only the identifier is read.
#[derive(Debug, serde::Deserialize)]
struct Listed {
    id: String,
}

fn track_ids(songs: Vec<Listed>) -> Vec<String> {
    songs.into_iter().map(|song| song.id).collect()
}

/// What a reply carries that has to be written down before the entry
/// leaves the queue.
///
/// The variants exist for the same reason: the reply is the only place
/// the value can be learnt. A creation's identifier cannot be derived
/// locally, and a metadata patch's result cannot be *predicted* locally
/// — removing a correction hands back whatever the file's tag says, and
/// this device has never seen that value, only the corrected one that
/// was masking it. Nor can what a playlist holds, which another device may
/// have changed too.
#[derive(Debug)]
enum Echo {
    Created(Created),
    /// The track as it stands after the patch, merged corrections
    /// included.
    Track(Box<super::dto::SongItem>),
    /// What the playlist holds, this change and those before it included.
    Playlist(Vec<String>),
}

impl Echo {
    /// What the playlist it is about holds, if it says it.
    fn tracks(&self) -> Option<Vec<String>> {
        match self {
            Self::Created(created) => created
                .songs
                .as_ref()
                .map(|songs| songs.iter().map(|song| song.id.clone()).collect()),
            Self::Playlist(held) => Some(held.clone()),
            Self::Track(_) => None,
        }
    }
}

/// Kick a pass without waiting for it.
///
/// Edge-triggered: called after a local change commits. The change is
/// already durable in the projection and the queue, so the user has
/// nothing to wait for, and a failure here costs a delay rather than a
/// loss — the entry stays queued for the next pass.
pub fn spawn(handle: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        use tauri::Manager;
        let state = handle.state::<AppState>();
        let mut report = DrainReport::default();
        if let Err(error) = drain(state.inner(), &mut report).await {
            tracing::debug!(%error, "could not push the queue after a local change");
        }
        tell_playlists(&handle, &report);
    });
}

/// [`spawn`], for a gesture that queued more than one pass holds.
///
/// A pass sends at most [`BATCH`] entries and nothing runs the next one
/// but another gesture or a sync, so thousands queued at once (a favourite
/// copied across every link) would otherwise wait in slices of a hundred.
/// Passes follow one another while each one fills its batch, or stops at
/// a row this build cannot read and sets it aside; the first that does
/// neither — the queue is empty, the device went offline, the
/// server answered with something to retry later — ends it, and the
/// ordinary triggers take over.
///
/// A second pass makes it long work: from there it is a task in the status
/// bar (`server_push`), counting what was sent, and a stop asked there is
/// seen between two passes. What is left stays in `remote_mutation`, the
/// queue on disk, and goes with the next gesture, sync or pass.
///
/// Every pass drains the queue of `profile_id`, the profile the copy wrote
/// into: once another one is active, the push ends, and that queue waits
/// on disk for its own profile's next gesture or sync.
///
/// The push goes on by itself whether or not the returned handle is awaited.
pub fn spawn_until_settled(
    handle: tauri::AppHandle,
    profile_id: i64,
) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        use tauri::Manager;
        let state = handle.state::<AppState>();
        let mut task: Option<crate::tasks::TaskHandle> = None;
        let mut passes = 0_u32;
        let mut pushed = 0_u64;
        loop {
            if task.as_ref().is_some_and(|task| task.is_cancelling()) {
                return;
            }
            let mut report = DrainReport::default();
            let pass = drain_profile(state.inner(), Some(profile_id), &mut report).await;
            tell_playlists(&handle, &report);
            match pass {
                // A full batch, or a read that stopped at an unreadable
                // row it set aside: more may wait. Never after a stop on
                // something retryable, which the next trigger retries.
                Ok(()) if !report.stopped_early && (report.interrupted || report.full) => {
                    passes += 1;
                    pushed += (report.sent + report.failed) as u64;
                    if passes == 1 {
                        task = crate::tasks::start(
                            &handle,
                            crate::tasks::TaskKind::ServerPush,
                            0,
                            crate::tasks::Cancellation::Flag,
                        );
                    }
                    if let Some(task) = &task {
                        task.progress(pushed, 0);
                    }
                }
                Ok(()) => return,
                Err(error) => {
                    tracing::debug!(%error, "could not push the queue after a bulk change");
                    return;
                }
            }
        }
    })
}

/// Push what is queued. Does nothing, successfully, when there is
/// nothing to push or nowhere to push it. `report` says what was done, up to
/// the error if it ends on one.
pub async fn drain(state: &AppState, report: &mut DrainReport) -> AppResult<()> {
    drain_profile(state, None, report).await
}

/// [`drain`], for the queue of `profile` when one is given: another profile
/// active by then answers `ProfileChanged` and sends nothing.
async fn drain_profile(
    state: &AppState,
    profile: Option<i64>,
    report: &mut DrainReport,
) -> AppResult<()> {
    if offline::is_offline() {
        return Ok(());
    }
    // Capture the profile once and pin BOTH the client and the pool to it,
    // so the whole pass reads tokens and writes the queue for the same
    // profile even if a switch lands mid-drain.
    let profile_id = match profile {
        Some(profile_id) => profile_id,
        None => state.require_profile_id().await?,
    };
    let Some(client) = RemoteClient::try_build_for(state, profile_id).await? else {
        return Ok(());
    };
    run_pass(state, profile_id, &client, report).await
}

/// One pass of `profile_id`'s queue through `client`, built for it.
///
/// The queue belongs to the account that wrote it, and a sign-in to another
/// account empties it (`binding::clear_account_state`) in the transaction
/// that binds the new one. So the pass sends only while the binding is still
/// the one `client` was built from ([`RemoteClient::binding_identity`]):
/// read once `PASS` is held, again before each request, and again under the
/// write lock before a reply is written, each time with the entry itself
/// still queued, since forgetting the server empties the queue too. On
/// another binding, or an entry gone, it stops with nothing more sent, the
/// entries it already read included — they are the old account's, and what
/// is queued now is the new one's, which its own client sends.
///
/// An entry a sync settled meanwhile, its own event read in the journal, is
/// passed over: nothing more is owed for it.
async fn run_pass(
    state: &AppState,
    profile_id: i64,
    client: &RemoteClient<'_>,
    report: &mut DrainReport,
) -> AppResult<()> {
    // Resolve the leased pool once and keep the handle bound for the whole
    // pass — re-resolving per entry both churns the lease and risks a
    // profile swap landing mid-drain, applying one profile's queue against
    // another's data.
    let pool = state.require_profile_pool_for(Some(profile_id)).await?;

    // Claimed here rather than at the top: the early returns above are
    // no-ops, and making them queue behind a running pass would serialise
    // work that does nothing. Held for the rest of the function, so the
    // queue is read and drained by one pass at a time.
    let _pass = PASS.lock().await;

    // The wait for the pass above can outlast a profile switch: a queue is
    // read and sent only while its own profile is the active one.
    let active = state.require_profile_id().await.ok();
    if active != Some(profile_id) {
        return Err(AppError::ProfileChanged {
            expected: profile_id,
            active,
        });
    }

    // The wait can outlast a sign-in to another account too.
    if !client.still_bound(&mut *pool.acquire().await?).await? {
        return Err(account_changed());
    }

    // The playlists that could not be read back: what else is queued for them
    // waits with the change they are read for, and nothing else does.
    let mut waiting = HashSet::new();
    let mut after = 0;
    loop {
        let queued = {
            let mut conn = pool.acquire().await?;
            let batch = mutation::pending_batch(&mut conn, after, BATCH).await?;
            report.interrupted = batch.interrupted;
            report.full = batch.entries.len() as i64 >= BATCH;
            batch.entries
        };
        let Some(last) = queued.last() else {
            return Ok(());
        };
        after = last.id;
        let goes_on = push_batch(client, &pool, queued, &mut waiting, report).await?;
        // The next pass starts over from what waits, and could see nothing
        // else: what comes after it goes now.
        let more = report.full || report.interrupted;
        if !goes_on || !more || waiting.is_empty() {
            return Ok(());
        }
    }
}

/// Send `queued`, in its order. See [`run_pass`], which reads it. `false` when
/// nothing behind it may be sent either.
async fn push_batch(
    client: &RemoteClient<'_>,
    pool: &ProfilePool,
    queued: Vec<QueuedMutation>,
    waiting: &mut HashSet<String>,
    report: &mut DrainReport,
) -> AppResult<bool> {
    for read in queued {
        // Read after the batch, so the first check also vouches for what
        // the batch read; then before every later request, since a sign-in
        // can land while one is out, and an answer can rename or give up
        // what waits behind it.
        let Some(entry) = owed(client, &mut *pool.acquire().await?, &read).await? else {
            continue;
        };
        let edited = entry.mutation.edited_playlist();
        if edited.is_some_and(|playlist_id| waiting.contains(playlist_id)) {
            continue;
        }
        let snapshot = snapshot_taken(&mut *pool.acquire().await?).await?;
        match send(client, &entry).await {
            Ok(echo) => {
                let mut tx = pool.begin().await?;
                let mut held = echo.as_ref().and_then(Echo::tracks);
                if let Some(playlist_id) =
                    outdated(&mut tx, &entry.mutation, echo.as_ref(), &snapshot).await?
                {
                    drop(tx);
                    match read_current(client, pool, playlist_id).await? {
                        Ok(current) => (tx, held) = current,
                        Err(unread) => {
                            put_off(pool, &entry, &unread, report).await?;
                            // What follows a creation names its placeholder,
                            // and would be refused as never created.
                            if matches!(entry.mutation, Mutation::CreatePlaylist { .. }) {
                                return Ok(false);
                            }
                            waiting.insert(playlist_id.to_owned());
                            continue;
                        }
                    }
                }
                // The reply is the old account's once another signed in
                // while the request was out: its identifier or its track
                // would land in the new account's projection.
                if owed(client, &mut tx, &entry).await?.is_none() {
                    continue;
                }
                // Whatever the reply taught us and the entry's removal
                // commit together. Resolving without removing would
                // re-send a creation the server has already accepted,
                // under an identifier whose fingerprint now names a
                // different playlist — the exact conflict the protocol
                // rejects.
                match (&entry.mutation, &echo) {
                    (Mutation::CreatePlaylist { local_id, .. }, Some(Echo::Created(created))) => {
                        mutation::resolve_placeholder(&mut tx, local_id, &created.id).await?;
                    }
                    (Mutation::CreateShare { local_id, .. }, Some(Echo::Created(created))) => {
                        mutation::resolve_share_placeholder(
                            &mut tx,
                            local_id,
                            &created.id,
                            created.url.as_deref(),
                        )
                        .await?;
                    }
                    (Mutation::UpdateTrackMetadata { .. }, Some(Echo::Track(song))) => {
                        projection::apply_track_metadata(&mut tx, song).await?;
                    }
                    _ => {}
                }
                mutation::accept(&mut tx, entry.id, &entry.operation_id).await?;
                // Once the entry is out of the queue and those behind it bear
                // the playlist's name: what the server holds, and what it is
                // still owed on top.
                let mut relisted = false;
                let changed = match (&entry.mutation, &echo) {
                    (Mutation::CreatePlaylist { .. }, Some(Echo::Created(created))) => {
                        Some(&created.id)
                    }
                    (Mutation::UpdatePlaylist { playlist_id, .. }, _) => Some(playlist_id),
                    _ => None,
                };
                if let (Some(playlist_id), Some(held)) = (changed, held) {
                    relisted = projection::list_playlist(&mut tx, playlist_id, held).await?;
                }
                tx.commit().await?;
                report.sent += 1;
                report.playlists_settled |= relisted;
                if let (Mutation::CreatePlaylist { local_id, .. }, Some(Echo::Created(created))) =
                    (entry.mutation, echo)
                {
                    report.playlists_settled = true;
                    report.created.push(CreatedPlaylist {
                        placeholder: local_id,
                        id: created.id,
                    });
                }
            }
            Err(failure) => match failure.kind {
                FailureKind::Permanent => {
                    // What it changed is on screen here and nowhere else. The
                    // server's list is read before anything is written, so a
                    // read that fails leaves the entry to be asked, and
                    // refused, again.
                    let (mut tx, held) = match edited {
                        Some(playlist_id) => match read_current(client, pool, playlist_id).await? {
                            Ok(read) => read,
                            Err(unread) => {
                                put_off(pool, &entry, &unread, report).await?;
                                waiting.insert(playlist_id.to_owned());
                                continue;
                            }
                        },
                        None => (pool.begin().await?, None),
                    };
                    // Set aside only while the refused entry is the one the
                    // pass read: purged while the request was out, there is
                    // nothing left to mark nor to count.
                    if owed(client, &mut tx, &entry).await?.is_none() {
                        continue;
                    }
                    tracing::warn!(
                        operation = %entry.operation_id,
                        kind = entry.mutation.kind(),
                        %failure,
                        "a queued change was refused and will not be retried"
                    );
                    mutation::mark_failed(&mut tx, entry.id, &failure.to_string()).await?;
                    report.failed += 1;
                    if let Some(playlist_id) = edited {
                        let given_up =
                            mutation::give_up_positions(&mut tx, entry.id, playlist_id).await?;
                        if given_up > 0 {
                            tracing::warn!(
                                given_up,
                                "changes made on top of the refused one are not sent"
                            );
                        }
                        report.failed += given_up as usize;
                        if let Some(held) = held {
                            projection::list_playlist(&mut tx, playlist_id, held).await?;
                        }
                    }
                    tx.commit().await?;
                    report.playlists_settled |= entry.mutation.playlist_body().is_some();
                }
                FailureKind::Transient | FailureKind::Unauthorized => {
                    put_off(pool, &entry, &failure.to_string(), report).await?;
                    return Ok(false);
                }
            },
        }
    }

    Ok(true)
}

/// Leave `entry` in the queue for a later pass, saying why.
async fn put_off(
    pool: &ProfilePool,
    entry: &QueuedMutation,
    why: &str,
    report: &mut DrainReport,
) -> AppResult<()> {
    let mut conn = pool.acquire().await?;
    mutation::record_attempt(&mut conn, entry.id, why).await?;
    report.stopped_early = true;
    Ok(())
}

/// When the last snapshot was written, which no two share.
async fn snapshot_taken(conn: &mut sqlx::SqliteConnection) -> AppResult<Option<i64>> {
    let binding = super::binding::read(conn).await?;
    Ok(binding.and_then(|binding| binding.bootstrapped_at))
}

/// The playlist `mutation` is about, when `echo` is no account of what it holds
/// now and the server has to be asked.
///
/// A snapshot written since the request left (`sent_under` is the one before)
/// may be newer than the answer, and nothing in the journal would come after to
/// say it. That goes for a new name too, whose answer lists the tracks. An event of the journal is no such case: one that settles the entry
/// is seen, and any other came before the change. And an answer that names no
/// track leaves the list as shown, which will not do for one in doubt: the
/// entry leaving the queue is what ends the doubt.
async fn outdated<'a>(
    conn: &mut sqlx::SqliteConnection,
    mutation: &'a Mutation,
    echo: Option<&'a Echo>,
    sent_under: &Option<i64>,
) -> AppResult<Option<&'a str>> {
    let (playlist_id, lists) = match (mutation, echo) {
        (Mutation::CreatePlaylist { .. }, Some(Echo::Created(created))) => (&created.id, true),
        (Mutation::UpdatePlaylist { playlist_id, .. }, _) => {
            (playlist_id, mutation.edited_playlist().is_some())
        }
        _ => return Ok(None),
    };
    let asked = if echo.and_then(Echo::tracks).is_some() {
        snapshot_taken(conn).await? != *sent_under
    } else {
        lists && mutation::list_in_doubt(conn, playlist_id).await?
    };
    Ok(asked.then_some(playlist_id.as_str()))
}

/// The entry read as `read`, if `client` may still send it or write its
/// reply: the binding is still the one `client` was built from, and the entry
/// is still queued. `None` for one that was settled meanwhile. The identity
/// alone does not vouch for the entry: a server forgotten and signed in again
/// under the same account and device binds the same identity, over a queue its
/// forgetting emptied.
async fn owed(
    client: &RemoteClient<'_>,
    conn: &mut sqlx::SqliteConnection,
    read: &QueuedMutation,
) -> AppResult<Option<QueuedMutation>> {
    if !client.still_bound(&mut *conn).await? {
        return Err(account_changed());
    }
    match mutation::standing(conn, read).await? {
        Standing::Owed(entry) => Ok(Some(entry)),
        Standing::Settled => Ok(None),
        Standing::Purged => Err(account_changed()),
    }
}

/// How far the journal was read, `None` when nothing is bound.
async fn heard(conn: &mut sqlx::SqliteConnection) -> AppResult<Option<i64>> {
    let binding = super::binding::read(conn).await?;
    Ok(binding.and_then(|binding| binding.identity.cursor()))
}

/// How many times [`read_current`] asks before it leaves it for later.
const READS: usize = 5;

/// [`read_playlist`], with the write lock to list it under. Read again when
/// the journal moved meanwhile: what a sync wrote may be newer than it. The
/// inner error says why it could not be read this time.
async fn read_current(
    client: &RemoteClient<'_>,
    pool: &ProfilePool,
    playlist_id: &str,
) -> AppResult<Result<(Transaction<'static, Sqlite>, Option<Vec<String>>), String>> {
    for _ in 0..READS {
        let from = heard(&mut *pool.acquire().await?).await?;
        let held = match read_playlist(client, playlist_id).await {
            Ok(held) => held,
            Err(unread) => return Ok(Err(unread.to_string())),
        };
        let mut tx = pool.begin().await?;
        if held.is_none() || heard(&mut tx).await? == from {
            return Ok(Ok((tx, held)));
        }
    }
    Ok(Err("the journal kept moving while it was read".into()))
}

/// What the server holds in `playlist_id`, `None` when it knows no such
/// playlist, or none this account may see. Any other refusal is a failure, as
/// is an answer that cannot be read: neither says that the playlist is gone.
async fn read_playlist(
    client: &RemoteClient<'_>,
    playlist_id: &str,
) -> Result<Option<Vec<String>>, RemoteFailure> {
    // No route names it, so no request ever will.
    let Ok(id) = super::client::segment(playlist_id) else {
        return Ok(None);
    };
    let path = format!("/api/v2/playlists/{id}");
    match client.send_json::<Answered>(client.get(&path)).await {
        Ok(playlist) => Ok(Some(track_ids(playlist.songs))),
        Err(failure) if matches!(failure.status, Some(404 | 410)) => Ok(None),
        Err(failure) => Err(failure),
    }
}

fn account_changed() -> AppError {
    AppError::shown(
        crate::error::ShownKind::RemoteAccountChanged,
        "another server account signed in: the push stopped",
    )
}

/// A creation the server answered with an identifier inside the placeholder
/// namespace. Resolving to it would leave the projection holding what reads
/// as a playlist the server never received; permanent, since a replay gets
/// the same answer.
fn created_outside_placeholders(created: Created) -> Result<Option<Echo>, RemoteFailure> {
    if mutation::is_reserved_for_placeholders(&created.id) {
        return Err(RemoteFailure {
            kind: FailureKind::Permanent,
            status: None,
            code: None,
            message: "the server named the creation inside the local placeholder namespace".into(),
        });
    }
    Ok(Some(Echo::Created(created)))
}

/// Issue one queued change.
///
/// Returns an [`Echo`] for the two mutations whose reply carries
/// something the caller must keep — a creation's identifier, and a
/// metadata patch's resulting track. Everything else answers `None`:
/// the queue entry did its whole job by being sent.
async fn send(
    client: &RemoteClient<'_>,
    entry: &QueuedMutation,
) -> Result<Option<Echo>, RemoteFailure> {
    let op = &entry.operation_id;
    match &entry.mutation {
        Mutation::SetFavorite {
            entity_type,
            entity_id,
            starred,
        } => {
            let method = if *starred {
                reqwest::Method::PUT
            } else {
                reqwest::Method::DELETE
            };
            let path = format!(
                "/api/v2/favorites/{}/{}",
                super::client::segment(entity_type)?,
                super::client::segment(entity_id)?
            );
            client.send_ok(client.mutate(method, &path, op)).await?;
            Ok(None)
        }

        Mutation::SetRating {
            entity_type,
            entity_id,
            rating,
        } => {
            let path = format!(
                "/api/v2/ratings/{}/{}",
                super::client::segment(entity_type)?,
                super::client::segment(entity_id)?
            );
            client
                .send_ok(
                    client
                        .mutate(reqwest::Method::PUT, &path, op)
                        .json(&serde_json::json!({ "rating": rating })),
                )
                .await?;
            Ok(None)
        }

        Mutation::ClearRating {
            entity_type,
            entity_id,
        } => {
            // Clearing is a rating of zero on the same endpoint — the
            // server turns it into a delete event. There is no DELETE
            // route for a rating.
            let path = format!(
                "/api/v2/ratings/{}/{}",
                super::client::segment(entity_type)?,
                super::client::segment(entity_id)?
            );
            client
                .send_ok(
                    client
                        .mutate(reqwest::Method::PUT, &path, op)
                        .json(&serde_json::json!({ "rating": 0 })),
                )
                .await?;
            Ok(None)
        }

        Mutation::CreatePlaylist { .. } => {
            let created: Created = client
                .send_json(
                    client
                        .mutate(reqwest::Method::POST, "/api/v2/playlists", op)
                        .json(&entry.mutation.playlist_body()),
                )
                .await?;
            created_outside_placeholders(created)
        }

        Mutation::UpdatePlaylist { playlist_id, .. } => {
            if mutation::is_placeholder(playlist_id) {
                // The creation this depends on never landed, so the
                // server has no such playlist and never will under this
                // identifier. Permanent, and reported as such rather
                // than retried against a URL that cannot exist.
                return Err(RemoteFailure {
                    kind: FailureKind::Permanent,
                    status: None,
                    code: None,
                    message: "the playlist this edit belongs to was never created on the server"
                        .into(),
                });
            }
            let path = format!("/api/v2/playlists/{}", super::client::segment(playlist_id)?);
            let answer = client
                .send_bytes(
                    client
                        .mutate(reqwest::Method::PATCH, &path, op)
                        .json(&entry.mutation.playlist_body()),
                )
                .await?;
            // The change is made whatever the answer says: one that names no
            // track leaves the list as it is shown.
            let playlist = serde_json::from_slice::<Answered>(&answer).ok();
            Ok(playlist.map(|playlist| Echo::Playlist(track_ids(playlist.songs))))
        }

        Mutation::DeletePlaylist { playlist_id } => {
            if mutation::is_placeholder(playlist_id) {
                // Deleting something the server never received is
                // already true. Nothing to send, and nothing to retry.
                return Ok(None);
            }
            let path = format!("/api/v2/playlists/{}", super::client::segment(playlist_id)?);
            client
                .send_ok(client.mutate(reqwest::Method::DELETE, &path, op))
                .await?;
            Ok(None)
        }

        Mutation::Scrobble {
            track_id,
            submission,
            played_at,
        } => {
            client
                .send_ok(
                    client
                        .mutate(reqwest::Method::POST, "/api/v2/scrobbles", op)
                        .json(&serde_json::json!({
                            "track_id": track_id,
                            "submission": submission,
                            "played_at": played_at,
                        })),
                )
                .await?;
            Ok(None)
        }

        Mutation::SaveQueue {
            track_ids,
            current,
            position_ms,
            client: client_name,
        } => {
            client
                .send_ok(
                    client
                        .mutate(reqwest::Method::PUT, "/api/v2/queue", op)
                        .json(&serde_json::json!({
                            "track_ids": track_ids,
                            "current": current,
                            "position_ms": position_ms,
                            "client": client_name,
                        })),
                )
                .await?;
            Ok(None)
        }

        Mutation::CreateShare {
            track_ids,
            description,
            expires_at,
            ..
        } => {
            // No special handling for a replay: the share token is
            // derived deterministically from the identifier, so
            // re-sending returns the same URL rather than minting a
            // second share.
            let created: Created = client
                .send_json(
                    client
                        .mutate(reqwest::Method::POST, "/api/v2/shares", op)
                        .json(&serde_json::json!({
                            "track_ids": track_ids,
                            "description": description,
                            "expires_at": expires_at,
                        })),
                )
                .await?;
            created_outside_placeholders(created)
        }

        Mutation::UpdateShare {
            share_id,
            description,
            expires_at,
            clear_description,
            clear_expires_at,
        } => {
            if mutation::is_placeholder(share_id) {
                return Err(RemoteFailure {
                    kind: FailureKind::Permanent,
                    status: None,
                    code: None,
                    message: "the share this edit belongs to was never created on the server"
                        .into(),
                });
            }
            let path = format!("/api/v2/shares/{}", super::client::segment(share_id)?);
            let mut body = serde_json::Map::new();
            if let Some(description) = description {
                body.insert("description".into(), serde_json::json!(description));
            }
            if let Some(expires_at) = expires_at {
                body.insert("expires_at".into(), serde_json::json!(expires_at));
            }
            let mut clear = Vec::new();
            if *clear_description {
                clear.push(FIELD_DESCRIPTION);
            }
            if *clear_expires_at {
                clear.push(FIELD_EXPIRES_AT);
            }
            if !clear.is_empty() {
                body.insert("clear".into(), serde_json::json!(clear));
            }
            client
                .send_ok(
                    client
                        .mutate(reqwest::Method::PATCH, &path, op)
                        .json(&serde_json::Value::Object(body)),
                )
                .await?;
            Ok(None)
        }

        Mutation::DeleteShare { share_id } => {
            if mutation::is_placeholder(share_id) {
                // Never reached the server, so it is already gone.
                return Ok(None);
            }
            let path = format!("/api/v2/shares/{}", super::client::segment(share_id)?);
            client
                .send_ok(client.mutate(reqwest::Method::DELETE, &path, op))
                .await?;
            Ok(None)
        }

        Mutation::UpdateTrackMetadata {
            track_id,
            title,
            artists,
            genres,
            year,
            track_number,
            disc_number,
        } => {
            let path = format!("/api/v2/tracks/{}", super::client::segment(track_id)?);
            // Every field, nulls included. The endpoint is a partial
            // patch in three states: absent leaves a correction alone,
            // `null` removes it, a value sets it. `None` here means the
            // editor emptied the field, which is a removal, so it has to
            // reach the server as `null` — skipped, it would read as
            // "leave it alone" and keep the old correction. A server
            // from before waveflow-server #177 erased absent fields
            // instead; the explicit null means the same on both.
            let song = client
                .send_json(client.mutate(reqwest::Method::PATCH, &path, op).json(
                    &serde_json::json!({
                        "title": title,
                        "artists": artists,
                        "genres": genres,
                        "year": year,
                        "track_number": track_number,
                        "disc_number": disc_number,
                    }),
                ))
                .await?;
            Ok(Some(Echo::Track(Box::new(song))))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
