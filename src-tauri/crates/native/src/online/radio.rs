use anyhow::{anyhow, bail, ensure, Context, Result};
use reqwest::{header::LOCATION, Url};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::{self, Read, Seek, SeekFrom},
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc,
    },
    time::Duration,
};
use symphonia::core::io::MediaSource;

const SERVERS: [&str; 2] = [
    "https://de1.api.radio-browser.info",
    "https://nl1.api.radio-browser.info",
];
const PLAYLIST_BYTES: usize = 128 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Station {
    pub title: String,
    pub url: String,
    pub detail: String,
    #[serde(default)]
    pub manual: bool,
}

impl Station {
    pub fn new(title: &str, url: &str, manual: bool) -> Result<Self> {
        let url = stream_url(url.trim())?;
        let title = if title.trim().is_empty() {
            url.host_str().unwrap_or("Radio")
        } else {
            title.trim()
        };
        let title = title.chars().take(128).collect();
        Ok(Self {
            title,
            url: url.to_string(),
            detail: String::new(),
            manual,
        })
    }
}

fn stream_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| anyhow!("Enter a valid HTTP or HTTPS stream URL."))?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Enter a direct HTTP or HTTPS stream URL without credentials."
    );
    Ok(url)
}

#[derive(Clone, Debug)]
pub enum Query {
    Name(String),
    Tag(String),
    Country(String),
    Top,
    Trending,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    url_resolved: String,
    country: String,
    codec: String,
    bitrate: u32,
    hls: u8,
}

pub fn find(query: Query) -> Result<Vec<Station>> {
    let client = super::http()?;
    let (path, order, filter) = match &query {
        Query::Name(s) => ("search", "votes", Some(("name", s.as_str()))),
        Query::Tag(s) => ("search", "votes", Some(("tag", s.as_str()))),
        Query::Country(s) => ("search", "votes", Some(("country", s.as_str()))),
        Query::Top => ("search", "votes", None),
        Query::Trending => ("search", "clicktrend", None),
    };
    for mirror in SERVERS {
        let mut request = client
            .get(format!("{mirror}/json/stations/{path}"))
            .query(&[
                ("hidebroken", "true"),
                ("limit", "36"),
                ("reverse", "true"),
                ("order", order),
            ]);
        if let Some(pair) = filter {
            request = request.query(&[pair]);
        }
        if let Ok(list) = request
            .send()
            .map_err(anyhow::Error::from)
            .and_then(|response| super::json::<Vec<Entry>>(response, 1024 * 1024))
        {
            let mut seen = HashSet::new();
            return Ok(list
                .into_iter()
                .filter(|e| e.hls == 0)
                .filter_map(|e| {
                    let mut station = Station::new(&e.name, &e.url_resolved, false).ok()?;
                    if !seen.insert(station.url.clone()) {
                        return None;
                    }
                    let rate = (e.bitrate > 0).then(|| format!("{} kbps", e.bitrate));
                    station.detail = [Some(e.country), Some(e.codec), rate]
                        .into_iter()
                        .flatten()
                        .filter(|s| !s.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ");
                    Some(station)
                })
                .collect());
        }
    }
    bail!("Radio Browser is temporarily unavailable.")
}

fn playlist_entries(text: &str) -> Vec<(String, String)> {
    if text
        .trim_start_matches('\u{feff}')
        .to_ascii_lowercase()
        .starts_with("[playlist]")
    {
        let mut slots = std::collections::BTreeMap::<usize, (String, String)>::new();
        for line in text.lines().take(2048) {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            if let Some(n) = key
                .strip_prefix("file")
                .and_then(|n| n.parse::<usize>().ok())
            {
                slots.entry(n).or_default().1 = value.to_owned();
            }
            if let Some(n) = key
                .strip_prefix("title")
                .and_then(|n| n.parse::<usize>().ok())
            {
                slots.entry(n).or_default().0 = value.to_owned();
            }
        }
        slots
            .into_values()
            .filter(|(_, url)| !url.is_empty())
            .collect()
    } else {
        let mut title = String::new();
        text.trim_start_matches('\u{feff}')
            .lines()
            .take(2048)
            .filter_map(|line| {
                let line = line.trim();
                if let Some(info) = line.strip_prefix("#EXTINF:") {
                    title = info
                        .split_once(',')
                        .map(|(_, t)| t.trim().to_owned())
                        .unwrap_or_default();
                }
                (!line.is_empty() && !line.starts_with('#'))
                    .then(|| (std::mem::take(&mut title), line.to_owned()))
            })
            .collect()
    }
}

pub fn import(path: &std::path::Path) -> Result<Vec<Station>> {
    let file = std::fs::File::open(path)?;
    let mut text = String::new();
    file.take((PLAYLIST_BYTES + 1) as u64)
        .read_to_string(&mut text)?;
    ensure!(
        text.len() <= PLAYLIST_BYTES,
        "The station list exceeds 128 KiB."
    );
    ensure!(
        !text.contains("#EXT-X-"),
        "HLS playlists are not supported."
    );
    let stations: Vec<_> = playlist_entries(&text)
        .into_iter()
        .filter_map(|(title, url)| Station::new(&title, &url, false).ok())
        .take(200)
        .collect();
    ensure!(
        !stations.is_empty(),
        "No HTTP or HTTPS stations found in the list."
    );
    Ok(stations)
}

pub(super) fn public(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        _ => ip,
    };
    let host = match ip {
        IpAddr::V4(_) => format!("{ip}"),
        IpAddr::V6(_) => format!("[{ip}]"),
    };
    waveflow_core::artwork::motion_cache::is_safe_motion_url(&format!("https://{host}/"))
        && !matches!(ip, IpAddr::V6(v6) if v6.to_ipv4().is_some())
}

pub(super) async fn request(url: &Url, manual: bool) -> Result<reqwest::Response> {
    request_range(url, manual, None).await
}

pub(super) async fn request_range(
    url: &Url,
    manual: bool,
    start: Option<u64>,
) -> Result<reqwest::Response> {
    let mut builder = reqwest::Client::builder()
        .user_agent(super::USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(4))
        .read_timeout(READ_TIMEOUT);
    if !manual {
        let host = url
            .host_str()
            .ok_or_else(|| anyhow!("Missing stream host"))?;
        match host.trim_matches(['[', ']']).parse::<IpAddr>() {
            Ok(ip) => ensure!(public(ip), "Non-public station address"),
            Err(_) => {
                let addrs: Vec<SocketAddr> = tokio::time::timeout(
                    Duration::from_secs(4),
                    tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(80))),
                )
                .await??
                .filter(|addr| public(addr.ip()))
                .collect();
                ensure!(!addrs.is_empty(), "Non-public station address");
                builder = builder.resolve_to_addrs(host, &addrs);
            }
        }
    }
    let mut request = builder.build()?.get(url.clone());
    if let Some(start) = start {
        request = request
            .header(reqwest::header::RANGE, format!("bytes={start}-"))
            .header(reqwest::header::ACCEPT_ENCODING, "identity");
    }
    Ok(request.send().await?)
}

pub fn open(
    station: &Station,
    cancelled: Arc<AtomicBool>,
) -> Result<(Box<dyn MediaSource>, Option<String>)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let response = runtime.block_on(async {
        let mut url = stream_url(&station.url)?;
        let mut allow_local = station.manual;
        for _ in 0..6 {
            if cancelled.load(Relaxed) {
                bail!("Radio stopped");
            }
            let response = request(&url, allow_local).await?;
            if response.status().is_redirection() {
                let next = url.join(
                    response
                        .headers()
                        .get(LOCATION)
                        .context("Missing stream redirect")?
                        .to_str()?,
                )?;
                allow_local = allow_local && next.origin() == url.origin();
                url = stream_url(next.as_str())?;
                continue;
            }
            let mut response = response.error_for_status()?;
            let mime = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let extension = url
                .path()
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase());
            if mime.contains("mpegurl")
                || mime.contains("scpls")
                || matches!(extension.as_deref(), Some("m3u" | "m3u8" | "pls"))
            {
                let mut list = Vec::new();
                while let Some(chunk) = response.chunk().await? {
                    if cancelled.load(Relaxed) {
                        bail!("Radio stopped");
                    }
                    ensure!(
                        list.len() + chunk.len() <= PLAYLIST_BYTES,
                        "The station playlist is too large."
                    );
                    list.extend(chunk);
                }
                let text = String::from_utf8_lossy(&list);
                ensure!(!text.contains("#EXT-X-"), "HLS streams are not supported.");
                let next = playlist_entries(&text)
                    .into_iter()
                    .find_map(|(_, entry)| {
                        let next = url.join(&entry).ok()?;
                        stream_url(next.as_str()).ok()
                    })
                    .context("No stream in the station playlist")?;
                allow_local = allow_local && next.origin() == url.origin();
                url = next;
                continue;
            }
            let hint = if mime.starts_with("audio/mpeg") {
                Some("mp3".into())
            } else if mime.starts_with("audio/aac") {
                Some("aac".into())
            } else if mime.contains("ogg") {
                Some("ogg".into())
            } else if mime.contains("flac") {
                Some("flac".into())
            } else {
                extension.filter(|e| {
                    matches!(e.as_str(), "mp3" | "aac" | "ogg" | "opus" | "flac" | "wav")
                })
            };
            return Ok((response, hint));
        }
        bail!("Too many stream redirects")
    })?;
    let source = LiveSource {
        inner: std::sync::Mutex::new(LiveReader {
            runtime,
            response: response.0,
            buffer: Vec::new(),
            cursor: 0,
        }),
        cancelled,
    };
    Ok((Box::new(source), response.1))
}

struct LiveReader {
    runtime: tokio::runtime::Runtime,
    response: reqwest::Response,
    buffer: Vec<u8>,
    cursor: usize,
}

struct LiveSource {
    inner: std::sync::Mutex<LiveReader>,
    cancelled: Arc<AtomicBool>,
}

impl Read for LiveSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.cancelled.load(Relaxed) {
            return Ok(0);
        }
        let LiveReader {
            runtime,
            response,
            buffer,
            cursor,
        } = self
            .inner
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *cursor == buffer.len() {
            match runtime
                .block_on(response.chunk())
                .map_err(io::Error::other)?
            {
                Some(chunk) => {
                    buffer.clear();
                    buffer.extend_from_slice(&chunk);
                    *cursor = 0;
                }
                None => return Ok(0),
            }
        }
        let count = out.len().min(buffer.len() - *cursor);
        out[..count].copy_from_slice(&buffer[*cursor..*cursor + count]);
        *cursor += count;
        Ok(count)
    }
}

impl Seek for LiveSource {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "Live stream"))
    }
}

impl MediaSource for LiveSource {
    fn is_seekable(&self) -> bool {
        false
    }
    fn byte_len(&self) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, net::TcpListener};
    use waveflow_core::playback::{channels::ChannelLayout, stream::ActiveStream};

    #[test]
    fn station_lists_keep_names_and_do_not_grant_local_access() {
        let m3u = "\u{feff}#EXTM3U\n#EXTINF:-1,Radio One\nhttps://example.org/one\nfile:///tmp/two";
        let entries = playlist_entries(m3u);
        assert_eq!(entries[0].0, "Radio One");
        assert!(
            !Station::new(&entries[0].0, &entries[0].1, false)
                .unwrap()
                .manual
        );
        assert!(Station::new(&entries[1].0, &entries[1].1, false).is_err());
        assert!(Station::new("", "http://user:pass@example.org", true).is_err());
        assert_eq!(
            playlist_entries("[playlist]\nTitle2=Station 2\nFile2=https://example.org\n")[0].0,
            "Station 2"
        );
    }

    #[test]
    fn directory_and_import_cannot_open_local_addresses() {
        for addr in [
            "127.0.0.1",
            "10.0.0.1",
            "::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!public(addr.parse().unwrap()), "{addr}");
        }
        let station = Station::new("", "http://127.0.0.1:9", false).unwrap();
        match open(&station, Default::default()) {
            Err(error) => assert!(error.to_string().contains("Non-public")),
            Ok(_) => panic!("a discovered station must not open a local address"),
        }
    }

    #[test]
    fn a_manual_station_stream_decodes_without_seeking() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = std::io::BufReader::new(&mut peer);
            let mut line = String::new();
            loop {
                use std::io::BufRead;
                if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                line.clear();
            }
            peer.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            let samples = 8192_u32;
            let mut wave = Vec::new();
            wave.extend(b"RIFF");
            wave.extend((36 + samples * 2).to_le_bytes());
            wave.extend(b"WAVEfmt ");
            wave.extend(16_u32.to_le_bytes());
            wave.extend(1_u16.to_le_bytes()); // PCM
            wave.extend(1_u16.to_le_bytes()); // Mono
            wave.extend(44_100_u32.to_le_bytes());
            wave.extend(88_200_u32.to_le_bytes());
            wave.extend(2_u16.to_le_bytes());
            wave.extend(16_u16.to_le_bytes());
            wave.extend(b"data");
            wave.extend((samples * 2).to_le_bytes());
            for _ in 0..samples {
                wave.extend(2000_i16.to_le_bytes());
            }
            peer.write_all(&wave).unwrap();
        });
        let station =
            Station::new("Fixture FM", &format!("http://{address}/radio.wav"), true).unwrap();
        let (source, ext) = open(&station, Default::default()).unwrap();
        assert!(!source.is_seekable());
        let mut decoder = ActiveStream::open_from_source(
            source,
            ext.as_deref(),
            0,
            0,
            "radio".into(),
            None,
            Default::default(),
        )
        .unwrap();
        let mut pcm = Vec::new();
        let mut scratch = Vec::new();
        decoder
            .decode_next(
                &mut pcm,
                &mut scratch,
                44_100,
                &ChannelLayout::from_count(2),
            )
            .unwrap();
        assert!(pcm.iter().any(|sample| sample.abs() > 0.01));
        server.join().unwrap();
    }
}
