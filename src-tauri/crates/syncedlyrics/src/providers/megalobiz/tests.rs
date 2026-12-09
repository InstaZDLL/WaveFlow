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
    let mut next = None;
    let mut asks: Vec<Instant> = vec![t0; waiters];
    let mut left = Vec::new();
    while !asks.is_empty() {
        // Whoever asks earliest goes first, as the runtime would wake them.
        asks.sort();
        let now = asks.remove(0);
        match try_depart(&mut next, now, gap) {
            Ok(()) => left.push(now),
            Err(wait) => asks.push(now + wait + stall),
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
    let mut next = None;
    assert_eq!(try_depart(&mut next, t0, gap), Ok(()));
    assert_eq!(try_depart(&mut next, t0, gap), Err(gap));
    let later = t0 + Duration::from_secs(60);
    assert_eq!(try_depart(&mut next, later, gap), Ok(()));
    assert_eq!(next, Some(later + gap));
}

#[test]
fn the_pacer_stays_under_the_keyless_limit() {
    // 30 requests a minute: any window of 60 s holds at most 30 slots.
    assert!(MIN_GAP * 30 > Duration::from_secs(60));
}

/// The real API, end to end: a search, then the sheet. Network, so
/// ignored by default: `cargo test -p waveflow-syncedlyrics -- --ignored
/// megalobiz_live`. Prints nothing of the lyrics, only their shape.
#[tokio::test]
#[ignore = "talks to api.megalobiz.com"]
async fn megalobiz_live_finds_a_synced_sheet_with_its_page() {
    let http = crate::http::build_client().unwrap();
    let query = Query {
        text: "Bohemian Rhapsody Queen",
        title: Some("Bohemian Rhapsody"),
        artist: Some("Queen"),
        duration_ms: Some(355_000),
    };
    let found = search(&http, &query).await.unwrap().expect("a sheet");
    let synced = found.synced.expect("synced lyrics");
    assert!(synced.lines().count() > 10);
    let page = found.synced_page.expect("a page to link to");
    assert!(page.starts_with("https://megalobiz.com/lrc/"), "{page}");
}
