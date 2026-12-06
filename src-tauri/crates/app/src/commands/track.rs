use serde::{Deserialize, Serialize};
use std::path::Path;

use waveflow_core::{
    domain::track::TrackRow,
    repository::{
        sqlite::{
            search::{fts5_expression, like_patterns, LIKE_TERM_BINDS, LIKE_TERM_CLAUSE},
            SqliteTrackRepository,
        },
        track::{SortDirection, TrackListFilter, TrackRepository, TrackSort, TrackSortColumn},
    },
    search::{plan_search, SearchPlan},
};

use crate::{error::AppResult, state::AppState};
// The plain-data DTOs (`Track`, `TrackListItem`, `ListTracksResponse`)
// + the joined `TrackRow` query target live in
// `waveflow_core::domain::track` since step 5.d. Re-exported here so
// existing call sites (`crate::commands::track::TrackRow`) keep
// resolving.
pub use waveflow_core::domain::track::{ListTracksResponse, Track, TrackListItem};

/// Build the slim row + check thumbnail existence in one pass. Shared
/// between every bulk endpoint so the conversion stays in lockstep; the
/// caller builds one [`ThumbnailIndex`](crate::thumbnails::ThumbnailIndex)
/// for the whole batch.
pub fn track_list_item_from_row(
    row: TrackRow,
    thumbs: &crate::thumbnails::ThumbnailIndex,
) -> TrackListItem {
    let (artwork_has_1x, artwork_has_2x) = match row.artwork_hash.as_deref() {
        Some(hash) => {
            let (p1, p2) = thumbs.paths_for(hash);
            (p1.is_some(), p2.is_some())
        }
        None => (false, false),
    };
    TrackListItem {
        id: row.id,
        library_id: row.library_id,
        title: row.title,
        album_id: row.album_id,
        album_title: row.album_title,
        artist_id: row.artist_id,
        artist_name: row.artist_name,
        artist_ids: row.artist_ids,
        duration_ms: row.duration_ms,
        track_number: row.track_number,
        disc_number: row.disc_number,
        year: row.year,
        bitrate: row.bitrate,
        sample_rate: row.sample_rate,
        channels: row.channels,
        bit_depth: row.bit_depth,
        codec: row.codec,
        musical_key: row.musical_key,
        file_path: row.file_path,
        file_size: row.file_size,
        added_at: row.added_at,
        artwork_hash: row.artwork_hash,
        artwork_format: row.artwork_format,
        artwork_has_1x,
        artwork_has_2x,
        rating: row.rating,
    }
}

/// Inflate a [`TrackRow`] into the frontend-facing [`Track`] by
/// resolving the artwork hash + format against the per-profile artwork
/// directory. Shared between every single-track endpoint
/// (`get_track`, `search_tracks`, `search_tracks_advanced`).
pub fn track_from_row(row: TrackRow, artwork_dir: &Path) -> Track {
    let (artwork_path, artwork_path_1x, artwork_path_2x) =
        match (row.artwork_hash.as_deref(), row.artwork_format.as_deref()) {
            (Some(hash), Some(format)) => {
                let full = artwork_dir
                    .join(format!("{}.{}", hash, format))
                    .to_string_lossy()
                    .to_string();
                let (p1, p2) = crate::thumbnails::thumbnail_paths_for(artwork_dir, hash);
                (Some(full), p1, p2)
            }
            _ => (None, None, None),
        };
    Track {
        id: row.id,
        library_id: row.library_id,
        title: row.title,
        album_id: row.album_id,
        album_title: row.album_title,
        artist_id: row.artist_id,
        artist_name: row.artist_name,
        artist_ids: row.artist_ids,
        duration_ms: row.duration_ms,
        track_number: row.track_number,
        disc_number: row.disc_number,
        year: row.year,
        bitrate: row.bitrate,
        sample_rate: row.sample_rate,
        channels: row.channels,
        bit_depth: row.bit_depth,
        codec: row.codec,
        musical_key: row.musical_key,
        file_path: row.file_path,
        file_size: row.file_size,
        added_at: row.added_at,
        artwork_path,
        artwork_path_1x,
        artwork_path_2x,
        rating: row.rating,
    }
}

/// Parse the wire-format `order_by` / `direction` strings into a
/// typed [`TrackSort`]. Unknown values fall back to the column /
/// direction defaults. Kept in app because the wire format is a
/// frontend contract.
fn parse_sort(order_by: Option<&str>, direction: Option<&str>) -> TrackSort {
    let column = match order_by {
        Some("title") => TrackSortColumn::Title,
        Some("artist") => TrackSortColumn::Artist,
        Some("album") => TrackSortColumn::Album,
        Some("duration_ms") => TrackSortColumn::DurationMs,
        Some("year") => TrackSortColumn::Year,
        Some("added_at") => TrackSortColumn::AddedAt,
        Some("rating") => TrackSortColumn::Rating,
        _ => TrackSortColumn::Default,
    };
    let direction = match direction {
        Some(d) if d.eq_ignore_ascii_case("asc") => Some(SortDirection::Asc),
        Some(d) if d.eq_ignore_ascii_case("desc") => Some(SortDirection::Desc),
        _ => None,
    };
    TrackSort { column, direction }
}

/// List tracks. When `library_id` is `Some`, only tracks from that library
/// are returned. When `None`, tracks across **all** libraries are shown —
/// the "Ma musique" mode where the concept of multiple libraries is hidden
/// from the user.
///
/// `order_by` and `direction` map to a whitelisted `ORDER BY` clause via
/// [`parse_sort`] + `repository::sqlite::track::order_clause`.
///
/// `artist_id` restricts to one artist's tracks, matched by row id (see
/// `TrackListFilter::artist_id`) — the artist page's list.
#[tauri::command]
pub async fn list_tracks(
    state: tauri::State<'_, AppState>,
    library_id: Option<i64>,
    order_by: Option<String>,
    direction: Option<String>,
    artist_id: Option<i64>,
) -> AppResult<ListTracksResponse> {
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    let artwork_dir = state.paths.profile_artwork_dir(profile_id);

    let sort = parse_sort(order_by.as_deref(), direction.as_deref());
    let rows = SqliteTrackRepository::new((*pool).clone())
        .list(
            TrackListFilter {
                library_id,
                artist_id,
            },
            sort,
        )
        .await?;

    // The thumbnail flags are blocking I/O — one directory listing for a
    // large batch, a probe per file for a small one. Hand the batch off
    // to the blocking pool in one hop rather than spawning per row.
    let artwork_dir_for_blocking = artwork_dir.clone();
    let items = tokio::task::spawn_blocking(move || {
        let thumbs = crate::thumbnails::ThumbnailIndex::new(
            &artwork_dir_for_blocking,
            rows.iter().filter(|r| r.artwork_hash.is_some()).count(),
        );
        rows.into_iter()
            .map(|row| track_list_item_from_row(row, &thumbs))
            .collect()
    })
    .await
    .map_err(|e| crate::error::AppError::Other(format!("list_tracks join: {e}")))?;

    Ok(ListTracksResponse {
        artwork_base: artwork_dir.to_string_lossy().into_owned(),
        items,
    })
}

/// Fetch a single track by id with the same joined shape as
/// `list_tracks`. Used by the Properties modal to refresh its local
/// state after a tag / cover edit so the user sees the change without
/// closing the dialog. Returns `None` when the id was deleted between
/// the open and the refetch (race-tolerant).
#[tauri::command]
pub async fn get_track(
    state: tauri::State<'_, AppState>,
    track_id: i64,
) -> AppResult<Option<Track>> {
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    let artwork_dir = state.paths.profile_artwork_dir(profile_id);

    let row = SqliteTrackRepository::new((*pool).clone())
        .get(track_id)
        .await?;
    Ok(row.map(|row| track_from_row(row, &artwork_dir)))
}

/// The genres linked to a track, in display order.
///
/// The properties dialog needs them to *pre-fill* its genre input. It
/// used to open that input empty and send it back on every save, which
/// read as "the user cleared the genre" and wiped it from the file and
/// from `track_genre` — a rescan could not undo it because the file no
/// longer carried the value either.
///
/// Every genre the track carries (#729), ordered by name: `track_genre`
/// keeps no position, and the dialog joins them with `"; "`.
#[tauri::command]
pub async fn get_track_genres(
    state: tauri::State<'_, AppState>,
    track_id: i64,
) -> AppResult<Vec<String>> {
    let pool = state.require_profile_pool().await?;
    let names = sqlx::query_scalar::<_, String>(
        "SELECT g.name
           FROM track_genre tg
           JOIN genre g ON g.id = tg.genre_id
          WHERE tg.track_id = ?
          ORDER BY g.name COLLATE FOLD",
    )
    .bind(track_id)
    .fetch_all(&*pool)
    .await?;
    Ok(names)
}

/// The artists credited on a track, in credit order.
///
/// The properties dialog pre-fills its artist field with these, joined
/// with `"; "` — the only separator `split_artist_name` splits on. The
/// row's `artist_name` is joined with `", "` for display, so a dialog
/// that echoed it back turned "A" and "B" into one artist named "A, B"
/// on any save, title-only ones included.
#[tauri::command]
pub async fn get_track_artists(
    state: tauri::State<'_, AppState>,
    track_id: i64,
) -> AppResult<Vec<String>> {
    let pool = state.require_profile_pool().await?;
    let names = sqlx::query_scalar::<_, String>(
        "SELECT ar.name
           FROM track_artist ta
           JOIN artist ar ON ar.id = ta.artist_id
          WHERE ta.track_id = ?
          ORDER BY ta.position",
    )
    .bind(track_id)
    .fetch_all(&*pool)
    .await?;
    Ok(names)
}

/// The two credits the properties dialog edits that the `Track` row does
/// not carry.
#[derive(Debug, Serialize)]
pub struct TrackCredits {
    /// The album's Album Artist, as `album.album_artist` holds it — the
    /// tag that keyed its grouping. `None` when the album took its artist
    /// from a track's first artist, which is no Album Artist at all.
    pub album_artist: Option<String>,
    /// The composer, from the `track_tag` row the scanner fills.
    pub composer: Option<String>,
}

/// The Album Artist and the composer of a track, to pre-fill the
/// properties dialog with. Like the genres and the credits, a field that
/// opened empty would be sent back as "clear it" — so the dialog gets the
/// stored values and sends a field only when it changed.
#[tauri::command]
pub async fn get_track_credits(
    state: tauri::State<'_, AppState>,
    track_id: i64,
) -> AppResult<TrackCredits> {
    let pool = state.require_profile_pool().await?;
    let (album_artist, composer) = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT (SELECT al.album_artist
                   FROM track t JOIN album al ON al.id = t.album_id
                  WHERE t.id = ?1),
                (SELECT value FROM track_tag WHERE track_id = ?1 AND key = ?2)",
    )
    .bind(track_id)
    .bind(waveflow_core::scanner::extra_tags::COMPOSER_KEY)
    .fetch_one(&*pool)
    .await?;
    Ok(TrackCredits {
        album_artist,
        composer,
    })
}

/// Text search over title / album / artist, up to 50 tracks.
///
/// The shape of the query — which route it takes, how each term is
/// quoted or escaped — is decided by [`waveflow_core::search::plan_search`],
/// which is where the reasoning lives. Since #579 a term matches
/// anywhere in a field rather than only at its start, which is what
/// makes a Chinese title findable by its middle characters.
#[tauri::command]
pub async fn search_tracks(
    state: tauri::State<'_, AppState>,
    query: String,
) -> AppResult<Vec<Track>> {
    let Some(plan) = plan_search(&query) else {
        return Ok(vec![]);
    };
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    let artwork_dir = state.paths.profile_artwork_dir(profile_id);

    let rows = SqliteTrackRepository::new((*pool).clone())
        .search(&plan, 50)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| track_from_row(row, &artwork_dir))
        .collect())
}

/// Optional multi-criteria filters layered on top of the FTS5 search.
///
/// Every field is `Option`: when `None`, the corresponding clause is
/// omitted entirely. The `query` field is itself optional so the command
/// doubles as a pure-filter browse when the search box is empty (the
/// user just wants to filter the whole library by genre/year/format).
///
/// All filters are AND-combined. Within a multi-value filter
/// (`genre_ids`, `formats`) the values are OR-combined (at least one
/// must match).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SearchFilters {
    pub query: Option<String>,
    pub genre_ids: Option<Vec<i64>>,
    pub year_min: Option<i64>,
    pub year_max: Option<i64>,
    pub bpm_min: Option<f64>,
    pub bpm_max: Option<f64>,
    pub duration_min_ms: Option<i64>,
    pub duration_max_ms: Option<i64>,
    pub formats: Option<Vec<String>>,
    pub min_sample_rate: Option<i64>,
    pub min_bit_depth: Option<i64>,
    /// Convenience flag: equivalent to `min_sample_rate >= 48000 AND
    /// min_bit_depth >= 24`. Applied in addition to (and intersected
    /// with) the explicit min_* fields if both are set.
    pub hi_res_only: Option<bool>,
    pub liked_only: Option<bool>,
}

/// Advanced search combining FTS5 full-text matching with structured
/// filters (genre, year, BPM, duration, format, Hi-Res, …).
///
/// Returns up to 200 rows (vs. 50 for the simple `search_tracks`)
/// because users often want to browse the result of a filter-only
/// query. Ordering: FTS rank when a query is supplied, otherwise the
/// canonical "Artist → Album → Disc → Track" order.
///
/// SQL is built dynamically here (still app-side) — the shape is too
/// client-specific to commit to a stable core trait method before the
/// future server defines its own filter language.
#[tauri::command]
pub async fn search_tracks_advanced(
    state: tauri::State<'_, AppState>,
    filters: SearchFilters,
) -> AppResult<Vec<Track>> {
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    let artwork_dir = state.paths.profile_artwork_dir(profile_id);

    // Empty / whitespace → pure-filter mode, no text clause at all.
    let plan: Option<SearchPlan> = filters.query.as_deref().and_then(plan_search);

    let mut sql = String::with_capacity(1024);
    sql.push_str(concat!(
        "SELECT t.id, t.library_id, t.title,\n\
                t.album_id,\n\
                al.title AS album_title,\n\
                t.primary_artist AS artist_id,\n\
                (SELECT GROUP_CONCAT(name, ', ') FROM (\n\
                   SELECT ar2.name FROM track_artist ta2\n\
                   JOIN artist ar2 ON ar2.id = ta2.artist_id\n\
                   WHERE ta2.track_id = t.id\n\
                   ORDER BY ta2.position\n\
                )) AS artist_name,\n\
                (SELECT GROUP_CONCAT(id, ',') FROM (\n\
                   SELECT ta2.artist_id AS id FROM track_artist ta2\n\
                   WHERE ta2.track_id = t.id\n\
                   ORDER BY ta2.position\n\
                )) AS artist_ids,\n\
                t.duration_ms, t.track_number, t.disc_number, t.year,\n\
                t.bitrate, t.sample_rate, t.channels,\n\
                t.bit_depth, t.codec, ",
        waveflow_core::effective_musical_key_sql!(),
        " AS musical_key,\n\
                t.file_path, t.file_size, t.added_at,\n\
                aw.hash   AS artwork_hash,\n\
                aw.format AS artwork_format,\n\
                t.rating  AS rating\n",
    ));

    // Only the MATCH route needs the index table joined in; the LIKE
    // route reads the real columns, which the joins below already bring.
    if matches!(plan, Some(SearchPlan::Indexed(_))) {
        sql.push_str("FROM track_fts fts JOIN track t ON t.id = fts.rowid\n");
    } else {
        sql.push_str("FROM track t\n");
    }
    sql.push_str(
        "LEFT JOIN album   al ON al.id = t.album_id\n\
         LEFT JOIN artist  ar ON ar.id = t.primary_artist\n\
         LEFT JOIN artwork aw ON aw.id = COALESCE(al.artwork_id, t.artwork_id)\n",
    );

    // Bind values are pushed in the same order as their `?` placeholders
    // appear in the SQL string. We use sqlx::Any-style binds via
    // `query_as::<_, TrackRow>` and `.bind(...)` chain at the end.
    enum Bind {
        Str(String),
        Int(i64),
        Real(f64),
    }
    let mut binds: Vec<Bind> = Vec::new();

    sql.push_str("WHERE t.is_available = 1\n");
    match &plan {
        Some(SearchPlan::Indexed(terms)) => {
            sql.push_str("  AND track_fts MATCH ?\n");
            binds.push(Bind::Str(fts5_expression(terms)));
        }
        Some(p @ SearchPlan::Scanned(_)) => {
            for pattern in like_patterns(p) {
                sql.push_str("  AND ");
                sql.push_str(LIKE_TERM_CLAUSE);
                sql.push('\n');
                for _ in 0..LIKE_TERM_BINDS {
                    binds.push(Bind::Str(pattern.clone()));
                }
            }
        }
        None => {}
    }

    if let Some(ids) = filters.genre_ids.as_ref().filter(|v| !v.is_empty()) {
        let placeholders = vec!["?"; ids.len()].join(",");
        sql.push_str(&format!(
            "  AND EXISTS (SELECT 1 FROM track_genre tg WHERE tg.track_id = t.id AND tg.genre_id IN ({placeholders}))\n"
        ));
        for id in ids {
            binds.push(Bind::Int(*id));
        }
    }

    if let Some(y) = filters.year_min {
        sql.push_str("  AND COALESCE(t.year, al.year) >= ?\n");
        binds.push(Bind::Int(y));
    }
    if let Some(y) = filters.year_max {
        sql.push_str("  AND COALESCE(t.year, al.year) <= ?\n");
        binds.push(Bind::Int(y));
    }

    if filters.bpm_min.is_some() || filters.bpm_max.is_some() {
        // BPM is in track_analysis; require the row to exist when the
        // user filters by tempo.
        sql.push_str("  AND EXISTS (SELECT 1 FROM track_analysis ta WHERE ta.track_id = t.id\n");
        if let Some(b) = filters.bpm_min {
            sql.push_str("           AND ta.bpm >= ?\n");
            binds.push(Bind::Real(b));
        }
        if let Some(b) = filters.bpm_max {
            sql.push_str("           AND ta.bpm <= ?\n");
            binds.push(Bind::Real(b));
        }
        sql.push_str("       )\n");
    }

    if let Some(d) = filters.duration_min_ms {
        sql.push_str("  AND t.duration_ms >= ?\n");
        binds.push(Bind::Int(d));
    }
    if let Some(d) = filters.duration_max_ms {
        sql.push_str("  AND t.duration_ms <= ?\n");
        binds.push(Bind::Int(d));
    }

    if let Some(fmts) = filters.formats.as_ref().filter(|v| !v.is_empty()) {
        let (condition, values) =
            waveflow_core::audio_format::format_filter::formats_condition(fmts);
        sql.push_str(&format!("  AND {condition}\n"));
        binds.extend(values.into_iter().map(Bind::Str));
    }

    if let Some(sr) = filters.min_sample_rate {
        sql.push_str("  AND t.sample_rate >= ?\n");
        binds.push(Bind::Int(sr));
    }
    if let Some(bd) = filters.min_bit_depth {
        sql.push_str("  AND t.bit_depth >= ?\n");
        binds.push(Bind::Int(bd));
    }
    if filters.hi_res_only.unwrap_or(false) {
        sql.push_str("  AND t.sample_rate >= 48000 AND t.bit_depth >= 24\n");
    }

    if filters.liked_only.unwrap_or(false) {
        sql.push_str("  AND EXISTS (SELECT 1 FROM liked_track lt WHERE lt.track_id = t.id)\n");
    }

    // `rank` exists only where an FTS match produced it.
    if matches!(plan, Some(SearchPlan::Indexed(_))) {
        sql.push_str("ORDER BY rank\n");
    } else {
        sql.push_str(
            "ORDER BY ar.canonical_name COLLATE NAME,\n\
                      al.canonical_title COLLATE NAME,\n\
                      t.disc_number,\n\
                      t.track_number,\n\
                      t.title COLLATE FOLD\n",
        );
    }
    sql.push_str("LIMIT 200");

    let mut q = sqlx::query_as::<_, TrackRow>(sqlx::AssertSqlSafe(sql));
    for b in binds {
        q = match b {
            Bind::Str(s) => q.bind(s),
            Bind::Int(i) => q.bind(i),
            Bind::Real(r) => q.bind(r),
        };
    }
    let rows = q.fetch_all(&*pool).await?;
    Ok(rows
        .into_iter()
        .map(|row| track_from_row(row, &artwork_dir))
        .collect())
}

/// Set or clear a track's rating. The value is the raw POPM byte (0-255);
/// passing `None` clears the rating.
///
/// Writes the rating to:
/// 1. the audio file's tag (POPM frame for ID3v2 — MP3/WAV/AAC/AIFF —
///    `RATING=0-100` for Vorbis, the freeform `RATING` atom for MP4), so
///    the rating survives a re-scan or import on another machine, and
/// 2. the per-profile `track.rating` column, so the UI updates without
///    waiting for a folder scan.
///
/// The database takes the rating whatever becomes of the file: a `.dff` has
/// no writable tag block, and a star is not lost over a file that could not
/// be written. That outcome is the answer, for the app to say so. Emits
/// `track:updated` so every open view refreshes without polling.
///
/// The track keeps playing while its file takes the rating (#1202). A tag
/// written in place, within its padding, does not pause it at all; a file
/// that has to be replaced through a copy pauses it for the rewrite and
/// resumes it where it stopped, if it was playing: [`RewritePause`].
#[tauri::command]
pub async fn set_track_rating(
    state: tauri::State<'_, AppState>,
    engine: tauri::State<'_, std::sync::Arc<crate::audio::AudioEngine>>,
    app: tauri::AppHandle,
    track_id: i64,
    rating: Option<u8>,
) -> AppResult<RatingOutcome> {
    use tauri::Emitter;

    // A zero is no rating, in the file and here alike.
    let rating = rating.filter(|byte| *byte > 0);
    let mut file_write_failed = false;
    let pool = state.require_profile_pool().await?;
    let repo = SqliteTrackRepository::new(pool.clone());

    // 1. Resolve the file path so we can write the POPM frame back.
    let file_path = repo
        .get_file_path(track_id)
        .await?
        // A share is only read: a rating set on one of its tracks stays in
        // the database, like one a container has no room for.
        .filter(|path| !waveflow_core::network_locator::is_locator(path));

    // 2. Write the tag and rehash. A rewrite through a copy pauses the
    //    track if it is the one playing, and resumes it after.
    if let Some(ref path_str) = file_path {
        let path = std::path::PathBuf::from(path_str);
        let pause = RewritePause::new(engine.inner().clone(), track_id);
        file_write_failed =
            !write_rating_and_rehash_with(&pool, track_id, &path, rating, Some(pause)).await?;
    }

    // 3. DB update + outbox enqueue in a single tx so a peer device
    //    sees the rating change at the same cross-device key
    //    (file_hash). The set_rating call above used the repo pool;
    //    we drop down to raw SQL for the tx so the enqueue is
    //    atomic with the rating write.
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE track SET rating = ? WHERE id = ?")
        .bind(rating.map(i64::from))
        .bind(track_id)
        .execute(&mut *tx)
        .await?;
    let file_hash = crate::sync::canonical::file_hash_for_local_track(&mut tx, track_id).await?;
    if let Some(hash) = file_hash {
        let stamp = crate::sync::hooks::enqueue_op_in_tx(
            &mut tx,
            &crate::sync::hooks::PendingOpDraft {
                entity: "track_rating".into(),
                entity_id: hash,
                field: None,
                op: if rating.is_some() { "set" } else { "delete" }.into(),
                payload: rating.map(|r| serde_json::json!({ "value": r })),
            },
        )
        .await?;
        // Phase B.0 — stamp the rating_* mirror columns on the
        // same track row. The metadata sub-entity ([`super::track`])
        // owns the regular hlc_*/payload_hash columns; rating runs
        // in parallel under its own §2 tuple so a metadata edit
        // and a rating change don't clobber each other on
        // read-modify-write.
        if let Some(stamp) = stamp {
            if let Some(value) = rating {
                crate::sync::payload::track_rating::stamp_set_in_tx(
                    &mut tx,
                    track_id,
                    i64::from(value),
                    stamp,
                )
                .await?;
            } else {
                crate::sync::payload::track_rating::stamp_delete_in_tx(&mut tx, track_id, stamp)
                    .await?;
            }
        }
    }
    tx.commit().await?;
    state.drain.notify();

    // Drop the legacy repo call now that the tx above wrote the row
    // — kept the binding alive only for its other call sites.
    let _ = repo;

    let _ = app.emit("track:updated", track_id);
    Ok(RatingOutcome { file_write_failed })
}

/// What [`set_track_rating`] did beyond the database.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RatingOutcome {
    /// The file could not take the rating, which the app tells the user:
    /// it stays in the library, and does not travel with the file.
    pub file_write_failed: bool,
}

/// Put the rating into the file, and answer whether it is there.
///
/// Reads it back rather than trusting the write. Lofty skips a value it
/// cannot convert without a word, and that is how a rating on a FLAC, an
/// Ogg, an Opus or an M4A went on never reaching the file for as long as
/// the write reported success.
///
/// An error is the rehash failing on a file just written, or a blocking task
/// that died: the scanner would then misjudge the row on its next pass, so
/// that goes to the caller, ahead of the rating. A write that failed is
/// `false`, because a `.dff` has no writable tag block and a star is not lost
/// over that.
///
/// Without a track to pause: the command goes through
/// [`write_rating_and_rehash_with`], which can.
#[cfg(test)]
pub(crate) async fn write_rating_and_rehash(
    pool: &sqlx::SqlitePool,
    track_id: i64,
    path: &std::path::Path,
    rating: Option<u8>,
) -> AppResult<bool> {
    write_rating_and_rehash_with(pool, track_id, path, rating, None).await
}

/// Put the rating into the file and answer whether it is there, as above,
/// with the track paused around the write if the file has to be replaced
/// rather than written in place, and resumed as soon as it is: the music
/// does not wait on the rehash and the check.
///
/// The write goes through the one writer that knows every container this
/// build indexes, [`super::edit::patch_file_with`]. A rating used to reach
/// for `lofty::read_from_path` itself, which cost it DSD, the non-standard
/// comments of every Vorbis-family file and the rewrite safety of #598
/// (#644). `rating = None` removes whatever rating the file carries.
async fn write_rating_and_rehash_with(
    pool: &sqlx::SqlitePool,
    track_id: i64,
    path: &std::path::Path,
    rating: Option<u8>,
    pause: Option<RewritePause>,
) -> AppResult<bool> {
    let owned = path.to_path_buf();
    let written = tokio::task::spawn_blocking(move || {
        let patch = super::edit::TagPatch::Rating(rating);
        let written = super::edit::patch_file_with(&owned, &patch, || {
            if let Some(pause) = &pause {
                pause.take();
            }
        });
        if let Some(pause) = &pause {
            pause.release();
        }
        written
    })
    .await
    .map_err(|e| crate::error::AppError::Other(format!("rating write join: {e}")))?;
    if let Err(err) = written {
        tracing::warn!(track_id, ?err, "rating tag write failed — DB-only");
        return Ok(false);
    }
    // Whatever the check below finds, the file was rewritten.
    super::edit::rehash_track_file(pool, track_id, path).await?;
    let owned = path.to_path_buf();
    let found = tokio::task::spawn_blocking(move || super::scan::read_file_rating(&owned))
        .await
        .map_err(|e| crate::error::AppError::Other(format!("rating check join: {e}")))?;
    match found {
        Ok(found) if found.is_some() == rating.is_some() => Ok(true),
        Ok(found) => {
            tracing::warn!(track_id, ?found, ?rating, "rating tag write did not land");
            Ok(false)
        }
        Err(err) => {
            tracing::warn!(track_id, %err, "rating tag write could not be checked");
            Ok(false)
        }
    }
}

/// The pause a rating takes on the track that is playing while its file is
/// replaced, and the resume that ends it (#1202).
///
/// Only a rewrite through a copy takes it: a tag written in place leaves
/// the track playing, which was measured, decoder and writer together, on
/// every container a rating reaches (`docs/architecture/invariants.md`,
/// file-write safety). The pause does not close the decoder's file, which
/// stays open until the track changes; what it buys is a decoder reading
/// nothing while the original is replaced, kept until the rename beside an
/// open handle is measured on Windows.
///
/// Resumed only if the track was playing, is still the current one, and is
/// still in the pause taken here: a pause or a resume the user made in
/// between is theirs to keep. A resume from a pause goes on from the
/// sample the decoder stopped at, so the track is where it was.
struct RewritePause {
    engine: std::sync::Arc<crate::audio::AudioEngine>,
    track_id: i64,
    /// Set by [`Self::take`] once it sent a pause.
    taken: std::sync::Mutex<Option<PauseTaken>>,
}

/// The pause [`RewritePause::take`] sent, told apart from any other.
#[derive(Clone, Copy)]
struct PauseTaken {
    /// The moment of the last pause before this one was sent.
    before: u64,
    /// The moment of this one, once the decoder took it.
    moment: Option<u64>,
}

impl RewritePause {
    /// How long each side waits for the decoder to take the pause, the
    /// moment from which it reads nothing until it resumes.
    const SETTLE: std::time::Duration = std::time::Duration::from_millis(250);

    fn new(engine: std::sync::Arc<crate::audio::AudioEngine>, track_id: i64) -> Self {
        Self {
            engine,
            track_id,
            taken: std::sync::Mutex::new(None),
        }
    }

    /// Pause the track if it is the one playing. Blocking: called on the
    /// writer's thread, right before the copy.
    fn take(&self) {
        use crate::audio::{AudioCmd, PlayerState};
        use std::sync::atomic::Ordering;

        let shared = self.engine.shared();
        if shared.current_track_id.load(Ordering::Acquire) != self.track_id
            || shared.state() != PlayerState::Playing
        {
            return;
        }
        let before = shared.last_pause_moment();
        if self.engine.send(AudioCmd::Pause).is_err() {
            return;
        }
        let moment = self.landed(before);
        *self.taken.lock().unwrap_or_else(|p| p.into_inner()) = Some(PauseTaken { before, moment });
    }

    /// The moment of the first pause taken after `before`, waited for up to
    /// [`Self::SETTLE`]. The decoder takes its commands in order, so a
    /// pause the user sends after ours lands after it: the first new one is
    /// ours.
    fn landed(&self, before: u64) -> Option<u64> {
        use crate::audio::PlayerState;

        let shared = self.engine.shared();
        let deadline = std::time::Instant::now() + Self::SETTLE;
        loop {
            let moment = shared.last_pause_moment();
            if moment != before && shared.state() == PlayerState::Paused {
                return Some(moment);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Resume the track if [`Self::take`] paused it and it is still in that
    /// pause.
    fn release(&self) {
        use crate::audio::{AudioCmd, PlayerState};
        use std::sync::atomic::Ordering;

        let Some(taken) = self.taken.lock().unwrap_or_else(|p| p.into_inner()).take() else {
            return;
        };
        let shared = self.engine.shared();
        if shared.current_track_id.load(Ordering::Acquire) != self.track_id {
            return;
        }
        let ours = match taken.moment.or_else(|| self.landed(taken.before)) {
            // Still the pause sent here: no resume and no other pause since.
            Some(moment) => {
                shared.state() == PlayerState::Paused && shared.last_pause_moment() == moment
            }
            // Not taken yet, so still queued: the resume lands right behind
            // it and the track never stops.
            None => {
                shared.state() == PlayerState::Playing && shared.last_pause_moment() == taken.before
            }
        };
        if ours {
            let _ = self.engine.send(AudioCmd::Resume);
        }
    }
}

/// New liked state of a track, broadcast so every surface showing a
/// heart for it can follow — the player bar, the mini-player in its own
/// webview, the liked list (#523).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LikedChangedPayload {
    track_id: i64,
    liked: bool,
}

/// Broadcast a track's new liked state as `track:liked-changed`. Every
/// write that moves a heart goes through here — the toggle, a favourite
/// copied from the server — so a listener (the hearts, the sidebar's
/// count) cannot miss one way of liking. Call it after the commit, so a
/// listener that refetches reads the state just written.
pub(crate) fn emit_liked_changed(app: &tauri::AppHandle, track_id: i64, liked: bool) {
    use tauri::Emitter;
    let _ = app.emit(
        "track:liked-changed",
        LikedChangedPayload { track_id, liked },
    );
}

/// Toggle the liked state of a track. If already liked → unlike (DELETE),
/// if not → like (INSERT). Returns `true` if the track is now liked.
#[tauri::command]
pub async fn toggle_like_track(app: tauri::AppHandle, track_id: i64) -> AppResult<bool> {
    toggle_like(&app, track_id).await
}

/// [`toggle_like_track`]'s body, shared with the global shortcut
/// (`player_actions::toggle_like_current`), so a heart flipped from
/// outside the window enqueues the same sync op and emits the same
/// `track:liked-changed`.
pub(crate) async fn toggle_like(app: &tauri::AppHandle, track_id: i64) -> AppResult<bool> {
    use tauri::Manager;

    let state = app.state::<AppState>();
    let pool = state.require_profile_pool().await?;
    let mut tx = pool.begin().await?;

    // Resolve the file hash once so both branches enqueue against
    // the same cross-device key. A track without a hash (shouldn't
    // happen post-scan, but handle defensively) silently skips the
    // outbox enqueue — the local DB still moves so the UI heart
    // animation lands.
    let file_hash = crate::sync::canonical::file_hash_for_local_track(&mut tx, track_id).await?;

    let now = chrono::Utc::now().timestamp_millis();
    // Inline the like-state check + flip against the open tx so the
    // read + write land atomically without a separate
    // SqliteTrackRepository acquire/release pair.
    let was_liked: Option<i64> = sqlx::query_scalar("SELECT 1 FROM liked_track WHERE track_id = ?")
        .bind(track_id)
        .fetch_optional(&mut *tx)
        .await?;
    // Both branches derive the post-state from `rows_affected()`
    // rather than assuming the action landed. `INSERT OR IGNORE`
    // silently no-ops on an FK violation (the scanner removed the
    // track between the UI render and this command, or a future
    // UNIQUE constraint trips), and we don't want to return
    // `now_liked = true` to a UI rendering a heart against a row
    // that doesn't exist anymore. A DELETE that matched 0 rows
    // means a concurrent unlike already happened — the post-state
    // is still "not liked".
    let (now_liked, did_change) = if was_liked.is_some() {
        let res = sqlx::query("DELETE FROM liked_track WHERE track_id = ?")
            .bind(track_id)
            .execute(&mut *tx)
            .await?;
        (false, res.rows_affected() > 0)
    } else {
        let res =
            sqlx::query("INSERT OR IGNORE INTO liked_track (track_id, liked_at) VALUES (?, ?)")
                .bind(track_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
        let actually_inserted = res.rows_affected() > 0;
        (actually_inserted, actually_inserted)
    };

    // Only enqueue when the local DB actually moved — emitting a
    // phantom op for a no-op INSERT wastes a Lamport draw and
    // bloats the queue with a like the peer can't resolve anyway.
    if did_change {
        if let Some(hash) = file_hash {
            let stamp = crate::sync::hooks::enqueue_op_in_tx(
                &mut tx,
                &crate::sync::hooks::PendingOpDraft {
                    entity: "liked_track".into(),
                    entity_id: hash,
                    field: None,
                    op: if now_liked { "insert" } else { "delete" }.into(),
                    payload: None,
                },
            )
            .await?;
            // Phase B.0 — stamp the liked_track row's payload_hash
            // on insert; on delete the row is already gone, so bump
            // the digest counter directly.
            if let Some(stamp) = stamp {
                if now_liked {
                    crate::sync::payload::liked_track::stamp_in_tx(&mut tx, track_id, stamp)
                        .await?;
                } else {
                    crate::sync::payload::liked_track::bump_for_delete_in_tx(&mut tx).await?;
                }
            }
        }
    }
    tx.commit().await?;
    // Same condition as the outbox enqueue above: a no-op flip has
    // nothing to tell anyone, and emitting one would make every heart in
    // every window repaint for free. After the commit, so a listener
    // that refetches reads the state we just wrote.
    if did_change {
        emit_liked_changed(app, track_id, now_liked);
    }
    state.drain.notify();
    Ok(now_liked)
}

/// Return the set of liked track IDs so the frontend can render hearts
/// without N+1 queries. Cheap because `liked_track` is indexed.
#[tauri::command]
pub async fn list_liked_track_ids(state: tauri::State<'_, AppState>) -> AppResult<Vec<i64>> {
    let pool = state.require_profile_pool().await?;
    Ok(SqliteTrackRepository::new((*pool).clone())
        .liked_ids()
        .await?)
}

/// List every liked track with full metadata, ordered by most recently
/// liked first. Used by the LikedView.
#[tauri::command]
pub async fn list_liked_tracks(state: tauri::State<'_, AppState>) -> AppResult<ListTracksResponse> {
    let (pool, profile_id) = state.require_profile_snapshot().await?;
    let artwork_dir = state.paths.profile_artwork_dir(profile_id);

    let rows = SqliteTrackRepository::new((*pool).clone())
        .list_liked()
        .await?;

    // Same blocking-pool offload as `list_tracks`.
    let artwork_dir_for_blocking = artwork_dir.clone();
    let items = tokio::task::spawn_blocking(move || {
        let thumbs = crate::thumbnails::ThumbnailIndex::new(
            &artwork_dir_for_blocking,
            rows.iter().filter(|r| r.artwork_hash.is_some()).count(),
        );
        rows.into_iter()
            .map(|row| track_list_item_from_row(row, &thumbs))
            .collect()
    })
    .await
    .map_err(|e| crate::error::AppError::Other(format!("list_liked_tracks join: {e}")))?;

    Ok(ListTracksResponse {
        artwork_base: artwork_dir.to_string_lossy().into_owned(),
        items,
    })
}
