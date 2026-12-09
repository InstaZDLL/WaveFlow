//! Megalobiz, through its public lyrics API.
//!
//! The site's HTML search (`www.megalobiz.com/search/all`, which this
//! provider used to scrape) answers `410 Gone` since the site moved to
//! the bare host, pointing at `https://megalobiz.com/developers`. The API
//! it points at is JSON, keyless, and limited per IP: 30 requests a
//! minute and 1,000 a day without a key. Its fair-use terms ask for a link
//! back to the sheet's Megalobiz page wherever the lyrics are shown, which
//! is why a hit carries [`Candidate::synced_page`] / `unsynced_page`, and
//! why a sheet with no page to link to is never read.
//!
//! One lookup is two requests: `/search`, then `/lrc/{id}` for the chosen
//! sheet. Every request waits for its turn on a process-wide pacer
//! ([`MIN_GAP`]), so a library prefetch never bursts. A `429` comes back
//! as an HTTP status error, which the host counts as the provider being
//! unreachable and answers with its cooldown: the provider is left out
//! for a while instead of being asked again on the next track.
//!
//! Nothing here follows an address out of a response. The sheet is read
//! by its numeric id under the pinned API host, and the page address the
//! search returns is only kept, never requested, and only when it is an
//! `https` page on the site itself ([`page_url`]); a sheet whose page is
//! anything else is passed over like one that names another song.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde::Deserialize;
use url::Url;

use crate::http::safe_json;
use crate::{utils, Candidate, Result};

const API_BASE: &str = "https://api.megalobiz.com/api/public/v1";

/// Hosts a sheet's page address may name to be kept as a link. The API
/// answers with the bare host; the `www.` one is what the site served
/// until it moved, and still redirects there.
const PAGE_HOSTS: &[&str] = &["megalobiz.com", "www.megalobiz.com"];

/// Minimum fuzzy score for a hit to be taken as the same track. The same
/// threshold the LRCLIB and Musixmatch providers use.
const MIN_SCORE: f64 = 65.0;

/// A sheet whose stated length is further than this from the track's is
/// timed for another recording (a radio edit, a live take): its lines
/// would land seconds off, which is worse than no synced lyrics at all.
const DURATION_TOLERANCE_SECS: f64 = 5.0;

/// How many results the search asks for. Enough to step past a few
/// sheets timed for another recording, and the API's default is 10.
const SEARCH_LIMIT: &str = "10";

/// Spacing between two requests to the API, process-wide. The keyless
/// limit is 30 a minute; a request every two seconds is exactly that, so
/// a little margin keeps a fixed one-minute window from ever counting 31.
const MIN_GAP: Duration = Duration::from_millis(2_100);

/// When the next request may leave: [`MIN_GAP`] after the last one that
/// did. `None` until the first one.
static NEXT_DEPARTURE: Mutex<Option<Instant>> = Mutex::new(None);

/// What a search needs to ask the API.
pub struct Query<'a> {
    /// Free text, `"{title} {artist}"`, used when there is no title, and
    /// always to score the results.
    pub text: &'a str,
    pub title: Option<&'a str>,
    pub artist: Option<&'a str>,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    results: Vec<SearchHit>,
}

#[derive(Debug, Deserialize)]
struct SearchHit {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: String,
    /// Seconds; `null` for a sheet that never stated one.
    duration: Option<f64>,
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LrcSheet {
    lrc: Option<String>,
}

pub async fn search(http: &reqwest::Client, query: &Query<'_>) -> Result<Option<Candidate>> {
    let mut params: Vec<(&str, String)> = match query.title.filter(|t| !t.trim().is_empty()) {
        Some(title) => {
            let mut params = vec![("title", title.to_string())];
            if let Some(artist) = query.artist.filter(|a| !a.trim().is_empty()) {
                params.push(("artist", artist.to_string()));
            }
            params
        }
        None => vec![("q", query.text.to_string())],
    };
    let duration_secs = query
        .duration_ms
        .filter(|ms| *ms > 0)
        .map(|ms| ms as f64 / 1000.0);
    if let Some(secs) = duration_secs {
        params.push(("duration", format!("{}", secs.round() as u64)));
    }
    params.push(("limit", SEARCH_LIMIT.to_string()));

    wait_for_slot().await;
    let response = http
        .get(format!("{API_BASE}/search"))
        .query(&params)
        .send()
        .await?;
    // A 400 is the API declining this query (it wants two letters or
    // digits): nothing to find for it, which says nothing about the
    // provider's health.
    if response.status() == StatusCode::BAD_REQUEST {
        return Ok(None);
    }
    let found: SearchResponse = safe_json(response.error_for_status()?).await?;
    let Some(hit) = best_hit(&found.results, query.text, duration_secs) else {
        return Ok(None);
    };
    // `best_hit` only offers a hit with a page; asked again rather than
    // assumed, since the lyrics must not leave without it.
    let Some(page) = hit.url.as_deref().and_then(page_url) else {
        return Ok(None);
    };

    wait_for_slot().await;
    let response = http
        .get(format!("{API_BASE}/lrc/{}", hit.id))
        .send()
        .await?;
    // The sheet was listed and is gone by the time it is read.
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let sheet: LrcSheet = safe_json(response.error_for_status()?).await?;
    let Some(text) = sheet.lrc.map(|s| s.trim().to_string()) else {
        return Ok(None);
    };
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(classify(text, page)))
}

/// Wait until this request may leave on the process-wide pacer.
///
/// The spacing is measured from the moment a request actually leaves, not
/// from a turn booked in advance: a task asks again each time it wakes,
/// so several waits that expire together (a runtime that stalled, a
/// machine back from sleep) still leave one [`MIN_GAP`] apart.
async fn wait_for_slot() {
    loop {
        let wait = {
            // Nothing panics while the lock is held; a poisoned one still
            // holds a valid instant, so pacing goes on.
            let mut next = NEXT_DEPARTURE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match try_depart(&mut next, Instant::now(), MIN_GAP) {
                Ok(()) => return,
                Err(wait) => wait,
            }
        };
        tokio::time::sleep(wait).await;
    }
}

/// Leave now if the last departure was at least `gap` ago, recording this
/// one; otherwise how long to wait before asking again.
fn try_depart(
    next: &mut Option<Instant>,
    now: Instant,
    gap: Duration,
) -> std::result::Result<(), Duration> {
    match *next {
        Some(at) if at > now => Err(at - now),
        _ => {
            *next = Some(now + gap);
            Ok(())
        }
    }
}

/// The hit to read, or `None` when none is the same track.
///
/// A hit must have a page to link to ([`page_url`]), which the terms ask
/// for wherever its lyrics are shown, and must name the track (title and
/// artist against the query, the same fuzzy score the other providers
/// use). When the track's length is
/// known, a sheet stating another length is dropped, and among the rest
/// the closest one wins; a sheet that states no length is kept, after the
/// ones that match. Otherwise the API's own order stands.
fn best_hit<'a>(
    hits: &'a [SearchHit],
    query: &str,
    duration_secs: Option<f64>,
) -> Option<&'a SearchHit> {
    let mut named = hits.iter().filter(|hit| {
        hit.url.as_deref().and_then(page_url).is_some()
            && utils::str_score(&format!("{} {}", hit.title, hit.artist), query) >= MIN_SCORE
    });
    let Some(wanted) = duration_secs else {
        return named.next();
    };
    let gap = |hit: &SearchHit| hit.duration.map(|d| (d - wanted).abs());
    named
        // `map_or(true, …)` rather than `is_none_or`: the MSRV is 1.80.
        .filter(|hit| gap(hit).map_or(true, |g| g <= DURATION_TOLERANCE_SECS))
        // `min_by` returns the first of equal minima, so a tie keeps the
        // API's order.
        .min_by(|a, b| {
            let key = |hit: &SearchHit| gap(hit).unwrap_or(f64::INFINITY);
            key(a).total_cmp(&key(b))
        })
}

/// `raw` as a page address worth linking to: an `https` page on the site
/// itself, with no credentials or port. Anything else (another host, a
/// look-alike, plain `http`, a malformed string) is no page, and the
/// sheet it came with is not read.
pub(crate) fn page_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let host_ok = url
        .host_str()
        .is_some_and(|host| PAGE_HOSTS.contains(&host));
    (url.scheme() == "https"
        && host_ok
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

fn classify(text: String, page: String) -> Candidate {
    if matches!(
        utils::detect_format(&text),
        crate::LyricsFormat::Lrc | crate::LyricsFormat::EnhancedLrc
    ) {
        Candidate {
            synced: Some(text),
            synced_page: Some(page),
            ..Candidate::default()
        }
    } else {
        Candidate {
            unsynced: Some(text),
            unsynced_page: Some(page),
            ..Candidate::default()
        }
    }
}

#[cfg(test)]
mod tests;
