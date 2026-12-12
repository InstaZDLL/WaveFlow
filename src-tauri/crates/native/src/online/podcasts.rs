use anyhow::{anyhow, ensure, Context as _, Result};
use lofty::file::AudioFile as _;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    time::Duration,
};
use waveflow_core::podcast::{
    self, address,
    chapters::{self, Chapter, ChapterSource},
    directory, feed, id3, opml,
    transcript::{self, TranscriptLine, TranscriptRef},
};

use crate::library::Settings;

mod stream;
pub(crate) use stream::StreamRequest;

pub const MAX_SUBSCRIPTIONS: usize = 100;
const MAX_AUDIO_BYTES: u64 = 300 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_TRANSCRIPT_ATTEMPTS: usize = 4;
const EMPTY_CHAPTER_RECHECK: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    pub url: String,
    // Only the original typed address can authorize a local request.
    pub manual: bool,
    pub title: String,
    pub author: Option<String>,
    pub description: Option<String>,
    pub cover: Option<PathBuf>,
    pub episodes: Vec<Episode>,
}

pub struct EpisodeOrigin {
    pub id: String,
    url: String,
    manual: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Episode {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub release: Option<i64>,
    pub duration: u64,
    pub url: String,
    pub cover: Option<PathBuf>,
    #[serde(default)]
    pub season: Option<i64>,
    #[serde(default)]
    pub number: Option<i64>,
    #[serde(default)]
    pub enclosure_type: Option<String>,
    #[serde(default)]
    pub chapters_url: Option<String>,
    #[serde(default)]
    pub inline_chapters: Vec<Chapter>,
    #[serde(default)]
    pub transcripts: Vec<TranscriptRef>,
    #[serde(default)]
    pub position: u64,
    #[serde(default)]
    pub played: bool,
    pub audio: Option<PathBuf>,
}

impl Episode {
    fn from_feed(item: feed::FeedEpisode, cover: Option<PathBuf>) -> Self {
        Self {
            id: address::item_key(&item.guid),
            title: if item.title.is_empty() {
                "Untitled episode".into()
            } else {
                item.title
            },
            description: item.description,
            release: item.published_at,
            duration: item.duration_ms.unwrap_or_default().max(0) as u64,
            url: item.enclosure_url,
            cover,
            season: item.season,
            number: item.episode_number,
            enclosure_type: item.enclosure_type,
            chapters_url: item.chapters_url,
            inline_chapters: item.inline_chapters,
            transcripts: item.transcripts,
            position: 0,
            played: false,
            audio: None,
        }
    }
}

pub fn path(settings: &Settings) -> Result<PathBuf> {
    if settings.transient {
        return Ok(
            std::env::temp_dir().join(format!("waveflow-native-podcasts-{}", std::process::id()))
        );
    }
    Ok(settings
        .path()
        .context("No configuration directory")?
        .with_file_name("podcast-audio"))
}

fn local_origin(url: &reqwest::Url, manual: bool) -> Option<reqwest::Url> {
    let host = url.host_str()?;
    let loopback_or_lan = host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".local")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| !super::radio::public(ip));
    (manual && loopback_or_lan).then(|| url.clone())
}

pub fn subscribe(url: &str, manual: bool, folder: &Path) -> Result<Channel> {
    super::on_network(async { read_channel(url, manual, folder).await }, 45)
}

async fn read_channel(raw: &str, manual: bool, folder: &Path) -> Result<Channel> {
    let url = address::parse_address(raw).context("Enter a valid HTTP or HTTPS feed address")?;
    let (response, base) = super::open(url.clone(), local_origin(&url, manual)).await?;
    let bytes = super::read(response, podcast::MAX_FEED_BYTES).await?;
    let data = feed::parse_feed(&bytes, &base)
        .map_err(|_| anyhow!("The address did not return a podcast feed"))?;
    let id = address::feed_key(&url);
    let cover = match data.image_url.as_deref() {
        Some(raw) => {
            let path = folder.join(&id).join("cover.png");
            tokio::time::timeout(std::time::Duration::from_secs(5), artwork(raw, &path))
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    Ok(Channel {
        id,
        url: url.to_string(),
        manual,
        title: if data.title.is_empty() {
            "Untitled podcast".into()
        } else {
            data.title
        },
        author: data.author,
        description: data.description,
        episodes: data
            .episodes
            .into_iter()
            .map(|item| Episode::from_feed(item, cover.clone()))
            .collect(),
        cover,
    })
}

fn extra_path(
    folder: &Path,
    channel: &EpisodeOrigin,
    episode: &Episode,
    kind: &str,
    url: &str,
) -> PathBuf {
    let key = address::item_key(&format!("{}\n{}\n{kind}\n{url}", channel.id, episode.id));
    folder.join("extras").join(key)
}

fn cached(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

fn cache(path: &Path, bytes: &[u8]) {
    if path
        .parent()
        .is_some_and(|parent| std::fs::create_dir_all(parent).is_ok())
    {
        let _ = waveflow_core::atomic_write::write_bytes(path, bytes);
    }
}

fn recently_cached(path: &Path) -> bool {
    path.metadata()
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age < EMPTY_CHAPTER_RECHECK)
}

fn extra_response(
    raw: &str,
    channel: &EpisodeOrigin,
    limit: usize,
    prefix: bool,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    ensure!(!cancel.load(Relaxed), "Request cancelled");
    let url = address::parse_address(raw).context("Invalid episode address")?;
    let origin =
        address::parse_address(&channel.url).and_then(|feed| local_origin(&feed, channel.manual));
    super::on_network(
        async {
            let (mut response, _) = super::open(url, origin).await?;
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| anyhow!("The response was interrupted"))?
            {
                ensure!(!cancel.load(Relaxed), "Request cancelled");
                let room = limit - bytes.len();
                ensure!(prefix || chunk.len() <= room, "The response is too large");
                bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
                if prefix
                    && (bytes.len() == limit || bytes.len() >= 3 && !bytes.starts_with(b"ID3"))
                {
                    break;
                }
            }
            Ok(bytes)
        },
        8,
    )
}

pub struct EpisodeChapters {
    pub chapters: Vec<Chapter>,
    pub failure: Option<&'static str>,
}

pub fn load_chapters(
    channel: &EpisodeOrigin,
    episode: &Episode,
    folder: &Path,
    offline: bool,
    retry: bool,
    cancel: &AtomicBool,
) -> EpisodeChapters {
    let limit = podcast::MAX_CHAPTERS_BYTES;
    let mut failure = None;
    let mut json = None;
    if let Some(raw) = &episode.chapters_url {
        let path = extra_path(folder, channel, episode, "chapters", raw);
        json = if offline || !retry {
            cached(&path, limit)
                .and_then(|bytes| chapters::read_json(&bytes))
                .filter(|items| offline || !items.is_empty() || recently_cached(&path))
        } else {
            None
        };
        if json.is_none() {
            if offline {
                failure = Some("Connect to the Internet to load the chapter file.");
            } else {
                json = extra_response(raw, channel, limit, false, cancel)
                    .ok()
                    .and_then(|bytes| {
                        let items = chapters::read_json(&bytes)?;
                        cache(&path, &bytes);
                        Some(items)
                    });
                if json.is_none() {
                    failure = Some("The chapter file could not be read.");
                }
            }
        }
    }
    if let Some((_, chapters)) = chapters::choose(json, episode.inline_chapters.clone(), Vec::new())
    {
        return EpisodeChapters {
            chapters,
            failure: None,
        };
    }

    let local = episode
        .audio
        .as_ref()
        .and_then(|path| std::fs::File::open(path).ok());
    let mut tagged = if let Some(file) = local {
        id3::read_chapters(&mut std::io::BufReader::new(file), limit)
    } else {
        let path = extra_path(folder, channel, episode, "id3", &episode.url);
        let stored = if offline || !retry {
            cached(&path, limit)
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|text| chapters::read_cache(&text))
                .filter(|(source, items)| {
                    *source == ChapterSource::Id3
                        && (offline || !items.is_empty() || recently_cached(&path))
                })
                .map(|(_, chapters)| chapters)
        } else {
            None
        };
        if let Some(list) = stored {
            list
        } else if address::parse_address(&episode.url)
            .is_some_and(|url| id3::may_carry_tag(episode.enclosure_type.as_deref(), &url))
        {
            if offline {
                failure.get_or_insert("Connect to the Internet to check for embedded chapters.");
                Vec::new()
            } else {
                extra_response(&episode.url, channel, limit, true, cancel)
                    .map(|bytes| {
                        let items = id3::read_chapters(&mut std::io::Cursor::new(bytes), limit);
                        if let Some(text) = chapters::write_cache(ChapterSource::Id3, &items) {
                            if text.len() <= limit {
                                cache(&path, text.as_bytes());
                            }
                        }
                        items
                    })
                    .unwrap_or_else(|_| {
                        failure.get_or_insert("Embedded chapters could not be read.");
                        Vec::new()
                    })
            }
        } else {
            Vec::new()
        }
    };
    tagged = chapters::normalize(tagged, None);
    EpisodeChapters {
        failure: if tagged.is_empty() { failure } else { None },
        chapters: tagged,
    }
}

pub fn load_transcript(
    channel: &EpisodeOrigin,
    episode: &Episode,
    folder: &Path,
    offline: bool,
    cancel: &AtomicBool,
) -> Result<Vec<TranscriptLine>> {
    let ranked = transcript::ranked(&episode.transcripts);
    for reference in ranked.into_iter().take(MAX_TRANSCRIPT_ATTEMPTS) {
        let limit = podcast::MAX_TRANSCRIPT_BYTES;
        let path = extra_path(
            folder,
            channel,
            episode,
            reference.kind.stored(),
            &reference.url,
        );
        let decode = |bytes: &[u8]| {
            let lines = transcript::lines_of(&transcript::read(reference.kind, bytes).ok()?);
            (!lines.is_empty()).then_some(lines)
        };
        if let Some(lines) = cached(&path, limit).and_then(|bytes| decode(&bytes)) {
            return Ok(lines);
        }
        if !offline && !cancel.load(Relaxed) {
            if let Ok(bytes) = extra_response(&reference.url, channel, limit, false, cancel) {
                if let Some(lines) = decode(&bytes) {
                    cache(&path, &bytes);
                    return Ok(lines);
                }
            }
        }
    }
    anyhow::bail!(if offline {
        "Connect to the Internet to load the transcript."
    } else {
        "The transcript could not be read."
    })
}

async fn artwork(raw: &str, path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_owned());
    }
    let url = address::parse_address(raw)?;
    let (response, _) = super::open(url, None).await.ok()?;
    let bytes = super::read(response, MAX_IMAGE_BYTES).await.ok()?;
    if !podcast::accepts_cover(&bytes) {
        return None;
    }
    // GPUI looks at the file name when loading file-backed images. Cache PNGs
    // regardless of the server's extension and validate the decode once here.
    let path = path.with_extension("png");
    let image = image::load_from_memory(&bytes).ok()?;
    let mut encoded = std::io::Cursor::new(Vec::new());
    image
        .thumbnail(384, 384)
        .write_to(&mut encoded, image::ImageFormat::Png)
        .ok()?;
    std::fs::create_dir_all(path.parent()?).ok()?;
    waveflow_core::atomic_write::write_bytes(&path, &encoded.into_inner()).ok()?;
    Some(path)
}

impl Channel {
    pub fn origin(&self) -> EpisodeOrigin {
        EpisodeOrigin {
            id: self.id.clone(),
            url: self.url.clone(),
            manual: self.manual,
        }
    }

    pub fn merge(&mut self, mut fresh: Self) {
        let mut old: HashMap<_, _> = std::mem::take(&mut self.episodes)
            .into_iter()
            .map(|episode| (episode.id.clone(), episode))
            .collect();
        for episode in &mut fresh.episodes {
            if let Some(prior) = old.remove(&episode.id) {
                episode.position = prior.position;
                episode.played = prior.played;
                episode.audio = prior.audio;
                if episode.duration == 0 {
                    episode.duration = prior.duration;
                }
            }
        }
        // Feeds often expire older episodes; keep the ones the user has started or saved.
        fresh.episodes.extend(
            old.into_values()
                .filter(|episode| episode.audio.is_some() || episode.position > 0),
        );
        fresh
            .episodes
            .sort_by_key(|episode| std::cmp::Reverse(episode.release));
        fresh.cover = fresh.cover.or_else(|| self.cover.clone());
        *self = fresh;
    }
}

pub fn update(channels: Vec<Channel>, folder: &Path, cancel: &AtomicBool) -> (Vec<Channel>, usize) {
    let mut failed = 0;
    let mut refreshed = Vec::with_capacity(channels.len());
    for channel in channels {
        if cancel.load(Relaxed) {
            break;
        }
        match subscribe(&channel.url, channel.manual, folder) {
            Ok(fresh) => refreshed.push(fresh),
            Err(_) => failed += 1,
        }
    }
    (refreshed, failed)
}

pub fn load_opml(path: &Path, folder: &Path, cancel: &AtomicBool) -> Result<(Vec<Channel>, usize)> {
    const MAX_IMPORT_BYTES: u64 = 4 * 1024 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_IMPORT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_IMPORT_BYTES,
        "The OPML file is too large"
    );
    let entries = opml::read_opml(&bytes).context("This file is not a valid OPML list")?;
    let mut failed = 0;
    let mut channels = Vec::new();
    for entry in entries.into_iter().take(MAX_SUBSCRIPTIONS) {
        if cancel.load(Relaxed) {
            break;
        }
        match subscribe(&entry.feed_url, false, folder) {
            Ok(channel) => channels.push(channel),
            Err(_) => failed += 1,
        }
    }
    Ok((channels, failed))
}

#[derive(Default)]
pub(crate) struct DownloadProgress {
    received: AtomicU64,
    total: AtomicU64,
}

impl DownloadProgress {
    pub fn percent(&self) -> Option<u64> {
        let total = self.total.load(Relaxed);
        (total > 0).then(|| (self.received.load(Relaxed) * 100 / total).min(100))
    }
}

pub(crate) struct StagedDownload {
    file: tempfile::NamedTempFile,
    destination: PathBuf,
    duration: Option<u64>,
}

impl StagedDownload {
    pub fn finish(self) -> Result<(PathBuf, Option<u64>)> {
        self.file.persist(&self.destination)?;
        Ok((self.destination, self.duration))
    }
}

pub fn download(
    channel: &EpisodeOrigin,
    episode: &Episode,
    folder: &Path,
    cancel: &AtomicBool,
    progress: &DownloadProgress,
) -> Result<StagedDownload> {
    let folder = folder.join(&channel.id);
    std::fs::create_dir_all(&folder)?;
    let origin =
        address::parse_address(&channel.url).and_then(|url| local_origin(&url, channel.manual));
    let (file, destination) = super::on_network(
        async {
            let mut response = super::open(
                address::parse_address(&episode.url).context("Invalid enclosure address")?,
                origin,
            )
            .await?
            .0;
            let size = response.content_length();
            ensure!(
                size.is_none_or(|size| size <= MAX_AUDIO_BYTES),
                "This episode exceeds the download limit"
            );
            progress.total.store(size.unwrap_or(0), Relaxed);
            let mut file = tempfile::NamedTempFile::new_in(&folder)?;
            let mut count = 0_u64;
            let mut header = Vec::with_capacity(12);
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| anyhow!("Episode download interrupted"))?
            {
                ensure!(!cancel.load(Relaxed), "Download cancelled");
                count += chunk.len() as u64;
                ensure!(
                    count <= MAX_AUDIO_BYTES,
                    "This episode exceeds the download limit"
                );
                header.extend_from_slice(&chunk[..chunk.len().min(12 - header.len())]);
                file.write_all(&chunk)?;
                progress.received.store(count, Relaxed);
            }
            ensure!(!cancel.load(Relaxed), "Download cancelled");
            let (suffix, _) = podcast::sniff_audio(&header)
                .context("The enclosure did not contain supported audio")?;
            let destination = folder.join(format!("{}.{}", episode.id, suffix));
            Ok((file, destination))
        },
        600,
    )?;
    let duration = lofty::probe::Probe::open(file.path())
        .and_then(|probe| Ok(probe.guess_file_type()?.read()?))
        .ok()
        .map(|audio| audio.properties().duration().as_millis() as u64)
        .filter(|&duration| duration > 0);
    Ok(StagedDownload {
        file,
        destination,
        duration,
    })
}

pub(crate) fn remove_download(
    root: &Path,
    channel: &str,
    episode: &str,
    path: &Path,
) -> Result<()> {
    let managed = root.join(channel);
    ensure!(
        path.parent() == Some(managed.as_path())
            && path.file_stem().and_then(|stem| stem.to_str()) == Some(episode),
        "The downloaded copy is outside this profile's podcast folder"
    );
    if !path.exists() {
        return Ok(());
    }
    let canonical_root = root.canonicalize()?;
    let canonical_parent = managed.canonicalize()?;
    ensure!(
        canonical_parent.parent() == Some(canonical_root.as_path()),
        "The podcast folder has moved outside this profile"
    );
    std::fs::remove_file(path)?;
    Ok(())
}

pub struct Search {
    pub term: String,
    pub country: String,
    pub genre: Option<u32>,
}

pub type Show = (directory::DirectoryShow, Option<PathBuf>);

pub fn discover(search: Search, folder: &Path) -> Result<Vec<Show>> {
    super::on_network(
        async {
            let country = directory::country_code(&search.country).context("Unknown country")?;
            let term = directory::search_term(&search.term);
            let endpoint = match &term {
                Some(term) => directory::search_url(term, &country),
                None => directory::chart_url(&country, search.genre),
            };
            let (response, _) = super::open(endpoint, None).await?;
            let bytes = super::read(response, directory::MAX_DIRECTORY_BYTES).await?;
            let shows = if term.is_some() {
                directory::parse_search(&bytes)
            } else {
                directory::parse_chart(&bytes)
            }
            .map_err(|_| anyhow!("The podcast directory returned an unreadable answer"))?;
            let mut result = Vec::with_capacity(shows.len());
            // Keep the first screen fast even when image hosts are unavailable.
            std::fs::create_dir_all(folder)?;
            let pending = shows
                .iter()
                .take(12)
                .map(|show| {
                    let url = show.artwork_url.clone();
                    let path = folder.join(format!("{}.png", show.id));
                    tokio::spawn(async move {
                        match url {
                            Some(url) => tokio::time::timeout(
                                std::time::Duration::from_secs(4),
                                artwork(&url, &path),
                            )
                            .await
                            .ok()
                            .flatten(),
                            None => None,
                        }
                    })
                })
                .collect::<Vec<_>>();
            for (show, task) in shows.into_iter().zip(
                pending
                    .into_iter()
                    .map(Some)
                    .chain(std::iter::repeat_with(|| None)),
            ) {
                let cover = match task {
                    Some(task) => task.await.ok().flatten(),
                    None => None,
                };
                result.push((show, cover));
            }
            Ok(result)
        },
        24,
    )
}

pub fn directory_feed(id: u64, country: &str) -> Result<String> {
    super::on_network(
        async {
            let (response, _) = super::open(directory::lookup_url(&[id], country), None).await?;
            let bytes = super::read(response, directory::MAX_DIRECTORY_BYTES).await?;
            directory::parse_search(&bytes)
                .map_err(|_| anyhow!("Could not read the directory answer"))?
                .into_iter()
                .find(|show| show.id == id)
                .and_then(|show| show.feed_url)
                .context("The directory did not provide a feed address")
        },
        20,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<rss xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"
              xmlns:podcast="https://podcastindex.org/namespace/1.0"
              xmlns:psc="http://podlove.org/simple-chapters">
      <channel><title>Fixture</title><item><title>Audio fixture</title><guid>item-1</guid>
        <itunes:season>2</itunes:season><itunes:episode>3</itunes:episode>
        <enclosure url="/episode.mp3" type="audio/mpeg"/>
        <podcast:chapters url="/chapters.json" type="application/json+chapters"/>
        <podcast:transcript url="/transcript.vtt" type="text/vtt"/>
        <psc:chapters><psc:chapter start="00:00:02.000" title="Inline"/></psc:chapters>
      </item></channel></rss>"#;
    const CHAPTERS: &str = r#"{"chapters":[{"startTime":3,"title":"JSON"}]}"#;
    const TRANSCRIPT: &str = "WEBVTT\n\n00:00:03.000 --> 00:00:04.000\nFixture transcript\n";

    #[test]
    fn local_feed_extras_are_kept_for_offline_reads() {
        let folder = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}/feed", listener.local_addr().unwrap());
        let fixture = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            for expected in [
                ("/feed", FEED),
                ("/chapters.json", CHAPTERS),
                ("/transcript.vtt", TRANSCRIPT),
            ] {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && std::time::Instant::now() < deadline =>
                        {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Err(error) => panic!("Fixture failed to accept {}: {error}", expected.0),
                    }
                };
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut request = String::new();
                std::io::BufRead::read_line(
                    &mut std::io::BufReader::new(&mut stream),
                    &mut request,
                )
                .unwrap();
                assert!(request.starts_with(&format!("GET {} ", expected.0)));
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    expected.1.len(),
                    expected.1
                )
                .unwrap();
            }
        });
        let channel = subscribe(&base, true, folder.path()).unwrap();
        let episode = &channel.episodes[0];
        let channel = channel.origin();
        assert_eq!((episode.season, episode.number), (Some(2), Some(3)));
        let cancel = AtomicBool::new(false);
        let local = load_chapters(&channel, episode, folder.path(), true, false, &cancel);
        assert_eq!(
            (local.chapters[0].title.as_str(), local.chapters[0].start_ms),
            ("Inline", 2000)
        );
        assert!(load_transcript(&channel, episode, folder.path(), true, &cancel).is_err());

        let online = load_chapters(&channel, episode, folder.path(), false, false, &cancel);
        assert_eq!(
            (
                online.chapters[0].title.as_str(),
                online.chapters[0].start_ms
            ),
            ("JSON", 3000)
        );
        let lines = load_transcript(&channel, episode, folder.path(), false, &cancel).unwrap();
        fixture.join().unwrap();
        assert_eq!(
            (lines[0].text.as_str(), lines[0].start_ms),
            ("Fixture transcript", Some(3000))
        );

        let cached = load_chapters(&channel, episode, folder.path(), true, false, &cancel);
        assert_eq!(cached.chapters, online.chapters);
        assert_eq!(
            load_transcript(&channel, episode, folder.path(), true, &cancel).unwrap(),
            lines
        );
    }

    #[test]
    fn old_episode_keeps_its_progress_when_extras_are_first_discovered() {
        let mut episode: Episode = serde_json::from_str(
            r#"{
            "id":"old","title":"Fixture","duration":60000,"url":"https://example.org/audio.mp3",
            "position":10000,"played":false,"audio":"/existing.mp3"
        }"#,
        )
        .unwrap();
        assert_eq!(episode.season, None);
        assert!(episode.inline_chapters.is_empty());
        assert!(episode.transcripts.is_empty());
        let base = reqwest::Url::parse("https://example.org/feed").unwrap();
        let mut feed = feed::parse_feed(FEED.as_bytes(), &base).unwrap();
        let fresh = Episode::from_feed(feed.episodes.remove(0), None);
        episode.id.clone_from(&fresh.id);
        let mut channel = Channel {
            id: "test".into(),
            url: base.to_string(),
            manual: false,
            title: feed.title,
            author: None,
            description: None,
            cover: None,
            episodes: vec![episode],
        };
        let refresh = Channel {
            episodes: vec![fresh],
            ..channel.clone()
        };
        channel.merge(refresh);
        let updated = &channel.episodes[0];
        assert_eq!(updated.position, 10000);
        assert_eq!(updated.duration, 60000);
        assert_eq!(updated.audio.as_deref(), Some(Path::new("/existing.mp3")));
        assert_eq!(updated.inline_chapters[0].title, "Inline");
        assert_eq!(updated.transcripts.len(), 1);
    }
}
