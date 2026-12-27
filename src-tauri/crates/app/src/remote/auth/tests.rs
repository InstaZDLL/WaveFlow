use super::*;

#[test]
fn the_challenge_is_what_the_server_will_accept() {
    // The server validates canonically: exactly 43 characters of
    // base64url decoding to a 32-byte digest. Anything else is
    // rejected before a grant is issued.
    let verifier = random_token();
    let challenge = pkce_challenge(&verifier);
    assert_eq!(challenge.len(), 43);
    assert_eq!(URL_SAFE_NO_PAD.decode(&challenge).unwrap().len(), 32);
    assert!(!challenge.contains('+') && !challenge.contains('/') && !challenge.contains('='));
}

#[test]
fn the_verifier_sits_inside_the_length_the_server_allows() {
    let verifier = random_token();
    assert_eq!(verifier.len(), 64);
    assert!((43..=128).contains(&verifier.len()));
}

#[test]
fn each_handshake_draws_fresh_secrets() {
    assert_ne!(random_token(), random_token());
}

#[test]
fn a_known_verifier_hashes_to_its_known_challenge() {
    // Pinned against the RFC 7636 appendix B vector, so a future
    // change of encoder or digest cannot pass silently.
    assert_eq!(
        pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn the_device_name_never_comes_back_empty() {
    // It is sent on every sign-in and the server rejects an empty
    // one, so the fallback matters more than the hostname does.
    let name = device_name();
    assert!(!name.trim().is_empty());
    assert!(name.len() <= MAX_DEVICE_NAME);
}

#[test]
fn a_long_hostname_is_trimmed_rather_than_failing_the_sign_in() {
    let name = truncate_device_name(format!("WaveFlow on {}", "h".repeat(400)));
    assert_eq!(name.len(), MAX_DEVICE_NAME);
}

#[test]
fn truncation_lands_on_a_character_boundary() {
    // The server counts bytes; a hostname may not be ASCII. Cutting
    // mid-character would produce invalid UTF-8 and panic on
    // `truncate`.
    let name = truncate_device_name(format!("WaveFlow on {}", "é".repeat(200)));
    assert!(name.len() <= MAX_DEVICE_NAME);
    assert!(name.chars().next_back().is_some());
}

#[test]
fn a_short_name_is_left_alone() {
    assert_eq!(
        truncate_device_name("WaveFlow on nas".into()),
        "WaveFlow on nas"
    );
}

/// A local server that counts connections and refuses each one.
async fn counting_server() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&count);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let mut request = [0_u8; 2048];
            let _ = socket.read(&mut request).await;
            let _ = socket
                .write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n")
                .await;
        }
    });
    (url, count)
}

/// The control for the test below: online, the same call does reach the server.
#[tokio::test]
async fn online_redeeming_the_code_reaches_the_server() {
    let (url, count) = counting_server().await;
    let _online = offline::scoped_to_this_thread(false);
    let redeemed = exchange_code(&url, "code", "verifier", "http://127.0.0.1/cb").await;
    assert!(redeemed.is_err());
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// `begin_login` tests offline mode when it opens the browser, and the person
/// can take minutes there, toggle included.
#[tokio::test]
async fn offline_since_the_browser_opened_the_code_is_not_redeemed() {
    let (url, count) = counting_server().await;
    let _offline = offline::scoped_to_this_thread(true);
    let redeemed = exchange_code(&url, "code", "verifier", "http://127.0.0.1/cb").await;
    assert!(redeemed.is_err());
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);
}

// What follows runs the sign-in against servers of this process and a browser
// that is a thread: it is handed the address to open, and requests the
// callback the way the consent page's redirect would.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex,
};

use crate::remote::{
    drain::tests::{Bench, First, PROFILE},
    mutation::{self, Mutation},
    server_source,
};

const PING: &str = "/rest/ping";
const METHODS: &str = "/api/v2/web/auth/methods";
const TOKEN: &str = "/api/v2/oauth/token";

const WAVEFLOW: &str =
    r#"{"subsonic-response":{"status":"failed","type":"waveflow","serverVersion":"2.7.0"}}"#;
const ANNOUNCED: &str =
    r#"{"password":true,"oidc":null,"authorization_response_iss_parameter_supported":true}"#;
const TOKENS: &str = r#"{"access_token":"wfa_new","refresh_token":"wfr_new","expires_in":3600,
    "device_id":"device-new","user":{"id":"account-a","username":"alice"}}"#;

/// What a server answers to one path.
#[derive(Clone)]
enum Answer {
    Json(u16, &'static str),
    /// To the same path and query, under this address.
    Redirect(String),
    /// To this very address.
    To(String),
    /// Closes the connection without a word.
    Nothing,
}

/// A server that writes down the paths it is asked for, until it is dropped.
struct Fake {
    address: SocketAddr,
    stopped: Arc<AtomicBool>,
    origin: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn start(answer: impl Fn(&str) -> Answer + Send + 'static) -> Self {
        Self::listen(None, answer)
    }

    /// The same over TLS, with a certificate only [`asking`] trusts.
    fn start_tls(answer: impl Fn(&str) -> Answer + Send + 'static) -> Self {
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![include_bytes!("../testdata/loopback-cert.der")
                .to_vec()
                .into()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(
                include_bytes!("../testdata/loopback-key.der").to_vec(),
            )
            .into(),
        )
        .unwrap();
        Self::listen(Some(Arc::new(config)), answer)
    }

    fn listen(
        tls: Option<Arc<rustls::ServerConfig>>,
        answer: impl Fn(&str) -> Answer + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let scheme = if tls.is_some() { "https" } else { "http" };
        let address = listener.local_addr().unwrap();
        let origin = format!("{scheme}://{address}");
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopped);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let written = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                // A connection that asks nothing does not hold the thread.
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                match &tls {
                    None => serve(stream, &written, &answer),
                    Some(config) => {
                        let session = rustls::ServerConnection::new(Arc::clone(config)).unwrap();
                        serve(rustls::StreamOwned::new(session, stream), &written, &answer);
                    }
                }
            }
        });
        Self {
            address,
            stopped,
            origin,
            seen,
        }
    }

    /// A native server under `prefix`, whose `methods` answers `methods`.
    fn waveflow(prefix: &'static str, methods: Answer) -> Self {
        Self::start(native(prefix, methods))
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn asked_for_tokens(&self) -> usize {
        let asked = self.seen();
        asked.iter().filter(|path| path.ends_with(TOKEN)).count()
    }
}

impl Drop for Fake {
    /// Wakes the thread up so that it ends, without waiting for it.
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
    }
}

fn native(prefix: &'static str, methods: Answer) -> impl Fn(&str) -> Answer + Send + 'static {
    move |path| match path.strip_prefix(prefix) {
        // As a live server does: the ping of nobody is refused, and says who
        // refuses it.
        Some(PING) => Answer::Json(400, WAVEFLOW),
        Some(METHODS) => methods.clone(),
        Some(TOKEN) => Answer::Json(200, TOKENS),
        _ => Answer::Json(404, "{}"),
    }
}

fn serve(
    mut stream: impl Read + Write,
    seen: &Mutex<Vec<String>>,
    answer: impl Fn(&str) -> Answer,
) {
    let mut read = Vec::new();
    let mut chunk = [0_u8; 1024];
    let head = loop {
        if let Some(end) = read.windows(4).position(|four| four == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(count) => read.extend_from_slice(&chunk[..count]),
        }
    };
    let text = String::from_utf8_lossy(&read[..head]).to_ascii_lowercase();
    let body = text
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |length| length.trim().parse::<usize>().unwrap());
    while read.len() < head + body {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(count) => read.extend_from_slice(&chunk[..count]),
        }
    }
    let request = String::from_utf8_lossy(&read[..head]).into_owned();
    let target = request.split(' ').nth(1).unwrap();
    let path = target.split('?').next().unwrap();
    seen.lock().unwrap().push(path.to_owned());
    let reply = match answer(path) {
        Answer::Nothing => return,
        Answer::Json(status, body) => format!(
            "HTTP/1.1 {status} Any\r\ncontent-type: application/json\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        ),
        Answer::Redirect(origin) => redirected(&format!("{origin}{target}")),
        Answer::To(location) => redirected(&location),
    };
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.flush();
}

fn redirected(location: &str) -> String {
    format!(
        "HTTP/1.1 308 Any\r\nlocation: {location}\r\n\
         content-length: 0\r\nconnection: close\r\n\r\n"
    )
}

/// What the browser was opened on.
#[derive(Clone, Default)]
struct Browser(Arc<Mutex<Option<url::Url>>>);

impl Browser {
    /// Opens the page, then requests the callback with the query `reply`
    /// makes of the request's `state`.
    fn answering(
        &self,
        reply: impl Fn(&str) -> String + Send + 'static,
    ) -> impl FnOnce(&str) -> AppResult<()> {
        let opened = Arc::clone(&self.0);
        move |address| {
            let page = url::Url::parse(address).unwrap();
            let asked = |name: &str| {
                let mut pairs = page.query_pairs();
                pairs.find(|(key, _)| key == name).unwrap().1.into_owned()
            };
            let callback = url::Url::parse(&asked("redirect_uri")).unwrap();
            let query = reply(&asked("state"));
            std::thread::spawn(move || {
                visit(
                    callback.port().unwrap(),
                    &format!("{}?{query}", callback.path()),
                )
            });
            *opened.lock().unwrap() = Some(page);
            Ok(())
        }
    }

    fn page(&self) -> Option<url::Url> {
        self.0.lock().unwrap().clone()
    }

    /// The address the page is under.
    fn address(&self) -> Option<String> {
        let page = self.page()?;
        let path = page.path().strip_suffix("/authorize").unwrap();
        Some(format!("{}{path}", page.origin().ascii_serialization()))
    }
}

/// Request `target` on the loopback `port`, and give the status back.
fn visit(port: u16, target: &str) -> u16 {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    reply
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or(0)
}

/// Trusts the certificate of [`Fake::start_tls`].
fn asking() -> probe::Asker {
    probe::Asker::trusting()
}

fn kind(err: &AppError) -> Option<ShownKind> {
    match err {
        AppError::Shown { kind, .. } => Some(*kind),
        _ => None,
    }
}

/// What the interface receives of an error, whole.
fn crossing(err: &AppError) -> String {
    serde_json::to_string(err).unwrap()
}

fn encoded(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn expecting(address: &str, announces_issuer: bool) -> Expected {
    Expected {
        state: "the-state".into(),
        opened: Opened {
            address: address.into(),
            announces_issuer,
            passed: Vec::new(),
        },
    }
}

/// The judgement of `query`, `None` for a request that is not the response.
fn judged(query: &str, expected: &Expected) -> Option<AppResult<String>> {
    match read_reply(query, expected) {
        Reply::Stray => None,
        Reply::Code(code) => Some(Ok(code)),
        Reply::Failed(_, err) => Some(Err(err)),
    }
}

/// The error `query` ends the attempt with.
fn refusal(query: &str, expected: &Expected) -> AppError {
    judged(query, expected).unwrap().unwrap_err()
}

/// Request each of `targets` in turn on a listener that waits for `expected`:
/// the statuses, and how the wait ended, within ten seconds.
fn requested(expected: Expected, targets: &[&str]) -> (Vec<u16>, AppResult<String>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let (send, ended) = mpsc::channel();
    std::thread::spawn(move || send.send(wait_for_code(server, &expected)));
    let statuses = targets.iter().map(|target| visit(port, target)).collect();
    let outcome = ended
        .recv_timeout(Duration::from_secs(10))
        .expect("the attempt is still waiting");
    (statuses, outcome)
}

const MUSIC: &str = "https://music.example.com";

/// Rule 1: the announcement is read before the browser opens, at the address
/// it is opened on.
#[tokio::test]
async fn the_announcement_is_read_before_the_browser_opens() {
    let bench = Bench::new(First::Accept, &[]).await;
    let server = Fake::waveflow("", Answer::Json(200, ANNOUNCED));
    let browser = Browser::default();
    let issuer = encoded(&server.origin);
    let open = browser.answering(move |state| format!("code=c&state={state}&iss={issuer}"));
    let seen = Arc::clone(&server.seen);
    let mut before = Vec::new();
    sign_in(bench.state, &server.origin, &asking(), |address| {
        before = seen.lock().unwrap().clone();
        open(address)
    })
    .await
    .unwrap();
    assert_eq!(before, [PING, METHODS]);
    assert_eq!(browser.address(), Some(server.origin.clone()));
    assert_eq!(server.asked_for_tokens(), 1);
}

/// Rule 1: a missing field and a missing route both announce nothing.
#[tokio::test]
async fn an_older_server_announces_nothing() {
    for (methods, announced) in [
        (Answer::Json(200, ANNOUNCED), true),
        (
            Answer::Json(
                200,
                r#"{"authorization_response_iss_parameter_supported":false}"#,
            ),
            false,
        ),
        (Answer::Json(200, r#"{"password":true,"oidc":null}"#), false),
        (Answer::Json(404, r#"{"code":"not_found"}"#), false),
    ] {
        let server = Fake::waveflow("", methods);
        let opened = settle(&asking(), &server.origin).await.unwrap();
        assert_eq!(opened.announces_issuer, announced);
    }
}

/// Rule 1: no answer, or one that does not say, is not "no": the browser
/// stays shut.
#[tokio::test]
async fn an_announcement_that_cannot_be_read_opens_no_browser() {
    let bench = Bench::new(First::Accept, &[]).await;
    for methods in [
        Answer::Nothing,
        Answer::Json(500, "{}"),
        Answer::Json(403, "{}"),
        Answer::Json(200, "<!doctype html><title>Sign in</title>"),
        Answer::Json(
            200,
            r#"{"authorization_response_iss_parameter_supported":"yes"}"#,
        ),
        Answer::Json(
            200,
            r#"{"authorization_response_iss_parameter_supported":null}"#,
        ),
        // JSON, but not the object that would say.
        Answer::Json(200, "[]"),
        Answer::Json(200, " [false]"),
        Answer::Json(200, "[true]"),
        Answer::Json(200, "null"),
        Answer::Json(200, r#""x""#),
        Answer::Json(200, ""),
    ] {
        let server = Fake::waveflow("", methods);
        let browser = Browser::default();
        let open = browser.answering(|state| format!("code=c&state={state}"));
        let err = sign_in(bench.state, &server.origin, &asking(), open)
            .await
            .unwrap_err();
        assert_eq!(kind(&err), Some(ShownKind::ServerSignInUnanswered));
        assert!(browser.page().is_none());
        assert_eq!(server.asked_for_tokens(), 0);
    }
}

/// Rule 1: what another route answers says nothing of this one, whether that
/// is a `404` or the very field asked for.
#[tokio::test]
async fn an_announcement_from_another_route_opens_no_browser() {
    let bench = Bench::new(First::Accept, &[]).await;
    let elsewhere = Fake::start(|path| match path {
        "/said" => Answer::Json(200, ANNOUNCED),
        _ => Answer::Json(404, "{}"),
    });
    for landing in ["/gone", "/said", "/api/v2/web/auth/methods/more"] {
        let server = Fake::waveflow("", Answer::To(format!("{}{landing}", elsewhere.origin)));
        let browser = Browser::default();
        let open = browser.answering(|state| format!("code=c&state={state}"));
        let err = sign_in(bench.state, &server.origin, &asking(), open)
            .await
            .unwrap_err();
        assert_eq!(
            kind(&err),
            Some(ShownKind::ServerSignInUnanswered),
            "{landing}"
        );
        assert!(browser.page().is_none());
        assert_eq!(server.asked_for_tokens(), 0);
    }
}

/// Rule 1: the same route, where a redirect leads to an older server, is
/// still one that announces nothing.
#[tokio::test]
async fn an_older_server_that_moved_announces_nothing() {
    let older = Fake::waveflow("/music", Answer::Json(404, "{}"));
    let to = format!("{}/music", older.origin);
    // The ping is answered here, so the announcement is what is redirected.
    let front = Fake::start(move |path| match path {
        PING => Answer::Json(400, WAVEFLOW),
        _ => Answer::Redirect(to.clone()),
    });
    let opened = settle(&asking(), &front.origin).await.unwrap();
    assert_eq!(opened.address, format!("{}/music", older.origin));
    assert!(!opened.announces_issuer);
    assert_eq!(front.seen(), [PING, METHODS]);
}

/// A certificate nobody vouches for stops the sign-in before the browser.
#[tokio::test]
async fn a_certificate_that_is_not_trusted_opens_no_browser() {
    let bench = Bench::new(First::Accept, &[]).await;
    let server = Fake::start_tls(native("", Answer::Json(200, ANNOUNCED)));
    let browser = Browser::default();
    let open = browser.answering(|state| format!("code=c&state={state}"));
    let ordinary = probe::Asker::new().unwrap();
    assert!(sign_in(bench.state, &server.origin, &ordinary, open)
        .await
        .is_err());
    assert!(browser.page().is_none());
    assert!(server.seen().is_empty());
    // The certificate is all that was wrong.
    assert!(settle(&asking(), &server.origin).await.is_ok());
}

#[tokio::test]
async fn offline_the_announcement_is_not_asked_for() {
    let server = Fake::waveflow("", Answer::Json(200, ANNOUNCED));
    let _offline = offline::scoped_to_this_thread(true);
    let asked = probe::announces_issuer(&asking(), &server.origin).await;
    assert_eq!(
        kind(&asked.unwrap_err()),
        Some(ShownKind::OfflineServerSignIn)
    );
    assert!(server.seen().is_empty());
}

/// Rule 2: whose response it is comes first, for an `error` as for a `code`,
/// and before `iss`.
#[test]
fn the_state_is_judged_before_anything_else() {
    let expected = expecting(MUSIC, true);
    for (case, query) in [
        (
            "another state",
            "code=c&state=another&iss=https%3A%2F%2Fmusic.example.com",
        ),
        (
            "a refusal of another state",
            "error=access_denied&state=another&iss=https%3A%2F%2Fmusic.example.com",
        ),
        (
            "a refusal without a state",
            "error=access_denied&iss=https%3A%2F%2Fmusic.example.com",
        ),
        (
            "neither the state nor the issuer",
            "error=access_denied&state=another&iss=https%3A%2F%2Felsewhere.example",
        ),
        (
            "the state twice",
            "code=c&state=the-state&state=the-state&iss=https%3A%2F%2Fmusic.example.com",
        ),
    ] {
        let err = refusal(query, &expected);
        assert_eq!(kind(&err), Some(ShownKind::ServerReplyMismatch), "{case}");
    }
}

/// Rule 2: then who issued it, before `error` or `code` is read, well formed
/// or not.
#[test]
fn the_issuer_is_judged_before_the_code_and_the_error() {
    let expected = expecting(MUSIC, true);
    for (case, said) in [
        ("a consent", "code=c"),
        ("a refusal", "error=access_denied"),
        ("two consents", "code=c&code=d"),
    ] {
        let elsewhere = format!("{said}&state=the-state&iss=https%3A%2F%2Felsewhere.example");
        let err = refusal(&elsewhere, &expected);
        assert_eq!(kind(&err), Some(ShownKind::ServerIssuerMismatch), "{case}");
    }
    let declined = "error=access_denied&state=the-state&iss=https%3A%2F%2Fmusic.example.com";
    assert_eq!(
        refusal(declined, &expected).to_string(),
        "sign-in was declined"
    );
}

/// A response of ours that says two things, or the same one twice, is not
/// guessed at.
#[test]
fn a_repeated_code_is_refused() {
    let own = "state=the-state&iss=https%3A%2F%2Fmusic.example.com";
    for (case, said) in [
        ("a consent", "code=c&code=c"),
        ("a refusal", "error=a&error=a"),
    ] {
        let err = refusal(&format!("{said}&{own}"), &expecting(MUSIC, true));
        assert_eq!(kind(&err), Some(ShownKind::ServerReplyMismatch), "{case}");
    }
}

/// Rule 3: a repeated `iss` ends the attempt at once, equal values included,
/// instead of a `404` and a wait.
#[test]
fn a_repeated_issuer_is_refused() {
    let own = "iss=https%3A%2F%2Fmusic.example.com";
    for announced in [true, false] {
        let target = format!("{CALLBACK_PATH}?code=c&state=the-state&{own}&{own}");
        let (statuses, outcome) = requested(expecting(MUSIC, announced), &[&target]);
        assert_eq!(statuses, [200]);
        assert_eq!(
            kind(&outcome.unwrap_err()),
            Some(ShownKind::ServerIssuerMismatch)
        );
    }
}

/// Rule 4: scheme, host and port as they parse, whatever the way to write
/// them, and whatever the server announced.
#[test]
fn an_issuer_must_name_the_origin_that_was_opened() {
    for (address, issuer, accepted) in [
        (MUSIC, "https://music.example.com", true),
        (MUSIC, "https://music.example.com:443", true),
        (MUSIC, "HTTPS://Music.Example.COM", true),
        ("https://music.example.com:443/", MUSIC, true),
        ("https://music.example.com/some/path", MUSIC, true),
        ("http://nas:80", "http://nas", true),
        ("http://nas:4533", "http://nas:4533", true),
        (
            "http://[fd00:0:0:0:0:0:0:10]:4533",
            "http://[fd00::10]:4533",
            true,
        ),
        (
            "https://musique-\u{e9}t\u{e9}.example",
            "https://xn--musique-t-i4ab.example",
            true,
        ),
        // Another scheme, host or port.
        (MUSIC, "http://music.example.com", false),
        (MUSIC, "http://music.example.com:443", false),
        (MUSIC, "https://elsewhere.example", false),
        (MUSIC, "https://music.example.com.elsewhere.example", false),
        (MUSIC, "https://music.example.com:8443", false),
        ("http://nas:4533", "https://nas:4533", false),
        ("http://nas:4533", "http://nas", false),
        ("http://[fd00::10]:4533", "http://[fd00::11]:4533", false),
        // Not an origin.
        (MUSIC, "", false),
        (MUSIC, "null", false),
        (MUSIC, "music.example.com", false),
        (MUSIC, "https:music.example.com", false),
        (MUSIC, "https://", false),
        (MUSIC, "https://music.example.com/", false),
        (MUSIC, "https://music.example.com/path", false),
        (MUSIC, "https://music.example.com?a=b", false),
        (MUSIC, "https://music.example.com#a", false),
        (MUSIC, "https://music.example.com:", false),
        (MUSIC, "https://music.example.com:port", false),
        (MUSIC, "https://user@music.example.com", false),
        (MUSIC, " https://music.example.com", false),
        (MUSIC, "https://music.example.com\n", false),
        (MUSIC, "https://music.\texample.com", false),
        (MUSIC, "https:\\\\music.example.com", false),
        (MUSIC, "https://music%2Eexample.com", false),
        (MUSIC, "ftp://music.example.com", false),
    ] {
        for announced in [true, false] {
            let query = format!("code=c&state=the-state&iss={}", encoded(issuer));
            let outcome = judged(&query, &expecting(address, announced)).unwrap();
            assert_eq!(outcome.is_ok(), accepted, "{issuer:?} for {address}");
        }
    }
}

/// Rule 5: its absence is refused from a server that announced it, and from
/// no other.
#[test]
fn a_missing_issuer_is_refused_only_when_announced() {
    for query in [
        "code=c&state=the-state",
        "error=access_denied&state=the-state",
    ] {
        let err = refusal(query, &expecting(MUSIC, true));
        assert_eq!(kind(&err), Some(ShownKind::ServerIssuerMismatch));
    }
    let older = expecting(MUSIC, false);
    assert_eq!(
        judged("code=c&state=the-state", &older).unwrap().unwrap(),
        "c"
    );
    assert_eq!(
        refusal("error=access_denied&state=the-state", &older).to_string(),
        "sign-in was declined"
    );
}

/// The servers out there today, which name no issuer: with and without the
/// route, the sign-in goes through as it did.
#[tokio::test]
async fn a_server_that_names_no_issuer_signs_in_as_before() {
    for methods in [
        Answer::Json(404, "{}"),
        Answer::Json(200, r#"{"password":true,"autostart":false,"oidc":null}"#),
    ] {
        let bench = Bench::new(First::Accept, &[]).await;
        let server = Fake::waveflow("", methods);
        let browser = Browser::default();
        let open = browser.answering(|state| format!("code=c&state={state}"));
        let bound = sign_in(
            bench.state,
            &format!(" {}/ ", server.origin),
            &asking(),
            open,
        )
        .await
        .unwrap();
        assert_eq!(bound.server_url, server.origin);
        assert_eq!(server.seen(), [PING, METHODS, TOKEN]);
    }
}

/// Rule 6: a refused response ends the attempt, and the server hears nothing
/// of it. Rule 7 with it: the origin the response names is not adopted.
#[tokio::test]
async fn a_refused_response_sends_nothing() {
    let bench = Bench::new(First::Accept, &["a-track"]).await;
    let before = bound_now(&bench).await;
    let elsewhere = Fake::waveflow("", Answer::Json(200, ANNOUNCED));
    let named = encoded(&elsewhere.origin);
    for said in [String::new(), format!("&iss={named}")] {
        let server = Fake::waveflow("", Answer::Json(200, ANNOUNCED));
        let browser = Browser::default();
        let open = browser.answering(move |state| format!("code=c&state={state}{said}"));
        let err = sign_in(bench.state, &server.origin, &asking(), open)
            .await
            .unwrap_err();
        assert_eq!(kind(&err), Some(ShownKind::ServerIssuerMismatchHttp));
        assert_eq!(server.seen(), [PING, METHODS]);
    }
    assert!(elsewhere.seen().is_empty());
    assert_eq!(bound_now(&bench).await, before);
}

/// Rule 7: the address a redirect leads to is the one opened, checked, sent
/// the code and kept, under the path the server has there.
#[tokio::test]
async fn a_redirect_is_followed_before_the_browser_opens_and_kept() {
    let bench = Bench::new(First::Accept, &[]).await;
    let server = Fake::waveflow("/music", Answer::Json(200, ANNOUNCED));
    let to = server.origin.clone();
    let front = Fake::start(move |_| Answer::Redirect(to.clone()));
    let browser = Browser::default();
    let issuer = encoded(&server.origin);
    let open = browser.answering(move |state| format!("code=c&state={state}&iss={issuer}"));
    let bound = sign_in(
        bench.state,
        &format!("{}/music", front.origin),
        &asking(),
        open,
    )
    .await
    .unwrap();
    let address = format!("{}/music", server.origin);
    assert_eq!(browser.address(), Some(address.clone()));
    assert_eq!(bound.server_url, address);
    assert_eq!(bound_now(&bench).await, address);
    assert_eq!(server.asked_for_tokens(), 1);
    assert_eq!(front.seen(), ["/music/rest/ping"]);
}

/// Rule 7: the server moved under another path of the same origin. The code
/// goes there too, since the exchange follows no redirect.
#[tokio::test]
async fn a_server_that_moved_under_another_path_is_signed_in_to_there() {
    let bench = Bench::new(First::Accept, &[]).await;
    let answer = native("/new", Answer::Json(200, ANNOUNCED));
    let own = Arc::new(Mutex::new(String::new()));
    let origin = Arc::clone(&own);
    let server = Fake::start(move |path| {
        if path.starts_with("/new/") {
            answer(path)
        } else {
            Answer::Redirect(format!("{}/new", origin.lock().unwrap()))
        }
    });
    own.lock().unwrap().clone_from(&server.origin);
    let browser = Browser::default();
    let issuer = encoded(&server.origin);
    let open = browser.answering(move |state| format!("code=c&state={state}&iss={issuer}"));
    let bound = sign_in(bench.state, &server.origin, &asking(), open)
        .await
        .unwrap();
    assert_eq!(bound.server_url, format!("{}/new", server.origin));
    assert_eq!(browser.address(), Some(bound.server_url));
}

/// Rule 7: a server that sends each address to the other is given up on.
#[tokio::test]
async fn addresses_that_redirect_to_each_other_end_the_sign_in() {
    let other = Arc::new(Mutex::new(String::new()));
    let second = Arc::clone(&other);
    let first = Fake::start(move |path| match path {
        PING => Answer::Json(400, WAVEFLOW),
        _ => Answer::Redirect(second.lock().unwrap().clone()),
    });
    let back = first.origin.clone();
    let server = Fake::start(move |path| match path {
        PING => Answer::Redirect(back.clone()),
        _ => Answer::Json(200, ANNOUNCED),
    });
    other.lock().unwrap().clone_from(&server.origin);
    let err = settle(&asking(), &first.origin).await.unwrap_err();
    assert_eq!(kind(&err), Some(ShownKind::ServerSignInUnanswered));
}

/// Rule 7, across two redirects: a profile bound to the address in the middle
/// is bound to this server, and keeps what waits to be sent.
#[tokio::test]
async fn a_binding_to_an_address_passed_on_the_way_is_kept() {
    let bench = Bench::new(First::Accept, &["a-track"]).await;
    let last = Fake::waveflow("", Answer::Json(200, ANNOUNCED));
    let to_last = last.origin.clone();
    let middle = Fake::start(move |_| Answer::Redirect(to_last.clone()));
    let to_middle = middle.origin.clone();
    let first = Fake::start(move |_| Answer::Redirect(to_middle.clone()));
    {
        let mut conn = bench.pool.acquire().await.unwrap();
        let mut bound = binding::read(&mut conn).await.unwrap().unwrap();
        bound.server_url.clone_from(&middle.origin);
        binding::write(&mut conn, &bound).await.unwrap();
    }
    let issuer = encoded(&last.origin);
    let browser = Browser::default();
    let open = browser.answering(move |state| format!("code=c&state={state}&iss={issuer}"));
    sign_in(bench.state, &first.origin, &asking(), open)
        .await
        .unwrap();
    assert_eq!(bound_now(&bench).await, last.origin);
    let mut conn = bench.pool.acquire().await.unwrap();
    let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM remote_mutation")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(queued, 1);
}

/// Rule 7, with TLS at the other end.
#[tokio::test]
async fn http_that_redirects_to_https_is_opened_in_https() {
    let secure = Fake::start_tls(native("/music", Answer::Json(200, ANNOUNCED)));
    let to = secure.origin.clone();
    let front = Fake::start(move |_| Answer::Redirect(to.clone()));
    let opened = settle(&asking(), &format!("{}/music", front.origin))
        .await
        .unwrap();
    assert_eq!(opened.address, format!("{}/music", secure.origin));
    assert!(opened.announces_issuer);
}

/// Rule 7: a proxy that leaves the ping alone and redirects the rest.
#[tokio::test]
async fn a_redirect_of_the_second_request_alone_is_followed_too() {
    let secure = Fake::start_tls(native("", Answer::Json(200, ANNOUNCED)));
    let to = secure.origin.clone();
    let front = Fake::start(move |path| match path {
        PING => Answer::Json(400, WAVEFLOW),
        _ => Answer::Redirect(to.clone()),
    });
    let opened = settle(&asking(), &front.origin).await.unwrap();
    assert_eq!(opened.address, secure.origin);
    // It was asked who it is, too.
    assert_eq!(secure.seen(), [METHODS, PING, METHODS]);
}

/// Rule 7: never from `https` to `http`, nothing sent there.
#[tokio::test]
async fn https_that_redirects_to_http_is_refused() {
    for redirected in [PING, METHODS] {
        let clear = Fake::waveflow("", Answer::Json(200, ANNOUNCED));
        let to = clear.origin.clone();
        let answer = native("", Answer::Json(200, ANNOUNCED));
        let secure = Fake::start_tls(move |path| {
            if path == redirected {
                Answer::Redirect(to.clone())
            } else {
                answer(path)
            }
        });
        let err = settle(&asking(), &secure.origin).await.unwrap_err();
        assert_eq!(kind(&err), Some(ShownKind::ServerRedirectsToHttp));
        assert!(clear.seen().is_empty(), "{redirected}");
    }
}

/// Rule 7: the code goes to the address that was settled, and no further.
#[tokio::test]
async fn the_exchange_follows_no_redirect() {
    let elsewhere = Fake::waveflow("", Answer::Json(404, "{}"));
    let to = elsewhere.origin.clone();
    let server = Fake::start(move |_| Answer::Redirect(to.clone()));
    let redeemed = exchange_code(&server.origin, "c", "verifier", "http://127.0.0.1/cb").await;
    assert!(redeemed.is_err());
    assert_eq!(server.asked_for_tokens(), 1);
    assert!(elsewhere.seen().is_empty());
}

#[test]
fn a_moved_server_keeps_the_path_it_is_under() {
    let reached = |asked: &str, reached: &str| {
        probe::address_reached(asked, PING, &url::Url::parse(reached).unwrap())
    };
    for (asked, landed, address) in [
        // The same origin: the address stays as it was given.
        (
            "http://Nas:80/music/",
            "http://nas/music/rest/ping?v=1",
            "http://Nas:80/music/",
        ),
        (
            "http://nas/old",
            "http://nas/new/rest/ping",
            "http://nas/new",
        ),
        ("http://nas/music", "http://nas/login", "http://nas/music"),
        (
            "http://nas/music",
            "https://nas/music/rest/ping?v=1",
            "https://nas/music",
        ),
        (
            "http://nas:4533",
            "https://nas:8443/rest/ping",
            "https://nas:8443",
        ),
        // Moved to a name of its own.
        (
            "http://nas/music",
            "https://music.example/rest/ping",
            "https://music.example",
        ),
        // Ends somewhere that says nothing of the path.
        ("http://nas/music", "https://nas/login", "https://nas/music"),
    ] {
        assert_eq!(reached(asked, landed), address);
    }
}

/// Rule 8: the message names the server expected, and neither it nor the log
/// repeats what the response held.
#[test]
fn a_refusal_names_the_expected_host_and_repeats_nothing() {
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl Write for Log {
        fn write(&mut self, written: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(written);
            Ok(written.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    // A second dispatcher, unused: with a single one, a line first reached by
    // another test's thread, which has none, is turned off for every thread.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let _logging = tracing::subscriber::set_default(subscriber);
    tracing::info!("the log is read");

    for (address, host, expected) in [
        (
            "https://music.example.com:8443/path",
            "music.example.com:8443",
            ShownKind::ServerIssuerMismatch,
        ),
        ("http://nas", "nas", ShownKind::ServerIssuerMismatchHttp),
        // Typed in capitals, `https` is still `https`.
        ("HTTPS://nas", "nas", ShownKind::ServerIssuerMismatch),
    ] {
        let server = Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let target = format!(
            "{CALLBACK_PATH}?code=the-code&state=the-state&iss=https%3A%2F%2Felsewhere.example"
        );
        let visitor = std::thread::spawn(move || visit(port, &target));
        // On this thread, whose log is the one read.
        let err = wait_for_code(server, &expecting(address, false)).unwrap_err();
        visitor.join().unwrap();
        assert_eq!(kind(&err), Some(expected));
        let shown = crossing(&err);
        assert!(shown.contains(&format!(r#""host":"{host}""#)), "for {host}");
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(log.contains("the log is read"));
        for secret in ["elsewhere", "the-code", "the-state"] {
            assert!(!shown.contains(secret), "quoted in the error, for {host}");
            assert!(!log.contains(secret), "quoted in the log, for {host}");
        }
    }
}

/// A prefetch, a bare visit, a favicon: answered `404`, and the wait goes on
/// to the response.
#[test]
fn requests_that_are_not_the_response_are_ignored() {
    let response = format!("{CALLBACK_PATH}?code=c&state=the-state");
    let (statuses, outcome) = requested(
        expecting(MUSIC, false),
        &[
            "/favicon.ico",
            "/?code=stray&state=the-state",
            CALLBACK_PATH,
            &format!("{CALLBACK_PATH}?state=the-state&iss=https%3A%2F%2Felsewhere.example"),
            &format!("{CALLBACK_PATH}?iss=https%3A%2F%2Fa.example&iss=https%3A%2F%2Fa.example"),
            &response,
        ],
    );
    assert_eq!(statuses, [404, 404, 404, 404, 404, 200]);
    assert_eq!(outcome.unwrap(), "c");
}

async fn bound_now(bench: &Bench) -> String {
    let mut conn = bench.pool.acquire().await.unwrap();
    binding::read(&mut conn).await.unwrap().unwrap().server_url
}

/// Bind the profile at `bound`, as the account `account-a` with a snapshot
/// read up to 42 in one of its libraries, a heart waiting to be sent and
/// another already mirrored. Then sign `account` in at `settled`, reached
/// from `typed`: what is left of it all.
async fn left_after(
    bound: &str,
    typed: &str,
    settled: &str,
    account: &str,
) -> (Option<RemoteBinding>, i64, i64) {
    let bench = Bench::new(First::Accept, &[]).await;
    {
        let mut conn = bench.pool.acquire().await.unwrap();
        binding::write(
            &mut conn,
            &RemoteBinding {
                server_url: bound.into(),
                identity: RemoteIdentity::Waveflow {
                    account_id: "account-a".into(),
                    device_id: "device-a".into(),
                    cursor: 42,
                },
                active_library_id: Some("library-1".into()),
                bootstrapped_at: Some(1_000),
            },
        )
        .await
        .unwrap();
        mutation::enqueue(
            &mut conn,
            &Mutation::SetFavorite {
                entity_type: "track".into(),
                entity_id: "waiting".into(),
                starred: true,
            },
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO remote_playlist (remote_id, name, created_at, updated_at)
             VALUES ('playlist-1', 'Mirrored', 1, 1)",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
    }
    let mut tokens: AuthTokensResponse = serde_json::from_str(TOKENS).unwrap();
    tokens.user.id = account.into();
    persist_session(bench.state, settled, &[typed.to_owned()], tokens)
        .await
        .unwrap();

    assert_eq!(bench.state.require_profile_id().await.unwrap(), PROFILE);
    let mut conn = bench.pool.acquire().await.unwrap();
    let binding = binding::read(&mut conn).await.unwrap();
    let queued = sqlx::query_scalar("SELECT COUNT(*) FROM remote_mutation")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    let mirrored = sqlx::query_scalar("SELECT COUNT(*) FROM remote_playlist")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    (binding, queued, mirrored)
}

/// Rule 7 takes the address of a bound profile from `http` to `https`: the
/// same account signing back in loses nothing, neither what waits to be sent
/// nor what was mirrored, nor its place in the journal.
#[tokio::test]
async fn signing_back_in_at_the_address_the_server_moved_to_loses_nothing() {
    for (bound, typed, settled) in [
        // The server redirected, to the default port or to another one.
        ("http://nas", "http://nas", "https://nas"),
        ("http://nas:4533", "http://nas:4533", "https://nas:8443"),
        (
            "http://nas/music",
            "http://NAS:80/music",
            "https://music.example",
        ),
        // Typed by hand, as the refusal suggests.
        ("http://nas", "https://nas", "https://nas"),
        (
            "http://nas:4533/m",
            "https://nas:4533/m",
            "https://nas:4533/m",
        ),
        // `:80` written, which the parser drops: the port kept, or not.
        ("http://nas:80", "https://nas:80", "https://nas:80"),
        ("http://nas:80", "https://nas", "https://nas"),
        ("http://[::1]:80", "https://[::1]:80", "https://[::1]:80"),
        ("http://[::1]:80", "https://[::1]", "https://[::1]"),
        ("HTTP://nas:80", "HTTPS://nas:80", "HTTPS://nas:80"),
        ("HTTP://nas:80", "HTTPS://nas", "HTTPS://nas"),
        // The same, at a server that has moved elsewhere since.
        (
            "http://nas/music",
            "https://nas/music",
            "https://music.example",
        ),
        // Typed as before, once the profile is bound in https.
        ("https://nas", "http://nas", "https://nas"),
    ] {
        let (binding, queued, mirrored) = left_after(bound, typed, settled, "account-a").await;
        let binding = binding.unwrap();
        assert_eq!(binding.server_url, settled);
        assert_eq!((queued, mirrored), (1, 1), "{bound} -> {settled}");
        assert_eq!(binding.identity.cursor(), Some(42));
        assert_eq!(binding.active_library_id.as_deref(), Some("library-1"));
        assert_eq!(binding.bootstrapped_at, Some(1_000));
    }
}

/// The same account at another address: the tickets that name the old one go,
/// with the word that it was out of reach, and the copies stay. At the same
/// address nothing goes, and with another account everything does.
#[tokio::test]
async fn a_new_address_forgets_the_tickets_of_the_old_one() {
    // The tickets are the process's, so a profile no other test signs in on.
    const OWN: i64 = 9201;
    let bench = Bench::new(First::Accept, &[]).await;
    *bench.state.profile.write().await = Some(crate::state::ActiveProfile::for_test(
        OWN,
        bench.pool.clone(),
    ));
    let copies = bench.state.paths.profile_remote_stream_dir(OWN);
    std::fs::create_dir_all(&copies).unwrap();
    let copy = copies.join("copy");
    let bound = bound_now(&bench).await;
    let moved = bound.replace("http://", "https://");
    for (case, address, account, tickets, copied) in [
        ("same address", bound.clone(), "account-a", true, true),
        (
            "trailing slash",
            format!("{bound}/"),
            "account-a",
            true,
            true,
        ),
        ("moved to https", moved.clone(), "account-a", false, true),
        ("another account", moved, "account-b", false, false),
    ] {
        std::fs::write(&copy, b"bytes").unwrap();
        server_source::tests::remember(OWN);
        let mut tokens: AuthTokensResponse = serde_json::from_str(TOKENS).unwrap();
        tokens.user.id = account.into();
        persist_session(
            bench.state,
            &address,
            std::slice::from_ref(&address),
            tokens,
        )
        .await
        .unwrap();
        assert_eq!(
            server_source::tests::remembered(OWN),
            (tickets, tickets),
            "{case}"
        );
        assert_eq!(copy.exists(), copied, "{case}");
    }
}

/// Another account, or another server, still leaves nothing behind.
#[tokio::test]
async fn another_account_or_server_still_drops_everything() {
    for (bound, typed, settled, account) in [
        ("http://nas", "http://nas", "https://nas", "account-b"),
        ("http://nas", "https://other", "https://other", "account-a"),
        ("https://nas", "http://nas", "http://nas", "account-a"),
        (
            "https://nas:80",
            "http://nas:80",
            "http://nas:80",
            "account-a",
        ),
        // Another port is another server.
        ("http://nas:4533", "https://nas", "https://nas", "account-a"),
        (
            "http://nas:80",
            "https://nas:8443",
            "https://nas:8443",
            "account-a",
        ),
        (
            "http://nas/one",
            "https://nas/two",
            "https://nas/two",
            "account-a",
        ),
        (
            "http://nas:4533",
            "https://nas:4534",
            "https://nas:4534",
            "account-a",
        ),
    ] {
        let (binding, queued, mirrored) = left_after(bound, typed, settled, account).await;
        let binding = binding.unwrap();
        assert_eq!((queued, mirrored), (0, 0), "{bound} -> {settled}");
        assert_eq!(binding.identity.cursor(), Some(0));
        assert_eq!(binding.bootstrapped_at, None);
    }
}
