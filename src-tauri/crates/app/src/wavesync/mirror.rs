//! The host's play queue as the session's (RFC-010 decision 3): there is one
//! playback, the host's, and every guest hears it.
//!
//! A task per hosted session reads the host's own queue and player and hands
//! them to [`Host::mirror`](waveflow_core::wavesync::Host::mirror), which
//! turns any difference into one op. So every ordinary gesture of the host
//! (play a track, an album, a playlist; add to the queue; play next; skip,
//! seek, pause) reaches the guests without a WaveSync path of its own.
//!
//! - **The queue** is read again when it may have changed: a
//!   `player:queue-changed` or `player:track-changed` event, the track under
//!   the player changing, and every few seconds anyway (a reorder that
//!   emits nothing). The session shows a window of it: a few tracks played,
//!   what plays, and what follows, capped.
//! - **The playback** is read from the engine's atomics. A new anchor goes
//!   out when the track, the play / pause state or the position as the
//!   guests predict it ([`Anchor::position_at`]) is off by more than
//!   [`ANCHOR_SLACK_MS`]: a seek, a stall, or the slow drift of two clocks.
//! - **An entry** is one queue row, and keeps its id while the row stays, so
//!   a guest reading it carries on through a reorder; a row that comes back
//!   later is a new entry.
//!
//! A track on a network share or in DSD is listed, and refused when read
//! (decision 10): what plays then is silence for the guests, said in their
//! panel.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sqlx::Row;
use tauri::{AppHandle, Listener, Manager};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;
use waveflow_core::lan;
use waveflow_core::network_locator;
use waveflow_core::wavesync::frame::{Frame, ReadFailure, ReadRequest};
use waveflow_core::wavesync::{
    Anchor, Entry, EntryId, Gain, NextTransition, ParticipantId, Transition, MAX_FILE_BYTES,
};

use super::host::HostSide;
use super::{Tx, WaveSync};
use crate::audio::state::PlayerState;
use crate::audio::AudioEngine;
use crate::state::AppState;

/// How often the player is looked at.
const TICK: Duration = Duration::from_millis(250);

/// How often the queue is read again when nothing said it changed.
const QUEUE_EVERY: Duration = Duration::from_secs(3);

/// Tracks already played that the session keeps listed.
const PLAYED_SHOWN: usize = 10;

/// Tracks after what plays that the session lists: with those played, the
/// most the protocol's queue holds to play.
const UPCOMING_SHOWN: usize = waveflow_core::wavesync::MAX_UPCOMING - PLAYED_SHOWN;

/// How far the guests' prediction of the position may be off before a new
/// anchor goes out: under the guests' own drift line, so a correction from
/// here never makes them seek for nothing.
const ANCHOR_SLACK_MS: u64 = 250;

/// Containers a stream read by range cannot play yet (decision 10).
const DSD: &[&str] = &["dsd", "dsf", "dff"];

/// A file that could not be looked at (gone, a disk asleep) is looked at
/// again after this, not at every tick.
const RETRY_UNREADABLE: Duration = Duration::from_secs(30);

/// Ranged reads one guest may have in flight on the host, and all guests
/// together: past them a read is refused at once, and the guest asks it again
/// for a while (`stream::ReadPort::read`). Covers are counted apart
/// (`covers::CoverSlot`), so they never take this room.
const READS_PER_GUEST: usize = 4;
const READS_IN_ALL: usize = 16;

/// What the host knows about a track of its queue.
#[derive(Clone)]
struct Track {
    /// The entry without its id.
    entry: Entry,
    /// The file to serve, or `None` when it cannot be read by range.
    path: Option<super::stream::ServedFile>,
    /// Its cover, which the guests ask for by the entry (lot 6).
    cover: Option<super::covers::OwnCover>,
    /// When to look at the file again: set when it could not be looked at,
    /// never for a format that is not served.
    retry_at: Option<Instant>,
}

/// One row of the host's queue.
struct QueueRow {
    row: i64,
    track: i64,
}

/// The host side's memory of the queue it mirrors.
#[derive(Default)]
pub(super) struct Mirrored {
    /// Queue row → its entry.
    rows: HashMap<i64, EntryId>,
    /// Entry → queue index, for a guest's "play this one".
    pub index: HashMap<EntryId, i64>,
    /// Entry → the file it serves.
    pub paths: HashMap<EntryId, super::stream::ServedFile>,
    /// Entry → its cover's artwork file.
    pub covers: HashMap<EntryId, PathBuf>,
}

impl Mirrored {
    /// Take `row` for `entry`, serving `file`: a session handed over to this
    /// machine (lot 7) keeps the ids its own tracks had, while the row still
    /// serves the file they were announced with.
    pub fn adopt(
        &mut self,
        row: i64,
        entry: EntryId,
        file: super::stream::ServedFile,
        cover: Option<PathBuf>,
    ) {
        self.rows.insert(row, entry);
        self.paths.insert(entry, file);
        if let Some(cover) = cover {
            self.covers.insert(entry, cover);
        }
    }

    /// The queue row `entry` stands for: what a jump to it keeps hold of,
    /// whatever index the row has by then.
    pub fn row_of(&self, entry: EntryId) -> Option<i64> {
        self.rows
            .iter()
            .find_map(|(&row, &e)| (e == entry).then_some(row))
    }
}

/// Start mirroring the host's queue for the session `generation`.
pub(super) fn spawn(app: &AppHandle, generation: u64) {
    let dirty = Arc::new(AtomicBool::new(true));
    let wake = Arc::new(Notify::new());
    let mut listeners = Vec::new();
    for event in ["player:queue-changed", "player:track-changed"] {
        let dirty = Arc::clone(&dirty);
        let wake = Arc::clone(&wake);
        listeners.push(app.listen_any(event, move |_| {
            dirty.store(true, Ordering::Release);
            wake.notify_one();
        }));
    }
    // A guest's add or removal wakes the mirror at once.
    let Some(redescribe) = app.state::<WaveSync>().with_host(generation, |side| {
        side.mirror_wake = Some(Arc::clone(&wake));
        Arc::clone(&side.mirror_redescribe)
    }) else {
        for id in listeners {
            app.unlisten(id);
        }
        return;
    };
    // A track edited, moved or relinked keeps its id: what was read of it
    // (its file above all) is read again.
    for event in ["library:rescanned", "track:updated"] {
        let dirty = Arc::clone(&dirty);
        let redescribe = Arc::clone(&redescribe);
        let wake = Arc::clone(&wake);
        listeners.push(app.listen_any(event, move |_| {
            redescribe.store(true, Ordering::Release);
            dirty.store(true, Ordering::Release);
            wake.notify_one();
        }));
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        run(&app, generation, &dirty, &redescribe, &wake).await;
        for id in listeners {
            app.unlisten(id);
        }
    });
}

async fn run(
    app: &AppHandle,
    generation: u64,
    dirty: &AtomicBool,
    redescribe: &AtomicBool,
    wake: &Notify,
) {
    let ws = app.state::<WaveSync>();
    let engine = app.state::<Arc<AudioEngine>>();
    let mut tracks: HashMap<i64, Track> = HashMap::new();
    let mut described_at: Option<Instant> = None;
    let mut queue: Vec<QueueRow> = Vec::new();
    let mut current: usize = 0;
    let mut read_at: Option<Instant> = None;
    let mut last_track: i64 = 0;
    // Counts the queue's reads, so the rows are indexed once per read.
    let mut read_count: u64 = 0;
    loop {
        let track_now = engine.shared().current_track_id.load(Ordering::Acquire);
        let stale = !read_at.is_some_and(|t| t.elapsed() < QUEUE_EVERY);
        // Described again at most once a queue read: a file that keeps
        // failing does not have the window read again at every request.
        let again = redescribe.load(Ordering::Acquire)
            && !described_at.is_some_and(|t| t.elapsed() < QUEUE_EVERY);
        if again {
            redescribe.store(false, Ordering::Release);
            described_at = Some(Instant::now());
        }
        if dirty.swap(false, Ordering::AcqRel) || stale || again || track_now != last_track {
            last_track = track_now;
            // A read that failed (the database busy a moment) keeps the last
            // one: an empty queue would revoke what the guests are reading.
            if let Some((rows, index)) = read_queue(app).await {
                queue = rows;
                current = index;
                read_count += 1;
            }
            read_at = Some(Instant::now());
            let now = Instant::now();
            tracks.retain(|_, t| !t.retry_at.is_some_and(|at| at <= now));
            let missing: Vec<i64> = window(&queue, current)
                .iter()
                .map(|r| r.track)
                .filter(|t| again || !tracks.contains_key(t))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !missing.is_empty() {
                // Described afresh beside the last descriptions, which stay
                // for whatever could not be read now (the database busy a
                // moment): a guest's read must not find a file gone that
                // is still there. Asked again at the next queue read.
                let mut fresh = HashMap::new();
                if !describe(app, &missing, &mut fresh).await && again {
                    redescribe.store(true, Ordering::Release);
                }
                tracks.extend(fresh);
            }
            // Keep only what the window may show again soon.
            let shown: HashSet<i64> = window(&queue, current).iter().map(|r| r.track).collect();
            tracks.retain(|t, _| shown.contains(t));
        }

        let shared = engine.shared();
        let player_track = shared.current_track_id.load(Ordering::Acquire);
        let state = shared.state();
        let position = shared.current_position_ms();
        let settings = Settings::read(shared, player_track);
        let published = ws.with_host(generation, |side| {
            publish(
                side,
                &queue,
                read_count,
                current,
                &tracks,
                player_track,
                state,
                position,
                &settings,
            )
        });
        let Some((changed, stalled)) = published else {
            return;
        };
        if changed {
            ws.emit(app);
        }
        // The host's decoder asked for its next track: if a guest's track
        // comes next, or a row after one, the session hands it over, and
        // again when the guests change the queue meanwhile.
        if settings.next_wanted {
            let session_says = super::guests::host_prepare_next(app).await;
            // A guest's track handed as the next one was taken out: when
            // the session has nothing else to hand, the library queue does.
            let withdrawn = ws
                .with_host(generation, |side| {
                    side.guests.withdrawn_after.take().is_some()
                })
                .unwrap_or(false);
            if withdrawn && !session_says {
                crate::audio::next_track::revise_soon(app);
            }
        }
        // The guests' covers around the entry playing, asked of their owners.
        super::covers::want(app, generation);
        if let Some(track_id) = stalled {
            // A guest's track that would not play (its owner gone before
            // the bytes came): the queue moves on rather than stopping, if
            // that very load is still the one stuck.
            super::guests::host_turn_if_stalled(app, track_id).await;
        }
        tokio::select! {
            () = tokio::time::sleep(TICK) => {}
            () = wake.notified() => {}
        }
    }
}

/// The rows the session shows around `current`.
fn window(queue: &[QueueRow], current: usize) -> &[QueueRow] {
    let start = current.saturating_sub(PLAYED_SHOWN);
    let end = (current + UPCOMING_SHOWN).min(queue.len());
    queue.get(start..end).unwrap_or(&[])
}

/// The host's transition, read from its engine.
pub(super) struct Settings {
    gapless: bool,
    crossfade_ms: u32,
    smart: bool,
    automix: bool,
    next_wanted: bool,
    next_crossfade_ms: u32,
    next_same_album: bool,
    automix_fade: Option<(u64, u64)>,
}

impl Settings {
    fn read(shared: &crate::audio::state::SharedPlayback, player_track: i64) -> Self {
        Self {
            gapless: shared.gapless_enabled.load(Ordering::Acquire),
            crossfade_ms: shared.crossfade_ms.load(Ordering::Acquire),
            smart: shared.smart_crossfade_enabled.load(Ordering::Acquire),
            automix: shared.automix.is_enabled(),
            next_wanted: shared.next_wanted.load(Ordering::Acquire),
            next_crossfade_ms: shared.pending_next_crossfade_ms.load(Ordering::Acquire),
            next_same_album: shared.pending_next_same_album.load(Ordering::Acquire),
            automix_fade: shared.automix.plan_after(player_track),
        }
    }
}

/// How long a guest's track may sit unplayable before the queue moves on.
const STALLED_AFTER: Duration = Duration::from_secs(4);

/// Hand the queue (the host's rows, the guests' tracks in their place) and
/// the player to the session: whether anything changed, and whether a
/// guest's track is stuck.
#[allow(clippy::too_many_arguments)]
fn publish(
    side: &mut HostSide,
    queue: &[QueueRow],
    read_count: u64,
    current: usize,
    tracks: &HashMap<i64, Track>,
    player_track: i64,
    state: PlayerState,
    position: u64,
    settings: &Settings,
) -> (bool, Option<i64>) {
    // What the guests' tracks are placed against.
    let guests = &mut side.guests;
    if guests.indexed_read != read_count {
        guests.row_index = queue.iter().enumerate().map(|(i, r)| (r.row, i)).collect();
        guests.indexed_read = read_count;
    }
    guests.current_row = queue.get(current).map(|r| r.row);
    guests.last_row = queue.last().map(|r| r.row);
    guests.reanchor();
    // The host moved off a guest's track by a gesture of its own (a track
    // picked, an album started): that track is over.
    let mut stalled = None;
    if let Some(p) = guests.playing {
        let settled = p.started.elapsed() > Duration::from_secs(2);
        if p.track_id != player_track && settled {
            guests.remove(p.entry);
            guests.playing = None;
        } else if p.track_id == player_track
            && state == PlayerState::Idle
            && p.started.elapsed() > STALLED_AFTER
        {
            stalled = Some(p.track_id);
        }
    }
    // A guest's track plays: the one the session started, or the one the
    // decoder just handed off to before the session heard of it.
    let on_guest = guests
        .playing
        .filter(|p| p.track_id == player_track)
        .map(|p| p.entry)
        .or_else(|| {
            guests
                .pending_next
                .filter(|p| p.track_id == player_track)
                .and_then(|p| p.entry)
        });
    // The decoder handed off to the next row before the queue's cursor
    // moved (a gapless or faded change): that row plays.
    let current = match (queue.get(current), queue.get(current + 1)) {
        (Some(row), Some(next))
            if on_guest.is_none()
                && player_track > 0
                && row.track != player_track
                && next.track == player_track =>
        {
            current + 1
        }
        _ => current,
    };

    let host_state = side.host.state();
    let present = |p: waveflow_core::wavesync::ParticipantId| {
        host_state
            .participant(p)
            .is_some_and(|p| p.state != waveflow_core::wavesync::ParticipantState::Away)
    };
    super::guests::set_next_is_a_guests(
        guests.playing.is_some()
            || guests
                .current_row
                .is_some_and(|row| guests.first_after_row(row, present).is_some()),
    );

    let start = current.saturating_sub(PLAYED_SHOWN);
    let end = (current + UPCOMING_SHOWN).min(queue.len());
    let rows = queue.get(start..end).unwrap_or(&[]);
    let mirrored = &mut side.mirrored;
    let mut entries = Vec::with_capacity(rows.len() + guests.items.len());
    let mut rows_now = HashMap::with_capacity(rows.len());
    let mut index = HashMap::with_capacity(rows.len());
    let mut paths = HashMap::new();
    let mut covers = HashMap::new();
    let mut own = HashMap::new();
    let mut cursor = None;
    // Waiting for the host's first row (its queue is empty).
    for item in guests.items.iter().filter(|g| g.after_row == 0) {
        if Some(item.entry.id) == on_guest {
            cursor = Some(entries.len());
        }
        entries.push(item.entry.clone());
    }
    for (i, row) in rows.iter().enumerate() {
        let is_current = start + i == current;
        if let Some(track) = tracks.get(&row.track) {
            // The row keeps its entry while it serves the file announced;
            // the file rewritten in place is another entry, so that no guest
            // reads one version after the other in the same stream.
            let id = match mirrored.rows.get(&row.row) {
                Some(id) if mirrored.paths.get(id) == track.path.as_ref() => *id,
                _ => EntryId::from_bytes(lan::random()),
            };
            rows_now.insert(row.row, id);
            index.insert(id, (start + i) as i64);
            if let Some(path) = &track.path {
                paths.insert(id, path.clone());
            }
            if let Some(cover) = &track.cover {
                covers.insert(id, cover.path.clone());
            }
            own.insert(id, row.track);
            if is_current && on_guest.is_none() {
                cursor = Some(entries.len());
            }
            let mut entry = track.entry.clone();
            entry.id = id;
            entries.push(entry);
        }
        // The guests' tracks that follow this row.
        for item in guests.items.iter().filter(|g| g.after_row == row.row) {
            if Some(item.entry.id) == on_guest {
                cursor = Some(entries.len());
            }
            entries.push(item.entry.clone());
        }
    }
    let cursor = cursor.unwrap_or(entries.len());
    // This machine's own tracks among the guests' (a session handed over to
    // it, lot 7): served from its files like its rows.
    for (id, file) in &guests.own_files {
        paths.insert(*id, file.file.clone());
        if let Some(cover) = &file.cover {
            covers.insert(*id, cover.clone());
        }
        own.insert(*id, file.track_id);
    }
    mirrored.rows = rows_now;
    mirrored.index = index;
    mirrored.paths = paths;
    mirrored.covers = covers;
    side.own = own;

    let now = side.now_ms();
    // What plays is the entry under the cursor: the host's row while the
    // player is on its track, or the guest's track the host plays.
    let playing_here = match (on_guest, queue.get(current)) {
        (Some(_), _) => true,
        (None, Some(row)) => row.track == player_track && player_track > 0,
        (None, None) => false,
    };
    // Loading counts as playing: the guests start opening the track while
    // the host does, and the first anchor after it corrects the position.
    let playing = matches!(state, PlayerState::Playing | PlayerState::Loading);
    let anchor = match entries.get(cursor) {
        Some(entry) if playing_here && state != PlayerState::Idle => {
            let held = side.host.state().anchor();
            let same = held.entry == Some(entry.id)
                && held.playing == playing
                && held.position_at(now).abs_diff(position) <= ANCHOR_SLACK_MS;
            if same {
                held
            } else {
                Anchor {
                    entry: Some(entry.id),
                    position_ms: position,
                    at_ms: now,
                    playing,
                }
            }
        }
        _ => {
            let held = side.host.state().anchor();
            if held.entry.is_none() {
                held
            } else {
                Anchor::idle(now)
            }
        }
    };
    let after = entries.get(cursor).map(|e| e.id);
    // Which entry the host's decoder goes to next: a guest's track the
    // session handed it, or the row at the queue position the library queue
    // (or the session, after a guest's track) handed it. By its position, not
    // its track: with repeat-one it is the entry playing, and a track that is
    // twice in the queue is two rows. `None` while the host has not settled
    // it for what plays (the guests then take the entry after theirs);
    // `Some(None)` when it goes to nothing the session shows: the end of the
    // queue, or a row outside the window shown.
    // The row at that position in this read of the queue, and only if it
    // still holds the track handed: after a reorder the position names
    // another row, and naming it would show the guests a track the decoder
    // was not given. Then the offer names nothing, and the guests follow the
    // host's change when it comes.
    let row_at = |position: i64, track: i64| {
        let row = queue
            .get(usize::try_from(position).ok()?)
            .filter(|r| r.track == track)?;
        side.mirrored.rows.get(&row.row).copied()
    };
    let next_entry = match side
        .guests
        .pending_next
        .filter(|p| p.after_track == player_track)
    {
        Some(p) => Some(
            p.entry
                .or_else(|| p.position.and_then(|at| row_at(at, p.track_id))),
        ),
        None => match super::guests::next_offered() {
            offered if offered.after == player_track => Some(
                offered
                    .next
                    .and_then(|(track, position)| row_at(position, track)),
            ),
            _ => None,
        },
    };
    let mut ops = side.host.mirror(entries, cursor, anchor);
    // How the host's player goes to the next track, for the guests' to do
    // the same (lot 5): its settings, and what it prepared after this entry.
    let transition = Transition {
        gapless: settings.gapless,
        crossfade_ms: settings.crossfade_ms,
        smart: settings.smart,
        automix: settings.automix,
        next: after
            .filter(|_| settings.next_wanted && playing_here)
            .zip(next_entry)
            .map(|(after, entry)| NextTransition {
                after,
                entry,
                crossfade_ms: settings.next_crossfade_ms,
                same_album: settings.next_same_album,
                automix_fade: settings.automix_fade,
            }),
    };
    ops.extend(side.host.set_transition(transition));
    side.broadcast(&ops, None);
    (!ops.is_empty(), stalled)
}

/// The host's queue rows in order, and the index of what plays.
async fn read_queue(app: &AppHandle) -> Option<(Vec<QueueRow>, usize)> {
    let state = app.state::<AppState>();
    let pool = state.require_profile_pool().await.ok()?;
    // The rows and the cursor in one statement, so one snapshot: a write
    // that moves both (an insert before what plays) is seen whole or not at
    // all, never the old rows under the new cursor.
    let rows = sqlx::query(
        "SELECT q.id, q.track_id, \
                (SELECT value FROM profile_setting WHERE key = 'queue.current_index') \
                  AS current \
         FROM queue_item q JOIN track t ON t.id = q.track_id \
         ORDER BY q.position",
    )
    .fetch_all(&*pool)
    .await
    .ok()?;
    let current = rows
        .first()
        .and_then(|r| r.get::<Option<String>, _>("current"))
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let rows: Vec<QueueRow> = rows
        .iter()
        .map(|r| QueueRow {
            row: r.get("id"),
            track: r.get("track_id"),
        })
        .collect();
    let current = usize::try_from(current).unwrap_or(0);
    let current = current.min(rows.len().saturating_sub(1));
    Some((rows, current))
}

/// Read what the session shows of `ids`, and whether each can be served.
/// `false` when some of `ids` could not be read (no profile, a query that
/// failed): a track that is not in the database is not one of them.
async fn describe(app: &AppHandle, ids: &[i64], into: &mut HashMap<i64, Track>) -> bool {
    let state = app.state::<AppState>();
    let Ok((pool, profile_id)) = state.require_profile_snapshot().await else {
        return false;
    };
    let mut complete = true;
    let artwork_dir = state.paths.profile_artwork_dir(profile_id);
    for &id in ids {
        let row = sqlx::query(
            r#"
            SELECT t.title, t.file_path, t.duration_ms, t.sample_rate, t.channels,
                   t.codec, t.container, t.file_size,
                   t.rg_track_gain_db, t.rg_track_peak, t.rg_album_gain_db, t.rg_album_peak,
                   al.title AS album_title,
                   aw.hash AS artwork_hash, aw.format AS artwork_format,
                   (SELECT GROUP_CONCAT(name, char(31)) FROM (
                      SELECT ar2.name FROM track_artist ta2
                      JOIN artist ar2 ON ar2.id = ta2.artist_id
                      WHERE ta2.track_id = t.id
                      ORDER BY ta2.position
                   )) AS artists
            FROM track t
            LEFT JOIN album al ON al.id = t.album_id
            LEFT JOIN artwork aw ON aw.id = COALESCE(al.artwork_id, t.artwork_id)
            WHERE t.id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(&*pool)
        .await;
        let row = match row {
            Ok(Some(row)) => row,
            Ok(None) => continue,
            Err(_) => {
                complete = false;
                continue;
            }
        };
        let file_path: String = row.get("file_path");
        let extension = std::path::Path::new(&file_path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let hint = [
            Some(extension.clone()),
            row.get::<Option<String>, _>("container"),
            row.get::<Option<String>, _>("codec"),
        ]
        .into_iter()
        .flatten()
        .map(|c| {
            c.to_ascii_lowercase()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(16)
                .collect::<String>()
        })
        .find(|c| !c.is_empty())
        .unwrap_or_else(|| "audio".into());
        // A share's file is not served at first, nor DSD, nor a file that is
        // gone or too large (decision 10).
        let excluded = network_locator::is_locator(&file_path)
            || DSD.contains(&extension.as_str())
            || DSD.contains(&hint.as_str());
        let served = if excluded {
            None
        } else {
            match tokio::fs::metadata(&file_path).await {
                Ok(m) if m.is_file() && m.len() > 0 && m.len() <= MAX_FILE_BYTES => Some(
                    super::stream::ServedFile::new(PathBuf::from(&file_path), &m),
                ),
                _ => None,
            }
        };
        let retry_at = (!excluded && served.is_none()).then(|| Instant::now() + RETRY_UNREADABLE);
        let artists: Option<String> = row.get("artists");
        let duration_ms: i64 = row.get("duration_ms");
        let cover = super::covers::OwnCover::of(
            &artwork_dir,
            row.get("artwork_hash"),
            row.get("artwork_format"),
        );
        let entry = Entry {
            id: EntryId::from_bytes([0; 16]),
            owner: ParticipantId(0),
            title: row.get("title"),
            artists: artists
                .map(|a| a.split('\u{1f}').map(str::to_string).collect())
                .unwrap_or_default(),
            album: row.get("album_title"),
            duration_ms: duration_ms.max(0) as u64,
            codec: hint,
            sample_rate: row
                .get::<Option<i64>, _>("sample_rate")
                .filter(|r| *r > 0)
                .map_or(44_100, |r| r as u32),
            channels: row
                .get::<Option<i64>, _>("channels")
                .filter(|c| (1..=8).contains(c))
                .map_or(2, |c| c as u16),
            size: served.as_ref().map_or(0, |served| served.size),
            full_hash: None,
            cover: cover.as_ref().map(|c| c.key.clone()),
            gain: Some(Gain {
                track_gain_db: row
                    .get::<Option<f64>, _>("rg_track_gain_db")
                    .map(|v| v as f32),
                track_peak: row.get::<Option<f64>, _>("rg_track_peak").map(|v| v as f32),
                album_gain_db: row
                    .get::<Option<f64>, _>("rg_album_gain_db")
                    .map(|v| v as f32),
                album_peak: row.get::<Option<f64>, _>("rg_album_peak").map(|v| v as f32),
            }),
        };
        into.insert(
            id,
            Track {
                entry,
                path: served,
                cover,
                retry_at,
            },
        );
    }
    complete
}

/// Reads in flight on the host, all guests together.
static READS_ALL: AtomicUsize = AtomicUsize::new(0);

/// A read in flight, counted against its guest and against all of them until
/// it is dropped.
pub(super) struct InFlight(Arc<AtomicUsize>);

impl InFlight {
    pub(super) fn take(guest: &Arc<AtomicUsize>) -> Option<Self> {
        if guest.fetch_add(1, Ordering::AcqRel) >= READS_PER_GUEST {
            guest.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        if READS_ALL.fetch_add(1, Ordering::AcqRel) >= READS_IN_ALL {
            READS_ALL.fetch_sub(1, Ordering::AcqRel);
            guest.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(Arc::clone(guest)))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
        READS_ALL.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A guest's ranged read: the bytes, or why not, sent back on `tx`. The file
/// is read off the session's lock, on a blocking thread, within the reads
/// `in_flight` allows that guest.
pub(super) fn serve_read(
    app: &AppHandle,
    generation: u64,
    tx: Tx,
    in_flight: &Arc<AtomicUsize>,
    request: ReadRequest,
) {
    let ws = app.state::<WaveSync>();
    let found = ws.with_host(generation, |side| {
        let entry = side.host.state().readable(request.entry)?.clone();
        let source = match side.mirrored.paths.get(&request.entry) {
            Some(path) => Source::File(path.clone()),
            // A guest's track: its owner serves it, the host relays it.
            None => Source::Relay(Arc::clone(side.guest_ports.get(&entry.owner)?)),
        };
        Some((entry, source))
    });
    let app = app.clone();
    let fail = |failure| {
        let _ = tx.send(Message::binary(
            Frame::Fail {
                req: request.req,
                failure,
            }
            .encode(),
        ));
    };
    let Some(Some((entry, source))) = found else {
        fail(ReadFailure::Gone);
        return;
    };
    let span = match request.span(&entry) {
        Ok(span) => span,
        Err(failure) => {
            fail(failure);
            return;
        }
    };
    let Some(slot) = InFlight::take(in_flight) else {
        fail(ReadFailure::Unavailable);
        return;
    };
    tauri::async_runtime::spawn_blocking(move || {
        let _slot = slot;
        let read = match &source {
            Source::File(served) => super::stream::read_file_span(served, request.offset, span),
            Source::Relay(port) => relay(port, &entry, request.offset, span),
        };
        // A file that is not where, or what, it was described as (moved and
        // relinked, rewritten): the mirror reads its row again.
        if matches!(source, Source::File(_))
            && matches!(read, Err(ReadFailure::Unavailable | ReadFailure::Changed))
        {
            app.state::<WaveSync>()
                .with_host(generation, |side| side.redescribe());
        }
        let frame = match read {
            Ok(bytes) => Frame::Data {
                req: request.req,
                bytes,
            },
            Err(failure) => Frame::Fail {
                req: request.req,
                failure,
            },
        };
        let _ = tx.send(Message::binary(frame.encode()));
    });
}

/// Where the bytes of a readable entry come from.
enum Source {
    File(super::stream::ServedFile),
    Relay(Arc<super::stream::ReadPort>),
}

/// `span` bytes of a guest's `entry` from `offset`, asked of its owner.
fn relay(
    port: &super::stream::ReadPort,
    entry: &Entry,
    offset: u64,
    span: u64,
) -> Result<Vec<u8>, ReadFailure> {
    let len = u32::try_from(span).map_err(|_| ReadFailure::OutOfRange)?;
    if len == 0 {
        return Ok(Vec::new());
    }
    match port.read(entry.id, offset, len) {
        Ok(bytes) if bytes.len() as u64 == span => Ok(bytes),
        Ok(_) => Err(ReadFailure::Changed),
        Err(_) => Err(ReadFailure::Unavailable),
    }
}
