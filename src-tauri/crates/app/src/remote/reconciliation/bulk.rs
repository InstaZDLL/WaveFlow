//! The links as a whole: what differs across them, the few that still need
//! a decision, and the favourite, rating or playback preference carried
//! across every confirmed one at once.
//!
//! A library linked to its server holds tens of thousands of pairs, and
//! nobody settles them one by one: the user pushes a whole side or pulls
//! it. So the card asks three cheap questions here — how many links, how
//! many differ, which ones need a person — and never loads the table.
//!
//! ## One definition for the preview and the write
//!
//! Every bulk action is [`plan`] applied to one link's [`LinkState`]. The
//! preview counts what `plan` would do; the write does it. The SQL that
//! selects rows only narrows them to those that *may* change, so the two
//! cannot disagree on a row: they both ask `plan`. And the write never
//! trusts the preview's numbers — it reads each batch again inside the
//! transaction that changes it.
//!
//! ## No file is read
//!
//! A copy moves hearts and stars, never bytes, so what it needs of a link is
//! that the server still holds the bytes it was proved on. A `stale` link
//! often does, its local file alone having changed: rating a track is enough
//! for that, the rating being written into the file. A link whose server half
//! moved is left alone, marked `stale` yet or not.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection, SqlitePool};

use crate::db::lock_waiters;
use crate::error::{AppError, AppResult, ShownKind};
use crate::remote::binding::binding_identity;

use super::{SERVER_HAS_IT, SERVER_HOLDS};

/// `profile_setting` key of the playback preference a new link is given.
/// Written by the settings card through `useProfileSetting`, read here when
/// a link is created.
pub const PREFERENCE_KEY: &str = "remote.playback_preference";

const LOCAL_FIRST: &str = "local_first";
const SERVER_FIRST: &str = "server_first";

/// Links read and written per transaction. Small enough that a click
/// waiting for the write lock waits for one batch at most.
const BATCH: i64 = 500;

/// Largest page of [`link_page`].
const MAX_PAGE: i64 = 500;

/// A link a copy may act on, one track's or all of them: the server holds the
/// bytes it was proved on, and its local file is there. The conditions of
/// [`super::links::copyable_link_on`], so no button is offered for a link the
/// copy refuses.
const ACTIONABLE: &str = concat!("(", server_holds_sql!(), " AND t.is_available = 1)");

/// A link that no longer matches: marked so, or not marked yet because the
/// server's new digest came by another way than its feed (a search, an album
/// opened), which leaves the link alone.
const NO_LONGER_MATCHES: &str = concat!("(l.status = 'stale' OR NOT ", server_holds_sql!(), ")");

/// [`popm_to_stars`] in SQL, on `t.rating`. Kept beside it: the summary
/// counts with this one and the actions decide with the other, and a test
/// holds them to the same answer for every byte.
const LOCAL_STARS: &str = "(CASE WHEN t.rating IS NULL OR t.rating <= 0 THEN 0 \
     ELSE max(1, min(5, (min(t.rating, 255) * 5 + 127) / 255)) END)";

/// The server's stars, 0 when unrated (`remote_rating` holds 1..=5).
const REMOTE_STARS: &str = "coalesce(rr.rating, 0)";

const FAVORITES_DIFFER: &str = "((lt.track_id IS NOT NULL) != (rf.entity_id IS NOT NULL))";

const LINK_FROM: &str = "FROM remote_track_link l
           JOIN track t ON t.id = l.local_track_id
           LEFT JOIN remote_track rt ON rt.remote_id = l.remote_track_id
           LEFT JOIN liked_track lt ON lt.track_id = l.local_track_id
           LEFT JOIN remote_favorite rf
                  ON rf.entity_type = 'track' AND rf.entity_id = l.remote_track_id
           LEFT JOIN remote_rating rr
                  ON rr.entity_type = 'track' AND rr.entity_id = l.remote_track_id";

fn ratings_differ() -> String {
    format!("({LOCAL_STARS} != {REMOTE_STARS})")
}

/// A link played from the other side than `preference`. Written into the
/// SQL rather than bound: it is one of the two constants above, never text
/// from outside.
fn other_preference(preference: &'static str) -> String {
    format!("(l.playback_preference != '{preference}')")
}

/// A link that needs a person: no longer matching, or carrying a favourite or a rating
/// that differs on a link a bulk action could settle, or played from the
/// other side than the profile's default.
fn needs_decision(default: &'static str) -> String {
    format!(
        "({NO_LONGER_MATCHES}
          OR ({ACTIONABLE} AND ({FAVORITES_DIFFER} OR {ratings}))
          OR {other})",
        ratings = ratings_differ(),
        other = other_preference(default),
    )
}

/// A local POPM byte (0–255, `None` unrated) as the 0–5 stars the server
/// stores, 0 meaning unrated. 0 is "unknown" in POPM, so it is unrated too.
pub(super) fn popm_to_stars(popm: Option<i64>) -> u8 {
    match popm {
        Some(value) if value > 0 => ((value.min(255) * 5 + 127) / 255).clamp(1, 5) as u8,
        _ => 0,
    }
}

/// Server stars as the local POPM byte; `None` for unrated. The inverse of
/// [`popm_to_stars`] on 1..=5, so a copied rating reads back the same.
pub(super) fn stars_to_popm(stars: Option<i64>) -> Option<i64> {
    stars
        .filter(|value| *value > 0)
        .map(|value| (value.clamp(1, 5) * 255 + 2) / 5)
}

fn parse_preference(raw: Option<&str>) -> &'static str {
    match raw {
        Some(SERVER_FIRST) => SERVER_FIRST,
        // Anything unrecognised plays the local file, which needs no network.
        _ => LOCAL_FIRST,
    }
}

/// The playback preference a link created now is given.
pub(super) async fn default_preference(conn: &mut SqliteConnection) -> AppResult<&'static str> {
    let raw: Option<String> = sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = ?")
        .bind(PREFERENCE_KEY)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(parse_preference(raw.as_deref()))
}

/// The counters at the top of the card, from one aggregate query.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ReconciliationSummary {
    pub links: i64,
    pub confirmed: i64,
    /// Links that no longer match ([`NO_LONGER_MATCHES`]).
    pub stale: i64,
    /// Links a copy can act on whose favourite differs on the two sides.
    pub favorites_differ: i64,
    /// Links a copy can act on whose rating, in stars, differs on the two
    /// sides.
    pub ratings_differ: i64,
    /// Links played from the other side than [`Self::default_preference`].
    pub preference_overrides: i64,
    /// Links [`link_page`] lists under "needs a decision".
    pub needs_decision: i64,
    pub default_preference: String,
}

pub async fn summary(pool: &SqlitePool) -> AppResult<ReconciliationSummary> {
    let mut conn = pool.acquire().await?;
    let default = default_preference(&mut conn).await?;
    let sql = format!(
        "SELECT count(*) AS links,
                coalesce(sum(NOT {NO_LONGER_MATCHES}), 0) AS confirmed,
                coalesce(sum({NO_LONGER_MATCHES}), 0) AS stale,
                coalesce(sum({ACTIONABLE} AND {FAVORITES_DIFFER}), 0) AS favorites_differ,
                coalesce(sum({ACTIONABLE} AND {ratings}), 0) AS ratings_differ,
                coalesce(sum({other}), 0) AS preference_overrides,
                coalesce(sum({needs}), 0) AS needs_decision
           {LINK_FROM}",
        ratings = ratings_differ(),
        other = other_preference(default),
        needs = needs_decision(default),
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .fetch_one(&mut *conn)
        .await?;
    Ok(ReconciliationSummary {
        links: row.try_get("links")?,
        confirmed: row.try_get("confirmed")?,
        stale: row.try_get("stale")?,
        favorites_differ: row.try_get("favorites_differ")?,
        ratings_differ: row.try_get("ratings_differ")?,
        preference_overrides: row.try_get("preference_overrides")?,
        needs_decision: row.try_get("needs_decision")?,
        default_preference: default.to_string(),
    })
}

/// Which links [`link_page`] lists.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LinkScope {
    /// The links that need a decision (see [`ReconciliationSummary::needs_decision`]).
    NeedsDecision,
    /// Every link, for finding one to change by hand.
    All,
}

/// The server's half of a link.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServerSide {
    /// It holds the bytes the link was proved on.
    Holds,
    /// Its track is another file since.
    Changed,
    /// Its track is not in the copy of the catalogue: deleted there, or not
    /// copied yet, which nothing here tells apart.
    Absent,
}

/// One link, as a row of the details list.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LinkRow {
    pub local_track_id: i64,
    pub remote_track_id: String,
    pub local_title: String,
    pub remote_title: Option<String>,
    pub status: String,
    pub playback_preference: String,
    pub local_favorite: bool,
    pub remote_favorite: bool,
    pub local_rating: Option<i64>,
    pub remote_rating: Option<i64>,
    /// Both ratings in stars, 0 unrated, converted as a copy would.
    pub local_stars: u8,
    pub remote_stars: u8,
    /// What became of the server's half: a `stale` link the server `holds` has
    /// only its local file changed.
    pub server_side: ServerSide,
    /// Whether a copy can act on it (see [`ACTIONABLE`]).
    pub actionable: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LinkPage {
    /// Rows matching the scope and the search, all pages together.
    pub total: i64,
    pub rows: Vec<LinkRow>,
}

/// A `LIKE` pattern finding `query` anywhere, its wildcards taken literally.
fn like_pattern(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() + 2);
    pattern.push('%');
    for ch in query.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

/// A page of links, ordered by local title. Bounded: at most [`MAX_PAGE`]
/// rows, whatever is asked.
pub async fn link_page(
    pool: &SqlitePool,
    scope: LinkScope,
    query: &str,
    offset: i64,
    limit: i64,
) -> AppResult<LinkPage> {
    // One read transaction, so the total and the page are counted on the
    // same snapshot: a link entering the filter between the two would
    // otherwise make the list believe it had loaded everything.
    let mut conn = pool.begin().await?;
    let default = default_preference(&mut conn).await?;
    let query = query.trim();
    let scope_sql = match scope {
        LinkScope::NeedsDecision => needs_decision(default),
        LinkScope::All => "1".to_string(),
    };
    let filter = format!(
        "WHERE {scope_sql}
           AND (? = '' OR t.title LIKE ? ESCAPE '\\' OR rt.title LIKE ? ESCAPE '\\')"
    );
    let pattern = like_pattern(query);

    let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) {LINK_FROM} {filter}"
    )))
    .bind(query)
    .bind(&pattern)
    .bind(&pattern)
    .fetch_one(&mut *conn)
    .await?;

    let sql = format!(
        "SELECT l.local_track_id, l.remote_track_id, t.title AS local_title,
                rt.title AS remote_title, l.status, l.playback_preference,
                (lt.track_id IS NOT NULL) AS local_favorite,
                (rf.entity_id IS NOT NULL) AS remote_favorite,
                t.rating AS local_rating, rr.rating AS remote_rating,
                (rt.remote_id IS NOT NULL AND {SERVER_HAS_IT}) AS server_has_it,
                {SERVER_HOLDS} AS server_holds, {ACTIONABLE} AS actionable
           {LINK_FROM}
           {filter}
          ORDER BY lower(t.title), l.local_track_id
          LIMIT ? OFFSET ?"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(query)
        .bind(&pattern)
        .bind(&pattern)
        .bind(limit.clamp(1, MAX_PAGE))
        .bind(offset.max(0))
        .fetch_all(&mut *conn)
        .await?;
    conn.commit().await?;
    let rows = rows
        .into_iter()
        .map(|row| {
            let local_rating: Option<i64> = row.try_get("local_rating")?;
            let remote_rating: Option<i64> = row.try_get("remote_rating")?;
            Ok(LinkRow {
                local_track_id: row.try_get("local_track_id")?,
                remote_track_id: row.try_get("remote_track_id")?,
                local_title: row.try_get("local_title")?,
                remote_title: row.try_get("remote_title")?,
                status: row.try_get("status")?,
                playback_preference: row.try_get("playback_preference")?,
                local_favorite: row.try_get::<i64, _>("local_favorite")? != 0,
                remote_favorite: row.try_get::<i64, _>("remote_favorite")? != 0,
                local_rating,
                remote_rating,
                local_stars: popm_to_stars(local_rating),
                remote_stars: remote_stars(remote_rating),
                server_side: if row.try_get::<i64, _>("server_holds")? != 0 {
                    ServerSide::Holds
                } else if row.try_get::<i64, _>("server_has_it")? != 0 {
                    ServerSide::Changed
                } else {
                    ServerSide::Absent
                },
                actionable: row.try_get::<i64, _>("actionable")? != 0,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(LinkPage { total, rows })
}

fn remote_stars(rating: Option<i64>) -> u8 {
    rating.map(|value| value.clamp(0, 5) as u8).unwrap_or(0)
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FavoriteDirection {
    /// The server's favourites are made equal to the local ones: a
    /// favourite only here is added there, one only there is removed.
    LocalToServer,
    /// The local favourites are made equal to the server's: a favourite
    /// only there is added here, one only here is removed.
    ServerToLocal,
    /// The union: a favourite on either side is added to the other, and
    /// nothing is removed.
    Merge,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CopyDirection {
    LocalToServer,
    ServerToLocal,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Preference {
    LocalFirst,
    ServerFirst,
}

impl Preference {
    fn as_str(self) -> &'static str {
        match self {
            Self::LocalFirst => LOCAL_FIRST,
            Self::ServerFirst => SERVER_FIRST,
        }
    }
}

/// One action over every link it applies to.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BulkAction {
    Favorites {
        direction: FavoriteDirection,
    },
    /// `overwrite` off writes only where the target has no rating; on, it
    /// writes wherever the two differ, an unrated source clearing the
    /// target.
    Ratings {
        direction: CopyDirection,
        overwrite: bool,
    },
    /// Every link, stale ones included: the preference only says where a
    /// confirmed link plays from, and a stale one keeps it for when it is
    /// confirmed again.
    Preference {
        preference: Preference,
    },
}

/// What happens on one side of the links: values that appear where there
/// were none, that replace another, that disappear.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct SideCounts {
    pub added: u64,
    pub changed: u64,
    pub removed: u64,
}

impl SideCounts {
    fn total(&self) -> u64 {
        self.added + self.changed + self.removed
    }
}

/// What a bulk action does, or would do.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct BulkCounts {
    /// Links it changes anything on.
    pub links: u64,
    pub local: SideCounts,
    pub server: SideCounts,
}

/// What a bulk action would do, and the server account it was counted
/// against: the write is handed that identity back and refuses to go on
/// under another one.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BulkPreview {
    #[serde(flatten)]
    pub counts: BulkCounts,
    pub binding: String,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct BulkOutcome {
    pub applied: BulkCounts,
    /// Stopped before the end. What was applied stays: every batch commits
    /// on its own.
    pub cancelled: bool,
}

/// A write that failed partway: what its earlier batches committed, so
/// the caller can still tell the interface about it, and why it stopped.
#[derive(Debug)]
pub struct BulkFailure {
    pub applied: BulkCounts,
    pub error: AppError,
}

/// One link, as a bulk action reads it.
#[derive(Debug, Clone)]
struct LinkState {
    local_track_id: i64,
    remote_track_id: String,
    local_favorite: bool,
    remote_favorite: bool,
    local_rating: Option<i64>,
    remote_rating: Option<i64>,
    preference: String,
}

/// What one action changes on one link. `None` leaves a field alone.
#[derive(Debug, Default, PartialEq, Eq)]
struct Change {
    local_favorite: Option<bool>,
    remote_favorite: Option<bool>,
    /// The new POPM byte, `Some(None)` to clear it.
    local_rating: Option<Option<i64>>,
    /// The new stars, `Some(0)` to clear them.
    remote_stars: Option<u8>,
    preference: Option<&'static str>,
}

impl Change {
    fn is_empty(&self) -> bool {
        *self == Change::default()
    }
}

/// The one definition of every bulk action, on one link. Each change it
/// makes leaves the link with nothing more to change for the same action,
/// which is what lets the write walk the links once.
fn plan(action: BulkAction, link: &LinkState) -> Change {
    let mut change = Change::default();
    match action {
        BulkAction::Favorites { direction } => {
            if link.local_favorite == link.remote_favorite {
                return change;
            }
            match direction {
                FavoriteDirection::LocalToServer => {
                    change.remote_favorite = Some(link.local_favorite);
                }
                FavoriteDirection::ServerToLocal => {
                    change.local_favorite = Some(link.remote_favorite);
                }
                FavoriteDirection::Merge => {
                    if link.local_favorite {
                        change.remote_favorite = Some(true);
                    } else {
                        change.local_favorite = Some(true);
                    }
                }
            }
        }
        BulkAction::Ratings {
            direction,
            overwrite,
        } => {
            let local = popm_to_stars(link.local_rating);
            let remote = remote_stars(link.remote_rating);
            if local == remote {
                return change;
            }
            match direction {
                CopyDirection::LocalToServer if overwrite || remote == 0 => {
                    change.remote_stars = Some(local);
                }
                CopyDirection::ServerToLocal if overwrite || local == 0 => {
                    change.local_rating = Some(stars_to_popm(Some(i64::from(remote))));
                }
                _ => {}
            }
        }
        BulkAction::Preference { preference } => {
            if link.preference != preference.as_str() {
                change.preference = Some(preference.as_str());
            }
        }
    }
    change
}

fn count_side(counts: &mut SideCounts, before_set: bool, after_set: bool) {
    match (before_set, after_set) {
        (false, true) => counts.added += 1,
        (true, true) => counts.changed += 1,
        (true, false) => counts.removed += 1,
        (false, false) => {}
    }
}

fn count(counts: &mut BulkCounts, link: &LinkState, change: &Change) {
    if change.is_empty() {
        return;
    }
    counts.links += 1;
    if let Some(liked) = change.local_favorite {
        count_side(&mut counts.local, link.local_favorite, liked);
    }
    if let Some(starred) = change.remote_favorite {
        count_side(&mut counts.server, link.remote_favorite, starred);
    }
    if let Some(popm) = change.local_rating {
        count_side(
            &mut counts.local,
            popm_to_stars(link.local_rating) > 0,
            popm_to_stars(popm) > 0,
        );
    }
    if let Some(stars) = change.remote_stars {
        count_side(
            &mut counts.server,
            remote_stars(link.remote_rating) > 0,
            stars > 0,
        );
    }
}

/// The rows an action may change: a superset of those [`plan`] changes,
/// so the SQL narrows the walk and `plan` alone decides.
fn candidates(action: BulkAction) -> String {
    match action {
        BulkAction::Favorites { .. } => format!("{ACTIONABLE} AND {FAVORITES_DIFFER}"),
        BulkAction::Ratings { .. } => format!("{ACTIONABLE} AND {}", ratings_differ()),
        BulkAction::Preference { preference } => other_preference(preference.as_str()),
    }
}

/// The next `limit` candidate links after `after`, in link order, read
/// as they stand on `conn`.
async fn load_states(
    conn: &mut SqliteConnection,
    action: BulkAction,
    after: i64,
    limit: i64,
) -> AppResult<Vec<LinkState>> {
    let sql = format!(
        "SELECT l.local_track_id, l.remote_track_id, l.playback_preference,
                (lt.track_id IS NOT NULL) AS local_favorite,
                (rf.entity_id IS NOT NULL) AS remote_favorite,
                t.rating AS local_rating, rr.rating AS remote_rating
           {LINK_FROM}
          WHERE {} AND l.local_track_id > ?
          ORDER BY l.local_track_id
          LIMIT ?",
        candidates(action)
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(after)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(LinkState {
                local_track_id: row.try_get("local_track_id")?,
                remote_track_id: row.try_get("remote_track_id")?,
                local_favorite: row.try_get::<i64, _>("local_favorite")? != 0,
                remote_favorite: row.try_get::<i64, _>("remote_favorite")? != 0,
                local_rating: row.try_get("local_rating")?,
                remote_rating: row.try_get("remote_rating")?,
                preference: row.try_get("playback_preference")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(Into::into)
}

/// How many links the action may change, for the progress bar. An upper
/// bound: [`plan`] may skip some (a rating gap that is not one).
async fn candidate_count(conn: &mut SqliteConnection, action: BulkAction) -> AppResult<i64> {
    let sql = format!("SELECT count(*) {LINK_FROM} WHERE {}", candidates(action));
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(&mut *conn)
        .await?)
}

fn binding_changed() -> AppError {
    AppError::shown(
        ShownKind::ReconciliationBindingChanged,
        "the server account changed: the copy stopped",
    )
}

/// What [`apply_bulk`] would do now, and the account it was counted
/// against. Writes nothing; read in one transaction, so the counts and
/// the account describe the same moment.
pub async fn preview_bulk(pool: &SqlitePool, action: BulkAction) -> AppResult<BulkPreview> {
    let mut conn = pool.begin().await?;
    let Some(binding) = binding_identity(&mut conn).await? else {
        return Err(binding_changed());
    };
    let mut counts = BulkCounts::default();
    let mut after = i64::MIN;
    loop {
        let batch = load_states(&mut conn, action, after, BATCH).await?;
        let Some(last) = batch.last() else {
            break;
        };
        after = last.local_track_id;
        for link in &batch {
            count(&mut counts, link, &plan(action, link));
        }
    }
    conn.commit().await?;
    Ok(BulkPreview { counts, binding })
}

async fn write_change(
    conn: &mut SqliteConnection,
    link: &LinkState,
    change: &Change,
    now: i64,
) -> AppResult<()> {
    if let Some(liked) = change.local_favorite {
        if liked {
            sqlx::query("INSERT OR IGNORE INTO liked_track (track_id, liked_at) VALUES (?, ?)")
                .bind(link.local_track_id)
                .bind(now)
                .execute(&mut *conn)
                .await?;
        } else {
            sqlx::query("DELETE FROM liked_track WHERE track_id = ?")
                .bind(link.local_track_id)
                .execute(&mut *conn)
                .await?;
        }
    }
    if let Some(starred) = change.remote_favorite {
        crate::remote::write::set_favorite_in_tx(conn, "track", &link.remote_track_id, starred)
            .await?;
    }
    if let Some(popm) = change.local_rating {
        // The database only, like a unit copy: reconciliation copies user
        // data, never audio tags.
        sqlx::query("UPDATE track SET rating = ? WHERE id = ?")
            .bind(popm)
            .bind(link.local_track_id)
            .execute(&mut *conn)
            .await?;
    }
    if let Some(stars) = change.remote_stars {
        crate::remote::write::set_rating_in_tx(conn, "track", &link.remote_track_id, stars).await?;
    }
    if let Some(preference) = change.preference {
        sqlx::query(
            "UPDATE remote_track_link SET playback_preference = ? WHERE local_track_id = ?",
        )
        .bind(preference)
        .bind(link.local_track_id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Apply `action` to every link it changes, [`BATCH`] links per
/// transaction.
///
/// Each batch is read again inside the transaction that writes it, so
/// what is written is what [`plan`] says of the link as it stands then,
/// whatever a preview counted. The walk goes up the link ids, so a link
/// is visited once even if something else changes it behind the walk.
///
/// `binding` is the account the preview was counted against
/// ([`binding_identity`]): each batch reads it again under the write lock
/// and stops, before writing, on another one (a sign-in to another
/// account meanwhile), keeping what the batches before it committed.
///
/// `cancelled` is asked between batches; a stop keeps what was committed.
/// Between batches the write lock is released, and when someone waited
/// for it during the batch, the walk steps aside before taking it back
/// (`db::lock_waiters`).
pub async fn apply_bulk(
    pool: &SqlitePool,
    action: BulkAction,
    binding: &str,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> Result<BulkOutcome, Box<BulkFailure>> {
    let mut applied = BulkCounts::default();
    match apply_batches(pool, action, binding, cancelled, progress, &mut applied).await {
        Ok(cancelled) => Ok(BulkOutcome { applied, cancelled }),
        Err(error) => Err(Box::new(BulkFailure { applied, error })),
    }
}

async fn apply_batches(
    pool: &SqlitePool,
    action: BulkAction,
    binding: &str,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    applied: &mut BulkCounts,
) -> AppResult<bool> {
    let total = {
        let mut conn = pool.acquire().await?;
        candidate_count(&mut conn, action).await?.max(0) as u64
    };
    let mut visited: u64 = 0;
    let mut after = i64::MIN;
    progress(0, total);
    loop {
        if cancelled() {
            return Ok(true);
        }
        let held_since = Instant::now();
        let mut tx = match lock_waiters::begin_write(pool).await {
            Ok(tx) => tx,
            // The lock stayed taken past the busy timeout while a stop was
            // asked: nothing more was written, so it ends as a stop, not as
            // a failure.
            Err(error) if crate::commands::analysis::is_busy(&error) && cancelled() => {
                return Ok(true);
            }
            Err(error) => return Err(error.into()),
        };
        // A stop asked while this waited for the lock is honoured before
        // the batch, not after it.
        if cancelled() {
            tx.rollback().await?;
            return Ok(true);
        }
        // Another account signed in since the preview: its projection is
        // not the one the user confirmed a copy into.
        if binding_identity(&mut tx).await?.as_deref() != Some(binding) {
            tx.rollback().await?;
            return Err(binding_changed());
        }
        let batch = load_states(&mut tx, action, after, BATCH).await?;
        let Some(last) = batch.last() else {
            tx.commit().await?;
            break;
        };
        after = last.local_track_id;
        let now = chrono::Utc::now().timestamp_millis();
        let mut counts = BulkCounts::default();
        for link in &batch {
            let change = plan(action, link);
            if change.is_empty() {
                continue;
            }
            write_change(&mut tx, link, &change, now).await?;
            count(&mut counts, link, &change);
        }
        tx.commit().await?;
        // Counted once committed, so the totals only ever say what is in
        // the database.
        add_counts(applied, &counts);
        visited += batch.len() as u64;
        progress(visited.min(total), total);
        if lock_waiters::waited_since(held_since) {
            lock_waiters::step_aside().await;
        }
    }
    Ok(false)
}

fn add_counts(total: &mut BulkCounts, batch: &BulkCounts) {
    total.links += batch.links;
    for (into, from) in [
        (&mut total.local, &batch.local),
        (&mut total.server, &batch.server),
    ] {
        into.added += from.added;
        into.changed += from.changed;
        into.removed += from.removed;
    }
}

impl BulkCounts {
    /// Whether anything was queued for the server.
    pub fn touches_server(&self) -> bool {
        self.server.total() > 0
    }
}

/// One bulk write at a time, process-wide: two would interleave their
/// batches and each count the other's changes as its own.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Holds the bulk slot; released when dropped.
pub struct BulkSlot(());

impl Drop for BulkSlot {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Claim the bulk slot, or say that a bulk write is already running.
pub fn claim_slot() -> AppResult<BulkSlot> {
    if RUNNING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(AppError::shown(
            ShownKind::ReconciliationBulkRunning,
            "a bulk copy across the links is already running",
        ));
    }
    Ok(BulkSlot(()))
}

#[cfg(test)]
#[path = "bulk_tests.rs"]
mod tests;
