//! Authorization Code + PKCE against a native server.
//!
//! The desktop is a public client — it ships no secret a user could not
//! extract — so PKCE is what binds an authorization code to the running
//! instance that asked for it (RFC 7636). The consent screen is a route
//! of the server's own web client, which is why granting happens in the
//! system browser rather than in a window we control.
//!
//! ```text
//! ask the server who it is, and whether it names itself in its responses
//!         │                       (following it to the address it redirects to)
//! bind 127.0.0.1:0  ──▶ port
//!         │
//! open <server>/authorize?client_id&redirect_uri&code_challenge&state&device_name
//!         │                       (browser session authenticates + consents)
//!         ▼
//! 127.0.0.1:<port>/wf/callback?code=…&state=…&iss=<server's origin>
//!         │                       (state, then iss, then code or error)
//! POST /api/v2/oauth/token {client_id, code, code_verifier, redirect_uri}
//!         ▼
//! access + refresh + device_id + account
//! ```
//!
//! ## Verified trap: a code is spent on first presentation
//!
//! Whatever the outcome. A wrong verifier burns it, and retrying the
//! same code is not a recovery path — the flow restarts from the
//! beginning. Nothing here retries an exchange.
//!
//! ## The port is ephemeral, and the URI is built exactly once
//!
//! RFC 8252 §7.3 tells a server not to pin the port of a loopback
//! redirect, and this one does not: it validates the *shape* — loopback
//! host, no fragment — and accepts any port. A fixed port would buy
//! nothing in exchange for two failure modes: anything else already
//! holding it makes sign-in impossible, and two sign-ins started at once
//! collide.
//!
//! But redemption is stricter than validation. The token endpoint
//! compares the grant's redirect URI with the one presented **as
//! strings** — measured against a live server, changing only the port
//! answers 401. So the value sent to `/authorize` and the value sent to
//! `/oauth/token` must be byte-identical. Binding first and building the
//! URI once, from the port we actually got, makes that true by
//! construction rather than by discipline.
//!
//! ## The response names its issuer
//!
//! `iss` holds the origin the browser was on (RFC 9207), for a consent as for
//! a refusal, and it is checked before `code` and `error` are read: see
//! [`read_reply`]. The origin it must name is the one of the address the
//! browser was given, so [`settle`] first follows the server to the address it
//! redirects to. No address is ever taken from the response itself.

use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};
use tiny_http::{Response, Server};
use waveflow_core::error::describe_http_error;

use crate::{
    commands::loopback::html_response,
    error::{AppError, AppResult, ShownKind},
    offline,
    remote::{
        binding::{self, RemoteBinding, RemoteIdentity},
        client::AuthTokensResponse,
        probe::{self, ServerFlavour},
        tokens::{self, TokenPair},
    },
    state::AppState,
};

/// How we name ourselves to the server. Shown on the consent screen and
/// stored with the grant, so it has to be recognisable to a human.
const CLIENT_ID: &str = "waveflow-desktop";

/// Path the browser is redirected back to. Only the port varies.
const CALLBACK_PATH: &str = "/wf/callback";

/// Long enough to find a password manager, short enough that a
/// forgotten tab does not hold the listener open forever.
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(180);

const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);

/// How many times [`settle`] lets the server send it to another address.
const MAX_MOVES: usize = 3;

/// What the browser came back with: every value of each parameter, since one
/// that is repeated has no value to go by.
#[derive(Default)]
struct CallbackQuery {
    code: Vec<String>,
    state: Vec<String>,
    error: Vec<String>,
    iss: Vec<String>,
}

impl CallbackQuery {
    fn parse(query: &str) -> Self {
        let mut read = Self::default();
        for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
            let values = match name.as_ref() {
                "code" => &mut read.code,
                "state" => &mut read.state,
                "error" => &mut read.error,
                "iss" => &mut read.iss,
                _ => continue,
            };
            values.push(value.into_owned());
        }
        read
    }
}

/// The server the browser is about to be opened on.
#[derive(Debug)]
struct Opened {
    /// Its address, without a trailing slash: the one typed, or the one it
    /// redirects to. The browser, the exchange and the binding all use it.
    address: String,
    /// Whether it announced that its responses carry `iss`.
    announces_issuer: bool,
    /// Every address the server answered or redirected from to get there:
    /// the one typed, then each one a redirect led to.
    passed: Vec<String>,
}

/// What the response must match.
struct Expected {
    state: String,
    opened: Opened,
}

/// What a request to the callback path turned out to be.
enum Reply {
    /// Not the response: neither a code nor an error in it.
    Stray,
    /// The person consented.
    Code(String),
    /// The attempt is over: what the browser's page says, and the error.
    Failed(&'static str, AppError),
}

/// The S256 challenge for a verifier: `base64url(sha256(verifier))`.
///
fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// 256 bits as 64 hex characters — inside the 43..=128 the server
/// accepts, with no encoding subtleties to get wrong.
fn random_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Run the whole handshake and bind the active profile to the server.
///
/// Returns the identity that was established. Any failure leaves the
/// previous binding untouched: nothing is written until the exchange has
/// succeeded.
pub async fn begin_login(state: &AppState, server_url: &str) -> AppResult<RemoteBinding> {
    let asker = probe::Asker::new()?;
    sign_in(state, server_url, &asker, crate::external_open::open_url).await
}

/// [`begin_login`], with the client that asks the server who it is and what
/// opens the browser.
async fn sign_in(
    state: &AppState,
    server_url: &str,
    asker: &probe::Asker,
    open_browser: impl FnOnce(&str) -> AppResult<()>,
) -> AppResult<RemoteBinding> {
    if offline::is_offline() {
        return Err(AppError::shown(
            ShownKind::OfflineServerSignIn,
            "offline mode is on; turn it off to sign in",
        ));
    }

    let typed = server_url.trim().trim_end_matches('/');
    let parsed = url::Url::parse(typed)
        .map_err(|err| AppError::Other(format!("invalid server URL: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::Other("server URL must use http or https".into()));
    }

    let opened = settle(asker, typed).await?;
    let server_url = opened.address.clone();
    let passed = opened.passed.clone();

    // Bind before opening the browser: the redirect URI has to carry the port
    // we actually got, and binding first also removes the race where a
    // fast browser reaches the callback before the listener is up.
    let server = Server::http("127.0.0.1:0").map_err(|err| {
        AppError::Other(format!("could not open a local port for sign-in: {err}"))
    })?;
    let port = server
        .server_addr()
        .to_ip()
        .ok_or_else(|| AppError::Other("local sign-in listener has no IP address".into()))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");

    let verifier = random_token();
    let challenge = pkce_challenge(&verifier);
    let csrf_state = random_token();

    let device_name = device_name();
    let authorize_url = format!(
        "{server_url}/authorize?{}",
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", CLIENT_ID)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &csrf_state)
            .append_pair("device_name", &device_name)
            .finish()
    );

    let expected = Expected {
        state: csrf_state,
        opened,
    };
    let callback = tauri::async_runtime::spawn_blocking(move || wait_for_code(server, &expected));

    open_browser(&authorize_url)
        .map_err(|err| AppError::Other(format!("could not open the browser: {err}")))?;

    let code = callback
        .await
        .map_err(|err| AppError::Other(format!("sign-in listener failed: {err}")))??;

    let tokens = exchange_code(&server_url, &code, &verifier, &redirect_uri).await?;

    persist_session(state, &server_url, &passed, tokens).await
}

/// Find the address to open the browser on, and what the server there
/// announces.
///
/// Refuses early anything that is not a native server, rather than after
/// sending the person to a consent screen that does not exist. A redirect to
/// another address makes it the server's, once the server there has identified
/// itself too: a proxy may redirect one route and not the other, so both must
/// be answered by the same address.
async fn settle(asker: &probe::Asker, typed: &str) -> AppResult<Opened> {
    let mut address = typed.to_owned();
    for _ in 0..=MAX_MOVES {
        let found = probe::identify(asker, &address).await?;
        if let ServerFlavour::Subsonic { server_type, .. } = found.value {
            let name = server_type.unwrap_or_else(|| "this server".into());
            return Err(AppError::Other(format!(
                "{name} speaks the Subsonic protocol, which signs in with a username \
                 and password rather than through the browser"
            )));
        }
        let announced = probe::announces_issuer(asker, &found.address).await?;
        if announced.address == found.address {
            return Ok(Opened {
                address: found.address,
                announces_issuer: announced.value,
                passed: std::iter::once(typed.to_owned())
                    .chain(asker.passed())
                    .collect(),
            });
        }
        address = announced.address;
    }
    Err(AppError::shown(
        ShownKind::ServerSignInUnanswered,
        "the server keeps redirecting from one address to another",
    )
    .with_param("host", probe::host_of(typed)))
}

/// The server rejects a device name longer than this, and it does so at
/// `/authorize` — which would fail the sign-in for a reason the user
/// could not possibly guess from a machine name.
const MAX_DEVICE_NAME: usize = 120;

/// How this install identifies itself in the account's device list.
/// The machine's hostname is what a user will recognise; falling back to
/// a generic label is better than failing the sign-in over it.
fn device_name() -> String {
    let name = match hostname() {
        Some(host) if !host.trim().is_empty() => format!("WaveFlow on {host}"),
        _ => "WaveFlow Desktop".to_string(),
    };
    truncate_device_name(name)
}

/// Truncate on a character boundary — the server counts bytes, and a
/// hostname may hold multi-byte characters.
fn truncate_device_name(mut name: String) -> String {
    if name.len() <= MAX_DEVICE_NAME {
        return name;
    }
    let mut end = MAX_DEVICE_NAME;
    while end > 0 && !name.is_char_boundary(end) {
        end -= 1;
    }
    name.truncate(end);
    name
}

fn hostname() -> Option<String> {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|value| value.trim().to_string())
        })
        .filter(|value| !value.is_empty())
}

/// Block until the browser hits the callback, and hand back the code.
///
/// The loopback port can receive requests that are not the callback — a
/// browser favicon probe, a prefetch, an OS port check. Those are answered
/// `404` and ignored rather than mistaken for a state-mismatched callback,
/// which would abort a sign-in that had not actually failed. All the
/// waiting shares one deadline, so those stray requests cannot extend the
/// window indefinitely.
fn wait_for_code(server: Server, expected: &Expected) -> AppResult<String> {
    let deadline = Instant::now() + CALLBACK_TIMEOUT;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| AppError::Other("sign-in timed out — try again".into()))?;
        let request = server
            .recv_timeout(remaining)
            .map_err(|err| AppError::Other(format!("sign-in callback failed: {err}")))?
            .ok_or_else(|| AppError::Other("sign-in timed out — try again".into()))?;

        let url = request.url().to_string();
        let (path, query) = match url.split_once('?') {
            Some((path, query)) => (path, query),
            None => (url.as_str(), ""),
        };

        let reply = if path == CALLBACK_PATH {
            read_reply(query, expected)
        } else {
            Reply::Stray
        };
        match reply {
            Reply::Stray => {
                let _ = request.respond(Response::empty(404));
            }
            Reply::Code(code) => {
                let _ = request.respond(html_response(
                    "<!doctype html><title>WaveFlow</title>\
                     <p>Signed in. You can close this tab and return to WaveFlow.</p>",
                ));
                return Ok(code);
            }
            Reply::Failed(page, error) => {
                let _ = request.respond(html_response(page));
                return Err(error);
            }
        }
    }
}

const DECLINED_PAGE: &str = "<!doctype html><title>WaveFlow</title>\
     <p>Sign-in was cancelled.</p>";
const MISMATCH_PAGE: &str = "<!doctype html><title>WaveFlow</title>\
     <p>Sign-in failed: the reply did not match this request. \
     Start again from WaveFlow.</p>";

/// Judge what came to the callback path: whose response it is (`state`), who
/// issued it (`iss`), and only then what it says (`code` or `error`).
///
/// Whatever is refused ends the attempt, and its code goes nowhere. Neither
/// the log nor an error quotes what the query holds, but for the word of an
/// `error` that passed both checks.
fn read_reply(query: &str, expected: &Expected) -> Reply {
    let reply = CallbackQuery::parse(query);

    // Nothing actionable — no authorization code and no error. A bare
    // hit to the callback path (a prefetch, a manual visit) is not a
    // completed sign-in, so ignore it and keep waiting; a real callback
    // still carries one of the two.
    if reply.code.is_empty() && reply.error.is_empty() {
        return Reply::Stray;
    }

    if !matches!(reply.state.as_slice(), [state] if *state == expected.state) {
        return Reply::Failed(
            MISMATCH_PAGE,
            AppError::shown(
                ShownKind::ServerReplyMismatch,
                "sign-in reply did not match this request (state mismatch)",
            ),
        );
    }

    if !issuer_accepted(&reply.iss, &expected.opened) {
        return Reply::Failed(MISMATCH_PAGE, issuer_mismatch(&expected.opened.address));
    }

    match (reply.code.as_slice(), reply.error.as_slice()) {
        // `error` absent is part of the success condition on purpose:
        // accepting a code that arrived alongside an error claim would
        // mask a protocol change instead of failing on it.
        ([code], []) => Reply::Code(code.clone()),
        // The consent screen's Deny button sends exactly this.
        (_, [error]) if error == "access_denied" => Reply::Failed(
            DECLINED_PAGE,
            AppError::Other("sign-in was declined".into()),
        ),
        (_, [error]) => Reply::Failed(
            DECLINED_PAGE,
            AppError::Other(format!("sign-in failed: {error}")),
        ),
        _ => Reply::Failed(
            MISMATCH_PAGE,
            AppError::shown(
                ShownKind::ServerReplyMismatch,
                "sign-in reply repeats a parameter",
            ),
        ),
    }
}

/// Whether the `iss` values of a response let it through (RFC 9207).
///
/// One that is there must name the origin the browser was opened on, whether
/// or not the server announced it; none at all is what a server older than
/// the parameter sends, so it passes unless the server announced one. Two are
/// refused, equal or not.
fn issuer_accepted(iss: &[String], opened: &Opened) -> bool {
    match iss {
        [] => !opened.announces_issuer,
        [issuer] => issuer_origin(issuer).is_some_and(|issuer| {
            url::Url::parse(&opened.address).is_ok_and(|opened| opened.origin() == issuer)
        }),
        _ => false,
    }
}

/// The origin `issuer` names, `None` unless it is an origin and nothing else:
/// `http` or `https`, a host, and a port at most.
///
/// Checked before parsing, because the URL parser is there to make sense of
/// what people type: it drops blanks and line breaks, and reads `\` as `/`.
fn issuer_origin(issuer: &str) -> Option<url::Origin> {
    let (scheme, authority) = issuer.split_once("://")?;
    let web = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
    let more_than_an_authority = |c: char| {
        matches!(c, '/' | '\\' | '?' | '#' | '@' | '%') || c.is_whitespace() || c.is_control()
    };
    if !web
        || authority.is_empty()
        || authority.ends_with(':')
        || authority.contains(more_than_an_authority)
    {
        return None;
    }
    Some(url::Url::parse(issuer).ok()?.origin())
}

/// The refusal of a response whose issuer is not `address`: it names the
/// server that was expected, never the one received.
fn issuer_mismatch(address: &str) -> AppError {
    let host = probe::host_of(address);
    // A browser can go to `https` by itself (a setting, or a site it
    // remembers as `https` only), which no request made here would show.
    let https = url::Url::parse(address).is_ok_and(|url| url.scheme() == "https");
    let kind = if https {
        ShownKind::ServerIssuerMismatch
    } else {
        ShownKind::ServerIssuerMismatchHttp
    };
    AppError::shown(
        kind,
        format!("nothing confirms that the sign-in reply comes from {host}"),
    )
    .with_param("host", host)
}

/// Redeem the code. One attempt, by contract — see the module docs — and at
/// `server_url` alone: a redirect is not followed, since [`settle`] already
/// went where the server redirects, and the code goes nowhere else.
async fn exchange_code(
    server_url: &str,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> AppResult<AuthTokensResponse> {
    // Tested again here: `begin_login` asked before opening the browser, and
    // the person can spend minutes there.
    if offline::is_offline() {
        return Err(AppError::shown(
            ShownKind::OfflineServerSignIn,
            "offline mode is on; turn it off to sign in",
        ));
    }

    let http = reqwest::Client::builder()
        .timeout(EXCHANGE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| AppError::Other(format!("http client init: {err}")))?;

    let response = http
        .post(format!("{server_url}/api/v2/oauth/token"))
        // No device name here: it belongs to the grant, which the
        // consent screen already created from the `/authorize` query.
        // Repeating it at redemption would be a field the token request
        // does not define.
        .json(&serde_json::json!({
            "client_id": CLIENT_ID,
            "code": code,
            "code_verifier": verifier,
            "redirect_uri": redirect_uri,
        }))
        .send()
        .await
        .map_err(|err| AppError::Other(format!("could not reach the server: {}", describe_http_error(&err))))?;

    let status = response.status();
    if !status.is_success() {
        return Err(AppError::Other(format!(
            "the server refused the sign-in ({status})"
        )));
    }

    response.json::<AuthTokensResponse>().await.map_err(|err| {
        AppError::Other(format!(
            "unexpected sign-in reply: {}",
            describe_http_error(&err)
        ))
    })
}

/// Store the session, and decide what the previous one leaves behind.
///
/// Binding to a **different account** discards the projection and the
/// pending queue in the same transaction as the new binding. Both belong
/// to the account that produced them: a cursor is a position in that
/// account's journal, and a queued mutation names that account's
/// resources. Replaying either against a new account would apply one
/// user's edits to another's library.
///
/// Signing back into the **same** account keeps both, which is what
/// makes a re-authentication after an expired session cheap: the cursor
/// resumes and offline writes survive. That holds when the server's address
/// changed with it: `server_url` is the one to keep, `passed` those that led
/// there, and [`is_same_server`] tells whether the profile was bound to it.
/// Only what was kept in memory for the address left then goes.
pub(super) async fn persist_session(
    state: &AppState,
    server_url: &str,
    passed: &[String],
    tokens: AuthTokensResponse,
) -> AppResult<RemoteBinding> {
    let profile_id = state.require_profile_id().await?;
    let pool = state.require_profile_pool_for(Some(profile_id)).await?;
    let mut tx = pool.begin().await?;

    let previous = binding::read(&mut tx).await?;
    // An account is its id on its server: the same id on another server is
    // another account.
    let same_server = previous
        .as_ref()
        .is_some_and(|b| is_same_server(&b.server_url, passed, server_url));
    let same_account = same_server
        && matches!(
            previous.as_ref().map(|b| &b.identity),
            Some(RemoteIdentity::Waveflow { account_id, .. }) if account_id == &tokens.user.id
        );

    if !same_account {
        binding::clear_account_state(&mut tx).await?;
    }

    let binding = RemoteBinding {
        server_url: server_url.to_string(),
        identity: RemoteIdentity::Waveflow {
            account_id: tokens.user.id.clone(),
            device_id: tokens.device_id.clone(),
            cursor: if same_account {
                previous
                    .as_ref()
                    .and_then(|b| b.identity.cursor())
                    .unwrap_or(0)
            } else {
                0
            },
        },
        active_library_id: if same_account {
            previous.as_ref().and_then(|b| b.active_library_id.clone())
        } else {
            None
        },
        bootstrapped_at: if same_account {
            previous.as_ref().and_then(|b| b.bootstrapped_at)
        } else {
            None
        },
    };
    binding::write(&mut tx, &binding).await?;

    tokens::write(
        &mut tx,
        &TokenPair {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: tokens::deadline_from_expires_in(tokens.expires_in),
            username: Some(tokens.user.username),
        },
    )
    .await?;

    tx.commit().await?;
    let moved = previous.is_some_and(|b| !is_same_address(&b.server_url, server_url));
    if !same_account {
        account_left(state, profile_id).await;
    } else if moved {
        // The tickets name the address left, and a server out of reach was
        // out of reach there. The copies stay: they are the same account's.
        crate::remote::server_source::account_left(profile_id);
    }
    Ok(binding)
}

/// Whether the server the profile is bound to, at `bound`, is the one that was
/// just signed in to at `settled`, by way of the addresses `passed`.
///
/// It is when any of them is the bound one: what answers there now is what
/// redirected. The bound address in `https` instead of `http` ([`is_secured`])
/// counts as the bound one, since that is what typing `https` by hand gives.
/// The other way round is another server.
fn is_same_server(bound: &str, passed: &[String], settled: &str) -> bool {
    passed
        .iter()
        .map(String::as_str)
        .chain([settled])
        .any(|address| is_same_address(bound, address) || is_secured(bound, address))
}

/// Whether `address` is `bound` in `https` instead of `http`: the same host and
/// path, and the same port or each scheme's own.
///
/// Both, because a bound `http://nas:80` parses as `http://nas`: the server may
/// have kept its port (`https://nas:80`) or taken the usual one
/// (`https://nas`), and the address does not say which.
fn is_secured(bound: &str, address: &str) -> bool {
    let (Ok(bound), Ok(address)) = (url::Url::parse(bound), url::Url::parse(address)) else {
        return false;
    };
    let path = |url: &url::Url| url.path().trim_end_matches('/').to_owned();
    bound.scheme() == "http"
        && address.scheme() == "https"
        && bound.host() == address.host()
        && path(&bound) == path(&address)
        && (bound.port_or_known_default() == address.port_or_known_default()
            || (bound.port().is_none() && address.port().is_none()))
}

/// Whether two addresses are one, however each was written.
fn is_same_address(one: &str, other: &str) -> bool {
    match (address_parts(one), address_parts(other)) {
        (Some(one), Some(other)) => one == other,
        _ => one.trim_end_matches('/') == other.trim_end_matches('/'),
    }
}

/// What tells one server's address from another's: its origin, and the path
/// it is under.
fn address_parts(address: &str) -> Option<(url::Origin, String)> {
    let url = url::Url::parse(address).ok()?;
    Some((url.origin(), url.path().trim_end_matches('/').to_owned()))
}

/// The account the profile was bound to is gone (forgotten, or another
/// one signed in): its stream tickets go, so a locator already handed to the
/// decoder opens the library file, and so do the bytes its server streamed,
/// which nothing ties to the server that sent them.
async fn account_left(state: &AppState, profile_id: i64) {
    crate::remote::server_source::account_left(profile_id);
    let dir = state.paths.profile_remote_stream_dir(profile_id);
    match tokio::task::spawn_blocking(move || crate::audio::stream_cache::clear(&dir)).await {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => tracing::warn!(%err, "stream cache of the account left not cleared"),
        Err(err) => tracing::warn!(%err, "stream cache of the account left not cleared"),
    }
}

/// Sign out without forgetting the server.
///
/// Drops the credentials and nothing else. The binding survives, so the
/// projection stays readable and a later sign-in to the same account
/// resumes from its cursor instead of re-downloading everything. Use
/// [`forget_server`] for the destructive version.
pub async fn sign_out(state: &AppState) -> AppResult<()> {
    let profile_id = state.require_profile_id().await?;
    let pool = state.require_profile_pool_for(Some(profile_id)).await?;
    let mut conn = pool.acquire().await?;
    tokens::clear(&mut conn).await?;
    // No ticket serves once signed out, nor does a fetch carry on. The
    // copies stay: the binding does, and they are the same account's when
    // it signs back in.
    crate::remote::server_source::account_left(profile_id);
    Ok(())
}

/// Forget the server entirely: credentials, binding, projection and any
/// write that never made it out. One transaction — a half-forgotten
/// server is worse than either state.
///
/// `shown` is the [`binding::binding_identity`] the caller means to drop. A
/// sign-in can finish while the user looks at the previous server, and the
/// writes of the new one that never left would go with it: refused, with
/// nothing dropped, unless the binding is still that one.
pub async fn forget_server(state: &AppState, shown: &str) -> AppResult<()> {
    let profile_id = state.require_profile_id().await?;
    let pool = state.require_profile_pool_for(Some(profile_id)).await?;
    let mut tx = pool.begin().await?;
    if binding::binding_identity(&mut tx).await?.as_deref() != Some(shown) {
        return Err(AppError::shown(
            ShownKind::RemoteAccountChanged,
            "another server account signed in: nothing was forgotten",
        ));
    }
    tokens::clear(&mut tx).await?;
    binding::clear_account_state(&mut tx).await?;
    binding::clear(&mut tx).await?;
    tx.commit().await?;
    account_left(state, profile_id).await;
    Ok(())
}

#[cfg(test)]
mod tests;
