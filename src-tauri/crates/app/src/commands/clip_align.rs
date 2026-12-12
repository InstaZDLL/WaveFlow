//! Where a music video plays its track's song, so the immersive view can
//! follow the track's lyrics on the clip
//! ([`waveflow_core::analysis::align`]).
//!
//! The frontend asks only when the clip's length differs from the track's:
//! when they match, it takes the clip's time as the song's. The answer is
//! `song = (clip − offset) × speed`, with whether it can be trusted; an
//! answer that cannot leaves the lyrics shown without being followed.
//!
//! - The clip is the track's, found again on the disk by the lookup that
//!   offered it ([`waveflow_core::scanner::clips::find_clip`]): the path the
//!   frontend names has to be that one, so this decodes nothing the
//!   webview could point it at. A track on a share, a server track and a
//!   file played without importing it are not aligned — the frontend keeps
//!   to the same-length rule for those, since aligning a clip on a share
//!   would mean reading the whole file from it.
//! - It costs a full decode of both files (well under a second each for a
//!   song in a release build), so it runs on the blocking pool and
//!   announces itself to the task registry. Each request carries an id the
//!   frontend picks, and [`cancel_clip_alignment`] (the clip closed, or the
//!   view no longer wants it) stops that request only, even when the cancel
//!   arrives before the request it names: a request a newer one replaced in
//!   the frontend can never stop the newer one. The status bar's stop
//!   button stops it too.
//! - The last answers are kept in memory, keyed by both files' paths,
//!   sizes and modification times, so opening the clip again answers at
//!   once and a file replaced in between is decoded again.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::Serialize;
use tauri::AppHandle;
use waveflow_core::analysis::align::{self, AlignError, Source};
use waveflow_core::scanner::clips::{self, ClipOrigin};

use crate::{
    error::{AppError, AppResult},
    state::AppState,
    tasks::{self, TaskKind},
};

/// Answers kept in memory. A few dozen bytes each.
const CACHE_LEN: usize = 32;

/// Where the song plays in the clip: `song = (clip − offset) × speed`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipAlignment {
    pub offset_ms: f64,
    /// Song seconds per clip second.
    pub speed: f64,
    /// Whether to follow the lyrics on it.
    pub confident: bool,
}

impl ClipAlignment {
    /// The clip is the track's own file: its time is the song's.
    const SAME_FILE: Self = Self {
        offset_ms: 0.0,
        speed: 1.0,
        confident: true,
    };

    /// Nothing to follow the lyrics on.
    const NOT_FOLLOWED: Self = Self {
        confident: false,
        ..Self::SAME_FILE
    };
}

/// A file as the cache tells it apart: its path, size and modification time.
type FileKey = (PathBuf, u64, Option<SystemTime>);
type CacheKey = (FileKey, FileKey);

/// Ids cancelled before their request arrived, kept until it does. A few
/// at most: the frontend cancels a request it has just sent.
const EARLY_CANCELS: usize = 16;

/// The alignments in flight, by request id, and the answers already found.
#[derive(Default)]
pub struct ClipAlignJobs {
    running: Mutex<Running>,
    cache: Mutex<VecDeque<(CacheKey, ClipAlignment)>>,
}

#[derive(Default)]
struct Running {
    flags: HashMap<u32, Arc<AtomicBool>>,
    cancelled_early: VecDeque<u32>,
}

impl ClipAlignJobs {
    /// Register request `id` for as long as the returned guard lives. Born
    /// stopped when its cancel came first: two IPC calls sent in order are
    /// not always handled in that order.
    fn slot(&self, id: u32) -> Slot<'_> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let early = running.cancelled_early.iter().position(|c| *c == id);
        if let Some(at) = early {
            running.cancelled_early.remove(at);
        }
        let flag = Arc::new(AtomicBool::new(early.is_some()));
        running.flags.insert(id, flag.clone());
        Slot {
            jobs: self,
            id,
            flag,
        }
    }

    fn cancel(&self, id: u32) {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        match running.flags.get(&id) {
            Some(flag) => flag.store(true, Ordering::Release),
            None => {
                running.cancelled_early.push_back(id);
                if running.cancelled_early.len() > EARLY_CANCELS {
                    running.cancelled_early.pop_front();
                }
            }
        }
    }

    fn cached(&self, key: &CacheKey) -> Option<ClipAlignment> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }

    fn remember(&self, key: CacheKey, found: ClipAlignment) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        // One answer per pair of paths: a replaced file's is stale.
        cache.retain(|(k, _)| (&k.0 .0, &k.1 .0) != (&key.0 .0, &key.1 .0));
        cache.push_front((key, found));
        cache.truncate(CACHE_LEN);
    }
}

/// The place of one request among those running, given back on every way
/// out of it.
struct Slot<'a> {
    jobs: &'a ClipAlignJobs,
    id: u32,
    flag: Arc<AtomicBool>,
}

impl Slot<'_> {
    fn cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut running = self.jobs.running.lock().unwrap_or_else(|e| e.into_inner());
        if running
            .flags
            .get(&self.id)
            .is_some_and(|f| Arc::ptr_eq(f, &self.flag))
        {
            running.flags.remove(&self.id);
        }
    }
}

fn file_key(path: PathBuf) -> std::io::Result<FileKey> {
    let meta = std::fs::metadata(&path)?;
    Ok((path, meta.len(), meta.modified().ok()))
}

/// What the lookup finds for the track at `track_path`, if it is the clip
/// at `clip_path`: both files' keys, and whether the clip is the track's
/// own file.
fn lookup(track_path: PathBuf, clip_path: &str) -> Option<(CacheKey, bool)> {
    let (found, origin) = clips::find_clip(&track_path)?;
    if found.to_string_lossy() != clip_path {
        return None;
    }
    let same_file = origin == ClipOrigin::Itself;
    match (file_key(track_path), file_key(found)) {
        (Ok(track), Ok(clip)) => Some(((track, clip), same_file)),
        (Err(err), _) | (_, Err(err)) => {
            tracing::warn!(%err, "clip alignment: file metadata unreadable");
            None
        }
    }
}

/// Put library track `track_id` on its clip at `clip_path` (the path its
/// lookup handed out), as request `request` (an id the frontend picks, for
/// [`cancel_clip_alignment`]). `Ok(None)` only when the request was stopped:
/// the frontend then keeps waiting rather than say the lyrics cannot be
/// matched. Everything else answers an alignment, one not to follow when
/// there is nothing to align — the track is not a local library file, the
/// clip is not the one its lookup finds, either file could not be decoded,
/// or the files are too short to match (under ten seconds).
#[tauri::command]
pub async fn align_track_clip(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    jobs: tauri::State<'_, ClipAlignJobs>,
    track_id: i64,
    clip_path: String,
    request: u32,
) -> AppResult<Option<ClipAlignment>> {
    // Taken before the first await: a clip closed while the database or a
    // sleeping drive answers must find something to cancel.
    let slot = jobs.slot(request);
    if slot.cancelled() {
        return Ok(None);
    }
    let row: Option<(String, Option<String>)> = {
        let pool = state.require_profile_pool().await?;
        sqlx::query_as("SELECT file_path, title FROM track WHERE id = ?")
            .bind(track_id)
            .fetch_optional(&*pool)
            .await?
    };
    let Some((file_path, title)) = row else {
        return Ok(Some(ClipAlignment::NOT_FOLLOWED));
    };
    if waveflow_core::network_locator::is_locator(&file_path) {
        return Ok(Some(ClipAlignment::NOT_FOLLOWED));
    }
    // A listing or two and a few header reads, then two metadata reads:
    // off the runtime, the folder can be a spun-down drive.
    let found = tokio::task::spawn_blocking(move || lookup(PathBuf::from(file_path), &clip_path))
        .await
        .map_err(|e| AppError::Other(format!("clip alignment task panicked: {e}")))?;
    if slot.cancelled() {
        return Ok(None);
    }
    let Some((key, same_file)) = found else {
        return Ok(Some(ClipAlignment::NOT_FOLLOWED));
    };
    if same_file {
        return Ok(Some(ClipAlignment::SAME_FILE));
    }
    if let Some(found) = jobs.cached(&key) {
        return Ok(Some(found));
    }

    let flag = slot.flag.clone();
    let task = tasks::start(
        &app,
        TaskKind::ClipAlignment,
        0,
        tasks::cancel_fn({
            let flag = flag.clone();
            move || flag.store(true, Ordering::Release)
        }),
    );
    if let (Some(task), Some(title)) = (task.as_ref(), title) {
        task.detail(title);
    }
    let (track_path, clip_path) = (key.0 .0.clone(), key.1 .0.clone());
    let result = tokio::task::spawn_blocking(move || {
        let keep_going = || !flag.load(Ordering::Acquire);
        let song = align::features_file(&track_path, Source::Track, keep_going)?;
        let clip = align::features_file(&clip_path, Source::Clip, keep_going)?;
        align::align_until(&song, &clip, keep_going)
    })
    .await
    .map_err(|e| AppError::Other(format!("clip alignment task panicked: {e}")));
    drop(task);
    // A stop asked for during the matching ends it (`Cancelled`, nothing
    // remembered); one that came after it finished still stops the
    // request: the whole answer is kept for the next opening, not handed
    // back.
    let stopped = slot.cancelled();
    drop(slot);

    let found = match result? {
        Ok(Some(found)) => found,
        // Too short to match: nothing to follow, and nothing that a second
        // try would change.
        Ok(None) => {
            jobs.remember(key, ClipAlignment::NOT_FOLLOWED);
            return Ok((!stopped).then_some(ClipAlignment::NOT_FOLLOWED));
        }
        Err(AlignError::Cancelled) => return Ok(None),
        // Not remembered: a file that a moment's read error kept from
        // decoding may decode at the next opening.
        Err(AlignError::Failed(message)) => {
            tracing::warn!(%message, "clip alignment: decode failed");
            return Ok((!stopped).then_some(ClipAlignment::NOT_FOLLOWED));
        }
    };
    tracing::info!(
        offset_secs = found.offset_secs,
        speed = found.speed,
        score = found.score,
        margin = found.margin,
        coverage = found.coverage,
        confident = found.confident,
        "clip aligned on its track"
    );
    let answer = ClipAlignment {
        offset_ms: found.offset_secs * 1000.0,
        speed: found.speed,
        confident: found.confident,
    };
    jobs.remember(key, answer);
    Ok((!stopped).then_some(answer))
}

/// Stop alignment request `request`, running or still to arrive: the clip
/// it was for has closed, or the view no longer wants it.
#[tauri::command]
pub fn cancel_clip_alignment(jobs: tauri::State<'_, ClipAlignJobs>, request: u32) {
    jobs.cancel(request);
}

#[cfg(test)]
mod tests;
