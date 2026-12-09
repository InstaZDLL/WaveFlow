use super::*;

fn hit(id: u64, title: &str, artist: &str, duration: Option<f64>) -> SearchHit {
    SearchHit {
        id,
        title: title.into(),
        artist: artist.into(),
        duration,
        url: Some(format!("https://megalobiz.com/lrc/{id}/x")),
    }
}

/// The hit a free-text lookup (no title) reads first.
fn best_hit<'a>(
    hits: &'a [SearchHit],
    query: &str,
    duration_secs: Option<f64>,
) -> Option<&'a SearchHit> {
    ranked_hits(hits, query, None, duration_secs)
        .into_iter()
        .next()
}

/// The hit a lookup by title reads first.
fn best_hit_titled<'a>(
    hits: &'a [SearchHit],
    query: &str,
    title: &str,
    duration_secs: Option<f64>,
) -> Option<&'a SearchHit> {
    ranked_hits(hits, query, Some(title), duration_secs)
        .into_iter()
        .next()
}

#[test]
fn reads_the_search_response_the_api_documents() {
    // Shape of `GET /search` as served on 2026-12-09, lyrics-free.
    let body = r#"{"query":{"title":"Hello","artist":"Adele","duration":295},"count":2,
        "results":[
          {"id":2914,"title":"Hello","artist":"Adele","duration":294.98,"duration_diff":0.02,
           "sync":"manual","score":1,"url":"https://megalobiz.com/lrc/2914/hello",
           "lrc_url":"https://api.megalobiz.com/api/public/v1/lrc/2914?format=lrc"},
          {"id":289864,"title":"Hello","artist":"Adele","duration":null,"sync":"manual",
           "score":1,"url":"https://megalobiz.com/lrc/289864/hello",
           "lrc_url":"https://api.megalobiz.com/api/public/v1/lrc/289864?format=lrc"}]}"#;
    let parsed: SearchResponse = serde_json::from_str(body).unwrap();
    assert_eq!(parsed.results.len(), 2);
    assert_eq!(parsed.results[0].id, 2914);
    assert_eq!(parsed.results[0].duration, Some(294.98));
    assert_eq!(parsed.results[1].duration, None);
    assert_eq!(
        parsed.results[1].url.as_deref(),
        Some("https://megalobiz.com/lrc/289864/hello")
    );
}

#[test]
fn an_empty_search_reads_as_no_results() {
    let parsed: SearchResponse =
        serde_json::from_str(r#"{"query":{"q":"zz"},"count":0,"results":[]}"#).unwrap();
    assert!(parsed.results.is_empty());
}

#[test]
fn a_hit_that_names_another_song_is_refused() {
    // What the API returns for a title it does not know: the artist's
    // other songs, ranked by the artist alone.
    let hits = [
        hit(1, "Skyfall", "Adele", None),
        hit(2, "Make You Feel My Love", "Adele", Some(212.2)),
    ];
    assert!(best_hit(&hits, "Some Unknown Song Adele", Some(200.0)).is_none());
    assert!(best_hit(&hits, "Some Unknown Song Adele", None).is_none());
}

#[test]
fn another_song_by_the_same_artist_is_refused() {
    // The artist's name alone carries "title + artist" past the threshold
    // (80 against the query); the title is asked on its own.
    let hits = [hit(
        1,
        "Californication",
        "Red Hot Chili Peppers",
        Some(321.0),
    )];
    let query = "Hello Red Hot Chili Peppers";
    assert!(best_hit_titled(&hits, query, "Hello", Some(320.0)).is_none());
    assert!(best_hit_titled(&hits, query, "Hello", None).is_none());
    // A free-text lookup has no title to ask, and keeps the one check.
    assert_eq!(best_hit(&hits, query, None).unwrap().id, 1);
}

#[test]
fn the_song_itself_still_passes_the_title_check() {
    let hits = [
        hit(1, "Californication", "Red Hot Chili Peppers", None),
        hit(2, "Hello", "Red Hot Chili Peppers", None),
    ];
    let query = "Hello Red Hot Chili Peppers";
    assert_eq!(best_hit_titled(&hits, query, "Hello", None).unwrap().id, 2);
    // A track title carrying more than the sheet's (a remaster note) still
    // names the same song.
    assert_eq!(
        best_hit_titled(&hits, query, "Hello (Remastered 2011)", None)
            .unwrap()
            .id,
        2
    );
}

#[test]
fn an_accented_title_still_names_its_sheet() {
    // A track tagged with its accents, a sheet listed without them.
    let hits = [hit(1, "Deja Vu", "Olivia Rodrigo", Some(215.0))];
    let query = "d\u{e9}j\u{e0} vu Olivia Rodrigo";
    assert_eq!(
        best_hit_titled(&hits, query, "d\u{e9}j\u{e0} vu", Some(215.0))
            .unwrap()
            .id,
        1
    );
}

#[test]
fn the_sheet_timed_for_this_recording_wins() {
    let hits = [
        // Listed first by the API, timed for another recording.
        hit(1, "Hello", "Adele", Some(150.0)),
        hit(2, "Hello", "Adele", None),
        hit(3, "Hello", "Adele", Some(297.5)),
        hit(4, "Hello", "Adele", Some(295.4)),
    ];
    assert_eq!(best_hit(&hits, "Hello Adele", Some(295.0)).unwrap().id, 4);
}

#[test]
fn a_sheet_with_no_page_to_link_to_is_passed_over() {
    // The terms ask for the link wherever the lyrics are shown: without a
    // page on the site, the sheet is not read, and the next one is.
    let mut no_page = hit(1, "Hello", "Adele", Some(295.0));
    no_page.url = None;
    let mut elsewhere = hit(2, "Hello", "Adele", Some(295.0));
    elsewhere.url = Some("https://megalobiz.com.evil.tld/lrc/2/hello".into());
    let linked = hit(3, "Hello", "Adele", Some(296.0));
    let hits = [no_page, elsewhere, linked];
    assert_eq!(best_hit(&hits, "Hello Adele", Some(295.0)).unwrap().id, 3);
    assert_eq!(best_hit(&hits, "Hello Adele", None).unwrap().id, 3);
    assert!(best_hit(&hits[..2], "Hello Adele", None).is_none());
}

#[test]
fn a_sheet_with_no_length_is_kept_when_none_matches() {
    let hits = [
        hit(1, "Hello", "Adele", Some(150.0)),
        hit(2, "Hello", "Adele", None),
    ];
    assert_eq!(best_hit(&hits, "Hello Adele", Some(295.0)).unwrap().id, 2);
}

#[test]
fn a_sheet_timed_for_another_recording_alone_is_no_hit() {
    let hits = [hit(1, "Hello", "Adele", Some(150.0))];
    assert!(best_hit(&hits, "Hello Adele", Some(295.0)).is_none());
}

#[test]
fn without_a_length_the_api_order_stands() {
    let hits = [
        hit(1, "Hello", "Adele", Some(150.0)),
        hit(2, "Hello", "Adele", Some(295.0)),
    ];
    assert_eq!(best_hit(&hits, "Hello Adele", None).unwrap().id, 1);
}

#[test]
fn ties_keep_the_api_order() {
    let hits = [
        hit(7, "Hello", "Adele", Some(296.0)),
        hit(8, "Hello", "Adele", Some(294.0)),
    ];
    assert_eq!(best_hit(&hits, "Hello Adele", Some(295.0)).unwrap().id, 7);
}

#[test]
fn only_an_https_page_on_the_site_is_kept_as_a_link() {
    assert_eq!(
        page_url("https://megalobiz.com/lrc/2914/hello").as_deref(),
        Some("https://megalobiz.com/lrc/2914/hello")
    );
    assert!(page_url("https://www.megalobiz.com/lrc/2914/hello").is_some());

    for refused in [
        // Plain http, another scheme.
        "http://megalobiz.com/lrc/2914/hello",
        "javascript:alert(1)",
        "file:///etc/passwd",
        // Look-alike hosts.
        "https://megalobiz.com.evil.tld/lrc/1",
        "https://evilmegalobiz.com/lrc/1",
        "https://api.megalobiz.com/api/public/v1/lrc/1",
        "https://x.megalobiz.com/lrc/1",
        // The site's name in the userinfo, another host behind it.
        "https://megalobiz.com@evil.tld/lrc/1",
        "https://user:pass@megalobiz.com/lrc/1",
        "https://megalobiz.com:8443/lrc/1",
        // Not an address at all, or a relative one.
        "/lrc/2914/hello",
        "//evil.tld/lrc/1",
        "",
    ] {
        assert_eq!(page_url(refused), None, "{refused}");
    }
}

#[test]
fn synced_and_plain_sheets_carry_their_page() {
    let page = "https://megalobiz.com/lrc/1/x".to_string();
    let synced = classify("[00:01.00]One\n[00:02.00]Two".into(), page.clone());
    assert!(synced.synced.is_some() && synced.unsynced.is_none());
    assert_eq!(synced.synced_page.as_deref(), Some(page.as_str()));
    assert_eq!(synced.unsynced_page, None);

    let plain = classify("One\nTwo".into(), page.clone());
    assert!(plain.unsynced.is_some() && plain.synced.is_none());
    assert_eq!(plain.unsynced_page.as_deref(), Some(page.as_str()));
    assert_eq!(plain.synced_page, None);
}

/// Run `waiters` requests that all ask at `t0` through the pacer, waking
/// each one when it was told to, plus `stall` (a runtime that stalled, a
/// machine back from sleep); returns the instants they actually left.
fn departures(waiters: usize, gap: Duration, stall: Duration) -> Vec<Instant> {
    let t0 = Instant::now();
    let mut state = PacerState::default();
    let mut asks: Vec<Instant> = vec![t0; waiters];
    let mut left = Vec::new();
    while !asks.is_empty() {
        // Whoever asks earliest goes first, as the runtime would wake them.
        asks.sort();
        let now = asks.remove(0);
        match try_depart(&mut state, now, gap) {
            Turn::Go => left.push(now),
            Turn::Wait(wait) => asks.push(now + wait + stall),
            Turn::Closed(_) => unreachable!("never closed here"),
        }
    }
    left
}

#[test]
fn requests_are_spaced_out_never_bunched() {
    let gap = Duration::from_secs(2);
    let left = departures(4, gap, Duration::ZERO);
    assert_eq!(left.len(), 4);
    for pair in left.windows(2) {
        assert!(pair[1] - pair[0] >= gap, "{:?}", pair[1] - pair[0]);
    }
}

#[test]
fn waits_that_expire_together_still_leave_one_gap_apart() {
    // Every waiter wakes ten seconds late, all at once: their booked turns
    // are long past, and still only one of them may leave at a time.
    let gap = Duration::from_secs(2);
    let left = departures(4, gap, Duration::from_secs(10));
    assert_eq!(left.len(), 4);
    for pair in left.windows(2) {
        assert!(pair[1] - pair[0] >= gap, "{:?}", pair[1] - pair[0]);
    }
}

#[test]
fn after_a_quiet_spell_a_request_leaves_at_once() {
    let gap = Duration::from_secs(2);
    let t0 = Instant::now();
    let mut state = PacerState::default();
    assert_eq!(try_depart(&mut state, t0, gap), Turn::Go);
    assert_eq!(try_depart(&mut state, t0, gap), Turn::Wait(gap));
    let later = t0 + Duration::from_secs(60);
    assert_eq!(try_depart(&mut state, later, gap), Turn::Go);
    assert_eq!(state.next, Some(later + gap));
}

#[test]
fn the_pacer_stays_under_the_keyless_limit() {
    // 30 requests a minute: any window of 60 s holds at most 30 slots.
    assert!(MIN_GAP * 30 > Duration::from_secs(60));
}

#[test]
fn the_sheets_timed_for_this_recording_come_closest_first() {
    let hits = [
        hit(1, "Hello", "Adele", None),
        hit(2, "Hello", "Adele", Some(298.0)),
        hit(3, "Hello", "Adele", Some(150.0)),
        hit(4, "Hello", "Adele", Some(295.5)),
    ];
    let ids: Vec<u64> = ranked_hits(&hits, "Hello Adele", Some("Hello"), Some(295.0))
        .iter()
        .map(|hit| hit.id)
        .collect();
    assert_eq!(ids, [4, 2, 1]);
}

/// Run [`first_readable`] over `hits` with sheets answered from `sheets`
/// (`None` = gone), recording which ids were read.
async fn read_sheets(
    hits: &[SearchHit],
    sheets: &[(u64, Option<&str>)],
) -> (Result<Option<(String, String)>>, Vec<u64>) {
    let refs: Vec<&SearchHit> = hits.iter().collect();
    let read_ids = std::cell::RefCell::new(Vec::new());
    let result = first_readable(&refs, |id| {
        read_ids.borrow_mut().push(id);
        let sheet = sheets
            .iter()
            .find(|(sheet_id, _)| *sheet_id == id)
            .and_then(|(_, text)| *text)
            .map(str::to_string);
        async move { Ok(sheet) }
    })
    .await;
    (result, read_ids.into_inner())
}

#[tokio::test]
async fn a_sheet_gone_since_the_search_hands_over_to_the_next() {
    let hits = [
        hit(1, "Hello", "Adele", None),
        hit(2, "Hello", "Adele", None),
    ];
    let (result, read) = read_sheets(&hits, &[(1, None), (2, Some("[00:01.00]Hello"))]).await;
    let (text, page) = result.unwrap().expect("the second sheet");
    assert_eq!(text, "[00:01.00]Hello");
    // The page that goes with the lyrics read, not the first hit's.
    assert_eq!(page, "https://megalobiz.com/lrc/2/x");
    assert_eq!(read, [1, 2]);
}

#[tokio::test]
async fn every_listed_sheet_gone_is_a_failure_not_a_miss() {
    // A miss would be cached as "no lyrics" for a track the search listed
    // lyrics for; an error leaves the lookup to be tried again.
    let hits = [
        hit(1, "Hello", "Adele", None),
        hit(2, "Hello", "Adele", None),
    ];
    let (result, read) = read_sheets(&hits, &[(1, None), (2, None)]).await;
    let err = result.unwrap_err();
    assert!(matches!(err, Error::Provider(_)), "{err:?}");
    assert!(!err.is_transport());
    assert_eq!(read, [1, 2]);
}

#[tokio::test]
async fn an_empty_sheet_alone_is_a_miss() {
    let hits = [hit(1, "Hello", "Adele", None)];
    let (result, _) = read_sheets(&hits, &[(1, Some("  \n "))]).await;
    assert!(result.unwrap().is_none());
}

#[tokio::test]
async fn sheets_left_unread_are_a_failure_not_a_miss() {
    // Three empty sheets read, a fourth never asked: it may hold the
    // lyrics, so the lookup cannot answer "no lyrics".
    let hits: Vec<SearchHit> = (1..=4).map(|id| hit(id, "Hello", "Adele", None)).collect();
    let empty = Some("");
    let (result, read) =
        read_sheets(&hits, &[(1, empty), (2, empty), (3, empty), (4, empty)]).await;
    let err = result.unwrap_err();
    assert!(matches!(err, Error::Provider(_)), "{err:?}");
    assert_eq!(read, [1, 2, 3]);
    // Every listed sheet read and empty: a miss.
    let (result, read) = read_sheets(&hits[..3], &[(1, empty), (2, empty), (3, empty)]).await;
    assert!(result.unwrap().is_none());
    assert_eq!(read, [1, 2, 3]);
}

#[tokio::test]
async fn a_lookup_reads_a_few_sheets_at_most() {
    let hits: Vec<SearchHit> = (1..=6).map(|id| hit(id, "Hello", "Adele", None)).collect();
    let (result, read) = read_sheets(&hits, &[]).await;
    assert!(result.is_err());
    assert_eq!(read.len(), MAX_SHEET_READS);
}

#[test]
fn retry_after_reads_seconds_and_http_dates() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    assert_eq!(retry_after("120", now), Some(Duration::from_secs(120)));
    assert_eq!(retry_after(" 0 ", now), Some(Duration::ZERO));
    // 2001-09-09T01:46:40Z is `now`; ninety seconds later.
    assert_eq!(
        retry_after("Sun, 09 Sep 2001 01:48:10 GMT", now),
        Some(Duration::from_secs(90))
    );
    // A date already past asks for no wait.
    assert_eq!(
        retry_after("Sun, 09 Sep 2001 01:00:00 GMT", now),
        Some(Duration::ZERO)
    );
    assert_eq!(retry_after("soon", now), None);
    assert_eq!(retry_after("-5", now), None);
    assert_eq!(retry_after("", now), None);
}

#[test]
fn retry_after_is_capped_at_a_day() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    assert_eq!(retry_after("31536000", now), Some(MAX_RETRY_AFTER));
    assert_eq!(
        retry_after(&u64::MAX.to_string(), now),
        Some(MAX_RETRY_AFTER)
    );
    assert_eq!(
        retry_after("Fri, 01 Jan 2100 00:00:00 GMT", now),
        Some(MAX_RETRY_AFTER)
    );
}

#[test]
fn nothing_leaves_while_a_retry_after_holds() {
    let gap = Duration::from_secs(2);
    let t0 = Instant::now();
    let mut state = PacerState::default();
    close(&mut state, t0, Duration::from_secs(60));
    // Not even a request whose spacing allows it: the search's and the
    // sheet's alike.
    assert_eq!(
        try_depart(&mut state, t0 + Duration::from_secs(10), gap),
        Turn::Closed(Duration::from_secs(50))
    );
    assert_eq!(state.next, None);
    // A later 429 asking for less does not shorten it.
    close(
        &mut state,
        t0 + Duration::from_secs(10),
        Duration::from_secs(5),
    );
    assert_eq!(state.closed_until, Some(t0 + Duration::from_secs(60)));
    let after = t0 + Duration::from_secs(60);
    assert_eq!(try_depart(&mut state, after, gap), Turn::Go);
    assert_eq!(state.closed_until, None);
}

#[tokio::test]
async fn a_closed_pacer_fails_at_once_instead_of_waiting() {
    let pacer = Pacer::new(Duration::from_millis(10));
    {
        let mut state = pacer.state.lock().unwrap();
        close(&mut state, Instant::now(), Duration::from_secs(3_600));
    }
    let asked = Instant::now();
    let err = pacer.turn(None).await.unwrap_err();
    assert!(asked.elapsed() < Duration::from_secs(1));
    // A transport failure, so the host puts the provider on its cooldown.
    assert!(err.is_transport(), "{err:?}");
}

static OFFLINE_FROM_THE_START: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[tokio::test]
async fn a_stopped_search_sends_nothing() {
    use std::sync::atomic::Ordering;
    let pacer = Pacer::new(Duration::from_millis(10));
    OFFLINE_FROM_THE_START.store(true, Ordering::SeqCst);
    let stop: fn() -> bool = || OFFLINE_FROM_THE_START.load(Ordering::SeqCst);
    assert!(matches!(pacer.turn(Some(stop)).await, Err(Error::Stopped)));
    // No departure was recorded: the slot was not spent.
    assert_eq!(*pacer.state.lock().unwrap(), PacerState::default());
}

static OFFLINE_WHILE_QUEUED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[tokio::test]
async fn offline_mode_coming_on_while_queued_is_seen_after_the_wait() {
    use std::sync::atomic::Ordering;
    let pacer = Pacer::new(Duration::from_millis(300));
    let stop: fn() -> bool = || OFFLINE_WHILE_QUEUED.load(Ordering::SeqCst);
    // The first request takes the slot; the second queues behind it.
    pacer.turn(Some(stop)).await.unwrap();
    let (queued, ()) = tokio::join!(pacer.turn(Some(stop)), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        OFFLINE_WHILE_QUEUED.store(true, Ordering::SeqCst);
    });
    assert!(matches!(queued, Err(Error::Stopped)), "{queued:?}");
}

/// The real API, end to end: a search, then the sheet. Network, so
/// ignored by default: `cargo test -p waveflow-syncedlyrics -- --ignored
/// megalobiz_live`. Prints nothing of the lyrics, only their shape.
#[tokio::test]
#[ignore = "talks to api.megalobiz.com"]
async fn megalobiz_live_finds_a_synced_sheet_with_its_page() {
    let http = crate::http::build_client_without_redirects().unwrap();
    let query = Query {
        text: "Bohemian Rhapsody Queen",
        title: Some("Bohemian Rhapsody"),
        artist: Some("Queen"),
        duration_ms: Some(355_000),
        stop: None,
    };
    let found = search(&http, &query).await.unwrap().expect("a sheet");
    let synced = found.synced.expect("synced lyrics");
    assert!(synced.lines().count() > 10);
    let page = found.synced_page.expect("a page to link to");
    assert!(page.starts_with("https://megalobiz.com/lrc/"), "{page}");
}
