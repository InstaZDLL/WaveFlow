//! Server flavour detection.
//!
//! Decides whether the URL the user typed is a WaveFlow server — and so
//! whether the journal capability exists at all — before asking them for
//! any credential.
//!
//! ## Why `ping`, and why it works unauthenticated
//!
//! Every server speaking the Subsonic protocol answers `/rest/ping`, and
//! WaveFlow stamps `type="waveflow"` into that answer. Measured against
//! a live server (2026-08-10), the discriminating fields are present
//! **even when the ping itself fails**:
//!
//! ```text
//! GET /rest/ping?f=json                       → 400
//!   {"subsonic-response":{"error":{"code":10,…},"status":"failed",
//!    "type":"waveflow","serverVersion":"2.0.0-beta.0","openSubsonic":true}}
//!
//! GET /rest/ping?u=nobody&p=nothing&…&f=json  → 401
//!   {"subsonic-response":{"error":{"code":40,…},"status":"failed",
//!    "type":"waveflow",…}}
//! ```
//!
//! Two consequences, both load-bearing:
//!
//! - detection needs **no credentials**, so the sign-in screen can offer
//!   the right flow — browser consent for WaveFlow, username and
//!   password for anything else — before the user types anything;
//! - the probe must parse the body **regardless of HTTP status**. A
//!   probe that bailed on a non-2xx response would learn nothing from
//!   either of the answers above, which are the only two an
//!   unauthenticated caller can obtain.
//!
//! ## What not to use
//!
//! Not `getOpenSubsonicExtensions`: it returns an *empty* container
//! today. A client probing capabilities that way would conclude the
//! server offers nothing, while it in fact offers the entire v2 API. The
//! discriminant is `type`, not the extension list.
//!
//! ## The address a redirect leads to
//!
//! A proxy often sends everybody from `http` to `https`, or to another name.
//! The browser follows it at sign-in, and the response then names the origin
//! it ended on. So what is asked here says which address answered
//! ([`Answered::address`]), and the sign-in takes it as the server's before it
//! opens anything. A redirect from `https` to `http` is never followed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use url::Url;
use waveflow_core::error::describe_http_error;

use crate::{
    error::{AppError, AppResult, ShownKind},
    offline,
};

/// Client name we identify as in the Subsonic query string. Required by
/// the protocol; servers surface it in their logs.
const CLIENT_NAME: &str = "WaveFlow";
/// Protocol version we claim. 1.16.1 is the level the modern extensions
/// are defined against.
const PROTOCOL_VERSION: &str = "1.16.1";

/// Short on purpose: this runs while the user waits on a settings
/// screen, and a wrong URL should say so quickly rather than hang.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

const PING_PATH: &str = "/rest/ping";
const AUTH_METHODS_PATH: &str = "/api/v2/web/auth/methods";

/// As many redirects as `reqwest` follows by itself.
const MAX_REDIRECTS: usize = 10;

/// What we found at the other end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerFlavour {
    /// A native WaveFlow server: the journal, per-device ACK and
    /// mutation idempotency are all available.
    Waveflow {
        /// The server's own version string, for display.
        server_version: Option<String>,
    },
    /// A server speaking the Subsonic protocol but not ours. Catalogue
    /// and playback only — no journal, and no safe blind replay of a
    /// mutation whose response was lost.
    Subsonic {
        /// Whatever the server calls itself, kept verbatim for display.
        server_type: Option<String>,
        server_version: Option<String>,
    },
}

impl ServerFlavour {
    /// Whether the optional synchronization surface exists here.
    ///
    /// Not currently called — the sync paths gate on the `Waveflow`
    /// binding variant directly — but kept as the named capability check
    /// the flavour exists to express.
    #[allow(dead_code)]
    pub fn supports_sync(&self) -> bool {
        matches!(self, ServerFlavour::Waveflow { .. })
    }
}

#[derive(Debug, Deserialize)]
struct PingEnvelope {
    #[serde(rename = "subsonic-response")]
    response: Option<PingResponse>,
}

#[derive(Debug, Deserialize)]
struct PingResponse {
    #[serde(rename = "type")]
    server_type: Option<String>,
    #[serde(rename = "serverVersion")]
    server_version: Option<String>,
}

/// An answer, and the address of the server that gave it.
#[derive(Debug)]
pub struct Answered<T> {
    pub value: T,
    /// The address asked, as it was given, unless a redirect led elsewhere:
    /// then the origin reached, and the path the server is under there.
    pub address: String,
}

/// Why a redirect was not followed: it left `https` for `http`.
#[derive(Debug, thiserror::Error)]
#[error("refused a redirect from https to http")]
struct Downgrade;

/// A client that follows redirects, but never from `https` to `http`, and
/// remembers where they led.
pub(super) struct Asker {
    http: reqwest::Client,
    /// Every address a redirect was followed to, in order.
    passed: Arc<Mutex<Vec<Url>>>,
}

impl Asker {
    pub(super) fn new() -> AppResult<Self> {
        Self::with(reqwest::Client::builder())
    }

    fn with(builder: reqwest::ClientBuilder) -> AppResult<Self> {
        let passed = Arc::new(Mutex::new(Vec::new()));
        let followed = Arc::clone(&passed);
        let http = builder
            .timeout(PROBE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                let from_https = attempt
                    .previous()
                    .last()
                    .is_some_and(|url| url.scheme() == "https");
                if from_https && attempt.url().scheme() != "https" {
                    attempt.error(Downgrade)
                } else if attempt.previous().len() > MAX_REDIRECTS {
                    attempt.error("too many redirects")
                } else {
                    if let Ok(mut followed) = followed.lock() {
                        followed.push(attempt.url().clone());
                    }
                    attempt.follow()
                }
            }))
            .build()
            .map_err(|err| AppError::Other(format!("http client init: {err}")))?;
        Ok(Self { http, passed })
    }

    /// Trusts the certificate the fake TLS servers of the tests show, for
    /// `127.0.0.1`, and no other: the check itself still runs.
    #[cfg(test)]
    pub(super) fn trusting() -> Self {
        Self::with(
            reqwest::Client::builder()
                .no_proxy()
                .tls_built_in_root_certs(false)
                .add_root_certificate(
                    reqwest::Certificate::from_der(include_bytes!("testdata/loopback-cert.der"))
                        .unwrap(),
                ),
        )
        .unwrap()
    }

    /// The addresses of the servers that redirects led to so far.
    pub(super) fn passed(&self) -> Vec<String> {
        let Ok(passed) = self.passed.lock() else {
            return Vec::new();
        };
        let paths = [PING_PATH, AUTH_METHODS_PATH];
        passed
            .iter()
            .filter_map(|url| {
                let base = paths.iter().find_map(|path| base_path(url, path))?;
                Some(address_of(url, base))
            })
            .collect()
    }
}

/// Identify the server behind `base_url`.
///
/// Errors only when we could not reach anything that looks like a music
/// server — a wrong URL, an unreachable host, or a reply that is not a
/// Subsonic envelope. A *failed* ping from a real server is a success
/// here: it still identifies itself.
pub async fn detect(base_url: &str) -> AppResult<ServerFlavour> {
    Ok(identify(&Asker::new()?, base_url).await?.value)
}

/// [`detect`], with the address that answered.
pub(super) async fn identify(asker: &Asker, base_url: &str) -> AppResult<Answered<ServerFlavour>> {
    if offline::is_offline() {
        return Err(AppError::shown(
            ShownKind::OfflineServer,
            "offline mode is on; turn it off to reach a server",
        ));
    }

    let url = format!(
        "{}{PING_PATH}?{}",
        base_url.trim_end_matches('/'),
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("v", PROTOCOL_VERSION)
            .append_pair("c", CLIENT_NAME)
            .append_pair("f", "json")
            .finish(),
    );

    let response = asker.http.get(url).send().await.map_err(|err| {
        refused_downgrade(&err, base_url).unwrap_or_else(|| {
            AppError::Other(format!(
                "could not reach the server: {}",
                describe_http_error(&err)
            ))
        })
    })?;
    let address = address_reached(base_url, PING_PATH, response.url());

    // Deliberately not checking the status — see the module docs. An
    // unauthenticated ping answers 400 or 401 and still identifies the
    // server.
    let body = response.text().await.map_err(|err| {
        AppError::Other(format!(
            "could not read the server's reply: {}",
            describe_http_error(&err)
        ))
    })?;

    Ok(Answered {
        value: classify_ping_body(&body)?,
        address,
    })
}

/// What `GET /api/v2/web/auth/methods` says that the sign-in needs. The rest
/// of the answer describes the sign-in page, which is the browser's.
#[derive(Debug, Deserialize)]
struct AuthMethods {
    /// Absent from a server older than the parameter it announces.
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

impl AuthMethods {
    /// Only out of an object: serde also reads a struct from an array, where
    /// a value that is not there takes its default, so `[]` would announce
    /// nothing instead of being unreadable.
    fn read(body: &[u8]) -> Result<Self, String> {
        if !body.trim_ascii_start().starts_with(b"{") {
            return Err("the answer is not a JSON object".into());
        }
        serde_json::from_slice(body).map_err(|err| err.to_string())
    }
}

/// Whether the server at `base_url` announces that its authorization
/// responses name their issuer (RFC 9207).
///
/// A server older than the field, or than the route (`404`), announces
/// nothing. Any other answer that does not say is an error, as is one a
/// redirect fetched from another route, its `404` included, or none at all:
/// taken for "not announced", it would let through a response without an
/// issuer from a server that always names one. The server answered the ping a
/// moment before, so asking again is what the person can do, and the browser
/// has not been opened yet.
pub(super) async fn announces_issuer(asker: &Asker, base_url: &str) -> AppResult<Answered<bool>> {
    if offline::is_offline() {
        return Err(AppError::shown(
            ShownKind::OfflineServerSignIn,
            "offline mode is on; turn it off to sign in",
        ));
    }
    let unanswered = |why: String| {
        AppError::shown(
            ShownKind::ServerSignInUnanswered,
            format!("the server did not say how to sign in: {why}"),
        )
        .with_param("host", host_of(base_url))
    };

    let response = asker
        .http
        .get(format!(
            "{}{AUTH_METHODS_PATH}",
            base_url.trim_end_matches('/')
        ))
        .send()
        .await
        .map_err(|err| {
            refused_downgrade(&err, base_url)
                .unwrap_or_else(|| unanswered(describe_http_error(&err)))
        })?;
    if base_path(response.url(), AUTH_METHODS_PATH).is_none() {
        return Err(unanswered("another route answered".into()));
    }
    let address = address_reached(base_url, AUTH_METHODS_PATH, response.url());

    let status = response.status();
    let value = if status == reqwest::StatusCode::NOT_FOUND {
        false
    } else if status.is_success() {
        let body = response
            .bytes()
            .await
            .map_err(|err| unanswered(describe_http_error(&err)))?;
        AuthMethods::read(&body)
            .map_err(unanswered)?
            .authorization_response_iss_parameter_supported
    } else {
        return Err(unanswered(format!("status {status}")));
    };
    Ok(Answered { value, address })
}

/// The address of the server that answered at `reached` when `asked` was asked
/// for `path`: `asked` itself, character for character, while neither the
/// origin nor the path the server is under changed.
///
/// That path is what precedes `path` at `reached`, so a server under a
/// sub-path keeps it, and one that moved to a name of its own loses it. A
/// redirect that ends anywhere else says nothing of it, and the one asked is
/// kept.
pub(super) fn address_reached(asked: &str, path: &str, reached: &Url) -> String {
    let Ok(asked_url) = Url::parse(asked) else {
        return asked.to_owned();
    };
    let asked_base = asked_url.path().trim_end_matches('/');
    let base = base_path(reached, path).unwrap_or(asked_base);
    if asked_url.origin() == reached.origin() && asked_base == base {
        return asked.to_owned();
    }
    address_of(reached, base)
}

/// The path a server is under, when `url` is its `path`.
fn base_path<'a>(url: &'a Url, path: &str) -> Option<&'a str> {
    let base = url.path().strip_suffix(path)?;
    Some(base.trim_end_matches('/'))
}

fn address_of(url: &Url, base: &str) -> String {
    format!("{}{base}", url.origin().ascii_serialization())
}

/// The host of `address`, with its port when it is not the scheme's own, to
/// name the server to the person.
pub(super) fn host_of(address: &str) -> String {
    let Ok(url) = Url::parse(address) else {
        return String::new();
    };
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// The error to show when `err` is a redirect refused as a [`Downgrade`].
fn refused_downgrade(err: &reqwest::Error, asked: &str) -> Option<AppError> {
    let mut cause = std::error::Error::source(err);
    while let Some(inner) = cause {
        if inner.is::<Downgrade>() {
            return Some(
                AppError::shown(ShownKind::ServerRedirectsToHttp, Downgrade.to_string())
                    .with_param("host", host_of(asked)),
            );
        }
        cause = inner.source();
    }
    None
}

/// Parse a ping body into a flavour. Split out from the request so the
/// interesting half is testable without a server.
pub fn classify_ping_body(body: &str) -> AppResult<ServerFlavour> {
    let envelope: PingEnvelope = serde_json::from_str(body)
        .map_err(|_| AppError::Other("this URL did not answer like a music server".to_string()))?;

    let Some(response) = envelope.response else {
        return Err(AppError::Other(
            "this URL did not answer like a music server".to_string(),
        ));
    };

    match response.server_type.as_deref() {
        Some(server_type) if server_type.eq_ignore_ascii_case("waveflow") => {
            Ok(ServerFlavour::Waveflow {
                server_version: response.server_version,
            })
        }
        // Anything else that answered in the protocol is a third-party
        // server. It is a perfectly valid target — it simply has no
        // journal, so `SyncProvider` stays absent.
        other => Ok(ServerFlavour::Subsonic {
            server_type: other.map(str::to_owned),
            server_version: response.server_version,
        }),
    }
}

#[cfg(test)]
mod tests;
