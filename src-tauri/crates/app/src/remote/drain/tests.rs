use super::*;
use crate::remote::{
    auth,
    binding::{self, RemoteBinding, RemoteIdentity},
    client::{AuthTokensResponse, AuthUserResponse},
    tokens::{self, TokenPair},
};
use std::sync::{Arc, Mutex};

// A pass against a real profile database (the migrations, foreign keys on) and
// a server that writes down every request with the token it carried. Account A
// signs in first and queues; account B signs in on the same profile through the
// sign-in's own `persist_session`, which purges A's queue, then queues its own.

pub(crate) const PROFILE: i64 = 7;
const TOKEN_A: &str = "wfa_account_a";
const TOKEN_B: &str = "wfa_account_b";
const TOKEN_A_AGAIN: &str = "wfa_account_a_again";

/// What the server does with the first mutation it receives.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum First {
    /// Accepts it, like every other.
    Accept,
    /// Lets B sign in while it is in flight, queue a change, then accepts it.
    SwitchThenAccept,
    /// Lets B sign in while it is in flight, queue a change, then refuses its
    /// token (`401`), so the client tries to refresh.
    SwitchThenRefuse,
    /// A's token has lapsed: the refresh a client starts with lets B sign
    /// in while it is out, then answers A a rotated pair.
    SwitchDuringRefresh,
    /// The snapshot and the journal page answered to A once B has signed
    /// in while they were out: cursor 42, and a page ending at 9.
    SwitchDuringSync,
    /// A's token has lapsed, and the refresh answers A a rotated pair under
    /// another device of the same account, which it writes into the binding.
    NewDeviceOnRefresh,
    /// A's token is refused (`401`) wherever it goes; the refresh answers a
    /// rotated pair under another device of the same account, and the
    /// replay, with that pair, is accepted (a mutation, or a journal page
    /// ending at 9).
    NewDeviceOnRetry,
    /// A's token has lapsed, and A signs in again (another device, another
    /// pair) while the refresh is out, which then answers the first device a
    /// rotated pair.
    SignInBackDuringRefresh,
    /// Lets the server be forgotten while the first mutation is in flight,
    /// and A sign in again under the same device, then accepts it.
    ForgetThenSignInBack,
    /// A's token is refused (`401`); the refresh lets the server be
    /// forgotten and A sign in again under another device while it is out,
    /// then answers that device a rotated pair. A replay would be accepted.
    ForgetDuringRetry,
    /// The journal page answered to A once the server was forgotten and A
    /// signed in again under the same device while it was out: a page
    /// ending at 9.
    ForgetDuringSync,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Request {
    path: String,
    bearer: String,
}

struct Server {
    first: First,
    seen: Mutex<Vec<Request>>,
    /// The device header of each request in `seen`, in the same order.
    devices: Mutex<Vec<String>>,
    /// The profile and the server's address, set once the router has one.
    bench: Mutex<Option<(&'static AppState, String)>>,
}

async fn answer(
    axum::extract::State(server): axum::extract::State<Arc<Server>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let path = request.uri().path().to_owned();
    let bearer = request
        .headers()
        .get(reqwest::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .trim_start_matches("Bearer ")
        .to_owned();
    if path == "/api/v2/auth/refresh" && server.first == First::SignInBackDuringRefresh {
        let (state, url) = server.bench.lock().unwrap().clone().unwrap();
        sign_in(state, &url, "account-a", "device-a2", TOKEN_A_AGAIN).await;
        return axum::Json(serde_json::json!({
            "access_token": "wfa_account_a_rotated",
            "refresh_token": "wfr_account_a_rotated",
            "expires_in": 3600,
            "device_id": "device-a",
            "user": { "id": "account-a", "username": "alice" },
        }))
        .into_response();
    }
    if path == "/api/v2/auth/refresh" && server.first == First::ForgetDuringRetry {
        let (state, url) = server.bench.lock().unwrap().clone().unwrap();
        forget(state).await;
        sign_in(state, &url, "account-a", "device-a2", TOKEN_A_AGAIN).await;
        return axum::Json(serde_json::json!({
            "access_token": "wfa_account_a_rotated",
            "refresh_token": "wfr_account_a_rotated",
            "expires_in": 3600,
            "device_id": "device-a2",
            "user": { "id": "account-a", "username": "alice" },
        }))
        .into_response();
    }
    if path == "/api/v2/auth/refresh"
        && matches!(
            server.first,
            First::NewDeviceOnRefresh | First::NewDeviceOnRetry
        )
    {
        return axum::Json(serde_json::json!({
            "access_token": "wfa_account_a_rotated",
            "refresh_token": "wfr_account_a_rotated",
            "expires_in": 3600,
            "device_id": "device-a2",
            "user": { "id": "account-a", "username": "alice" },
        }))
        .into_response();
    }
    if path == "/api/v2/auth/refresh" {
        if server.first != First::SwitchDuringRefresh {
            // No new pair: what a client ends up sending after a `401` is
            // whatever it adopted from the profile.
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let (state, url) = server.bench.lock().unwrap().clone().unwrap();
        sign_in_as_b(state, &url).await;
        return axum::Json(serde_json::json!({
            "access_token": "wfa_account_a_rotated",
            "refresh_token": "wfr_account_a_rotated",
            "expires_in": 3600,
            "device_id": "device-a",
            "user": { "id": "account-a", "username": "alice" },
        }))
        .into_response();
    }
    if server.first == First::ForgetDuringSync && path == "/api/v2/sync/changes" {
        let (state, url) = server.bench.lock().unwrap().clone().unwrap();
        forget(state).await;
        sign_in(state, &url, "account-a", "device-a", TOKEN_A).await;
        return axum::Json(serde_json::json!({
            "changes": [],
            "has_more": false,
            "next_cursor": 9,
        }))
        .into_response();
    }
    if server.first == First::SwitchDuringSync {
        let body = match path.as_str() {
            "/api/v2/sync/snapshot" => Some(serde_json::json!({ "cursor": 42 })),
            "/api/v2/sync/changes" => Some(serde_json::json!({
                "changes": [],
                "has_more": false,
                "next_cursor": 9,
            })),
            _ => None,
        };
        if let Some(body) = body {
            let (state, url) = server.bench.lock().unwrap().clone().unwrap();
            sign_in_as_b(state, &url).await;
            return axum::Json(body).into_response();
        }
    }
    let device = request
        .headers()
        .get("x-waveflow-device-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let refused = matches!(
        server.first,
        First::NewDeviceOnRetry | First::ForgetDuringRetry
    ) && bearer == TOKEN_A;
    let first = {
        let mut seen = server.seen.lock().unwrap();
        seen.push(Request {
            path: path.clone(),
            bearer,
        });
        server.devices.lock().unwrap().push(device);
        seen.len() == 1
    };
    if refused {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if server.first == First::NewDeviceOnRetry && path == "/api/v2/sync/changes" {
        return axum::Json(serde_json::json!({
            "changes": [],
            "has_more": false,
            "next_cursor": 9,
        }))
        .into_response();
    }
    if first && server.first == First::ForgetThenSignInBack {
        let (state, url) = server.bench.lock().unwrap().clone().unwrap();
        forget(state).await;
        sign_in(state, &url, "account-a", "device-a", TOKEN_A).await;
    }
    if first
        && matches!(
            server.first,
            First::SwitchThenAccept | First::SwitchThenRefuse
        )
    {
        let (state, url) = server.bench.lock().unwrap().clone().unwrap();
        sign_in_as_b(state, &url).await;
        if server.first == First::SwitchThenRefuse {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

/// Account B signs in on the profile, through the sign-in's own write, and
/// hearts a track of its own.
async fn sign_in_as_b(state: &AppState, server_url: &str) {
    sign_in(state, server_url, "account-b", "device-b", TOKEN_B).await;
    let pool = state.require_profile_pool_for(Some(PROFILE)).await.unwrap();
    queue_favorite(&pool, "b-track").await;
}

/// A sign-in through the sign-in's own write: another account's purges the
/// queue, the same account's keeps it.
async fn sign_in(state: &AppState, server_url: &str, account: &str, device: &str, token: &str) {
    auth::persist_session(
        state,
        server_url,
        AuthTokensResponse {
            access_token: token.into(),
            refresh_token: format!("wfr_{token}"),
            expires_in: 3600,
            device_id: device.into(),
            user: AuthUserResponse {
                id: account.into(),
                username: account.into(),
            },
        },
    )
    .await
    .unwrap();
}

/// The binding as Settings shows it, to be handed back to forget it.
async fn shown_binding(state: &AppState) -> String {
    let pool = state.require_profile_pool().await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    binding::binding_identity(&mut conn).await.unwrap().unwrap()
}

async fn forget(state: &AppState) {
    let shown = shown_binding(state).await;
    auth::forget_server(state, &shown).await.unwrap();
}

async fn queue_favorite(pool: &sqlx::SqlitePool, track: &str) {
    let mut conn = pool.acquire().await.unwrap();
    mutation::enqueue(
        &mut conn,
        &Mutation::SetFavorite {
            entity_type: "track".into(),
            entity_id: track.into(),
            starred: true,
        },
    )
    .await
    .unwrap();
}

pub(crate) struct Bench {
    /// Never dropped: its plugin runtime holds a blocking HTTP client, which
    /// cannot be dropped from inside an async test, and the server signs B in
    /// through it.
    pub(crate) state: &'static AppState,
    pub(crate) pool: sqlx::SqlitePool,
    server: Arc<Server>,
    _dir: tempfile::TempDir,
}

impl Bench {
    /// A profile signed in to account A on a local server, with A's hearts
    /// for `tracks` queued.
    pub(crate) async fn new(first: First, tracks: &[&str]) -> Self {
        Self::with_router(first, tracks, None).await
    }

    /// The same profile, on a server that answers what `router` says instead
    /// of accepting everything with nothing in the reply.
    pub(crate) async fn on(router: axum::Router) -> Self {
        Self::with_router(First::Accept, &[], Some(router)).await
    }

    async fn with_router(first: First, tracks: &[&str], router: Option<axum::Router>) -> Self {
        use sqlx::sqlite::SqliteConnectOptions;
        use std::str::FromStr;

        let dir = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::from_str(&format!(
            "sqlite://{}",
            dir.path().join("profile.db").display()
        ))
        .unwrap()
        .create_if_missing(true)
        .foreign_keys(true);
        let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
        sqlx::migrate!("../../migrations/profile")
            .run(&pool)
            .await
            .unwrap();

        let server = Arc::new(Server {
            first,
            seen: Mutex::new(Vec::new()),
            devices: Mutex::new(Vec::new()),
            bench: Mutex::new(None),
        });
        let app_db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let state = AppState::for_test(dir.path().to_path_buf(), app_db).await;
        *state.profile.write().await =
            Some(crate::state::ActiveProfile::for_test(PROFILE, pool.clone()));
        let state: &'static AppState = Box::leak(Box::new(state));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_url = format!("http://{}", listener.local_addr().unwrap());
        *server.bench.lock().unwrap() = Some((state, server_url.clone()));
        let router = router.unwrap_or_else(|| {
            axum::Router::new()
                .fallback(answer)
                .with_state(Arc::clone(&server))
        });
        tokio::spawn(async move { axum::serve(listener, router).await });

        {
            let mut conn = pool.acquire().await.unwrap();
            binding::write(
                &mut conn,
                &RemoteBinding {
                    server_url,
                    identity: RemoteIdentity::Waveflow {
                        account_id: "account-a".into(),
                        device_id: "device-a".into(),
                        cursor: 0,
                    },
                    active_library_id: None,
                    bootstrapped_at: None,
                },
            )
            .await
            .unwrap();
            tokens::write(
                &mut conn,
                &TokenPair {
                    access_token: TOKEN_A.into(),
                    refresh_token: "wfr_account_a".into(),
                    // Long gone, so the client refreshes before anything.
                    expires_at: matches!(
                        first,
                        First::SwitchDuringRefresh
                            | First::NewDeviceOnRefresh
                            | First::SignInBackDuringRefresh
                    )
                    .then_some(1),
                    username: Some("alice".into()),
                },
            )
            .await
            .unwrap();
        }
        for track in tracks {
            queue_favorite(&pool, track).await;
        }

        Self {
            state,
            pool,
            server,
            _dir: dir,
        }
    }

    /// The client a pass builds: A's, while A is signed in.
    pub(crate) async fn client(&self) -> RemoteClient<'_> {
        RemoteClient::try_build_for(self.state, PROFILE)
            .await
            .unwrap()
            .expect("account A is signed in")
    }

    pub(crate) async fn sign_in_as_b(&self) {
        let url = self.server.bench.lock().unwrap().clone().unwrap().1;
        sign_in_as_b(self.state, &url).await;
    }

    fn seen(&self) -> Vec<Request> {
        self.server.seen.lock().unwrap().clone()
    }

    pub(crate) fn devices(&self) -> Vec<String> {
        self.server.devices.lock().unwrap().clone()
    }

    /// The hearts still queued, oldest first.
    async fn queued(&self) -> Vec<String> {
        let mut conn = self.pool.acquire().await.unwrap();
        mutation::pending(&mut conn, 100)
            .await
            .unwrap()
            .into_iter()
            .map(|entry| match entry.mutation {
                Mutation::SetFavorite { entity_id, .. } => entity_id,
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }
}

fn favorite(track: &str, bearer: &str) -> Request {
    Request {
        path: format!("/api/v2/favorites/track/{track}"),
        bearer: bearer.into(),
    }
}

#[tokio::test]
async fn a_pass_sends_its_accounts_queue_with_its_accounts_token() {
    let bench = Bench::new(First::Accept, &["a-one", "a-two"]).await;
    let client = bench.client().await;

    let report = pass(bench.state, PROFILE, &client).await.unwrap();

    assert_eq!(report.sent, 2);
    assert_eq!(
        bench.seen(),
        vec![favorite("a-one", TOKEN_A), favorite("a-two", TOKEN_A)]
    );
    assert!(bench.queued().await.is_empty());
}

/// The client is built, then the pass waits for `PASS` while B signs in and
/// queues: what the pass then reads is B's queue.
#[tokio::test]
async fn a_pass_built_for_one_account_sends_nothing_of_the_next() {
    let bench = Bench::new(First::Accept, &["a-one"]).await;
    let client = bench.client().await;
    bench.sign_in_as_b().await;

    let result = pass(bench.state, PROFILE, &client).await;

    assert!(
        bench.seen().is_empty(),
        "sent after the account changed: {:?} ({result:?})",
        bench.seen()
    );
    assert_eq!(bench.queued().await, vec!["b-track".to_owned()]);
}

/// B signs in while the pass's first send is in flight: the entries the pass
/// already read are A's, and the queue they came from is gone.
#[tokio::test]
async fn a_pass_stops_between_two_sends_when_the_account_changes() {
    let bench = Bench::new(First::SwitchThenAccept, &["a-one", "a-two", "a-three"]).await;
    let client = bench.client().await;

    let result = pass(bench.state, PROFILE, &client).await;

    assert_eq!(
        bench.seen(),
        vec![favorite("a-one", TOKEN_A)],
        "sent after the account changed ({result:?})"
    );
    assert_eq!(bench.queued().await, vec!["b-track".to_owned()]);
}

/// B signs in while the first send is in flight, and the server refuses A's
/// token: the refresh finds B's pair stored, and must not hand it to A's pass.
#[tokio::test]
async fn a_refused_token_is_not_replaced_by_the_next_accounts() {
    let bench = Bench::new(First::SwitchThenRefuse, &["a-one", "a-two"]).await;
    let client = bench.client().await;

    let result = pass(bench.state, PROFILE, &client).await;

    let seen = bench.seen();
    assert!(
        seen.iter().all(|request| request.bearer != TOKEN_B),
        "A's pass sent with B's token: {seen:?} ({result:?})"
    );
    assert_eq!(seen, vec![favorite("a-one", TOKEN_A)]);
    assert_eq!(bench.queued().await, vec!["b-track".to_owned()]);
}

/// A's lapsed token is refreshed while B signs in: the pair the server rotates
/// for A must not be written over B's, which B's client would then send.
#[tokio::test]
async fn a_refresh_answered_after_another_sign_in_keeps_the_new_accounts_pair() {
    let bench = Bench::new(First::SwitchDuringRefresh, &["a-one"]).await;

    let built = RemoteClient::try_build_for(bench.state, PROFILE).await;

    assert!(built.is_err(), "a client was built for A after B signed in");
    let mut conn = bench.pool.acquire().await.unwrap();
    let stored = tokens::read(&mut conn).await.unwrap().unwrap();
    assert_eq!(stored.access_token, TOKEN_B);
    drop(conn);
    assert!(bench.seen().is_empty());
    assert_eq!(bench.queued().await, vec!["b-track".to_owned()]);
}

/// The device a refresh corrects is the same account's: the pass built
/// after it sends, stamped with the new device.
#[tokio::test]
async fn a_device_corrected_by_a_refresh_is_not_another_account() {
    let bench = Bench::new(First::NewDeviceOnRefresh, &["a-one"]).await;
    let client = bench.client().await;

    let report = pass(bench.state, PROFILE, &client).await.unwrap();

    assert_eq!(client.device_id().as_deref(), Some("device-a2"));
    assert_eq!(report.sent, 1);
    assert_eq!(
        bench.seen(),
        vec![favorite("a-one", "wfa_account_a_rotated")]
    );
    assert!(bench.queued().await.is_empty());
}

/// A `401` whose refresh corrects the device: the replay is the same
/// account's and the server accepted it, so its entry leaves the queue —
/// left there, it would be sent again, twice for a creation.
#[tokio::test]
async fn a_reply_after_a_refresh_that_corrected_the_device_is_kept() {
    let bench = Bench::new(First::NewDeviceOnRetry, &["a-one", "a-two"]).await;
    let client = bench.client().await;

    let report = pass(bench.state, PROFILE, &client).await.unwrap();

    assert_eq!(report.sent, 2);
    assert_eq!(
        bench.seen(),
        vec![
            favorite("a-one", TOKEN_A),
            favorite("a-one", "wfa_account_a_rotated"),
            favorite("a-two", "wfa_account_a_rotated"),
        ]
    );
    assert_eq!(bench.devices(), vec!["device-a", "device-a2", "device-a2"]);
    assert!(bench.queued().await.is_empty());
}

/// A signs in again while its lapsed token is refreshed: the client pairs
/// the token and the device of one sign-in, the one stored last.
#[tokio::test]
async fn a_sign_in_back_during_a_refresh_builds_a_client_of_one_sign_in() {
    let bench = Bench::new(First::SignInBackDuringRefresh, &["a-one"]).await;
    let client = bench.client().await;

    let report = pass(bench.state, PROFILE, &client).await.unwrap();

    assert_eq!(report.sent, 1);
    assert_eq!(bench.seen(), vec![favorite("a-one", TOKEN_A_AGAIN)]);
    assert_eq!(bench.devices(), vec!["device-a2"]);
}

#[tokio::test]
async fn a_pass_sends_nothing_a_forgotten_server_emptied_from_the_queue() {
    let bench = Bench::new(First::ForgetThenSignInBack, &["a-one", "a-two"]).await;
    let client = bench.client().await;

    // The same account and device sign in again: the binding's identity is the
    // one the client was built from, over a queue the forgetting emptied.
    let error = pass(bench.state, PROFILE, &client).await.unwrap_err();

    assert!(matches!(
        error,
        AppError::Shown {
            kind: crate::error::ShownKind::RemoteAccountChanged,
            ..
        }
    ));
    assert_eq!(bench.seen(), vec![favorite("a-one", TOKEN_A)]);
    assert!(bench.queued().await.is_empty());
}

#[tokio::test]
async fn a_refresh_that_adopts_a_new_sign_in_does_not_revive_the_purged_queue() {
    let bench = Bench::new(First::ForgetDuringRetry, &["a-one", "a-two"]).await;
    let client = bench.client().await;

    let report = pass(bench.state, PROFILE, &client).await.unwrap();

    // The refused entry is not replayed under the new sign-in once the purge
    // has taken it, and nothing behind it goes out: the refused token stands.
    assert_eq!(report.sent, 0);
    assert!(report.stopped_early);
    assert_eq!(bench.seen(), vec![favorite("a-one", TOKEN_A)]);
    assert!(bench.queued().await.is_empty());
}

/// The page showed A when B's sign-in finished: what the user meant to forget
/// is not what is bound, and B's change has not left yet.
#[tokio::test]
async fn forgetting_a_server_replaced_since_drops_nothing_of_the_new_one() {
    let bench = Bench::new(First::Accept, &["a-one"]).await;
    let shown = shown_binding(bench.state).await;
    bench.sign_in_as_b().await;

    let error = auth::forget_server(bench.state, &shown).await.unwrap_err();

    assert!(matches!(
        error,
        AppError::Shown {
            kind: crate::error::ShownKind::RemoteAccountChanged,
            ..
        }
    ));
    assert_eq!(bench.queued().await, vec!["b-track".to_owned()]);
    let mut conn = bench.pool.acquire().await.unwrap();
    assert!(tokens::read(&mut conn).await.unwrap().is_some());
    drop(conn);

    forget(bench.state).await;
    assert!(bench.queued().await.is_empty());
    let mut conn = bench.pool.acquire().await.unwrap();
    assert!(binding::read(&mut conn).await.unwrap().is_none());
}

/// A server that creates playlists: every request it took, body included.
#[derive(Default)]
struct Playlists {
    seen: Mutex<Vec<(String, serde_json::Value, usize)>>,
    refuse_adds: bool,
}

/// What the server reads of a playlist request's body, at most.
const PLAYLIST_BODY_LIMIT: usize = 16 * 1024;

async fn playlists(
    axum::extract::State(server): axum::extract::State<Arc<Playlists>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let called = format!("{} {}", request.method(), request.uri().path());
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap();
    server.seen.lock().unwrap().push((
        called.clone(),
        serde_json::from_slice(&body).unwrap_or_default(),
        body.len(),
    ));
    if body.len() > PLAYLIST_BODY_LIMIT {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    if called == "POST /api/v2/playlists" {
        return axum::Json(serde_json::json!({ "id": "server-playlist" })).into_response();
    }
    if server.refuse_adds {
        return StatusCode::NOT_FOUND.into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn playlist_bench(refuse_adds: bool) -> (Bench, Arc<Playlists>) {
    let server = Arc::new(Playlists {
        refuse_adds,
        ..Default::default()
    });
    let router = axum::Router::new()
        .fallback(playlists)
        .with_state(Arc::clone(&server));
    (Bench::on(router).await, server)
}

async fn queue_playlist(bench: &Bench, tracks: &[String]) -> crate::remote::write::QueuedPlaylist {
    let mut tx = bench.pool.begin().await.unwrap();
    let queued = crate::remote::write::create_playlist_in_tx(&mut tx, "Mix", tracks)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    queued
}

async fn state_of(bench: &Bench, operations: &[String]) -> mutation::GroupState {
    let mut conn = bench.pool.acquire().await.unwrap();
    mutation::group_state(&mut conn, operations).await.unwrap()
}

/// A playlist too long for one request goes as a creation and appends, all in
/// the pass that reads them together. The appends were read under the
/// placeholder, and have to leave under the identifier the creation brought.
#[tokio::test]
async fn a_long_playlist_reaches_the_server_whole_in_one_pass() {
    let (bench, server) = playlist_bench(false).await;
    let tracks: Vec<String> = (0..980).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let queued = queue_playlist(&bench, &tracks).await;
    assert_eq!(
        state_of(&bench, &queued.operations).await,
        mutation::GroupState::Waiting
    );

    let report = pass(bench.state, PROFILE, &bench.client().await)
        .await
        .unwrap();

    assert_eq!((report.sent, report.failed), (4, 0));
    let seen = server.seen.lock().unwrap().clone();
    let called: Vec<&str> = seen.iter().map(|(called, ..)| called.as_str()).collect();
    assert_eq!(
        called,
        [
            "POST /api/v2/playlists",
            "PATCH /api/v2/playlists/server-playlist",
            "PATCH /api/v2/playlists/server-playlist",
            "PATCH /api/v2/playlists/server-playlist",
        ]
    );
    let received: Vec<String> = seen
        .iter()
        .flat_map(|(_, body, _)| {
            let ids = body.get("track_ids").or(body.get("add")).unwrap();
            serde_json::from_value::<Vec<String>>(ids.clone()).unwrap()
        })
        .collect();
    assert_eq!(received, tracks, "every track, in the playlist's order");
    assert_eq!(
        state_of(&bench, &queued.operations).await,
        mutation::GroupState::Sent
    );
    let shown: Vec<String> = sqlx::query_scalar(
        "SELECT track_remote_id FROM remote_playlist_track
          WHERE playlist_remote_id = 'server-playlist' ORDER BY position",
    )
    .fetch_all(&bench.pool)
    .await
    .unwrap();
    assert_eq!(shown, tracks);
}

/// The longest name the server takes, on top of a full request.
#[tokio::test]
async fn a_full_request_fits_what_the_server_reads() {
    let (bench, server) = playlist_bench(false).await;
    let tracks: Vec<String> = (0..300).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let mut tx = bench.pool.begin().await.unwrap();
    crate::remote::write::create_playlist_in_tx(&mut tx, &"\u{1F3B5}".repeat(200), &tracks)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    pass(bench.state, PROFILE, &bench.client().await)
        .await
        .unwrap();

    let seen = server.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].2 <= PLAYLIST_BODY_LIMIT, "{} bytes", seen[0].2);
}

/// A part the server refuses is not a playlist that arrived, nor one it
/// refused: creating it again would make a second one.
#[tokio::test]
async fn a_playlist_refused_in_part_reads_as_such() {
    let (bench, _server) = playlist_bench(true).await;
    let tracks: Vec<String> = (0..301).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let queued = queue_playlist(&bench, &tracks).await;

    let report = pass(bench.state, PROFILE, &bench.client().await)
        .await
        .unwrap();

    assert_eq!((report.sent, report.failed), (1, 1));
    assert_eq!(
        state_of(&bench, &queued.operations).await,
        mutation::GroupState::PartlyRefused
    );
}

#[tokio::test]
async fn a_playlist_the_server_refuses_to_create_reads_as_refused() {
    let refuse = axum::Router::new().fallback(|| async { axum::http::StatusCode::NOT_FOUND });
    let bench = Bench::on(refuse).await;
    let queued = queue_playlist(&bench, &["gone".to_owned()]).await;

    pass(bench.state, PROFILE, &bench.client().await)
        .await
        .unwrap();

    assert_eq!(
        state_of(&bench, &queued.operations).await,
        mutation::GroupState::Refused
    );
}
