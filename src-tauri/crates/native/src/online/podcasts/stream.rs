use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Mutex,
    },
};

use anyhow::{ensure, Context as _, Result};
use reqwest::{header::CONTENT_RANGE, Response, StatusCode, Url};
use symphonia::core::io::MediaSource;

use super::{address, local_origin, podcast, Episode, EpisodeOrigin, MAX_AUDIO_BYTES};

#[derive(Clone)]
pub(crate) struct StreamRequest {
    origin: Origin,
}

#[derive(Clone)]
enum Origin {
    Feed {
        address: Url,
        local_origin: Option<Url>,
    },
    Server {
        client: crate::online::server::Client,
        id: String,
        music: bool,
    },
}

impl StreamRequest {
    pub fn new(channel: &EpisodeOrigin, episode: &Episode) -> Result<Self> {
        let address = address::parse_address(&episode.url).context("Invalid enclosure address")?;
        let local_origin =
            address::parse_address(&channel.url).and_then(|url| local_origin(&url, channel.manual));
        Ok(Self {
            origin: Origin::Feed {
                address,
                local_origin,
            },
        })
    }

    pub fn server(client: crate::online::server::Client, episode: String) -> Self {
        Self {
            origin: Origin::Server {
                client,
                id: episode,
                music: false,
            },
        }
    }

    pub fn music(client: crate::online::server::Client, id: String) -> Self {
        Self {
            origin: Origin::Server {
                client,
                id,
                music: true,
            },
        }
    }

    pub fn open(self, cancel: Arc<AtomicBool>) -> Result<(Box<dyn MediaSource>, &'static str)> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let response = runtime.block_on(self.response(0))?;
        let length = if response.status() == StatusCode::PARTIAL_CONTENT {
            Some(range_size(&response, 0, None)?)
        } else {
            response.content_length()
        };
        let music = matches!(&self.origin, Origin::Server { music: true, .. });
        let limit = if music {
            1024 * 1024 * 1024
        } else {
            MAX_AUDIO_BYTES
        };
        ensure!(
            length.is_none_or(|size| size <= limit),
            "The audio exceeds the playback limit"
        );

        // Some servers ignore Range. Retain only the bytes the decoder reads
        // in an anonymous file, so a backward seek still works on that body.
        let seek = if response.status() == StatusCode::PARTIAL_CONTENT {
            SeekMode::Range
        } else {
            SeekMode::Spool(tempfile::tempfile()?)
        };
        let mut reader = Reader {
            response,
            request: self,
            runtime,
            cancel,
            seek,
            length,
            downloaded: 0,
            limit,
            position: 0,
            chunk: Vec::new(),
            index: 0,
            eof: false,
        };
        let mut header = [0; 12];
        let mut total = 0;
        while total < header.len() {
            let len = reader.read(&mut header[total..])?;
            if len == 0 {
                break;
            }
            total += len;
        }
        let hint = match podcast::sniff_audio(&header[..total]) {
            Some((hint, _)) => hint,
            None if music => "",
            None => anyhow::bail!("The enclosure did not contain supported audio"),
        };
        // The initial bytes of a ranged response are already in memory.
        // Give them back to the decoder without issuing a duplicate request.
        if matches!(reader.seek, SeekMode::Range) {
            reader
                .chunk
                .splice(0..reader.index, header[..total].iter().copied());
            reader.index = 0;
        }
        reader.position = 0;
        Ok((Box::new(Source(Mutex::new(reader))), hint))
    }

    async fn response(&self, start: u64) -> Result<Response> {
        match &self.origin {
            Origin::Feed {
                address,
                local_origin,
            } => Ok(
                super::super::open_range(address.clone(), local_origin.clone(), Some(start))
                    .await?
                    .0,
            ),
            Origin::Server { client, id, .. } => client.stream(id, start).await,
        }
    }
}

fn range_size(response: &Response, start: u64, expected: Option<u64>) -> Result<u64> {
    let header = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok());
    let parse = || -> Option<(u64, u64, u64)> {
        let (range, total) = header?.strip_prefix("bytes ")?.split_once('/')?;
        let (first, last) = range.split_once('-')?;
        Some((first.parse().ok()?, last.parse().ok()?, total.parse().ok()?))
    };
    let (first, last, total) = parse().context("Invalid enclosure range")?;
    ensure!(
        response.status() == StatusCode::PARTIAL_CONTENT
            && first == start
            && last >= first
            && last.checked_add(1) == Some(total)
            && expected.is_none_or(|value| total == value),
        "The enclosure did not return the requested range"
    );
    Ok(total)
}

enum SeekMode {
    Range,
    Spool(File),
}

struct Reader {
    runtime: tokio::runtime::Runtime,
    response: Response,
    request: StreamRequest,
    cancel: Arc<AtomicBool>,
    seek: SeekMode,
    length: Option<u64>,
    downloaded: u64,
    limit: u64,
    position: u64,
    chunk: Vec<u8>,
    index: usize,
    eof: bool,
}

impl Reader {
    fn fetch(&mut self) -> io::Result<bool> {
        if self.cancel.load(Relaxed) || self.eof {
            return Ok(false);
        }
        let Some(chunk) = self
            .runtime
            .block_on(self.response.chunk())
            .map_err(|_| io::Error::other("Audio stream interrupted"))?
        else {
            self.eof = true;
            if self.length.is_some_and(|length| self.downloaded < length) {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Audio stream ended early",
                ));
            }
            self.length = Some(self.downloaded);
            return Ok(false);
        };
        let end = self.downloaded + chunk.len() as u64;
        if end > self.length.unwrap_or(self.limit) {
            return Err(io::Error::other("The audio exceeds the playback limit"));
        }
        match &mut self.seek {
            SeekMode::Range => {
                self.chunk.clear();
                self.chunk.extend_from_slice(&chunk);
                self.index = 0;
            }
            SeekMode::Spool(file) => {
                file.seek(SeekFrom::Start(self.downloaded))?;
                file.write_all(&chunk)?;
            }
        }
        self.downloaded = end;
        Ok(true)
    }
}

impl Read for Reader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.cancel.load(Relaxed) {
            return Ok(0);
        }
        while self.position >= self.downloaded {
            if !self.fetch()? {
                return Ok(0);
            }
        }
        let count = match &mut self.seek {
            SeekMode::Spool(file) => {
                let count = out.len().min((self.downloaded - self.position) as usize);
                file.seek(SeekFrom::Start(self.position))?;
                file.read(&mut out[..count])?
            }
            SeekMode::Range => {
                let count = out.len().min(self.chunk.len() - self.index);
                out[..count].copy_from_slice(&self.chunk[self.index..self.index + count]);
                self.index += count;
                count
            }
        };
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for Reader {
    fn seek(&mut self, seek: SeekFrom) -> io::Result<u64> {
        let target = match seek {
            SeekFrom::Start(target) => Some(target),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.length.and_then(|end| end.checked_add_signed(delta)),
        }
        .filter(|target| *target <= self.length.unwrap_or(self.limit))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid enclosure seek"))?;
        if matches!(self.seek, SeekMode::Range) {
            let start = self.downloaded - self.chunk.len() as u64;
            if (start..=self.downloaded).contains(&target) {
                self.index = (target - start) as usize;
            } else if self.length == Some(target) {
                self.downloaded = target;
                self.chunk.clear();
                self.index = 0;
                self.eof = true;
            } else {
                if self.cancel.load(Relaxed) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Episode stream stopped",
                    ));
                }
                let response = self
                    .runtime
                    .block_on(self.request.response(target))
                    .map_err(|_| io::Error::other("Could not seek in this episode"))?;
                range_size(&response, target, self.length).map_err(io::Error::other)?;
                self.response = response;
                self.downloaded = target;
                self.chunk.clear();
                self.index = 0;
                self.eof = false;
            }
        }
        self.position = target;
        Ok(target)
    }
}

struct Source(Mutex<Reader>);

impl Read for Source {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .read(out)
    }
}

impl Seek for Source {
    fn seek(&mut self, seek: SeekFrom) -> io::Result<u64> {
        self.0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .seek(seek)
    }
}

impl MediaSource for Source {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .length
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead as _, BufReader},
        net::{TcpListener, TcpStream},
        time::{Duration, Instant},
    };

    fn request(listener: &TcpListener, expected: &str) -> TcpStream {
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("Fixture request missing: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
            lines.push(line.to_ascii_lowercase());
        }
        assert!(
            lines.iter().any(|line| line.trim() == expected),
            "{lines:?}"
        );
        stream
    }

    #[test]
    fn returns_the_header_before_eof_and_uses_ranges_for_a_distant_seek() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = Url::parse(&format!(
            "http://{}/episode.mp3",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = std::thread::spawn(move || {
            let mut initial = request(&listener, "range: bytes=0-");
            initial.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-31/32\r\nContent-Length: 32\r\nConnection: close\r\n\r\nID3-START-012345").unwrap();
            // The initial response stays open and incomplete while a seek asks
            // for the last eight bytes in a separate request.
            let mut sought = request(&listener, "range: bytes=24-");
            sought.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 24-31/32\r\nContent-Length: 8\r\nConnection: close\r\n\r\nend-song").unwrap();
        });
        let request = StreamRequest {
            origin: Origin::Feed {
                address: address.clone(),
                local_origin: Some(address),
            },
        };
        let (mut source, kind) = request.open(Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(kind, "mp3");
        assert_eq!(source.byte_len(), Some(32));
        let mut header = [0; 12];
        source.read_exact(&mut header).unwrap();
        assert_eq!(&header, b"ID3-START-01");
        source.seek(SeekFrom::Start(24)).unwrap();
        let mut tail = Vec::new();
        source.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"end-song");
        server.join().unwrap();
    }

    #[test]
    fn supports_seeking_on_a_server_without_range_using_the_same_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = Url::parse(&format!(
            "http://{}/episode.mp3",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = std::thread::spawn(move || {
            let mut stream = request(&listener, "range: bytes=0-");
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\nConnection: close\r\n\r\nID3-START-012345").unwrap();
        });
        let request = StreamRequest {
            origin: Origin::Feed {
                address: address.clone(),
                local_origin: Some(address),
            },
        };
        let (mut source, _) = request.open(Arc::new(AtomicBool::new(false))).unwrap();
        source.seek(SeekFrom::End(-3)).unwrap();
        let mut tail = Vec::new();
        source.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"345");
        source.seek(SeekFrom::Start(0)).unwrap();
        let mut signature = [0; 3];
        source.read_exact(&mut signature).unwrap();
        assert_eq!(&signature, b"ID3");
        server.join().unwrap();
    }
}
