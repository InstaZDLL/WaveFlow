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
//! One lookup is a `/search`, then `/lrc/{id}` for the chosen sheet (or
//! the next ones, up to [`MAX_SHEET_READS`], when a sheet is gone since
//! the search listed it). Every request waits for its turn on a
//! process-wide pacer ([`MIN_GAP`]), so a library prefetch never bursts.
//! A `429` comes back as an HTTP status error, which the host counts as
//! the provider being unreachable and answers with its cooldown; its
//! `Retry-After`, when it gives one, also closes the pacer until then, so
//! no request of this process leaves before the API said it may.
//!
//! The pacer's queue can last a while, and the caller may go offline in
//! the meantime: the search asks its [`Query::stop`] after every wait,
//! right before each request, and gives up with [`Error::Stopped`].
//!
//! Nothing here follows an address out of a response. The sheet is read
//! by its numeric id under the pinned API host, and the page address the
//! search returns is only kept, never requested, and only when it is an
//! `https` page on the site itself ([`page_url`]); a sheet whose page is
//! anything else is passed over like one that names another song.

use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use reqwest::header::RETRY_AFTER;
use reqwest::StatusCode;
use serde::Deserialize;
use url::Url;

use crate::http::safe_json;
use crate::{utils, Candidate, Error, Result, SearchMode};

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
/// In milliseconds, compared as integers: 5 s off exactly still passes.
const DURATION_TOLERANCE_MS: u64 = 5_000;

/// How many results the search asks for. Enough to step past a few
/// sheets timed for another recording, and the API's default is 10.
const SEARCH_LIMIT: &str = "10";

/// How many sheets one lookup reads at most, best first, when the ones
/// before are gone (`404`) or empty. Each read is one more slot on the
/// pacer, so a lookup never queues more than a few of them.
const MAX_SHEET_READS: usize = 3;

/// Spacing between two requests to the API, process-wide. The keyless
/// limit is 30 a minute; a request every two seconds is exactly that, so
/// a little margin keeps a fixed one-minute window from ever counting 31.
const MIN_GAP: Duration = Duration::from_millis(2_100);

/// The longest `Retry-After` taken at its word. The daily quota resets
/// within a day; a longer wait is a malformed or hostile header, and
/// closing the provider for longer than a day on its say-so is not worth
/// it.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The process-wide pacer every request to the API goes through.
static PACER: Pacer = Pacer::new(MIN_GAP);

/// What a search needs to ask the API.
pub struct Query<'a> {
    /// Free text, `"{title} {artist}"`, used when there is no title, and
    /// always to score the results.
    pub text: &'a str,
    pub title: Option<&'a str>,
    pub artist: Option<&'a str>,
    pub duration_ms: Option<u64>,
    /// What the search wants: a sheet in plain text ends a lookup only
    /// when plain text is what it asks for.
    pub mode: SearchMode,
    /// Asked before each request, after any wait for its turn: `true`
    /// gives the search up with [`Error::Stopped`] instead of sending it
    /// (the host going offline while the request queued).
    pub stop: Option<fn() -> bool>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    /// Required: a `200` whose body lacks the list is no answer, and must
    /// not read as an empty one, which would be cached as "no lyrics".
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
    let title = query.title.filter(|t| !t.trim().is_empty());
    let mut params: Vec<(&str, String)> = match title {
        Some(title) => {
            let mut params = vec![("title", title.to_string())];
            if let Some(artist) = query.artist.filter(|a| !a.trim().is_empty()) {
                params.push(("artist", artist.to_string()));
            }
            params
        }
        None => vec![("q", query.text.to_string())],
    };
    let duration_ms = query.duration_ms.filter(|ms| *ms > 0);
    if let Some(ms) = duration_ms {
        // Whole seconds, rounded half up.
        params.push(("duration", format!("{}", (ms + 500) / 1000)));
    }
    params.push(("limit", SEARCH_LIMIT.to_string()));

    PACER.turn(query.stop).await?;
    let response = refuse_redirect(
        http.get(format!("{API_BASE}/search"))
            .query(&params)
            .send()
            .await?,
    )?;
    // A 400 is the API declining this query (it wants two letters or
    // digits): nothing to find for it, which says nothing about the
    // provider's health.
    if response.status() == StatusCode::BAD_REQUEST {
        return Ok(None);
    }
    PACER.note_refusal(&response);
    let found: SearchResponse = safe_json(response.error_for_status()?).await?;
    let hits = ranked_hits(&found.results, query.text, title, duration_ms);

    first_readable(&hits, query.mode, |id| {
        read_sheet(http, &PACER, API_BASE, id, query.stop)
    })
    .await
}

/// `GET {base}/lrc/{id}`, on `pacer`: the sheet's text, or `None` when the
/// API no longer has it (`404`). A sheet that does not decode is
/// [`Error::Json`]; anything else that fails is the provider failing.
async fn read_sheet(
    http: &reqwest::Client,
    pacer: &Pacer,
    base: &str,
    id: u64,
    stop: Option<fn() -> bool>,
) -> Result<Option<String>> {
    pacer.turn(stop).await?;
    let response = refuse_redirect(http.get(format!("{base}/lrc/{id}")).send().await?)?;
    // The sheet was listed and is gone by the time it is read.
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    pacer.note_refusal(&response);
    let sheet: LrcSheet = safe_json(response.error_for_status()?).await?;
    Ok(Some(sheet.lrc.unwrap_or_default()))
}

/// The API answers in place, so a redirect is a failure of the provider,
/// never followed: `http` is a client that follows none
/// ([`crate::http::build_client_without_redirects`]), and the `3xx` it
/// hands back stops here, where `error_for_status` would let it through.
fn refuse_redirect(response: reqwest::Response) -> Result<reqwest::Response> {
    if response.status().is_redirection() {
        return Err(Error::Provider(format!(
            "megalobiz answered with a redirect ({})",
            response.status().as_u16()
        )));
    }
    Ok(response)
}

/// Read the hits in order until one gives the lyrics `mode` asks for, at
/// most [`MAX_SHEET_READS`] of them; `read` answers a sheet's text, or
/// `None` when the API no longer has it (`404`). Returns the lyrics with
/// the page to link to.
///
/// Each sheet is classified as it is read. Synced lyrics end the lookup in
/// every mode; plain text ends it only in [`SearchMode::Plaintext`]. When
/// synced lyrics are preferred, the first plain-text sheet is kept, with
/// its page, and given back if no synced sheet follows within the reads;
/// when only synced lyrics will do, a plain-text sheet counts like an
/// empty one. After that plain-text one, a sheet gone (`404`), empty or
/// undecodable ends the lookup with it; any other failure still fails it.
///
/// A sheet gone since the search listed it says nothing about this track,
/// so the next one is read. When none answers and one of them was gone,
/// or the cap left some unread, the lookup is an error rather than a miss:
/// the search listed lyrics for this track that were not all read, so "no
/// lyrics" would be wrong, and a miss can be cached for good (a radio song
/// is never asked again). Only every listed sheet read and empty is a
/// miss.
async fn first_readable<F, Fut>(
    hits: &[&SearchHit],
    mode: SearchMode,
    mut read: F,
) -> Result<Option<Candidate>>
where
    F: FnMut(u64) -> Fut,
    Fut: Future<Output = Result<Option<String>>>,
{
    let mut gone = false;
    let mut reads = 0;
    // The first plain-text sheet, while a synced one is looked for.
    let mut plain: Option<Candidate> = None;
    for hit in hits {
        // `ranked_hits` only offers a hit with a page; asked again rather
        // than assumed, since the lyrics must not leave without it.
        let Some(page) = hit.url.as_deref().and_then(page_url) else {
            continue;
        };
        if reads == MAX_SHEET_READS {
            if plain.is_some() {
                break;
            }
            return Err(Error::Provider(
                "megalobiz listed more sheets for this track than a lookup reads".into(),
            ));
        }
        reads += 1;
        let answer = match read(hit.id).await {
            Ok(answer) => answer,
            // A sheet that does not decode, after a plain-text one was
            // found, leaves that one standing: it says nothing of the
            // provider. Every other failure ends the lookup as one, plain
            // text in hand or not: a refusal (a `429`, the pacer closed by
            // its `Retry-After`), a redirect, a 5xx, the API unreachable.
            // Answering then would count as the provider answering and lift
            // its cooldown. A stop gives the search up.
            Err(Error::Json(_)) if plain.is_some() => break,
            Err(err) => return Err(err),
        };
        let Some(text) = answer else {
            gone = true;
            continue;
        };
        let text = text.trim();
        // An empty sheet: no lyrics on this one, the next may have.
        if text.is_empty() {
            continue;
        }
        let found = classify(text.to_string(), page);
        if found.synced.is_some() || mode == SearchMode::Plaintext {
            return Ok(Some(found));
        }
        if mode == SearchMode::PreferSynced && plain.is_none() {
            plain = Some(found);
        }
    }
    if plain.is_some() {
        return Ok(plain);
    }
    if gone {
        return Err(Error::Provider(
            "megalobiz listed sheets for this track that are gone".into(),
        ));
    }
    Ok(None)
}

/// The process-wide spacing of requests to the API, and the wait a `429`
/// asked for.
struct Pacer {
    gap: Duration,
    state: Mutex<PacerState>,
}

#[derive(Debug, Default, PartialEq)]
struct PacerState {
    /// When the next request may leave: `gap` after the last one that
    /// did. `None` until the first one.
    next: Option<Instant>,
    /// No request leaves before this: the `Retry-After` of the last `429`.
    closed_until: Option<Instant>,
}

/// What a request asking for its turn is told.
#[derive(Debug, PartialEq)]
enum Turn {
    /// Leave now; the departure is recorded.
    Go,
    /// Ask again after this long.
    Wait(Duration),
    /// The API asked for no request before this long from now.
    Closed(Duration),
}

impl Pacer {
    const fn new(gap: Duration) -> Self {
        Self {
            gap,
            state: Mutex::new(PacerState {
                next: None,
                closed_until: None,
            }),
        }
    }

    /// Wait until this request may leave.
    ///
    /// `stop` is asked before every attempt, so right after each wait and
    /// right before the request leaves. While a `Retry-After` holds, the
    /// request fails at once instead of waiting it out: a lookup is not
    /// held for minutes, and the failure puts the provider on the host's
    /// cooldown.
    ///
    /// The spacing is measured from the moment a request actually leaves,
    /// not from a turn booked in advance: a task asks again each time it
    /// wakes, so several waits that expire together (a runtime that
    /// stalled, a machine back from sleep) still leave one gap apart.
    async fn turn(&self, stop: Option<fn() -> bool>) -> Result<()> {
        loop {
            if stop.is_some_and(|stop| stop()) {
                return Err(Error::Stopped);
            }
            let turn = {
                // Nothing panics while the lock is held; a poisoned one
                // still holds valid instants, so pacing goes on.
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                try_depart(&mut state, Instant::now(), self.gap)
            };
            match turn {
                Turn::Go => return Ok(()),
                Turn::Wait(wait) => tokio::time::sleep(wait).await,
                Turn::Closed(left) => {
                    return Err(Error::Transport {
                        message: format!(
                            "megalobiz asked for no request for another {} s",
                            left.as_secs()
                        ),
                        source: None,
                    })
                }
            }
        }
    }

    /// Close the pacer for the `Retry-After` of a `429`, if it gives one.
    fn note_refusal(&self, response: &reqwest::Response) {
        if response.status() != StatusCode::TOO_MANY_REQUESTS {
            return;
        }
        let Some(wait) = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| retry_after(value, SystemTime::now()))
        else {
            return;
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        close(&mut state, Instant::now(), wait);
    }
}

/// Leave now if no `Retry-After` holds and the last departure was at least
/// `gap` ago, recording this one; otherwise how long until either is over.
fn try_depart(state: &mut PacerState, now: Instant, gap: Duration) -> Turn {
    if let Some(until) = state.closed_until {
        if until > now {
            return Turn::Closed(until - now);
        }
        state.closed_until = None;
    }
    match state.next {
        Some(at) if at > now => Turn::Wait(at - now),
        _ => {
            state.next = Some(now + gap);
            Turn::Go
        }
    }
}

/// Keep requests back for `wait` from `now`. A later `429` asking for less
/// never shortens a wait already asked for.
fn close(state: &mut PacerState, now: Instant, wait: Duration) {
    let until = now + wait;
    if state.closed_until.map_or(true, |current| current < until) {
        state.closed_until = Some(until);
    }
}

/// A `Retry-After` value as a wait from `now`: either seconds or an HTTP
/// date (RFC 9110), capped at [`MAX_RETRY_AFTER`]. A date already past is
/// no wait; anything unreadable is `None`.
fn retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    let wait = match value.parse::<u64>() {
        Ok(secs) => Duration::from_secs(secs),
        Err(_) => httpdate::parse_http_date(value)
            .ok()?
            .duration_since(now)
            .unwrap_or(Duration::ZERO),
    };
    Some(wait.min(MAX_RETRY_AFTER))
}

/// The hits worth reading, best first; empty when none is the same track.
///
/// A hit must have a page to link to ([`page_url`]), which the terms ask
/// for wherever its lyrics are shown, and must name the track: its title
/// and artist against the query, the same fuzzy score the other providers
/// use, and, when the track's title is known, its title against that
/// alone. The words of an artist's name are enough to carry the first
/// score past the threshold for any song of theirs ("Californication Red
/// Hot Chili Peppers" scores 80 against "Hello Red Hot Chili Peppers"),
/// and a sheet for another song is worse than none. When the track's
/// length is known, a sheet stating another length
/// is dropped, and the rest go closest first; a sheet that states no
/// length comes after the ones that match. Otherwise the API's own order
/// stands.
fn ranked_hits<'a>(
    hits: &'a [SearchHit],
    query: &str,
    title: Option<&str>,
    duration_ms: Option<u64>,
) -> Vec<&'a SearchHit> {
    let named = hits.iter().filter(|hit| {
        hit.url.as_deref().and_then(page_url).is_some()
            && utils::str_score(&format!("{} {}", hit.title, hit.artist), query) >= MIN_SCORE
            && title.map_or(true, |title| {
                utils::str_score(&hit.title, title) >= MIN_SCORE
            })
    });
    let Some(wanted) = duration_ms else {
        return named.collect();
    };
    let gap = |hit: &SearchHit| sheet_duration_ms(hit).map(|ms| ms.abs_diff(wanted));
    let mut ranked: Vec<&SearchHit> = named
        // `map_or(true, …)` rather than `is_none_or`: the MSRV is 1.80.
        .filter(|hit| gap(hit).map_or(true, |g| g <= DURATION_TOLERANCE_MS))
        .collect();
    // A stable sort, so a tie keeps the API's order.
    ranked.sort_by_key(|hit| gap(hit).unwrap_or(u64::MAX));
    ranked
}

/// A sheet's stated length in milliseconds, its seconds rounded to the
/// nearest one (half away from zero), so `128.002` is 128 002 ms and not
/// the float's 128 001.999…; `None` for a sheet that states none, or a
/// length that is no length (negative, not finite).
fn sheet_duration_ms(hit: &SearchHit) -> Option<u64> {
    let secs = hit.duration?;
    (secs.is_finite() && secs >= 0.0).then(|| (secs * 1000.0).round() as u64)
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
