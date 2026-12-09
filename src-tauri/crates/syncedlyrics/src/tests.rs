use super::*;

#[test]
fn only_an_unreachable_provider_counts_as_transport() {
    assert!(Error::Transport {
        message: "connect timeout".into(),
        source: None,
    }
    .is_transport());
    assert!(!Error::Provider("stub page".into()).is_transport());
    let json = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
    assert!(!Error::Json(json).is_transport());
}

#[test]
fn a_miss_is_a_verdict_only_when_someone_answered() {
    let nobody = SearchReport {
        failures: vec![ProviderFailure {
            provider: Provider::Megalobiz,
            error: Error::Transport {
                message: "connect timeout".into(),
                source: None,
            },
        }],
        ..SearchReport::default()
    };
    assert!(!nobody.has_verdict());

    let partial = SearchReport {
        answered: vec![Provider::Lrclib],
        ..nobody
    };
    assert!(partial.has_verdict());
    assert!(!partial.failures.is_empty());
}

#[test]
fn detects_enhanced_lrc() {
    let content = "[00:01.00]<00:01.00>Hello <00:01.50>world";
    assert_eq!(detect_format(content), LyricsFormat::EnhancedLrc);
}

#[test]
fn a_page_link_follows_the_lyrics_it_credits() {
    let page = Some("https://megalobiz.com/lrc/1/x".to_string());
    // Plain lyrics with their page, then synced lyrics from a provider
    // that gives none: the synced text wins and must not borrow the link.
    let mut merged = Candidate {
        unsynced: Some("One\nTwo".into()),
        unsynced_page: page.clone(),
        ..Candidate::default()
    };
    merged.update(Candidate {
        synced: Some("[00:01.00]One".into()),
        ..Candidate::default()
    });
    let synced = merged
        .into_result(SearchMode::PreferSynced, Provider::Lrclib)
        .unwrap();
    assert_eq!(synced.source_url, None);

    // The same plain lyrics, alone: the link comes with them.
    let plain = Candidate {
        unsynced: Some("One\nTwo".into()),
        unsynced_page: page.clone(),
        ..Candidate::default()
    }
    .into_result(SearchMode::PreferSynced, Provider::Megalobiz)
    .unwrap();
    assert_eq!(plain.source_url, page);

    // Synced lyrics read as plain text keep their page.
    let flattened = Candidate {
        synced: Some("[00:01.00]One".into()),
        synced_page: page.clone(),
        ..Candidate::default()
    }
    .into_result(SearchMode::Plaintext, Provider::Megalobiz)
    .unwrap();
    assert_eq!(flattened.content, "One");
    assert_eq!(flattened.source_url, page);
}
