use crate::library::Library;
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};
use waveflow_core::{
    metadata::musicbrainz::shared_pacer,
    release_radar::{self, musicbrainz::MusicBrainzClient, ArtistQuery, LocalTrack, ReleaseRef},
};

pub const MAX_ARTISTS: usize = 100;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Release {
    pub id: String,
    pub artist: String,
    pub credit: String,
    pub title: String,
    pub date: String,
    pub kind: Option<String>,
}

pub struct Refresh {
    pub releases: Vec<Release>,
    pub checked: usize,
    pub complete: bool,
}

fn followable(name: &str) -> bool {
    !name.trim().is_empty()
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "unknown artist" | "various artists"
        )
}

pub fn artists(library: &Library) -> Vec<String> {
    let mut ranked: Vec<_> = library
        .artists
        .iter()
        .filter(|(name, _)| followable(name))
        .collect();
    ranked.sort_by(|(a, at), (b, bt)| bt.len().cmp(&at.len()).then_with(|| a.cmp(b)));
    ranked
        .into_iter()
        .take(MAX_ARTISTS)
        .map(|(name, _)| name.clone())
        .collect()
}

pub fn refresh(artists: Vec<String>, cancelled: &AtomicBool) -> Result<Refresh> {
    refresh_with(MusicBrainzClient::new(), artists, cancelled)
}

fn refresh_with(
    client: MusicBrainzClient,
    artists: Vec<String>,
    cancelled: &AtomicBool,
) -> Result<Refresh> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let pacer = shared_pacer();
        let cutoff = release_radar::cutoff_date(Utc::now(), release_radar::RECENT_DAYS);
        let mut releases = Vec::new();
        let mut seen = HashSet::new();
        let mut checked = 0;
        for name in &artists {
            pacer.wait().await;
            if cancelled.load(Relaxed) {
                break;
            }
            let page = match client
                .recent_release_groups(&ArtistQuery::Name(name), &cutoff)
                .await
            {
                Ok(page) => page,
                Err(error) if checked == 0 => return Err(anyhow!("MusicBrainz: {error}")),
                Err(_) => break,
            };
            checked += 1;
            for group in page.releases {
                // Keep each local-artist association for collaborations. The view
                // groups duplicate release IDs after finding a playable match.
                if seen.insert((group.id.clone(), name.clone())) {
                    releases.push(Release {
                        id: group.id,
                        artist: name.clone(),
                        credit: group.artist_credit,
                        title: group.title,
                        date: group.first_release_date,
                        kind: group.primary_type,
                    });
                }
            }
        }
        sort(&mut releases);
        Ok(Refresh {
            releases,
            checked,
            complete: checked == artists.len(),
        })
    })
}

pub fn sort(releases: &mut [Release]) {
    releases.sort_by(|a, b| {
        release_radar::date_key(&b.date)
            .cmp(&release_radar::date_key(&a.date))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.artist.cmp(&b.artist))
    });
}

pub fn local_matches(releases: &[Release], library: &Library) -> HashMap<String, Vec<usize>> {
    let artist_ids: HashMap<_, _> = releases
        .iter()
        .map(|r| r.artist.as_str())
        .filter(|artist| library.artists.contains_key(*artist))
        .enumerate()
        .map(|(i, artist)| (artist, i as i64))
        .collect();
    let refs: Vec<_> = releases
        .iter()
        .filter_map(|r| {
            Some(ReleaseRef {
                id: format!("{}:{}", r.id, r.artist),
                artist_id: *artist_ids.get(r.artist.as_str())?,
                title: r.title.clone(),
                primary_type: r.kind.clone(),
            })
        })
        .collect();
    let mut tracks = Vec::new();
    for (album_id, album) in library.albums.iter().enumerate() {
        for &id in &album.tracks {
            let t = &library.tracks[id];
            let mut seen = HashSet::new();
            for name in crate::library::credit_names(&t.artist)
                .chain(crate::library::credit_names(&t.album_artist))
                .filter(|name| seen.insert(*name))
            {
                if let Some(&artist_id) = artist_ids.get(name) {
                    tracks.push(LocalTrack {
                        track_id: id as i64,
                        artist_id,
                        title: t.title.clone(),
                        album_id: Some(album_id as i64),
                        album_title: Some(t.album.clone()),
                        disc_number: Some(t.disc.into()),
                        track_number: Some(t.number.into()),
                    });
                }
            }
        }
    }
    let matched = release_radar::match_releases(&refs, &tracks);
    let mut result = HashMap::new();
    for (key, found) in matched {
        let Some((release_id, _)) = key.split_once(':') else {
            continue;
        };
        let local: Vec<_> = found.track_ids.into_iter().map(|id| id as usize).collect();
        let entry = result.entry(release_id.to_owned()).or_insert_with(Vec::new);
        if local.len() > entry.len() || (local.len() == entry.len() && local < *entry) {
            *entry = local;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radar_ranks_library_artists_and_skips_compilation_credits() {
        let mut library = Library::default();
        library
            .artists
            .insert("Various Artists".into(), vec![0; 500]);
        library
            .artists
            .insert("Unknown Artist".into(), vec![0; 100]);
        library.artists.insert("Radiohead".into(), vec![2; 20]);
        for i in 0..MAX_ARTISTS + 3 {
            library.artists.insert(format!("Artist {i:02}"), vec![0]);
        }
        let names = artists(&library);
        assert_eq!(names.len(), MAX_ARTISTS);
        assert_eq!(names[0], "Radiohead");
        assert_eq!(names[1], "Artist 00");
        assert!(!names.iter().any(|name| name == "Various Artists"));
    }

    #[test]
    fn radar_parses_a_recent_release_from_the_core_client() {
        use std::io::{BufRead, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/ws/2", listener.local_addr().unwrap());
        let listener_thread = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut reader = std::io::BufReader::new(&mut conn);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("GET /ws/2/release-group?"));
            assert!(line.contains("Fixture+Artist"));
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            let body = serde_json::json!({"release-groups":[{
                "id":"12345678-0000-0000-0000-000000000000", "title":"Recent Record",
                "first-release-date": Utc::now().format("%Y-%m-%d").to_string(),
                "primary-type":"Album", "artist-credit":[{"name":"Fixture Artist"}]
            }]});
            let body = body.to_string();
            write!(conn, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let fresh = refresh_with(
            MusicBrainzClient::at(&endpoint),
            vec!["Fixture Artist".into()],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(fresh.complete);
        assert_eq!(fresh.checked, 1);
        assert_eq!(fresh.releases[0].title, "Recent Record");
        listener_thread.join().unwrap();
    }
}

pub fn valid_release_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn cover_destination(id: &str) -> Option<std::path::PathBuf> {
    valid_release_id(id).then_some(())?;
    Some(
        dirs::cache_dir()?
            .join("waveflow-native/radar")
            .join(format!("{id}.png")),
    )
}

pub fn cover(id: &str) -> Option<std::path::PathBuf> {
    cover_destination(id).filter(|path| path.is_file())
}

pub fn fetch_covers(ids: Vec<String>, cancel: &AtomicBool) -> Result<()> {
    use waveflow_core::metadata::coverartarchive::{CoverArtArchiveClient, CoverOf};
    let client = CoverArtArchiveClient::new(env!("CARGO_PKG_VERSION"), shared_pacer());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        for id in ids {
            if cancel.load(Relaxed) {
                break;
            }
            let Some(path) = cover_destination(&id) else {
                continue;
            };
            if path.is_file() {
                continue;
            }
            let bytes = match client.front(CoverOf::ReleaseGroup, &id).await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(_) => break,
            };
            if cancel.load(Relaxed) {
                break;
            }
            if !waveflow_core::podcast::accepts_cover(&bytes) {
                continue;
            }
            let Ok(image) = image::load_from_memory(&bytes) else {
                continue;
            };
            let mut png = std::io::Cursor::new(Vec::new());
            image
                .thumbnail(420, 420)
                .write_to(&mut png, image::ImageFormat::Png)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            waveflow_core::atomic_write::write_bytes(&path, &png.into_inner())?;
        }
        Ok(())
    })
}
