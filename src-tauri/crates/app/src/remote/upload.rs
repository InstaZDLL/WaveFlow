//! Offering the bound server the tracks it does not have — lot 5, the half
//! that sends bytes *out*.
//!
//! The mirror image of [`super::import`], and the reason lot 5 is called
//! "balance": a library that can pull from the server and never push to it
//! keeps two collections that drift apart on purpose.
//!
//! ## The digest goes before the bytes
//!
//! Nothing is transferred until the server has been told what it would be
//! receiving and has said it wants it. That is the server's protocol (its
//! RFC-008, decision 2) and it is the only moment a refusal is cheap: a
//! `present`, a closed library or an unsupported container costs one question
//! here and a whole transfer anywhere later.
//!
//! ## Most of the deduplication never reaches the server
//!
//! The catalogue mirror already holds every server track's `full_hash`. A
//! local file whose digest is in that table is a file the server has, and the
//! answer is a *link*, written offline, with no request at all. The server's
//! own RFC says as much — it expects the bulk of this to happen client-side,
//! and sizes its negotiation route for the leftovers rather than for the
//! volume.
//!
//! ## One session at a time, deliberately
//!
//! The negotiation route takes a batch, and this does not use it. A batch does
//! not merely ask questions: every `accepted` verdict **opens a session and
//! reserves that file's size against the library's quota**. Offering two
//! hundred files at once would open two hundred sessions, all but one of them
//! idle, holding quota that nothing is spending — and would run into a
//! per-account session ceiling this client cannot know the value of. Since our
//! deduplication is already done offline, the batch buys nothing here.
//!
//! ## What resumption rests on
//!
//! The session state is *read*, never deduced. A chunk whose acknowledgement
//! was lost is the ordinary shape of a home connection dropping, so the server
//! answers a re-sent chunk idempotently and tells us where it actually is. We
//! ask rather than assume, which is the only way a resumed upload cannot skip
//! a fragment and discover it at the final digest.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use tauri::{AppHandle, Emitter};
use waveflow_core::error::one_line;

use super::client::RemoteClient;
use super::reconciliation::{ExactLink, SERVER_HAS_ROW};
use crate::{
    error::{AppError, AppResult, ShownKind},
    state::AppState,
};

/// Cooperative stop for a sweep that can run for a long time.
///
/// A plain flag rather than the phase machine reconciliation needs: there is
/// no all-or-nothing commit to race against here. Every track that has already
/// been committed is committed for good — the protocol is resumable and the
/// server keeps what it validated — so stopping between two tracks leaves a
/// state that is correct rather than half-written, and the next sweep picks up
/// what is left.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// Whether a survey or an upload owns the slot right now.
///
/// One at a time, and not for the database's sake — both are idempotent. It is
/// [`CANCEL`] that cannot be shared: two runs would clear each other's stop
/// request, so a cancel aimed at the long one would be swallowed by the short
/// one finishing.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Ask a running sweep to stop after the track it is on.
pub fn request_cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// Claims the slot, and clears both flags on every exit path — early return,
/// `?` or panic — so one cancel cannot poison the next run.
struct RunGuard;

impl RunGuard {
    /// `None` when a sweep is already running.
    fn claim() -> Option<Self> {
        RUNNING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        CANCEL.store(false, Ordering::SeqCst);
        Some(Self)
    }
}

fn already_running() -> AppError {
    AppError::shown(
        ShownKind::UploadRunning,
        "an upload sweep is already running",
    )
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        CANCEL.store(false, Ordering::SeqCst);
        RUNNING.store(false, Ordering::SeqCst);
    }
}

fn cancelled() -> bool {
    CANCEL.load(Ordering::SeqCst)
}

/// A server library, as an upload destination.
#[derive(Clone, Serialize)]
pub struct UploadLibrary {
    pub library_id: String,
    pub name: String,
}

/// One local track the server does not appear to have.
#[derive(Clone, Serialize)]
pub struct UploadCandidate {
    pub track_id: i64,
    pub title: String,
    pub artist: Option<String>,
    pub size: i64,
    pub full_hash: String,
    pub extension: String,
}

/// What a survey of the local library found.
#[derive(Clone, Serialize, Default)]
pub struct UploadPlan {
    pub candidates: Vec<UploadCandidate>,
    /// Linked without a single request: their digest was already in the
    /// mirrored catalogue.
    pub linked_offline: usize,
    /// Second copies: the server has these bytes, and their link is held by
    /// another local file with the same content. Nothing to send, and nothing
    /// linked either, so every survey finds them again.
    pub duplicates: usize,
    /// Files that could not be read at all.
    pub unreadable: usize,
    /// Containers the server would refuse, so they are never offered.
    pub unsupported: usize,
    /// True when the survey stopped early.
    pub cancelled: bool,
}

/// Progress of the survey, which is the expensive half: it reads every
/// unlinked file once.
#[derive(Clone, Serialize)]
struct SurveyProgress {
    processed: usize,
    total: usize,
}

/// Where an upload stands: how its tracks ended so far, and the file whose
/// bytes are moving, if one is.
///
/// Told apart because a refusal is quick and a transfer is not: a sweep whose
/// every track is refused goes through its list at full speed, and must not
/// look like one that sends.
#[derive(Clone, Default, Serialize)]
struct UploadProgress {
    /// Tracks sent by this sweep.
    uploaded: usize,
    /// Tracks the server turned out to have already.
    present: usize,
    /// Tracks that did not go, whatever the reason.
    refused: usize,
    /// Tracks the sweep was given.
    tracks: usize,
    sending: Option<Sending>,
}

#[derive(Clone, Serialize)]
struct Sending {
    track_id: i64,
    sent: i64,
    total: i64,
}

/// Why one track was not sent. The server's verdicts, plus the two this side
/// decides on its own.
#[derive(Clone, Copy, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum UploadRefusal {
    /// The library already holds these bytes; the link was written instead.
    Present,
    /// The container is not one the server indexes.
    UnsupportedFormat,
    /// Above the server's per-file ceiling.
    TooLarge,
    /// The library has no room. Worth retrying later.
    QuotaExceeded,
    /// The library does not accept uploads. Its operator decides that, not us.
    LibraryClosed,
    /// The account holds as many sessions as it may. Retryable.
    TooManySessions,
    /// A verdict this build does not know. Never retried blindly.
    UnknownVerdict,
    /// The file could not be read, or the transfer failed.
    Failed,
}

impl UploadRefusal {
    /// Whether every other track would get the same answer, whatever file it
    /// is: asking for the next one is then asking the same question again.
    ///
    /// Only a closed library. The format, the size and the room left on the
    /// quota are about one file, and a smaller one behind it can pass. The
    /// session ceiling is about the account, but the server answers it after
    /// `present` and after an upload already begun, so a later track can
    /// still link or resume where this one was refused.
    fn holds_for_the_library(self) -> bool {
        matches!(self, Self::LibraryClosed)
    }
}

#[derive(Clone, Serialize)]
pub struct UploadedTrack {
    pub track_id: i64,
    pub remote_track_id: String,
    pub full_hash: String,
}

#[derive(Clone, Serialize)]
pub struct SkippedUpload {
    pub track_id: i64,
    pub reason: UploadRefusal,
}

#[derive(Clone, Serialize, Default)]
pub struct UploadOutcome {
    pub uploaded: Vec<UploadedTrack>,
    pub skipped: Vec<SkippedUpload>,
    /// Tracks never offered because the library takes no uploads at all: the
    /// sweep ended on that answer, whose track is in `skipped`.
    pub unasked: usize,
    /// Tracks the server has whose entry could not be read back from it: they
    /// are linked, but the copy of its catalogue does not list them yet, and
    /// nothing that asks the copy (a playlist's preview) sees them.
    pub unlisted: usize,
    pub cancelled: bool,
}

// ---- wire shapes -------------------------------------------------------

#[derive(Serialize)]
struct WireOffer {
    full_hash: String,
    size_bytes: i64,
    extension: String,
}

#[derive(Serialize)]
struct NegotiateBody {
    offers: Vec<WireOffer>,
}

#[derive(Deserialize)]
struct NegotiateResponse {
    verdicts: Vec<WireVerdict>,
}

#[derive(Deserialize)]
struct WireVerdict {
    #[allow(dead_code)]
    full_hash: String,
    decision: String,
    #[serde(default)]
    track_id: Option<String>,
    #[serde(default)]
    session: Option<WireSession>,
}

#[derive(Deserialize, Clone)]
struct WireSession {
    session_id: String,
    next_chunk: i64,
    #[allow(dead_code)]
    received_bytes: i64,
    chunk_bytes: i64,
    #[allow(dead_code)]
    expires_at: i64,
}

#[derive(Deserialize)]
struct WireCommitted {
    track_id: String,
    full_hash: String,
}

// ---- survey ------------------------------------------------------------

/// The server libraries this profile knows about, as destinations.
///
/// Whether one *accepts* uploads is not knowable from here: the flag lives on
/// the server and a non-member is answered with a 404 rather than a refusal,
/// on purpose. A closed library comes back as the `library_closed` verdict on
/// the first offer, which is where it is reported.
pub async fn libraries(pool: &SqlitePool) -> AppResult<Vec<UploadLibrary>> {
    let rows = sqlx::query("SELECT remote_id, name FROM remote_library ORDER BY name")
        .fetch_all(pool)
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(UploadLibrary {
                library_id: row.try_get("remote_id")?,
                name: row.try_get("name")?,
            })
        })
        .collect()
}

/// Read every unlinked local file once, link the ones the mirror already
/// knows, and return the rest as candidates.
///
/// This is the pass the server's RFC calls a cost to be assumed rather than
/// discovered: `full_hash` covers whole files, so deciding what is missing
/// means reading the library. It is paid once — [`super::hashing`] keeps the
/// result — and it is interruptible.
pub async fn survey(app: &AppHandle, state: &AppState) -> AppResult<UploadPlan> {
    let _guard = RunGuard::claim().ok_or_else(already_running)?;
    let (pool, _) = state.require_profile_snapshot().await?;
    let report = |progress: SurveyProgress| {
        let _ = app.emit("remote:upload-survey", progress);
    };
    plan(&pool, &report).await
}

/// The survey itself, telling `report` how many files it has read. Apart from
/// [`survey`] so that it runs without a window.
async fn plan(
    pool: &SqlitePool,
    report: &(dyn Fn(SurveyProgress) + Send + Sync),
) -> AppResult<UploadPlan> {
    let tracks = super::hashing::unlinked_tracks(pool).await?;
    let total = tracks.len();
    let mut plan = UploadPlan::default();

    for (index, (track_id, path, size, modified)) in tracks.into_iter().enumerate() {
        if cancelled() {
            plan.cancelled = true;
            break;
        }
        if index % 25 == 0 {
            report(SurveyProgress {
                processed: index,
                total,
            });
        }
        let extension = extension_of(&path);
        // Offering a container the server cannot index would spend a transfer
        // on something its catalogue could never show. Checked against the
        // same list the server checks, which both sides get from this
        // workspace's core crate rather than from a copy of each other's.
        if !waveflow_core::scanner::AUDIO_EXTENSIONS.contains(&extension.as_str()) {
            plan.unsupported += 1;
            continue;
        }
        let Some(full_hash) =
            super::hashing::full_hash(pool, track_id, &path, size, modified).await?
        else {
            plan.unreadable += 1;
            continue;
        };

        // The mirror is the cheap half of the deduplication: a digest already
        // in the catalogue is a file the server has, and the answer is a link
        // rather than a transfer. Not one a favourite or a playlist alone
        // still names: the server has deleted that file, and sending it is
        // what brings it back.
        let known: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT rt.remote_id FROM remote_track rt
              WHERE rt.full_hash = ? AND {SERVER_HAS_ROW} LIMIT 1"
        )))
        .bind(&full_hash)
        .fetch_optional(pool)
        .await?;
        if let Some(remote_track_id) = known {
            match super::reconciliation::link_exact(pool, track_id, &remote_track_id, &full_hash)
                .await
            {
                Ok(ExactLink::Written) => {
                    plan.linked_offline += 1;
                    continue;
                }
                // Not a candidate: the server holds these bytes, for another
                // local file. Not linked either, and counted as such.
                Ok(ExactLink::TakenElsewhere) => {
                    plan.duplicates += 1;
                    continue;
                }
                // The link was not written, so the track is still to deal
                // with. Offered, it costs one question: the server answers
                // that it is present, and the link is tried again.
                Err(err) => {
                    tracing::warn!(track = track_id, %err, "upload survey: offline link failed");
                }
            }
        }

        // `primary_artist` is a rowid into `artist`, not a name — reading it
        // as text would label every candidate with a number. Joined the way
        // the rest of the codebase resolves it, and LEFT so a track whose
        // artist is unknown still appears in the plan under its title.
        let row = sqlx::query(
            "SELECT t.title AS title, ar.name AS artist_name
               FROM track t
               LEFT JOIN artist ar ON ar.id = t.primary_artist
              WHERE t.id = ?",
        )
        .bind(track_id)
        .fetch_optional(pool)
        .await?;
        let (title, artist) = match row {
            Some(row) => (
                row.try_get::<String, _>("title").unwrap_or_default(),
                row.try_get::<Option<String>, _>("artist_name")
                    .unwrap_or_default(),
            ),
            None => (String::new(), None),
        };
        plan.candidates.push(UploadCandidate {
            track_id,
            title,
            artist,
            size,
            full_hash,
            extension,
        });
    }

    report(SurveyProgress {
        processed: total,
        total,
    });
    Ok(plan)
}

// ---- transfer ----------------------------------------------------------

/// Offer the given local tracks to one server library, one session at a time.
pub async fn upload(
    app: &AppHandle,
    state: &AppState,
    library_id: &str,
    track_ids: &[i64],
) -> AppResult<UploadOutcome> {
    if crate::offline::is_offline() {
        return Err(AppError::shown(crate::error::ShownKind::Offline, "offline"));
    }
    let _guard = RunGuard::claim().ok_or_else(already_running)?;

    // After the guard, so a second call that bails with "already
    // running" does not put a second row in the status bar for one
    // sweep. Stops after the track it is on, never mid-track: a
    // committed upload stays committed and an interrupted one is
    // resumable, so the registry routes straight to the existing
    // mechanism (#601).
    let task = crate::tasks::start(
        app,
        crate::tasks::TaskKind::Upload,
        track_ids.len() as u64,
        crate::tasks::cancel_fn(request_cancel),
    );
    let (pool, profile_id) = state.require_profile_snapshot().await?;

    let report = |progress: UploadProgress| {
        if let Some(task) = task.as_ref() {
            // What the server does not have is counted apart, so the bar of a
            // sweep it refused stays empty instead of ending full.
            task.progress_refusing(
                (progress.uploaded + progress.present) as u64,
                progress.refused as u64,
                progress.tracks as u64,
            );
        }
        let _ = app.emit("remote:upload-progress", progress);
    };
    let mut swept = Swept::default();
    let ended = sweep(
        state, &pool, profile_id, library_id, track_ids, &report, &mut swept,
    )
    .await;
    // Before the error is passed on: a sweep cut short by a profile switch
    // had already been refused what it was refused.
    log_sweep(&swept);
    ended?;
    Ok(swept.outcome)
}

/// What a sweep did, and what it learnt that only the log says.
#[derive(Default)]
struct Swept {
    outcome: UploadOutcome,
    /// Why a track failed, or the verdict that was not recognised, by track.
    causes: HashMap<i64, String>,
    /// Why the first of [`UploadOutcome::unlisted`] could not be read back.
    unlisted_cause: Option<String>,
}

/// The sweep itself, telling `report` where it stands after each fragment and
/// each track. Apart from [`upload`] so that it runs without a window.
async fn sweep(
    state: &AppState,
    pool: &SqlitePool,
    profile_id: i64,
    library_id: &str,
    track_ids: &[i64],
    report: &(dyn Fn(UploadProgress) + Send + Sync),
    swept: &mut Swept,
) -> AppResult<()> {
    let mut progress = UploadProgress {
        tracks: track_ids.len(),
        ..Default::default()
    };
    let Swept {
        outcome,
        causes,
        unlisted_cause,
    } = swept;
    for (index, track_id) in track_ids.iter().enumerate() {
        if cancelled() {
            outcome.cancelled = true;
            break;
        }
        let sending = |sending: Sending| {
            report(UploadProgress {
                sending: Some(sending),
                ..progress.clone()
            });
        };
        let mut unlisted = None;
        let sent = upload_one(
            state,
            pool,
            profile_id,
            library_id,
            *track_id,
            &sending,
            &mut unlisted,
        )
        .await;
        if let Some(error) = unlisted {
            outcome.unlisted += 1;
            unlisted_cause.get_or_insert_with(|| error.to_string());
        }
        let reason = match sent {
            Ok(Sent::Uploaded(entry)) => {
                outcome.uploaded.push(entry);
                None
            }
            // Set here rather than only at the top of the loop: a stop during
            // the last track's transfer would otherwise fall out of the loop
            // without the flag ever being read, and the run would report
            // itself as having finished.
            Ok(Sent::Cancelled) => {
                outcome.cancelled = true;
                break;
            }
            Ok(Sent::Present(_)) => Some(UploadRefusal::Present),
            Ok(Sent::Refused(reason)) => Some(reason),
            Ok(Sent::Unrecognised(verdict)) => {
                causes.insert(*track_id, verdict);
                Some(UploadRefusal::UnknownVerdict)
            }
            // The profile the sweep started on is no longer the active one:
            // every track left would fail the same way, so the sweep stops
            // here instead of reporting each of them as a failed upload.
            Err(err @ AppError::ProfileChanged { .. }) => return Err(err),
            Err(err) => {
                causes.insert(*track_id, err.to_string());
                Some(UploadRefusal::Failed)
            }
        };
        if let Some(reason) = reason {
            outcome.skipped.push(SkippedUpload {
                track_id: *track_id,
                reason,
            });
        }
        match reason {
            None => progress.uploaded += 1,
            Some(UploadRefusal::Present) => progress.present += 1,
            Some(_) => progress.refused += 1,
        }
        report(progress.clone());
        if reason.is_some_and(UploadRefusal::holds_for_the_library) {
            outcome.unasked = track_ids.len() - index - 1;
            break;
        }
    }
    Ok(())
}

/// Local track ids named by one line of the log.
const LOGGED_TRACKS: usize = 100;

/// Write what the server did not take to the log, one line per reason.
///
/// The interface keeps an outcome until the next upload and no longer, so the
/// log is what is left to answer "what happened to my upload" with. Grouped,
/// because a sweep is usually refused for one reason, and the same line for
/// each of its thousand tracks would bury everything around it.
fn log_sweep(swept: &Swept) {
    let outcome = &swept.outcome;
    tracing::info!(
        uploaded = outcome.uploaded.len(),
        not_uploaded = outcome.skipped.len(),
        unasked = outcome.unasked,
        cancelled = outcome.cancelled,
        "upload finished"
    );
    if let Some(cause) = &swept.unlisted_cause {
        tracing::warn!(
            tracks = outcome.unlisted,
            cause,
            "upload: sent, but not in the copy of the catalogue yet"
        );
    }
    for line in refusal_lines(swept) {
        tracing::warn!("{line}");
    }
}

/// The refusals of a sweep, grouped by reason and cause in the order they
/// were met. Local track ids only: a path or a title would tell more than
/// whoever is handed the log needs, and an id finds the track again.
fn refusal_lines(swept: &Swept) -> Vec<String> {
    let mut groups: Vec<((UploadRefusal, Option<&str>), Vec<i64>)> = Vec::new();
    for skipped in &swept.outcome.skipped {
        // Already on the server is how a sweep is meant to end too.
        if skipped.reason == UploadRefusal::Present {
            continue;
        }
        let cause = swept.causes.get(&skipped.track_id).map(String::as_str);
        let key = (skipped.reason, cause);
        match groups.iter_mut().find(|(known, _)| *known == key) {
            Some((_, tracks)) => tracks.push(skipped.track_id),
            None => groups.push((key, vec![skipped.track_id])),
        }
    }
    let mut lines = Vec::new();
    for ((reason, cause), tracks) in groups {
        let mut said = format!("upload: {} track(s) not sent, {reason:?}", tracks.len());
        if let Some(cause) = cause {
            said.push_str(&format!(" ({cause})"));
        }
        if reason.holds_for_the_library() {
            said.push_str(&format!(
                ", which goes for the whole library: {} more not offered",
                swept.outcome.unasked
            ));
        }
        for ids in tracks.chunks(LOGGED_TRACKS) {
            lines.push(format!("{said}; local tracks {ids:?}"));
        }
    }
    lines
}

/// Put a track the server has just taken, or already had, in the copy of its
/// catalogue, unless the copy lists it.
///
/// Read through the `client` that sent it, so for the account it was sent to:
/// one built since would read that identifier on whatever server the profile
/// signed in to meanwhile.
async fn list_in_copy(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    remote_track_id: &str,
) -> AppResult<()> {
    let listed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM remote_track WHERE remote_id = ? AND in_catalogue = 1)",
    )
    .bind(remote_track_id)
    .fetch_one(pool)
    .await?;
    if listed {
        return Ok(());
    }
    super::mirror::mirror_track(client, pool, remote_track_id).await
}

enum Sent {
    Uploaded(UploadedTrack),
    /// The server already had these bytes, under the identifier it gave.
    Present(Option<String>),
    Refused(UploadRefusal),
    /// A verdict this build does not know, as the server spelled it.
    Unrecognised(String),
    /// Stopped part-way through this track's transfer. Distinct from a
    /// refusal: nothing was decided about the file, and the session holds
    /// what it received, so the next sweep carries on from there.
    Cancelled,
}

/// A file as it is offered.
struct Offered {
    track_id: i64,
    path: String,
    size: i64,
    extension: String,
    full_hash: String,
}

/// Offer one track, send it if the server wants it, and put it in the copy of
/// the catalogue once it is over there. `unlisted` says why that last step
/// failed, which takes nothing from the upload.
async fn upload_one(
    state: &AppState,
    pool: &SqlitePool,
    profile_id: i64,
    library_id: &str,
    track_id: i64,
    sending: &(dyn Fn(Sending) + Send + Sync),
    unlisted: &mut Option<AppError>,
) -> AppResult<Sent> {
    let row = sqlx::query(
        "SELECT file_path, file_size, file_modified FROM track
          WHERE id = ? AND is_available = 1",
    )
    .bind(track_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::Other(format!("upload: track {track_id} is unavailable")))?;
    let path: String = row.try_get("file_path")?;
    let size: i64 = row.try_get("file_size")?;
    let modified: i64 = row.try_get("file_modified")?;

    let extension = extension_of(&path);
    if !waveflow_core::scanner::AUDIO_EXTENSIONS.contains(&extension.as_str()) {
        return Ok(Sent::Refused(UploadRefusal::UnsupportedFormat));
    }
    let Some(full_hash) = super::hashing::full_hash(pool, track_id, &path, size, modified).await?
    else {
        return Err(AppError::Other("the file could not be read".into()));
    };

    let client = RemoteClient::try_build_for(state, profile_id)
        .await?
        .ok_or_else(|| AppError::Other("not signed in to a remote server".into()))?;
    let offered = Offered {
        track_id,
        path,
        size,
        extension,
        full_hash,
    };
    let sent = transfer(&client, pool, library_id, offered, sending).await?;
    let on_server = match &sent {
        Sent::Uploaded(entry) => Some(entry.remote_track_id.as_str()),
        Sent::Present(remote_track_id) => remote_track_id.as_deref(),
        _ => None,
    };
    // The server leaves this device's own uploads out of what it tells it
    // about, so without this only a new copy of the catalogue would bring them.
    if let Some(remote_track_id) = on_server {
        *unlisted = list_in_copy(&client, pool, remote_track_id).await.err();
    }
    Ok(sent)
}

async fn transfer(
    client: &RemoteClient<'_>,
    pool: &SqlitePool,
    library_id: &str,
    offered: Offered,
    sending: &(dyn Fn(Sending) + Send + Sync),
) -> AppResult<Sent> {
    let Offered {
        track_id,
        path,
        size,
        extension,
        full_hash,
    } = offered;
    let negotiated: NegotiateResponse = client
        .send_json(
            client
                .request(
                    reqwest::Method::POST,
                    &format!(
                        "/api/v2/libraries/{}/uploads",
                        super::client::segment(library_id)?
                    ),
                )
                .json(&NegotiateBody {
                    offers: vec![WireOffer {
                        full_hash: full_hash.clone(),
                        size_bytes: size,
                        extension: extension.clone(),
                    }],
                }),
        )
        .await
        .map_err(|err| AppError::Other(format!("upload negotiation: {}", err.message)))?;

    let verdict = negotiated
        .verdicts
        .into_iter()
        .next()
        .ok_or_else(|| AppError::Other("upload negotiation: no verdict".into()))?;

    match verdict.decision.as_str() {
        "present" => {
            // The server already holds these bytes. The identifier it hands
            // back is what saves a catalogue sweep to find our own file.
            if let Some(remote_track_id) = verdict.track_id.as_deref() {
                let link = super::reconciliation::link_exact_through(
                    client,
                    pool,
                    track_id,
                    remote_track_id,
                    &full_hash,
                )
                .await;
                if !matches!(link, Ok(ExactLink::Written)) {
                    tracing::warn!(
                        track = track_id,
                        ?link,
                        "upload: linking a present track failed"
                    );
                }
            }
            return Ok(Sent::Present(verdict.track_id));
        }
        "unsupported_format" => return Ok(Sent::Refused(UploadRefusal::UnsupportedFormat)),
        "too_large" => return Ok(Sent::Refused(UploadRefusal::TooLarge)),
        "quota_exceeded" => return Ok(Sent::Refused(UploadRefusal::QuotaExceeded)),
        "library_closed" => return Ok(Sent::Refused(UploadRefusal::LibraryClosed)),
        "too_many_sessions" => return Ok(Sent::Refused(UploadRefusal::TooManySessions)),
        "accepted" => {}
        // A verdict added after this build. Treated as a refusal rather than
        // as an acceptance: guessing that an unknown answer meant "go ahead"
        // is how a client spends a transfer against a server that said no.
        other => {
            let said: String = other.chars().take(40).collect();
            return Ok(Sent::Unrecognised(one_line(&said)));
        }
    }

    let mut session = verdict
        .session
        .ok_or_else(|| AppError::Other("upload: accepted without a session".into()))?;
    // Pinned to what the session was opened with. Every offset is
    // `index * chunk_bytes`, so a server that changed the figure mid-transfer
    // would silently move where fragment N is meant to start — a corruption
    // the final digest would catch only after paying for the whole file.
    let chunk_bytes = session.chunk_bytes;
    if chunk_bytes <= 0 {
        return Err(AppError::Other(
            "upload: server asked for empty chunks".into(),
        ));
    }

    while session.next_chunk * chunk_bytes < size {
        if cancelled() {
            // Nothing is lost: the session holds what it received and the next
            // sweep reads its state and carries on from there. Reported as a
            // stop rather than as a failure — the user asked for this, and a
            // track listed under "failed" reads as something to investigate.
            return Ok(Sent::Cancelled);
        }
        let offset = session.next_chunk * chunk_bytes;
        let want = chunk_bytes.min(size - offset);
        let chunk = read_chunk(&path, offset, want as usize).await?;
        let index = session.next_chunk;
        session = client
            .send_json(
                client
                    .request(
                        reqwest::Method::PUT,
                        &format!(
                            "/api/v2/uploads/{}/chunks/{index}",
                            super::client::segment(&session.session_id)?
                        ),
                    )
                    .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                    .body(chunk),
            )
            .await
            .map_err(|err| AppError::Other(format!("upload chunk {index}: {}", err.message)))?;
        // The loop's only exit is the server moving forward. A state that does
        // not advance — a fragment answered as already-received without the
        // pointer changing — would otherwise re-send the same bytes for ever.
        if session.next_chunk <= index {
            return Err(AppError::Other(format!(
                "upload: session stalled at chunk {index}"
            )));
        }
        if session.chunk_bytes != chunk_bytes {
            return Err(AppError::Other(
                "upload: server changed the fragment size mid-transfer".into(),
            ));
        }
        sending(Sending {
            track_id,
            sent: (session.next_chunk * chunk_bytes).min(size),
            total: size,
        });
    }

    let committed: WireCommitted = client
        .send_json(client.request(
            reqwest::Method::POST,
            &format!(
                "/api/v2/uploads/{}/commit",
                super::client::segment(&session.session_id)?
            ),
        ))
        .await
        .map_err(|err| AppError::Other(format!("upload commit: {}", err.message)))?;

    // The server recomputes the digest from the bytes it received and refuses
    // a mismatch, so this can only disagree if one of us is wrong about which
    // file this was. Writing the link anyway would record a proof neither side
    // can stand behind.
    if !committed.full_hash.eq_ignore_ascii_case(&full_hash) {
        return Err(AppError::Other(format!(
            "upload: server hashed track {track_id} differently"
        )));
    }
    let link = super::reconciliation::link_exact_through(
        client,
        pool,
        track_id,
        &committed.track_id,
        &full_hash,
    )
    .await;
    if !matches!(link, Ok(ExactLink::Written)) {
        // The file is on the server and the catalogue has it. Only the local
        // link failed, and a reconciliation pass would establish it later.
        tracing::warn!(
            track = track_id,
            ?link,
            "upload: linking a committed track failed"
        );
    }
    Ok(Sent::Uploaded(UploadedTrack {
        track_id,
        remote_track_id: committed.track_id,
        full_hash,
    }))
}

/// One fragment, read at its offset.
///
/// By offset rather than by a held-open handle: a sweep can sit on one file
/// for minutes over a slow link, and keeping a descriptor open across that
/// would block the file being retagged or moved on Windows for the duration.
async fn read_chunk(path: &str, offset: i64, len: usize) -> AppResult<Vec<u8>> {
    let owned = path.to_string();
    tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(&owned)?;
        file.seek(SeekFrom::Start(offset as u64))?;
        let mut buffer = vec![0u8; len];
        file.read_exact(&mut buffer)?;
        Ok(buffer)
    })
    .await
    .map_err(|err| AppError::Other(format!("upload read task failed: {err}")))?
    .map_err(AppError::from)
}

/// A path's extension, lower-cased and without its dot.
fn extension_of(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests;
