use serde_json::json;
use waveflow_core::smart_playlists::custom::CustomRules;

use super::*;
use crate::{
    playlists::{Playlist, PlaylistLook, SmartField, SmartRule},
    profile_migration::{self, Play},
};

#[test]
fn exports_portable_profile_with_remapped_rules_and_activity() -> Result<()> {
    let work = tempfile::tempdir()?;
    let root = work.path().join("Music");
    fs::create_dir(&root)?;
    let original = work.path().join("Old Music");
    let song = root.join("Track.flac");
    let missing = root.join("Missing.flac");
    fs::write(&song, b"music fixture")?;
    let cover = work.path().join("cover.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([31, 180, 127])).save(&cover)?;
    let rule = |folder: &Path| {
        json!({
            "tree": {"type": "all", "children": [
                {"type": "any", "children": [
                    {"type": "leaf", "predicate": {"kind": "liked"}},
                    {"type": "leaf", "predicate": {"kind": "rating_min", "value": 204}}
                ]},
                {"type": "not", "child": {"type": "leaf", "predicate": {"kind": "year_min", "value": 2100}}},
                {"type": "leaf", "predicate": {"kind": "path_contains", "value": folder.to_string_lossy().replace('\\', "/")}}
            ]},
            "sort": "title_asc",
            "limit": 1
        })
    };
    let settings = Settings {
        folders: vec![root.clone()],
        liked: vec![song.clone()],
        recent: vec![missing.clone()],
        ratings: [(song.clone(), 4)].into(),
        profile_name: Some("Studio archive".into()),
        profile_color_id: Some("sky".into()),
        avatar: Some(cover.clone()),
        lyrics_overrides: [(song.clone(), "[00:12.20]Original lyric".into())].into(),
        archive_playlist_metadata: crate::imported_smart::ArchiveMetadata {
            folders: vec![(original.clone(), root.clone())],
            ..Default::default()
        },
        playlists: vec![
            Playlist {
                id: 1,
                name: "Manual".into(),
                description: "Ordered".into(),
                tracks: vec![song.clone(), missing.clone(), song.clone()],
                smart: None,
                look: PlaylistLook {
                    cover: Some(cover.clone()),
                    ..Default::default()
                },
            },
            Playlist {
                id: 2,
                name: "Smart".into(),
                description: String::new(),
                tracks: vec![song.clone()],
                smart: Some(SmartRule {
                    field: SmartField::All,
                    value: String::new(),
                    sort: Default::default(),
                    limit: None,
                    imported: None,
                    custom: Some(serde_json::from_value::<CustomRules>(rule(&original))?),
                }),
                look: Default::default(),
            },
        ],
        ..Default::default()
    };
    let track = Track {
        title: "Track".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        album_artist: "Artist".into(),
        genres: vec!["Electronic".into()],
        smart_tags: vec![("composer".into(), "Fixture".into())],
        year: Some(2024),
        number: 1,
        disc: 1,
        duration: 23_000,
        cover: Some(cover),
        artist_image: None,
        path: song.clone(),
        codec: Some("FLAC".into()),
        sample_rate: Some(48_000),
        bit_depth: Some(24),
        bitrate_kbps: None,
        channels: Some(2),
    };
    let history = History {
        events: vec![Play {
            path: song.clone(),
            ts: 1_792_000_000_000,
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration: track.duration,
            listened_ms: Some(20_400),
            completed: true,
            skipped: false,
        }],
        undated: vec![missing.clone()],
    };
    let target = work.path().join("studio.waveflow");
    write(
        &target,
        Snapshot {
            settings,
            tracks: vec![track],
            history,
        },
    )?;

    let archive = profile_migration::read(&target)?;
    assert_eq!(archive.name, "Studio archive");
    assert_eq!(archive.settings.folders, [root.clone()]);
    assert_eq!(archive.settings.liked, [song.clone()]);
    assert_eq!(archive.settings.recent, [missing.clone(), song.clone()]);
    assert_eq!(archive.settings.ratings[&song], 4);
    assert_eq!(
        archive.settings.lyrics_overrides[&song],
        "[00:12.20]Original lyric"
    );
    assert_eq!(archive.settings.profile_color_id.as_deref(), Some("sky"));
    assert!(archive.avatar.is_some());
    assert_eq!(archive.covers.len(), 1);
    assert_eq!(archive.covers[0].playlist_id, 1);
    assert_eq!(archive.smart_playlists, 1);
    assert_eq!(
        archive.settings.playlists[0].tracks,
        [song.clone(), missing.clone(), song.clone()]
    );
    let restored = archive.settings.playlists[1]
        .smart
        .as_ref()
        .unwrap()
        .rules()
        .unwrap();
    assert_eq!(serde_json::to_value(restored)?, rule(&root));
    assert_eq!(archive.history.events.len(), 1);
    let play = &archive.history.events[0];
    assert_eq!(play.path, song);
    assert_eq!(play.listened_ms, Some(20_400));
    assert!(play.completed);
    assert_eq!(archive.history.undated, [missing]);
    Ok(())
}
