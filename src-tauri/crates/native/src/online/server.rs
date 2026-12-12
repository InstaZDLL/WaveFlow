use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};

use anyhow::{anyhow, bail, ensure, Context as _, Result};
use reqwest::{header, Method, Response, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use waveflow_core::podcast::{address, server::feed_word};

pub(crate) use waveflow_core::podcast::server::{ServerChannel, ServerEpisode, ServerOverview};

use crate::library::Settings;

pub(crate) mod catalogue;
pub(crate) mod history;
mod login;
pub(crate) mod music_actions;
pub(crate) mod music_store;
pub(crate) mod play_queue;
pub(crate) use login::Login;

const JSON_LIMIT: usize = 12 * 1024 * 1024;
const ART_LIMIT: usize = 5 * 1024 * 1024;
const SESSION_NAME: &str = "server-session.json";
const SIGNED_OUT: &str = "Sign in again to use the WaveFlow server.";
const UNREACHABLE: &str = "Could not reach the WaveFlow server.";
static SESSION_IO: Mutex<()> = Mutex::new(());
static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize, Serialize)]
struct Session {
    id: String,
    base: String,
    tokens: Tokens,
    expires_at: i64,
}

#[derive(Deserialize, Serialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    device_id: String,
    user: User,
}

#[derive(Deserialize, Serialize)]
struct User {
    id: String,
    username: String,
}

impl Session {
    fn with_tokens(id: String, base: String, tokens: Tokens) -> Self {
        let expires_at = if tokens.expires_in > 0 {
            now().saturating_add(tokens.expires_in)
        } else {
            i64::MAX
        };
        Self {
            id,
            base,
            tokens,
            expires_at,
        }
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(super::USER_AGENT)
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

fn server_base(input: &str) -> Result<Url> {
    let url = address::parse_address(input).context("Enter an HTTP or HTTPS server address.")?;
    ensure!(
        url.query().is_none(),
        "Enter the server address without a query."
    );
    Ok(url)
}

fn endpoint(base: &Url, route: &str) -> Url {
    // Routes are constant prefixes with individual encoded IDs.
    Url::parse(&format!("{}{route}", base.as_str().trim_end_matches('/')))
        .expect("a validated server base and a fixed route")
}

fn segment(id: &str) -> Result<String> {
    ensure!(
        !matches!(id, "" | "." | "..") && id.len() <= 512,
        "Invalid server item."
    );
    let mut encoded = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write as _;
            write!(encoded, "%{byte:02X}").expect("formatting into String");
        }
    }
    Ok(encoded)
}

fn read_session(path: &Path) -> Result<Option<Session>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| anyhow!("Could not read the saved server session."))
}

fn session_path(settings: &Settings) -> Option<PathBuf> {
    if settings.transient {
        return None;
    }
    Some(settings.path()?.with_file_name(SESSION_NAME))
}

fn persist(path: &Path, session: &Session) -> Result<()> {
    let parent = path.parent().context("No profile directory.")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(file.as_file_mut(), session)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Client {
    base: Url,
    path: PathBuf,
    session_id: String,
    user_id: String,
    username: String,
    online: Arc<AtomicBool>,
    http: reqwest::Client,
}

impl Client {
    fn from_session(path: PathBuf, session: &Session, offline: bool) -> Result<Self> {
        ensure!(
            uuid::Uuid::parse_str(&session.id).is_ok(),
            "Invalid saved server session."
        );
        Ok(Self {
            base: server_base(&session.base)?,
            path,
            session_id: session.id.clone(),
            user_id: session.tokens.user.id.clone(),
            username: session.tokens.user.username.clone(),
            online: Arc::new(AtomicBool::new(!offline)),
            http: http()?,
        })
    }

    pub fn load(settings: &Settings) -> Result<Option<Self>> {
        let Some(path) = session_path(settings) else {
            return Ok(None);
        };
        let _guard = SESSION_IO.lock().unwrap();
        let Some(session) = read_session(&path)? else {
            return Ok(None);
        };
        Self::from_session(path, &session, settings.offline).map(Some)
    }

    pub fn base(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn owns_playlist(&self, playlist: &catalogue::Playlist) -> bool {
        playlist.owner_id.as_deref() == Some(self.user_id.as_str())
    }

    pub fn set_online(&self, online: bool) {
        self.online.store(online, Relaxed);
    }

    pub fn sign_out(&self) -> Result<()> {
        let _guard = SESSION_IO.lock().unwrap();
        if read_session(&self.path)?.is_some_and(|session| session.id == self.session_id) {
            fs::remove_file(&self.path)?;
        }
        self.set_online(false);
        Ok(())
    }

    fn session(&self) -> Result<Session> {
        read_session(&self.path)?
            .filter(|session| session.id == self.session_id)
            .ok_or_else(|| anyhow!(SIGNED_OUT))
    }

    fn check_online(&self) -> Result<()> {
        ensure!(
            self.online.load(Relaxed),
            "The WaveFlow server needs an online connection."
        );
        Ok(())
    }

    async fn bearer(&self, rejected: Option<&str>) -> Result<Tokens> {
        self.check_online()?;
        {
            let _guard = SESSION_IO.lock().unwrap();
            let session = self.session()?;
            if rejected.is_none() && session.expires_at > now() + 30 {
                return Ok(session.tokens);
            }
        }
        // A refresh rotates the pair. Concurrent requests reuse the winner's pair.
        let _refresh = REFRESH.lock().await;
        let known = {
            let _guard = SESSION_IO.lock().unwrap();
            let session = self.session()?;
            if rejected != Some(session.tokens.access_token.as_str())
                && session.expires_at > now() + 30
            {
                return Ok(session.tokens);
            }
            session
        };
        self.check_online()?;
        let response = self
            .http
            .post(endpoint(&self.base, "/api/v2/auth/refresh"))
            .timeout(Duration::from_secs(12))
            .json(&json!({"refresh_token": known.tokens.refresh_token}))
            .send()
            .await
            .map_err(|_| anyhow!(UNREACHABLE))?;
        let fresh: Tokens = decode(check(response).await?).await?;
        ensure!(fresh.user.id == known.tokens.user.id, "{SIGNED_OUT}");
        let _guard = SESSION_IO.lock().unwrap();
        self.session()?;
        let updated = Session::with_tokens(known.id, known.base, fresh);
        persist(&self.path, &updated)?;
        Ok(updated.tokens)
    }

    async fn request(
        &self,
        method: Method,
        route: &str,
        body: Option<Value>,
        timeout: u64,
    ) -> Result<Response> {
        self.request_url(method, endpoint(&self.base, route), body, timeout)
            .await
    }

    async fn request_url(
        &self,
        method: Method,
        url: Url,
        body: Option<Value>,
        timeout: u64,
    ) -> Result<Response> {
        check(self.send_url(method, url, body, timeout, None).await?).await
    }

    async fn send_url(
        &self,
        method: Method,
        url: Url,
        body: Option<Value>,
        timeout: u64,
        operation: Option<uuid::Uuid>,
    ) -> Result<Response> {
        let send = |tokens: &Tokens| {
            let mut request = self
                .http
                .request(method.clone(), url.clone())
                .timeout(Duration::from_secs(timeout))
                .bearer_auth(&tokens.access_token)
                .header("X-WaveFlow-Device-Id", &tokens.device_id);
            if let Some(operation) = operation {
                request = request.header("X-WaveFlow-Operation-Id", operation.to_string());
            }
            if let Some(body) = &body {
                request = request.json(body);
            }
            request.send()
        };
        let tokens = self.bearer(None).await?;
        self.check_online()?;
        let mut result = send(&tokens).await;
        if operation.is_some() && result.is_err() {
            self.check_online()?;
            result = send(&tokens).await;
        }
        let mut response = result.map_err(|_| anyhow!(UNREACHABLE))?;
        if response.status() == StatusCode::UNAUTHORIZED {
            let fresh = self.bearer(Some(&tokens.access_token)).await?;
            self.check_online()?;
            response = send(&fresh).await.map_err(|_| anyhow!(UNREACHABLE))?;
        }
        Ok(response)
    }

    pub fn overview(&self) -> Result<ServerOverview> {
        super::on_network(
            async {
                decode(
                    self.request(Method::GET, "/api/v2/podcasts", None, 8)
                        .await?,
                )
                .await
            },
            25,
        )
    }

    pub fn channel(&self, id: &str) -> Result<ServerChannel> {
        super::on_network(
            async {
                decode(
                    self.request(
                        Method::GET,
                        &format!("/api/v2/podcasts/{}", segment(id)?),
                        None,
                        12,
                    )
                    .await?,
                )
                .await
            },
            30,
        )
    }

    pub fn subscribe(&self, input: &str) -> Result<ServerChannel> {
        let url =
            address::parse_address(input).context("Enter a valid HTTP or HTTPS feed address.")?;
        super::on_network(
            async {
                decode(
                    self.request(
                        Method::POST,
                        "/api/v2/podcasts",
                        Some(json!({"url": url.as_str()})),
                        35,
                    )
                    .await?,
                )
                .await
            },
            55,
        )
    }

    pub fn refresh(&self) -> Result<()> {
        self.send(Method::POST, "/api/v2/podcasts/refresh")
    }

    pub fn unsubscribe(&self, channel: &str) -> Result<()> {
        self.send(
            Method::DELETE,
            &format!("/api/v2/podcasts/{}", segment(channel)?),
        )
    }

    pub fn download(&self, episode: &str) -> Result<()> {
        self.send(
            Method::POST,
            &format!("/api/v2/podcast-episodes/{}/download", segment(episode)?),
        )
    }

    pub fn delete(&self, episode: &str) -> Result<()> {
        self.send(
            Method::DELETE,
            &format!("/api/v2/podcast-episodes/{}", segment(episode)?),
        )
    }

    fn send(&self, method: Method, route: &str) -> Result<()> {
        super::on_network(
            async { self.request(method, route, None, 12).await.map(|_| ()) },
            30,
        )
    }

    pub fn bookmark(&self, episode: &str, position: Option<u64>) -> Result<()> {
        let route = format!("/api/v2/bookmarks/{}", segment(episode)?);
        let (method, body) = match position {
            Some(ms) => (Method::PUT, Some(json!({"position_ms": ms}))),
            None => (Method::DELETE, None),
        };
        super::on_network(
            async { self.request(method, &route, body, 5).await.map(|_| ()) },
            24,
        )
    }

    pub fn covers(&self, hashes: impl IntoIterator<Item = String>) -> Vec<(String, PathBuf)> {
        let mut remaining = hashes.into_iter();
        super::on_network(
            async {
                let mut covers = Vec::new();
                let mut jobs = tokio::task::JoinSet::new();
                loop {
                    while jobs.len() < 4 {
                        let Some(hash) = remaining.next() else { break };
                        let client = self.clone();
                        jobs.spawn(async move {
                            let path = client.cover(&hash).await?;
                            Some((hash, path))
                        });
                    }
                    match jobs.join_next().await {
                        Some(Ok(Some(cover))) => covers.push(cover),
                        Some(_) => (),
                        None => return Ok(covers),
                    }
                }
            },
            60,
        )
        .unwrap_or_default()
    }

    async fn cover(&self, hash: &str) -> Option<PathBuf> {
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let folder = self
            .path
            .with_file_name("server-artwork")
            .join(&self.session_id);
        let destination = |suffix| folder.join(format!("{hash}.{suffix}"));
        for suffix in ["jpg", "png", "webp", "gif"] {
            let path = destination(suffix);
            if path.is_file() {
                return Some(path);
            }
        }
        let response = self
            .request(Method::GET, &format!("/api/v2/artwork/{hash}"), None, 5)
            .await
            .ok()?;
        let bytes = super::read(response, ART_LIMIT).await.ok()?;
        if !waveflow_core::podcast::accepts_cover(&bytes) {
            return None;
        }
        let suffix = match image::guess_format(&bytes).ok()? {
            image::ImageFormat::Jpeg => "jpg",
            image::ImageFormat::Png => "png",
            image::ImageFormat::WebP => "webp",
            image::ImageFormat::Gif => "gif",
            _ => return None,
        };
        let path = destination(suffix);
        waveflow_core::atomic_write::write_bytes(&path, &bytes).ok()?;
        Some(path)
    }

    pub(crate) async fn stream(&self, id: &str, start: u64) -> Result<Response> {
        #[derive(Deserialize)]
        struct Ticket {
            url: String,
        }
        let route = format!("/api/v2/tracks/{}/stream-ticket", segment(id)?);
        let ticket: Ticket = decode(self.request(Method::POST, &route, None, 12).await?).await?;
        ensure!(
            ticket.url.starts_with('/')
                && !ticket.url.starts_with("//")
                && !ticket.url.contains('\\'),
            "Invalid audio address."
        );
        let url = Url::parse(&format!("{}{}", self.base(), ticket.url))
            .map_err(|_| anyhow!("Invalid audio address."))?;
        ensure!(
            url.origin() == self.base.origin() && url.fragment().is_none(),
            "Invalid audio address."
        );
        // The ticket authorizes the media request, which carries no bearer token.
        self.check_online()?;
        let reply = self
            .http
            .get(url)
            .header(header::RANGE, format!("bytes={start}-"))
            .send()
            .await
            .map_err(|_| anyhow!("The server audio stream could not be opened."))?;
        check(reply).await
    }
}

struct Bookmark {
    episode: String,
    position: Option<u64>,
    reply: Option<mpsc::Sender<Result<()>>>,
}

pub(crate) struct BookmarkWriter(mpsc::Sender<Bookmark>);

impl BookmarkWriter {
    pub fn new(client: Client) -> Self {
        let (sender, receiver) = mpsc::channel::<Bookmark>();
        std::thread::spawn(move || {
            for bookmark in receiver {
                let result = client.bookmark(&bookmark.episode, bookmark.position);
                if let Some(reply) = bookmark.reply {
                    let _ = reply.send(result);
                }
            }
        });
        Self(sender)
    }

    pub fn send(
        &self,
        id: String,
        position: Option<u64>,
        reply: Option<std::sync::mpsc::Sender<Result<()>>>,
    ) {
        let _ = self.0.send(Bookmark {
            episode: id,
            position,
            reply,
        });
    }
}

async fn decode<T: DeserializeOwned>(response: Response) -> Result<T> {
    let bytes = super::read(response, JSON_LIMIT).await?;
    serde_json::from_slice(&bytes)
        .map_err(|_| anyhow!("Unexpected reply from the WaveFlow server."))
}

async fn check(response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    match status {
        StatusCode::UNAUTHORIZED => bail!(SIGNED_OUT),
        StatusCode::CONFLICT => {
            bail!("This feed is already on the server or the episode has changed.")
        }
        StatusCode::UNPROCESSABLE_ENTITY => {
            let word = super::read(response, 8192)
                .await
                .ok()
                .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
                .filter(|body| body["code"] == "feed_rejected")
                .and_then(|body| {
                    body["message"]
                        .as_str()
                        .map(|word| feed_word(word).to_owned())
                });
            if word.as_deref() == Some("invalid_feed") {
                bail!("The address did not return a podcast feed.");
            }
            bail!("The server could not read this feed address.");
        }
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            bail!("The server refused this action or the item is unavailable.")
        }
        _ => bail!(UNREACHABLE),
    }
}
