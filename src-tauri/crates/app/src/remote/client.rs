//! HTTP surface for the native `/api/v2` server.
//!
//! Four jobs, none of which the caller should have to think about:
//!
//! 1. **Bearer on every request**, base URL prepended once.
//! 2. **Idempotency headers on mutations** — `X-WaveFlow-Operation-Id`
//!    and `X-WaveFlow-Device-Id`, which is what lets the outbound queue
//!    re-issue a call after a lost response without duplicating the
//!    effect. Only the `/api/v2` routes read them, which is the direct
//!    reason RFC-005 §Decision 2 forbids routing our own traffic through
//!    the compatibility façade.
//! 3. **Refresh once on a 401**, single-flighted process-wide.
//! 4. **Classify failures** as permanent or transient, so the queue
//!    knows whether retrying can ever help.
//!
//! ## Why refresh has to be single-flighted
//!
//! Refresh tokens rotate: spending one mints a new pair and kills the
//! old. Two tasks that 401 at the same moment and both refresh do not
//! merely duplicate work — the second presents a token the first has
//! already spent, gets a 401 back, and concludes the profile is signed
//! out while the server holds a perfectly valid session.
//!
//! The gate is process-wide rather than per-client because two clients
//! built from the same profile share the credential row. After taking
//! the gate, [`refresh`] **re-reads** the stored pair: if it changed
//! while we queued, somebody else already refreshed and we adopt their
//! result instead of spending our now-stale token. Without that second
//! read the gate would only serialize the damage, not prevent it.

use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::Mutex;
use waveflow_core::error::{describe_http_error, one_line};

use crate::{
    error::{AppError, AppResult},
    offline,
    remote::{
        binding::{self, RemoteBinding, RemoteIdentity},
        tokens::{self, TokenPair},
    },
    state::AppState,
};

/// Header the server reads to recognize a replayed mutation.
const OPERATION_ID_HEADER: &str = "X-WaveFlow-Operation-Id";
/// Header identifying the device a mutation originated from. The server
/// rejects a device owned by another account.
const DEVICE_ID_HEADER: &str = "X-WaveFlow-Device-Id";

/// Refresh this long before the access token actually lapses. A token
/// with two seconds left passes a naive validity test and then 401s
/// mid-flight; one spare round-trip is cheaper than that retry.
const REFRESH_MARGIN_MS: i64 = 30_000;

/// Matches the server's own request timeout, so a client-side abort
/// does not race a response that was about to arrive.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Process-wide refresh gate. See the module docs.
fn refresh_gate() -> &'static Mutex<()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(()))
}

/// Why a request failed, reduced to the only distinction the caller
/// actually acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// Retrying cannot change the outcome. The caller stops and
    /// surfaces the problem.
    ///
    /// Covers both a malformed payload (`422 validation_error`) and an
    /// idempotency conflict (`409 conflict`). The server separates the
    /// two on purpose — the fixes differ, one is "correct the request"
    /// and the other "mint a new operation id" — but neither is helped
    /// by sending the same bytes again.
    Permanent,
    /// The condition may clear on its own — congestion, a restart, a
    /// flaky link. Worth retrying with backoff.
    Transient,
    /// Credentials were refused. Handled internally by one refresh; if
    /// it reaches the caller, the profile is genuinely signed out.
    Unauthorized,
}

/// Error code for a cursor that precedes the oldest retained event.
///
/// Shares its `409` with [`CODE_CONFLICT`], and the two demand **opposite**
/// reactions — which is precisely why the code, not the status, is what
/// gets tested. See [`RemoteFailure::is_cursor_expired`].
pub const CODE_CURSOR_EXPIRED: &str = "cursor_expired";

/// Error code for a request that collides with existing state — an
/// operation id replayed with a different payload, most of all.
///
/// Kept as the documented counterpart to [`CODE_CURSOR_EXPIRED`] — the two
/// share `409` and demand opposite reactions — and exercised by the tests
/// that pin that distinction, though the drain classifies a conflict as
/// permanent by status alone rather than reading this.
#[allow(dead_code)]
pub const CODE_CONFLICT: &str = "conflict";

/// Classify an HTTP status.
///
/// `408` and `429` sit with the 5xx range rather than with the other
/// 4xx: they describe a moment, not a malformed request.
///
/// `409` is permanent **as a status**, which is right for a conflict:
/// replaying it can never succeed. It is not the whole story for a read,
/// where the same status may carry `cursor_expired` and mean "recover" —
/// so callers branch on the code rather than on this alone.
pub fn classify_status(status: u16) -> Option<FailureKind> {
    match status {
        200..=299 => None,
        401 => Some(FailureKind::Unauthorized),
        408 | 429 => Some(FailureKind::Transient),
        500..=599 => Some(FailureKind::Transient),
        _ => Some(FailureKind::Permanent),
    }
}

/// A failed call, with enough context to be actionable in a log or a
/// diagnostics panel. What the server said in it is on one line ([`one_line`]).
#[derive(Debug, Clone)]
pub struct RemoteFailure {
    pub kind: FailureKind,
    pub status: Option<u16>,
    /// The server's machine-readable code, kept **structured** rather
    /// than folded into the message.
    ///
    /// It has to be: `409` covers both `conflict` and `cursor_expired`,
    /// and reacting to one as the other is destructive in both
    /// directions — treating an expired cursor as a conflict abandons a
    /// write that would have succeeded, and treating a conflict as an
    /// expired cursor throws away a perfectly healthy projection.
    pub code: Option<String>,
    pub message: String,
}

impl std::fmt::Display for RemoteFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.status, &self.code) {
            (Some(status), Some(code)) => write!(f, "{status} {code}: {}", self.message),
            (Some(status), None) => write!(f, "{status}: {}", self.message),
            (None, _) => write!(f, "{}", self.message),
        }
    }
}

impl RemoteFailure {
    /// Transient: offline is a state the user toggles back, not a reason to
    /// give up on a queued write.
    fn offline() -> Self {
        Self {
            kind: FailureKind::Transient,
            status: None,
            code: None,
            message: "offline mode is on".into(),
        }
    }

    /// Transient: a refresh went through, but the profile could not be read
    /// back to replay under it. The account is fine; a later pass reads it.
    fn unverified() -> Self {
        Self {
            kind: FailureKind::Transient,
            status: None,
            code: None,
            message: "the refreshed session could not be read back".into(),
        }
    }

    fn transport(error: reqwest::Error) -> Self {
        Self {
            // A transport error is a statement about the link, never
            // about the request's validity — always worth retrying.
            kind: FailureKind::Transient,
            status: None,
            code: None,
            message: describe_http_error(&error),
        }
    }

    /// The journal no longer reaches back this far: discard the
    /// projection and take a fresh snapshot.
    pub fn is_cursor_expired(&self) -> bool {
        self.code.as_deref() == Some(CODE_CURSOR_EXPIRED)
    }

    /// The request collides with existing state. Permanent, and the fix
    /// is a new operation id — never a retry of this one.
    ///
    /// The symmetric counterpart to [`Self::is_cursor_expired`], and the one
    /// the library change feed answers with: that endpoint maps its refusal
    /// through `ServiceError::Conflict`, so a reader watching for
    /// `cursor_expired` there would never match and would retry a permanent
    /// refusal forever.
    pub fn is_conflict(&self) -> bool {
        self.code.as_deref() == Some(CODE_CONFLICT)
    }
}

/// The server's error body. Both fields are always present.
#[derive(Debug, Deserialize)]
struct ErrorBody {
    code: String,
    message: String,
    /// A feed the server would not subscribe to says why, as a word from a fixed
    /// list. It is the part worth keeping: the message is one fixed sentence.
    #[serde(default)]
    reason: Option<String>,
}

/// Shape returned by `/auth/login`, `/auth/refresh` and `/oauth/token`.
#[derive(Debug, Deserialize)]
pub struct AuthTokensResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub device_id: String,
    pub user: AuthUserResponse,
}

#[derive(Debug, Deserialize)]
pub struct AuthUserResponse {
    pub id: String,
    pub username: String,
}

/// What a client needs to refresh its own token and replay a request
/// once when the server answers `401`. Held only by a client built from a
/// live [`AppState`] (via [`RemoteClient::try_build`]); a
/// [`RemoteClient::from_parts`] client — the test constructor — has none
/// and simply surfaces the `401`.
struct RefreshCtx<'a> {
    state: &'a AppState,
    profile_id: i64,
    binding: RemoteBinding,
    pair: TokenPair,
}

/// A client bound to one profile's server and credentials.
///
/// Built per operation rather than held long-term: the credential it
/// carries is a snapshot, and a client kept across a refresh would go on
/// presenting a token that has been rotated away.
pub struct RemoteClient<'a> {
    base_url: String,
    /// The account of the binding the rest of this client was built from, read
    /// with it, so what names a server and an account is one snapshot.
    account_id: Option<String>,
    /// The device and the binding identity the client stamps and vouches
    /// for. In a cell, like the token, because a refresh can correct the
    /// device in the binding: the client takes the binding as it stands
    /// after it, the same account's, rather than go on as another.
    stamp: RwLock<Stamp>,
    /// Shared so a `401` refresh can publish the rotated token in place:
    /// a client is reused across a whole drain batch, and without this
    /// every entry after a mid-batch rotation would 401 once on the stale
    /// token before the gate re-read recovered it.
    access_token: Arc<RwLock<String>>,
    http: reqwest::Client,
    /// Present when built from a live profile: lets [`Self::send`] refresh
    /// and replay a single `401` in-band. Absent for the test constructor.
    refresh_ctx: Option<RefreshCtx<'a>>,
}

impl<'a> RemoteClient<'a> {
    /// Build against the active profile's binding and tokens, or
    /// `Ok(None)` when the profile is not bound to a native server.
    ///
    /// Returns `None` — not an error — for an unbound profile, a
    /// signed-out one, or a Subsonic binding: local-only is the normal
    /// case, and a server without a journal has no business here.
    pub async fn try_build(state: &'a AppState) -> AppResult<Option<Self>> {
        // Capture the profile up front and pin every later acquisition to
        // it. A switch landing mid-way must fail this call rather than
        // read one profile's binding and write another profile's tokens.
        let profile_id = state.require_profile_id().await?;
        Self::try_build_for(state, profile_id).await
    }

    /// Like [`Self::try_build`], but pinned to a profile id the caller
    /// captured earlier. Lets the caller bind the client and its own pool
    /// acquisition to the *same* profile across an operation, so a switch
    /// landing mid-way fails cleanly instead of reading one profile's
    /// tokens and writing another's data.
    pub async fn try_build_for(state: &'a AppState, profile_id: i64) -> AppResult<Option<Self>> {
        let (binding, identity, pair) = {
            let pool = state.require_profile_pool_for(Some(profile_id)).await?;
            let mut conn = pool.acquire().await?;
            // One read transaction, never written in: a sign-in to another
            // account commits the binding and the tokens together, and three
            // reads outside one could take the binding from before it and
            // the tokens from after.
            let mut read = sqlx::Connection::begin(&mut *conn).await?;

            let Some(binding) = binding::read(&mut read).await? else {
                return Ok(None);
            };
            if !matches!(binding.identity, RemoteIdentity::Waveflow { .. }) {
                return Ok(None);
            }
            let identity = binding::binding_identity(&mut read).await?;
            let Some(pair) = tokens::read(&mut read).await? else {
                return Ok(None);
            };
            read.rollback().await?;
            (binding, identity, pair)
            // The lease ends here, before any network call: holding it
            // across a 30-second request would stall a profile switch for
            // the whole duration.
        };

        // Pre-emptive refresh: cheaper than discovering the lapse
        // mid-request and unwinding.
        let (binding, identity, pair) =
            if pair.needs_refresh(chrono::Utc::now().timestamp_millis(), REFRESH_MARGIN_MS) {
                refresh(state, profile_id, &binding, &pair).await?;
                match read_after_refresh(state, profile_id, &binding).await {
                    AfterRefresh::Bound(binding, identity, pair) => (binding, identity, pair),
                    // Signed out since: like a profile that was signed out.
                    AfterRefresh::SignedOut => return Ok(None),
                    AfterRefresh::AccountChanged => return Err(account_changed()),
                    AfterRefresh::Unreadable(error) => return Err(error),
                }
            } else {
                (binding, identity, pair)
            };

        let mut client = Self::from_parts(&binding, &pair)?;
        client.stamp_mut().binding_identity = identity;
        client.refresh_ctx = Some(RefreshCtx {
            state,
            profile_id,
            binding,
            pair,
        });
        Ok(Some(client))
    }

    pub(super) fn from_parts(binding: &RemoteBinding, pair: &TokenPair) -> AppResult<Self> {
        Ok(Self {
            base_url: binding.server_url.trim_end_matches('/').to_string(),
            account_id: match &binding.identity {
                RemoteIdentity::Waveflow { account_id, .. } => Some(account_id.clone()),
                RemoteIdentity::Subsonic { .. } => None,
            },
            stamp: RwLock::new(Stamp {
                device_id: binding.identity.device_id().map(str::to_owned),
                binding_identity: None,
            }),
            access_token: Arc::new(RwLock::new(pair.access_token.clone())),
            http: reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .build()
                .map_err(|err| AppError::Other(format!("http client init: {err}")))?,
            refresh_ctx: None,
        })
    }

    /// The current access token, cloned out of the shared cell. Read fresh
    /// on every request so a `401` refresh (which writes the rotated token
    /// back into the cell) is picked up by later calls on the same client.
    fn token(&self) -> String {
        self.access_token
            .read()
            .expect("access token lock poisoned")
            .clone()
    }

    /// A read request. No idempotency headers — a GET has nothing to
    /// replay.
    pub fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::GET, path)
    }

    /// A plain authenticated request, with no idempotency headers.
    ///
    /// For the endpoints that are not journalled mutations — the
    /// acknowledgement above all. Stamping those with an operation
    /// identifier would advertise a replay guarantee the server does not
    /// implement for them.
    pub fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, self.url(path))
            .bearer_auth(self.token())
    }

    /// A mutation, stamped so the server can recognize a replay.
    ///
    /// `operation_id` must be the identifier stored alongside the queued
    /// entry and must never change for a given logical mutation: the
    /// server fingerprints the action, target and normalized payload,
    /// and answers a same-id-different-fingerprint call with a conflict
    /// rather than a replay.
    pub fn mutate(
        &self,
        method: reqwest::Method,
        path: &str,
        operation_id: &str,
    ) -> reqwest::RequestBuilder {
        let mut builder = self
            .http
            .request(method, self.url(path))
            .bearer_auth(self.token())
            .header(OPERATION_ID_HEADER, operation_id);
        if let Some(device_id) = self.device_id() {
            builder = builder.header(DEVICE_ID_HEADER, device_id);
        }
        builder
    }

    fn url(&self, path: &str) -> String {
        if path.starts_with('/') {
            format!("{}{}", self.base_url, path)
        } else {
            format!("{}/{}", self.base_url, path)
        }
    }

    /// This device's identifier, when the binding carries one.
    ///
    /// Read by the change feed for two things: acknowledging a position, which
    /// the server records per device, and recognising this device's own writes
    /// coming back so they are not applied twice.
    pub fn device_id(&self) -> Option<String> {
        self.stamp().device_id.clone()
    }

    fn stamp(&self) -> std::sync::RwLockReadGuard<'_, Stamp> {
        self.stamp.read().expect("client stamp lock poisoned")
    }

    fn stamp_mut(&self) -> std::sync::RwLockWriteGuard<'_, Stamp> {
        self.stamp.write().expect("client stamp lock poisoned")
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The account this client speaks for, when the binding names one.
    pub fn account_id(&self) -> Option<&str> {
        self.account_id.as_deref()
    }

    /// [`binding::binding_identity`] as it stood when the client was built,
    /// or after a refresh of its own corrected the device.
    pub fn binding_identity(&self) -> Option<String> {
        self.stamp().binding_identity.clone()
    }

    /// Whether the profile is still bound as it was when the client was
    /// built. A caller that writes what the client sent or fetched reads it
    /// in the transaction that writes, so under the write lock: once another
    /// account has signed in, what it holds is the old account's and the
    /// tables are the new one's. Never true for the test constructor.
    pub async fn still_bound(&self, conn: &mut sqlx::SqliteConnection) -> AppResult<bool> {
        let Some(held) = self.binding_identity() else {
            return Ok(false);
        };
        Ok(binding::binding_identity(conn).await?.as_deref() == Some(held.as_str()))
    }

    /// Whether the profile is still bound to the account the client was built
    /// for, under whatever device: a refresh made by another client can have
    /// corrected it. For writing down what became of something the server has
    /// already answered, in the transaction that writes; never for sending,
    /// which asks [`Self::still_bound`].
    pub async fn same_account(&self, conn: &mut sqlx::SqliteConnection) -> AppResult<bool> {
        let (Some(held), Some(bound)) = (
            self.binding_identity(),
            binding::binding_identity(conn).await?,
        ) else {
            return Ok(false);
        };
        Ok(binding::same_account(&held, &bound))
    }

    /// The current access token, cloned out of the shared cell. Owned
    /// rather than borrowed so a caller (the socket upgrade) isn't tied to
    /// the lock guard's lifetime.
    pub fn access_token(&self) -> String {
        self.token()
    }

    /// Send a request and decode its JSON body.
    ///
    /// Refuses to leave the machine while the process is in offline
    /// mode, and reports that as transient — offline is a state the user
    /// toggles back, not a reason to give up on a queued write.
    pub async fn send_json<T: serde::de::DeserializeOwned>(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Result<T, RemoteFailure> {
        let body = self.send_bytes(builder).await?;
        serde_json::from_slice(&body).map_err(|err| RemoteFailure {
            // A body we cannot parse is not a link problem: the server
            // answered, and its answer is not what the contract
            // promises. Retrying re-fetches the same bytes.
            kind: FailureKind::Permanent,
            status: None,
            code: None,
            message: one_line(&format!("malformed response body: {err}")),
        })
    }

    /// Send a request and read its whole answer. A link that breaks part-way
    /// through the answer is a broken link: taken for a refusal, it would give
    /// up for good on a change the server has just made.
    pub async fn send_bytes(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Result<Vec<u8>, RemoteFailure> {
        let response = self.send(builder).await?;
        let body = response.bytes().await.map_err(RemoteFailure::transport)?;
        Ok(body.to_vec())
    }

    /// Send a request, discarding a successful body. For the `204`
    /// mutations.
    pub async fn send_ok(&self, builder: reqwest::RequestBuilder) -> Result<(), RemoteFailure> {
        self.send(builder).await.map(|_| ())
    }

    async fn send(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, RemoteFailure> {
        if offline::is_offline() {
            return Err(RemoteFailure::offline());
        }

        let request = builder.build().map_err(RemoteFailure::transport)?;
        // Keep a clone to replay after a refresh if the token is refused.
        // `try_clone` returns `None` only for a streaming body, which none
        // of our requests use.
        let replay = request.try_clone();
        let response = self
            .http
            .execute(request)
            .await
            .map_err(RemoteFailure::transport)?;

        if response.status().as_u16() != 401 {
            return Self::interpret(response).await;
        }

        // A 401 means the access token was refused. `try_build`'s
        // pre-emptive refresh covers the common lapse; this handles the
        // narrow race where the token expired (or was rotated) between that
        // check and the server reading it. Refresh once — single-flighted
        // process-wide — and replay with the fresh token. What stops us (no
        // refresh context, an uncloneable request, a refresh refused) falls
        // through to surfacing the original 401 as `Unauthorized`, and the
        // queue retries later. A refresh that got no verdict is not one of
        // them: the account may be fine, so it is transient.
        //
        // The refusal is read now, body included: whatever stops the replay
        // below hands it back as it came.
        let refused = match Self::interpret(response).await {
            Err(refused) => refused,
            Ok(response) => return Ok(response),
        };
        let (Some(ctx), Some(mut replay)) = (self.refresh_ctx.as_ref(), replay) else {
            return Err(refused);
        };
        let fresh = match refresh(ctx.state, ctx.profile_id, &ctx.binding, &ctx.pair).await {
            Ok(_) => after_refresh(
                read_after_refresh(ctx.state, ctx.profile_id, &ctx.binding).await,
                &refused,
            )?,
            Err(err) if offline::is_offline() || says_nothing_of_the_account(&err) => {
                return Err(RemoteFailure {
                    kind: FailureKind::Transient,
                    status: None,
                    code: None,
                    message: "the token could not be refreshed".into(),
                });
            }
            Err(_) => return Err(refused),
        };
        let (binding, identity, fresh) = fresh;
        // Publish the rotated token so later requests on this same client
        // (a drain reuses one across the batch) don't 401 on the stale one,
        // and the device and identity of the binding the refresh may have
        // corrected: what this client sends and writes from here vouches for
        // the binding as it is, the same account's.
        if let Ok(mut guard) = self.access_token.write() {
            guard.clone_from(&fresh.access_token);
        }
        let device_id = binding.identity.device_id().map(str::to_owned);
        *self.stamp_mut() = Stamp {
            device_id: device_id.clone(),
            binding_identity: identity,
        };
        // A mutation is the queued entry its operation identifier names
        // (only the drain stamps one, from the row), and it goes again only
        // while that entry is still queued: forgetting the server while the
        // refresh was out empties the queue, and a same-account sign-in
        // after it is one this client has just adopted. The refused token
        // then stands, and the drain stops on it.
        if let Some(operation) = replay.headers().get(OPERATION_ID_HEADER) {
            let operation = operation.to_str().unwrap_or_default().to_owned();
            match operation_still_queued(ctx.state, ctx.profile_id, &operation).await {
                Ok(true) => {}
                Ok(false) => return Err(refused),
                Err(_) => return Err(RemoteFailure::unverified()),
            }
        }
        // The first request left before this could be tested again, and a
        // refresh that adopted a stored pair asked the network nothing.
        if offline::is_offline() {
            return Err(RemoteFailure::offline());
        }
        let Ok(bearer) =
            reqwest::header::HeaderValue::from_str(&format!("Bearer {}", fresh.access_token))
        else {
            return Err(refused);
        };
        replay
            .headers_mut()
            .insert(reqwest::header::AUTHORIZATION, bearer);
        // A mutation goes again under the device the binding now names.
        if replay.headers().contains_key(DEVICE_ID_HEADER) {
            if let Some(device) = device_id
                .as_deref()
                .and_then(|device| reqwest::header::HeaderValue::from_str(device).ok())
            {
                replay.headers_mut().insert(DEVICE_ID_HEADER, device);
            }
        }
        let retried = self
            .http
            .execute(replay)
            .await
            .map_err(RemoteFailure::transport)?;
        Self::interpret(retried).await
    }

    /// Turn a completed response into `Ok(response)` or a classified
    /// [`RemoteFailure`], reading the structured error body while it is
    /// still available. The code is kept as a field, not formatted away:
    /// callers branch on it, and a substring match on a message would be a
    /// fragile way to make a destructive decision.
    async fn interpret(response: reqwest::Response) -> Result<reqwest::Response, RemoteFailure> {
        let status = response.status().as_u16();
        match classify_status(status) {
            None => Ok(response),
            Some(kind) => {
                let (code, message) = match response.json::<ErrorBody>().await {
                    Ok(body) => (
                        Some(one_line(&body.code)),
                        one_line(&body.reason.unwrap_or(body.message)),
                    ),
                    Err(_) => (None, "no error body".to_string()),
                };
                Err(RemoteFailure {
                    kind,
                    status: Some(status),
                    code,
                    message,
                })
            }
        }
    }
}

/// Whether a failed refresh leaves the question of the account open: no answer, one
/// nobody can read, or one from a server that is not well. Only its 401 says the session
/// is over.
fn says_nothing_of_the_account(err: &AppError) -> bool {
    match err {
        AppError::RemoteRefreshUnanswered(_) => true,
        AppError::RemoteRefreshRejected(status) => *status != 401,
        _ => false,
    }
}

/// What the `401` that started a refresh becomes once the profile has been
/// read back after it: the binding and pair to replay under while it is still
/// the same account's; `refused`, the `401` as it came, once signed out or
/// another account signed in; transient, with nothing replayed, when the
/// profile could not be read, since the refresh went through and says the
/// account is fine.
fn after_refresh(
    read: AfterRefresh,
    refused: &RemoteFailure,
) -> Result<(RemoteBinding, Option<String>, TokenPair), RemoteFailure> {
    match read {
        AfterRefresh::Bound(binding, identity, pair) => Ok((binding, identity, pair)),
        AfterRefresh::SignedOut | AfterRefresh::AccountChanged => Err(refused.clone()),
        AfterRefresh::Unreadable(_) => Err(RemoteFailure::unverified()),
    }
}

/// What a client stamps and vouches for: see [`RemoteClient`]'s `stamp`.
struct Stamp {
    device_id: Option<String>,
    /// [`binding::binding_identity`] of the binding the client was built
    /// from, read with it and its tokens. A pass sending what the profile
    /// queued checks the binding still says this before each request: the
    /// queue it reads after another account signed in is that account's.
    /// `None` for the test constructor, which reads no profile.
    binding_identity: Option<String>,
}

/// Whether the queued entry `operation` names is still in the profile's
/// queue.
async fn operation_still_queued(
    state: &AppState,
    profile_id: i64,
    operation: &str,
) -> AppResult<bool> {
    let pool = state.require_profile_pool_for(Some(profile_id)).await?;
    let mut conn = pool.acquire().await?;
    super::mutation::is_operation_queued(&mut conn, operation).await
}

/// What the profile says after a refresh, read by [`read_after_refresh`].
enum AfterRefresh {
    /// Still the account the refresh was for: its binding, the binding's
    /// identity and the tokens, from one read.
    Bound(RemoteBinding, Option<String>, TokenPair),
    /// The same account's binding, and no tokens: signed out since.
    SignedOut,
    /// The binding names another server or account, or none.
    AccountChanged,
    /// The profile could not be read; says nothing of the account.
    Unreadable(AppError),
}

/// The binding, its identity and the tokens as they stand after a refresh,
/// from one read: the pair the refresh returned may already be behind a
/// sign-in back into the same account (another device, another pair), and a
/// client must not pair one connection's token with the other's device.
async fn read_after_refresh(
    state: &AppState,
    profile_id: i64,
    known: &RemoteBinding,
) -> AfterRefresh {
    let read = async {
        let pool = state.require_profile_pool_for(Some(profile_id)).await?;
        let mut conn = pool.acquire().await?;
        let mut read = sqlx::Connection::begin(&mut *conn).await?;
        let stored = binding::read(&mut read).await?;
        if !same_account(stored.as_ref(), known) {
            return Ok(AfterRefresh::AccountChanged);
        }
        let identity = binding::binding_identity(&mut read).await?;
        let pair = tokens::read(&mut read).await?;
        read.rollback().await?;
        Ok::<_, AppError>(match stored.zip(pair) {
            Some((binding, pair)) => AfterRefresh::Bound(binding, identity, pair),
            None => AfterRefresh::SignedOut,
        })
    };
    read.await.unwrap_or_else(AfterRefresh::Unreadable)
}

/// Whether the binding stored now names the account `known` does: the same
/// server and the same account, whatever device either holds (a refresh and a
/// sign-in back into the same account both may change it).
fn same_account(stored: Option<&RemoteBinding>, known: &RemoteBinding) -> bool {
    stored.is_some_and(|stored| {
        stored.server_url.trim_end_matches('/') == known.server_url.trim_end_matches('/')
            && match (&stored.identity, &known.identity) {
                (
                    RemoteIdentity::Waveflow { account_id, .. },
                    RemoteIdentity::Waveflow {
                        account_id: known, ..
                    },
                ) => account_id == known,
                _ => false,
            }
    })
}

fn account_changed() -> AppError {
    AppError::shown(
        crate::error::ShownKind::RemoteAccountChanged,
        "another server account signed in during a token refresh",
    )
}

/// Exchange the stored refresh token for a fresh pair and persist it.
///
/// Single-flighted process-wide, with a re-read after taking the gate so
/// a task that queued behind another adopts its result rather than
/// spending a token that has already been rotated away.
///
/// In offline mode only that adoption can succeed. This is the one request of
/// a [`RemoteClient`] that does not go through [`RemoteClient::send`], and
/// [`RemoteClient::try_build_for`] makes it before the caller has asked for
/// anything, so testing offline mode here is what keeps a lapsed token from
/// going out with a client nobody meant to use yet.
pub async fn refresh(
    state: &AppState,
    profile_id: i64,
    binding: &RemoteBinding,
    known: &TokenPair,
) -> AppResult<TokenPair> {
    let _guard = refresh_gate().lock().await;

    {
        let pool = state.require_profile_pool_for(Some(profile_id)).await?;
        let mut conn = pool.acquire().await?;
        // The binding and the pair from one read: a sign-in to another
        // account commits both together.
        let mut read = sqlx::Connection::begin(&mut *conn).await?;

        // Another account signed in while we waited: the pair stored now is
        // its own, and a client built for the caller's account would send
        // that account's queue with it (a `401` replays the request on
        // whatever this returns).
        if !same_account(binding::read(&mut read).await?.as_ref(), binding) {
            return Err(account_changed());
        }

        // Somebody may have acted while we waited for the gate. If the
        // stored pair changed, another task already refreshed — adopt its
        // result rather than spend our now-stale token. If it is gone
        // entirely, a concurrent sign-out or forget cleared it, and
        // refreshing now would silently resurrect the credentials the user
        // just dropped — so stop and let the caller treat this as
        // signed-out.
        match tokens::read(&mut read).await? {
            Some(current) if current.refresh_token != known.refresh_token => {
                return Ok(current);
            }
            Some(_) => {}
            None => {
                return Err(AppError::Other(
                    "signed out while a token refresh was queued".into(),
                ));
            }
        }
        // Lease released before the request — see `try_build`.
    }

    // After the wait for the gate, which can outlast a toggle in Settings.
    if offline::is_offline() {
        return Err(AppError::Other("offline mode is on".into()));
    }

    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|err| AppError::Other(format!("http client init: {err}")))?;

    let url = format!(
        "{}/api/v2/auth/refresh",
        binding.server_url.trim_end_matches('/')
    );
    let response = http
        .post(url)
        .json(&serde_json::json!({ "refresh_token": known.refresh_token }))
        .send()
        .await
        .map_err(|err| AppError::RemoteRefreshUnanswered(describe_http_error(&err)))?;

    let status = response.status().as_u16();
    if classify_status(status).is_some() {
        return Err(AppError::RemoteRefreshRejected(status));
    }

    let fresh: AuthTokensResponse = response.json().await.map_err(|err| {
        AppError::RemoteRefreshUnanswered(format!(
            "malformed response: {}",
            describe_http_error(&err)
        ))
    })?;

    let pair = TokenPair {
        access_token: fresh.access_token,
        refresh_token: fresh.refresh_token,
        expires_at: tokens::deadline_from_expires_in(fresh.expires_in),
        username: Some(fresh.user.username),
    };

    // The server has now rotated: the token we presented is dead, and the
    // replacement exists only in this function. If the profile switched
    // while the request was in flight we cannot persist it — its `data.db`
    // is closed — and the pair is lost, leaving that profile to sign in
    // again. Losing it is the right side of the trade: the alternative is
    // writing one account's credentials into another profile's database.
    let pool = state
        .require_profile_pool_for(Some(profile_id))
        .await
        .inspect_err(|_| {
            tracing::warn!(
                profile_id,
                "profile switched during a token refresh; the rotated pair \
                 could not be stored and that profile will need to sign in again"
            );
        })?;

    // The rotated pair and any device-id correction commit together. A
    // half-write — new tokens stored but the re-issued device left behind —
    // would let every subsequent mutation stamp the wrong device and 401,
    // so the two writes share one transaction.
    let mut tx = pool.begin().await?;
    // Read under the write lock: another account that signed in while the
    // request was out keeps its own pair, and this one, the caller's
    // account's, is lost like a pair whose profile closed.
    if !same_account(binding::read(&mut tx).await?.as_ref(), binding) {
        tx.rollback().await?;
        return Err(account_changed());
    }
    // The same account signed in again meanwhile (another device, another
    // pair), or signed out: what is stored now is newer than the pair this
    // rotated, which is not written over it, nor written back after a
    // sign-out.
    match tokens::read(&mut tx).await? {
        Some(current) if current.refresh_token != known.refresh_token => {
            tx.rollback().await?;
            return Ok(current);
        }
        Some(_) => {}
        None => {
            tx.rollback().await?;
            return Err(AppError::Other(
                "signed out while a token refresh was out".into(),
            ));
        }
    }
    tokens::write(&mut tx, &pair).await?;

    // The server echoes the device back rather than minting a new one,
    // so this normally matches what we already hold. Adopting it anyway
    // costs nothing and keeps a re-issued device from silently
    // invalidating every subsequent mutation.
    if let RemoteIdentity::Waveflow {
        account_id, cursor, ..
    } = &binding.identity
    {
        if binding.identity.device_id() != Some(fresh.device_id.as_str()) {
            let updated = RemoteBinding {
                identity: RemoteIdentity::Waveflow {
                    account_id: account_id.clone(),
                    device_id: fresh.device_id,
                    cursor: *cursor,
                },
                ..binding.clone()
            };
            binding::write(&mut tx, &updated).await?;
        }
    }
    tx.commit().await?;

    Ok(pair)
}

/// An identifier the server handed us that cannot stand as one segment of
/// a request path: empty, or `.` / `..`, which the URL parser resolves away
/// whatever their encoding (`%2e` is a dot to it too).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPathSegment;

impl std::fmt::Display for InvalidPathSegment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server sent an identifier that cannot be used in a request path")
    }
}

impl From<InvalidPathSegment> for AppError {
    fn from(err: InvalidPathSegment) -> Self {
        AppError::Other(err.to_string())
    }
}

/// Permanent: the identifier will be just as unusable on every retry.
impl From<InvalidPathSegment> for RemoteFailure {
    fn from(err: InvalidPathSegment) -> Self {
        Self {
            kind: FailureKind::Permanent,
            status: None,
            code: None,
            message: err.to_string(),
        }
    }
}

/// `id` encoded as **one** segment of a REST path.
///
/// Every identifier the server supplies — a track, an album, a playlist, an
/// upload session — goes through here before it is formatted into a path.
/// Raw, an ID holding `/`, `?` or `#` would move the authenticated request to
/// another route of the same host, or into its query; a `..` would climb out
/// of the resource. Every byte outside RFC 3986's unreserved set is
/// percent-encoded, so the server's router decodes back exactly the ID it
/// sent; the dot segments cannot be encoded out of the parser's reach, so
/// they are refused.
pub fn segment(id: &str) -> Result<String, InvalidPathSegment> {
    if id.is_empty() || id == "." || id == ".." {
        return Err(InvalidPathSegment);
    }
    let mut out = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    Ok(out)
}

/// Whether a media URL the server minted is a path we may append to our own
/// base.
///
/// Every ticket route (audio, Canvas, clip) answers a **relative** path, and
/// the caller prepends the binding's `base_url`. An absolute or
/// protocol-relative answer would point the webview or the decoder at a host
/// the user never authenticated against, and a `<video>` element would load
/// it without a murmur, so it is refused rather than followed. One function
/// for every route, so a test of it is a test of the rule each one applies.
pub fn is_relative(path: &str) -> bool {
    path.starts_with('/') && !path.starts_with("//")
}

#[cfg(test)]
mod tests;
