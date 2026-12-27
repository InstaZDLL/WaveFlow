use super::*;
use crate::remote::{
    auth,
    binding::{self, RemoteBinding, RemoteIdentity},
    client::{AuthTokensResponse, AuthUserResponse},
    overtaken,
    tokens::{self, TokenPair},
};
use std::sync::{Arc, Mutex};

// A pass against a real profile database (the migrations, foreign keys on) and
// a server that writes down every request with the token it carried. Account A
// signs in first and queues; account B signs in on the same profile through the
// sign-in's own `persist_session`, which purges A's queue, then queues its own.

pub(crate) const PROFILE: i64 = 7;

async fn pass(
    state: &AppState,
    profile_id: i64,
    client: &RemoteClient<'_>,
) -> AppResult<DrainReport> {
    let mut report = DrainReport::default();
    run_pass(
        state,
        profile_id,
        client,
        &mut Reached::default(),
        &mut report,
    )
    .await?;
    Ok(report)
}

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

/// The state is never dropped, so its database would stay open for as long as
/// the test process runs, and there are enough benches for that to count
/// against the limit of open files.
impl Drop for Bench {
    fn drop(&mut self) {
        let pool = self.pool.clone();
        tauri::async_runtime::spawn(async move { pool.close().await });
    }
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

/// A server that keeps one playlist the way the real one does: it reads
/// [`PLAYLIST_BODY_LIMIT`] of a request, removes before it appends, checks the
/// track a removal or a move names, and answers a replayed operation without
/// doing it again.
#[derive(Default)]
struct Playlists {
    /// Every request it took, by method and path, with its size.
    seen: Mutex<Vec<(String, usize)>>,
    held: Mutex<Vec<String>>,
    /// The tracks whose file is gone: it holds them and names them in its
    /// journal, and neither shows them nor counts them in a position.
    hidden: Mutex<Vec<String>>,
    /// Its journal: the operation of each change made, and what it held then.
    told: Mutex<Vec<(String, Vec<String>)>>,
    /// This many reads of the playlist find another device at work: it adds
    /// `x` right after, and this profile hears of it before the answer.
    crossed: Mutex<Option<(sqlx::SqlitePool, usize)>>,
    /// While the next change is out, once: another device takes out the first
    /// track, and this profile takes a snapshot before the answer comes.
    snapshotted: Mutex<Option<&'static AppState>>,
    /// What goes wrong with the requests to come, in their order.
    hiccups: Mutex<std::collections::VecDeque<Option<Hiccup>>>,
    refuse_adds: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hiccup {
    /// Nothing is done.
    Down,
    /// All is done, and the answer never comes back.
    AnswerLost,
    /// All is done, and the answer does not say what the playlist holds.
    Terse,
    /// Nothing is done, and never will be.
    Refused,
    /// The answer comes from something that is not the server.
    Garbled,
}

impl Playlists {
    /// Another device changes the playlist.
    fn elsewhere(&self, change: impl FnOnce(&mut Vec<String>)) {
        let mut held = self.held.lock().unwrap();
        change(&mut held);
        let operation = uuid::Uuid::new_v4().to_string();
        self.told.lock().unwrap().push((operation, held.clone()));
    }

    fn holds(&self) -> Vec<String> {
        self.held.lock().unwrap().clone()
    }

    fn shows(&self) -> Vec<String> {
        let hidden = self.hidden.lock().unwrap();
        let mut shown = self.holds();
        shown.retain(|track| !hidden.contains(track));
        shown
    }

    fn item(&self) -> serde_json::Value {
        let songs: Vec<_> = self
            .shows()
            .into_iter()
            .map(|id| serde_json::json!({ "id": id }))
            .collect();
        serde_json::json!({ "id": "server-playlist", "name": "Mix", "songs": songs })
    }

    fn answer(&self) -> axum::response::Response {
        axum::response::IntoResponse::into_response(axum::Json(self.item()))
    }
}

/// What the server reads of a playlist request's body, at most.
const PLAYLIST_BODY_LIMIT: usize = 16 * 1024;

async fn playlists(
    axum::extract::State(server): axum::extract::State<Arc<Playlists>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let called = format!("{} {}", request.method(), request.uri().path());
    match called.as_str() {
        "GET /api/v2/sync/snapshot" => {
            let cursor = server.told.lock().unwrap().len();
            return axum::Json(serde_json::json!({
                "cursor": cursor, "playlists": [server.item()],
            }))
            .into_response();
        }
        _ if !called.contains("/playlists") => return StatusCode::NOT_FOUND.into_response(),
        _ => {}
    }
    let operation = request
        .headers()
        .get("x-waveflow-operation-id")
        .map(|operation| operation.to_str().unwrap().to_owned());
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap();
    server
        .seen
        .lock()
        .unwrap()
        .push((called.clone(), body.len()));
    let hiccup = server.hiccups.lock().unwrap().pop_front().flatten();
    if hiccup == Some(Hiccup::Down) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if hiccup == Some(Hiccup::Refused) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    if hiccup == Some(Hiccup::Garbled) {
        return "<html>sign in to the network</html>".into_response();
    }
    if called == "GET /api/v2/playlists/server-playlist" {
        let answer = server.answer();
        let crossed = match server.crossed.lock().unwrap().as_mut() {
            Some((pool, left)) if *left > 0 => {
                *left -= 1;
                Some(pool.clone())
            }
            _ => None,
        };
        if let Some(pool) = crossed {
            server.elsewhere(|held| held.push("x".into()));
            sqlx::query("UPDATE remote_binding SET cursor = cursor + 1")
                .execute(&pool)
                .await
                .unwrap();
        }
        return answer;
    }
    let operation = operation.unwrap();
    if body.len() > PLAYLIST_BODY_LIMIT {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let creation = called == "POST /api/v2/playlists";
    if !creation && server.refuse_adds {
        return StatusCode::NOT_FOUND.into_response();
    }
    {
        let mut told = server.told.lock().unwrap();
        if !told.iter().any(|(done, _)| *done == operation) {
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let at = |key: &str| body.get(key).map(|at| at.as_u64().unwrap() as usize);
            // Positions among the tracks it shows.
            if let Some(from) = at("position").or(at("from")) {
                let to = at("to");
                let shown = server.shows();
                if from >= shown.len() || to.is_some_and(|to| to >= shown.len()) {
                    return StatusCode::UNPROCESSABLE_ENTITY.into_response();
                }
                if body["track_id"] != shown[from] {
                    return StatusCode::CONFLICT.into_response();
                }
                let mut held = server.held.lock().unwrap();
                let stored = |held: &[String], at: usize| {
                    let hidden = server.hidden.lock().unwrap();
                    let shown = |track: &String| !hidden.contains(track);
                    (0..held.len()).filter(|i| shown(&held[*i])).nth(at)
                };
                let source = stored(&held, from).unwrap();
                let entry = held.remove(source);
                if let Some(to) = to {
                    let to = stored(&held, to).unwrap_or(held.len());
                    held.insert(to, entry);
                }
                told.push((operation, held.clone()));
                drop((held, told));
                if hiccup == Some(Hiccup::AnswerLost) {
                    return StatusCode::BAD_GATEWAY.into_response();
                }
                if hiccup == Some(Hiccup::Terse) {
                    return StatusCode::NO_CONTENT.into_response();
                }
                return server.answer();
            }
            let named = |key: &str| -> Vec<String> {
                serde_json::from_value(body.get(key).cloned().unwrap_or(serde_json::json!([])))
                    .unwrap()
            };
            let mut removed: Vec<usize> = serde_json::from_value(
                body.get("remove_indexes")
                    .cloned()
                    .unwrap_or(serde_json::json!([])),
            )
            .unwrap();
            removed.sort_unstable();
            let mut held = server.held.lock().unwrap();
            for position in removed.into_iter().rev() {
                held.remove(position);
            }
            held.extend(named(if creation { "track_ids" } else { "add" }));
            told.push((operation, held.clone()));
        }
    }
    let snapshotted = server.snapshotted.lock().unwrap().take();
    if let Some(state) = snapshotted {
        let answer = server.answer();
        server.elsewhere(|held| {
            held.remove(0);
        });
        let client = RemoteClient::try_build_for(state, PROFILE).await.unwrap();
        crate::remote::sync::bootstrap(state, PROFILE, &client.unwrap())
            .await
            .unwrap();
        return answer;
    }
    if hiccup == Some(Hiccup::AnswerLost) {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    if hiccup == Some(Hiccup::Terse) {
        return StatusCode::NO_CONTENT.into_response();
    }
    server.answer()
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

fn some_tracks(count: usize) -> Vec<String> {
    (0..count)
        .map(|_| uuid::Uuid::new_v4().to_string())
        .collect()
}

async fn queue_playlist(bench: &Bench, tracks: &[String]) -> crate::remote::write::QueuedPlaylist {
    let mut tx = bench.pool.begin().await.unwrap();
    let queued = crate::remote::write::create_playlist_in_tx(&mut tx, "Mix", tracks)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    queued
}

/// A playlist of `tracks` the server holds and the profile lists, with
/// nothing queued.
async fn settled_playlist(bench: &Bench, tracks: &[String]) {
    queue_playlist(bench, tracks).await;
    let report = push(bench).await;
    assert!(!report.stopped_early && report.failed == 0);
}

async fn push(bench: &Bench) -> DrainReport {
    pass(bench.state, PROFILE, &bench.client().await)
        .await
        .unwrap()
}

async fn state_of(bench: &Bench, operations: &[String]) -> mutation::GroupState {
    let mut conn = bench.pool.acquire().await.unwrap();
    mutation::group_state(&mut conn, operations).await.unwrap()
}

async fn shown(bench: &Bench, playlist: &str) -> Vec<String> {
    let mut conn = bench.pool.acquire().await.unwrap();
    projection::listed_tracks(&mut conn, playlist)
        .await
        .unwrap()
}

/// The sync reads what the server's journal has told since the last time, and
/// answers the playlists of ours it says were created.
async fn echo(bench: &Bench, server: &Playlists) -> Vec<CreatedPlaylist> {
    let told = server.told.lock().unwrap().clone();
    let mut created = Vec::new();
    let mut conn = bench.pool.acquire().await.unwrap();
    let after = binding::read(&mut conn)
        .await
        .unwrap()
        .unwrap()
        .identity
        .cursor()
        .unwrap();
    for (index, (operation, held)) in told.into_iter().enumerate() {
        let cursor = index as i64 + 1;
        if cursor <= after {
            continue;
        }
        let change = crate::remote::dto::SyncChange {
            cursor,
            entity_type: "playlist".into(),
            entity_id: "server-playlist".into(),
            action: "upsert".into(),
            operation_id: Some(operation),
            payload: serde_json::json!({
                "id": "server-playlist", "name": "Mix", "track_ids": held,
            }),
            origin_device_id: None,
            changed_at: 1,
        };
        crate::remote::sync::apply_told(&mut conn, &change, &mut created)
            .await
            .unwrap();
        binding::advance_cursor(&mut conn, cursor).await.unwrap();
    }
    created
}

/// A playlist too long for one request goes as a creation and appends, all in
/// the pass that reads them together. The appends were read under the
/// placeholder, and have to leave under the identifier the creation brought.
/// Ten thousand is the most the server keeps in one.
#[tokio::test]
async fn a_long_playlist_reaches_the_server_whole_in_one_pass() {
    for count in [980, 10_000] {
        let (bench, server) = playlist_bench(false).await;
        let tracks = some_tracks(count);
        let queued = queue_playlist(&bench, &tracks).await;
        assert_eq!(
            state_of(&bench, &queued.operations).await,
            mutation::GroupState::Waiting
        );

        let report = push(&bench).await;

        assert_eq!((report.sent, report.failed), (queued.operations.len(), 0));
        assert!(report.playlists_settled);
        assert_eq!(
            report.created,
            [CreatedPlaylist {
                placeholder: queued.local_id.clone(),
                id: "server-playlist".into(),
            }]
        );
        assert_eq!(
            *server.held.lock().unwrap(),
            tracks,
            "every track, in order"
        );
        let seen = server.seen.lock().unwrap().clone();
        assert_eq!(seen[0].0, "POST /api/v2/playlists");
        assert!(seen[1..]
            .iter()
            .all(|(called, _)| called == "PATCH /api/v2/playlists/server-playlist"));
        // As few requests as the limit allows: each full but the last.
        assert_eq!(seen.len(), (count * 39).div_ceil(PLAYLIST_BODY_LIMIT));
        assert_eq!(
            state_of(&bench, &queued.operations).await,
            mutation::GroupState::Sent
        );
        assert_eq!(shown(&bench, "server-playlist").await, tracks);
    }
}

/// The order a local playlist is shown in, unlike the one it is stored in,
/// crosses the cuts and comes back in the journal as it left: nothing is left
/// to send for it, and the local playlist keeps its own.
#[tokio::test]
async fn a_long_playlist_leaves_in_its_shown_order_from_end_to_end() {
    let (bench, server) = playlist_bench(false).await;
    let remote = some_tracks(980);
    let mut tx = bench.pool.begin().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO library (id, name, created_at, updated_at) VALUES (1, 'Library', 0, 0);
         INSERT INTO playlist (id, name, created_at, updated_at) VALUES (10, 'Mix', 1, 1);",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    for (position, id) in remote.iter().enumerate() {
        let local = position as i64 + 1;
        sqlx::query(
            "INSERT INTO track
                    (id, library_id, file_path, file_hash, file_size, file_modified,
                     title, duration_ms, added_at, is_available)
                 VALUES (?, 1, ?, ?, 10, 0, 'Title', 0, 0, 1)",
        )
        .bind(local)
        .bind(format!("/nowhere/{local}.flac"))
        .bind(format!("scan-{local}"))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO playlist_track (playlist_id, track_id, position, added_at)
                 VALUES (10, ?, ?, 1)",
        )
        .bind(local)
        .bind(position as i64)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO remote_track (remote_id, title, size, full_hash, cached_at, in_catalogue)
                 VALUES (?, 'Title', 10, ?, 1, 1)",
        )
        .bind(id)
        .bind(format!("{local:064x}"))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO remote_track_link
                    (local_track_id, remote_track_id, method, verified_full_hash,
                     status, playback_preference, confirmed_at, verified_at)
                 VALUES (?, ?, 'exact_full_hash', ?, 'confirmed', 'local_first', 100, 100)",
        )
        .bind(local)
        .bind(id)
        .bind(format!("{local:064x}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    // Every track once, in neither the stored order nor its reverse: 9 has no
    // factor in common with 980.
    let shown_ids: Vec<i64> = (0..980).map(|rank| rank * 9 % 980 + 1).collect();
    let expected: Vec<String> = shown_ids
        .iter()
        .map(|id| remote[*id as usize - 1].clone())
        .collect();

    let twin = crate::remote::reconciliation::create_server_twin(
        &bench.pool,
        10,
        &shown_binding(bench.state).await,
        Some(&shown_ids),
    )
    .await
    .unwrap();
    assert!(
        twin.queued.operations.len() > 1,
        "it takes several requests"
    );
    push(&bench).await;
    echo(&bench, &server).await;
    push(&bench).await;

    assert_eq!(*server.held.lock().unwrap(), expected);
    assert_eq!(shown(&bench, "server-playlist").await, expected);
    let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_mutation")
        .fetch_one(&bench.pool)
        .await
        .unwrap();
    assert_eq!(waiting, 0);
    let stored: Vec<i64> = sqlx::query_scalar(
        "SELECT track_id FROM playlist_track WHERE playlist_id = 10 ORDER BY position",
    )
    .fetch_all(&bench.pool)
    .await
    .unwrap();
    assert_eq!(stored, (1..=980).collect::<Vec<i64>>());
}

/// The body is measured, name included: the longest name the server takes
/// leaves less room for the tracks beside it.
#[tokio::test]
async fn a_long_name_leaves_room_for_fewer_tracks() {
    let (bench, server) = playlist_bench(false).await;
    let tracks = some_tracks(415);
    let name = "\u{1F3B5}".repeat(200);
    let mut tx = bench.pool.begin().await.unwrap();
    crate::remote::write::create_playlist_in_tx(&mut tx, &name, &tracks)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let report = push(&bench).await;

    assert_eq!((report.sent, report.failed), (2, 0));
    assert_eq!(*server.held.lock().unwrap(), tracks);
}

/// The server goes away before the first append, then takes the second and its
/// answer is lost. Each time the journal tells what it holds so far, and each
/// time the next pass goes on from there.
#[tokio::test]
async fn a_push_cut_short_resumes_without_a_double_or_a_shorter_playlist() {
    let (bench, server) = playlist_bench(false).await;
    server.hiccups.lock().unwrap().extend([
        None,
        Some(Hiccup::Down),
        None,
        Some(Hiccup::AnswerLost),
    ]);
    let tracks = some_tracks(1_600);
    let queued = queue_playlist(&bench, &tracks).await;
    assert_eq!(queued.operations.len(), 4);

    assert!(push(&bench).await.stopped_early);
    assert!(server.held.lock().unwrap().len() < 500);
    echo(&bench, &server).await;
    assert_eq!(shown(&bench, "server-playlist").await, tracks);

    // The second append is on the server and still queued here.
    assert!(push(&bench).await.stopped_early);
    echo(&bench, &server).await;
    assert_eq!(shown(&bench, "server-playlist").await, tracks);

    let report = push(&bench).await;
    // The journal told of it: only the last one is left to send.
    assert_eq!(
        (report.sent, report.failed, report.stopped_early),
        (1, 0, false)
    );
    assert_eq!(*server.held.lock().unwrap(), tracks);
    echo(&bench, &server).await;
    assert_eq!(shown(&bench, "server-playlist").await, tracks);
}

/// The creation's answer is lost and the journal brings the playlist first,
/// with the tracks the creation carried: that is the answer. The playlist takes
/// its name here, the creation is not asked again, and the tracks queued behind
/// it are not lost with the placeholder.
#[tokio::test]
async fn the_journal_answers_for_a_creation_whose_answer_was_lost() {
    let (bench, server) = playlist_bench(false).await;
    server
        .hiccups
        .lock()
        .unwrap()
        .extend([Some(Hiccup::AnswerLost), Some(Hiccup::Down)]);
    let tracks = some_tracks(980);
    let queued = queue_playlist(&bench, &tracks).await;

    assert!(push(&bench).await.stopped_early);
    let created = echo(&bench, &server).await;

    assert_eq!(
        created,
        [CreatedPlaylist {
            placeholder: queued.local_id.clone(),
            id: "server-playlist".into(),
        }]
    );
    assert_eq!(shown(&bench, "server-playlist").await, tracks);
    assert!(shown(&bench, &queued.local_id).await.is_empty());
    assert!(push(&bench).await.stopped_early);
    assert_eq!(shown(&bench, "server-playlist").await, tracks);
    push(&bench).await;
    assert_eq!(server.holds(), tracks);
    assert_eq!(shown(&bench, "server-playlist").await, tracks);
    assert_eq!(
        state_of(&bench, &queued.operations).await,
        mutation::GroupState::Sent
    );
    let creations = server
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(call, _)| call == "POST /api/v2/playlists")
        .count();
    assert_eq!(creations, 1);
}

async fn add(bench: &Bench, track: &str) {
    let mut tx = bench.pool.begin().await.unwrap();
    crate::remote::write::add_playlist_tracks_in_tx(
        &mut tx,
        "server-playlist",
        &[track.to_owned()],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn remove(bench: &Bench, position: usize) {
    let mut tx = bench.pool.begin().await.unwrap();
    crate::remote::write::remove_playlist_track_in_tx(&mut tx, "server-playlist", position)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn settled_abc() -> (Bench, Arc<Playlists>) {
    let (bench, server) = playlist_bench(false).await;
    settled_playlist(&bench, &["a", "b", "c"].map(str::to_owned)).await;
    (bench, server)
}

fn fail_next(server: &Playlists, hiccups: impl IntoIterator<Item = Hiccup>) {
    let mut coming = server.hiccups.lock().unwrap();
    coming.extend(hiccups.into_iter().map(Some));
}

/// An edit and what another device adds to the same playlist meanwhile, with
/// the edit taken and its answer lost, or not taken at all. Either way the
/// list shows both, once each, which is what the server ends up with.
#[tokio::test]
async fn an_unanswered_edit_is_neither_applied_twice_nor_lost_on_screen() {
    for hiccup in [Hiccup::AnswerLost, Hiccup::Down] {
        for elsewhere in [false, true] {
            for adds in [false, true] {
                let (bench, server) = settled_abc().await;
                fail_next(&server, [hiccup]);
                if adds {
                    add(&bench, "d").await;
                } else {
                    remove(&bench, 1).await;
                }

                assert!(push(&bench).await.stopped_early);
                if elsewhere {
                    server.elsewhere(|held| held.push("x".into()));
                }
                echo(&bench, &server).await;
                let listed = shown(&bench, "server-playlist").await;

                // The journal answers for the one that was taken.
                let sent = push(&bench).await.sent;
                assert_eq!(sent, usize::from(hiccup == Hiccup::Down));
                assert_eq!(listed, server.holds());
                assert_eq!(listed, shown(&bench, "server-playlist").await);
                assert_eq!(listed.contains(&"d".to_owned()), adds);
                assert_eq!(listed.contains(&"b".to_owned()), adds);
                assert_eq!(listed.contains(&"x".to_owned()), elsewhere);
            }
        }
    }
}

/// The server takes `d`, its answer is lost, and another device takes it out
/// again before the journal is read. Shown once more, it would shift what the
/// next removal points at.
#[tokio::test]
async fn a_track_another_device_took_out_does_not_come_back_with_a_lost_answer() {
    for asked_again_first in [false, true] {
        let (bench, server) = settled_abc().await;
        fail_next(&server, [Hiccup::AnswerLost]);
        add(&bench, "d").await;
        assert!(push(&bench).await.stopped_early);
        server.elsewhere(|held| {
            held.retain(|track| track != "d");
            held.push("x".into());
        });

        if asked_again_first {
            assert_eq!(push(&bench).await.sent, 1);
        } else {
            echo(&bench, &server).await;
        }

        let listed = shown(&bench, "server-playlist").await;
        assert_eq!(listed, ["a", "b", "c", "x"]);
        let last = listed.len() - 1;
        remove(&bench, last).await;
        push(&bench).await;
        echo(&bench, &server).await;
        assert_eq!(server.holds(), ["a", "b", "c"]);
        assert_eq!(shown(&bench, "server-playlist").await, ["a", "b", "c"]);
    }
}

/// The page shows `a` first and another device has just taken it out: the row
/// pointed at is not the track there now, and nothing is removed nor moved.
#[tokio::test]
async fn a_row_of_an_older_list_takes_out_no_other_track() {
    use crate::remote::write::{remove_playlist_track, reorder_playlist};
    let (bench, server) = settled_abc().await;
    server.elsewhere(|held| {
        held.remove(0);
    });
    echo(&bench, &server).await;

    let removed = remove_playlist_track(bench.state, "server-playlist", 0, "a").await;
    let moved = reorder_playlist(bench.state, "server-playlist", 0, 1, "a").await;

    assert!(!removed.unwrap() && !moved.unwrap());
    assert!(bench.queued().await.is_empty());
    let gone = remove_playlist_track(bench.state, "server-playlist", 2, "c").await;
    assert!(!gone.unwrap());
    let moved = reorder_playlist(bench.state, "server-playlist", 0, 1, "b").await;
    let removed = remove_playlist_track(bench.state, "server-playlist", 0, "c").await;
    assert!(moved.unwrap() && removed.unwrap());
    push(&bench).await;
    assert_eq!(server.holds(), ["b"]);
}

/// The server takes an edit, its answer is lost, and a snapshot comes before
/// the journal could tell: the edit is in it and in the queue.
#[tokio::test]
async fn a_snapshot_holding_an_unanswered_edit_lists_it_once() {
    let (bench, server) = settled_abc().await;
    fail_next(&server, [Hiccup::AnswerLost]);
    remove(&bench, 0).await;

    let report = crate::remote::sync::sync_now(bench.state, None)
        .await
        .unwrap();

    assert!(report.resnapshotted);
    assert_eq!(server.holds(), ["b", "c"]);
    assert_eq!(shown(&bench, "server-playlist").await, ["b", "c"]);
    assert!(bench.queued().await.is_empty());
}

/// The same, with the server gone again before it can be asked: the list
/// counts the edit twice, so no position of it is taken. It mends by itself as
/// soon as the edit is out of the queue, taken or refused.
#[tokio::test]
async fn no_position_is_taken_from_a_list_that_counts_an_edit_twice() {
    use crate::remote::write::{remove_playlist_track, reorder_playlist};
    for (next, failed) in [
        (None, 0),
        (Some(Hiccup::Terse), 0),
        (Some(Hiccup::Refused), 1),
    ] {
        // Two copies: what names the track cannot tell one from the other.
        let (bench, server) = playlist_bench(false).await;
        settled_playlist(&bench, &["b", "b", "c"].map(str::to_owned)).await;
        fail_next(&server, [Hiccup::AnswerLost, Hiccup::Down]);
        remove(&bench, 0).await;
        // A clock put back after the removal changes nothing.
        sqlx::query("UPDATE remote_mutation SET created_at = created_at + 3600000")
            .execute(&bench.pool)
            .await
            .unwrap();
        crate::remote::sync::sync_now(bench.state, None)
            .await
            .unwrap();
        assert_eq!(server.holds(), ["b", "c"]);
        assert_eq!(shown(&bench, "server-playlist").await, ["c"]);

        let removed = remove_playlist_track(bench.state, "server-playlist", 0, "c").await;
        add(&bench, "d").await;
        let moved = reorder_playlist(bench.state, "server-playlist", 0, 1, "c").await;
        for refused in [removed, moved] {
            let error = serde_json::to_value(refused.unwrap_err()).unwrap();
            assert_eq!(error["kind"], "playlist_changed");
        }

        fail_next(&server, next);
        assert_eq!(push(&bench).await.failed, failed);
        assert_eq!(server.holds(), ["b", "c", "d"]);
        assert_eq!(shown(&bench, "server-playlist").await, ["b", "c", "d"]);
        let removed = remove_playlist_track(bench.state, "server-playlist", 1, "c").await;
        assert!(removed.unwrap());
        push(&bench).await;
        assert_eq!(server.holds(), ["b", "d"]);
    }
}

/// An answer that says nothing of the playlist does not end the doubt when
/// the playlist cannot be read either.
#[tokio::test]
async fn a_list_in_doubt_waits_for_what_the_server_holds() {
    let (bench, server) = settled_abc().await;
    fail_next(&server, [Hiccup::AnswerLost, Hiccup::Down]);
    remove(&bench, 0).await;
    crate::remote::sync::sync_now(bench.state, None)
        .await
        .unwrap();

    fail_next(&server, [Hiccup::Garbled, Hiccup::Garbled]);
    let report = push(&bench).await;
    assert_eq!((report.sent, report.waiting), (0, true));
    push(&bench).await;

    assert_eq!(shown(&bench, "server-playlist").await, ["b", "c"]);
}

/// A creation whose answer was lost, then a snapshot, then no server: the page
/// has two copies of the playlist, and neither shows what is asked of the
/// other. With no such copy, the placeholder's list is right and takes edits.
#[tokio::test]
async fn no_position_is_taken_from_either_copy_of_an_unanswered_creation() {
    use crate::remote::write::remove_playlist_track;
    let tracks = ["a", "b", "c"].map(str::to_owned);
    for taken in [false, true] {
        let (bench, server) = playlist_bench(false).await;
        let made = queue_playlist(&bench, &tracks).await;
        let first = if taken {
            Hiccup::AnswerLost
        } else {
            Hiccup::Down
        };
        fail_next(&server, [first, Hiccup::Down]);
        crate::remote::sync::sync_now(bench.state, None)
            .await
            .unwrap();
        if !taken {
            sqlx::query("DELETE FROM remote_playlist WHERE remote_id = 'server-playlist'")
                .execute(&bench.pool)
                .await
                .unwrap();
        }

        let here = remove_playlist_track(bench.state, &made.local_id, 0, "a").await;
        assert_eq!(here.is_err(), taken);
        if taken {
            let there = remove_playlist_track(bench.state, "server-playlist", 0, "a").await;
            assert!(there.is_err());
            // Nor does another name, given here or by another device.
            sqlx::query(
                "UPDATE remote_playlist SET name = 'Other' WHERE remote_id = 'server-playlist'",
            )
            .execute(&bench.pool)
            .await
            .unwrap();
            let there = remove_playlist_track(bench.state, "server-playlist", 0, "a").await;
            assert!(there.is_err());
        }
        push(&bench).await;
        let left: &[&str] = if taken { &["a", "b", "c"] } else { &["b", "c"] };
        assert_eq!(shown(&bench, "server-playlist").await, left);
        assert_eq!(server.holds(), left);
    }
}

/// A snapshot written while a request is out is newer than its answer, which
/// would bring back what another device took out.
#[tokio::test]
async fn an_answer_older_than_a_snapshot_does_not_undo_it() {
    let (bench, server) = settled_abc().await;
    *server.snapshotted.lock().unwrap() = Some(bench.state);
    add(&bench, "d").await;
    assert_eq!(push(&bench).await.sent, 1);
    assert_eq!(shown(&bench, "server-playlist").await, ["b", "c", "d"]);

    let (bench, server) = playlist_bench(false).await;
    *server.snapshotted.lock().unwrap() = Some(bench.state);
    queue_playlist(&bench, &["a", "b", "c"].map(str::to_owned)).await;
    assert_eq!(push(&bench).await.sent, 1);
    assert_eq!(shown(&bench, "server-playlist").await, ["b", "c"]);

    // The answer to a new name lists the tracks as well.
    let (bench, server) = settled_abc().await;
    *server.snapshotted.lock().unwrap() = Some(bench.state);
    rename(&bench, "Other").await;
    assert_eq!(push(&bench).await.sent, 1);
    assert_eq!(shown(&bench, "server-playlist").await, ["b", "c"]);

    // Nor is it taken because the server will not say what is true now.
    let (bench, server) = settled_abc().await;
    *server.snapshotted.lock().unwrap() = Some(bench.state);
    let refused_read = [None, Some(Hiccup::Refused)];
    server.hiccups.lock().unwrap().extend(refused_read);
    rename(&bench, "Other").await;
    let report = push(&bench).await;
    assert_eq!((report.sent, report.waiting), (0, true));
    assert_eq!(shown(&bench, "server-playlist").await, ["b", "c"]);
    assert_eq!(push(&bench).await.sent, 1);
    assert_eq!(shown(&bench, "server-playlist").await, ["b", "c"]);
}

async fn rename(bench: &Bench, name: &str) {
    let name = Some(name.to_owned());
    crate::remote::write::update_playlist(bench.state, "server-playlist", name, None, None, false)
        .await
        .unwrap();
}

/// A refused change waits for its playlist to be read, and so does what is
/// queued behind it for the same one. The rest of the queue does not.
#[tokio::test]
async fn a_playlist_that_cannot_be_read_holds_only_its_own_changes() {
    let (bench, server) = settled_abc().await;
    fail_next(&server, [Hiccup::Refused, Hiccup::Garbled]);
    remove(&bench, 0).await;
    // More of them than one read of the queue takes.
    for _ in 0..BATCH {
        add(&bench, "d").await;
    }
    queue_favorite(&bench.pool, "a").await;
    let favorite = async || {
        let mut conn = bench.pool.acquire().await.unwrap();
        let left = mutation::pending(&mut conn, 1000).await.unwrap();
        left.iter()
            .any(|entry| entry.mutation.edited_playlist().is_none())
    };

    // The series yields between two batches, where it is told to stop.
    let mut passes = 0;
    push_on(bench.state, PROFILE, Reached::default(), |report| {
        passes += 1;
        assert!(report.waiting && report.more());
        false
    })
    .await
    .unwrap();
    assert_eq!((passes, favorite().await), (1, true));

    fail_next(&server, [Hiccup::Refused, Hiccup::Garbled]);
    push_on(bench.state, PROFILE, Reached::default(), |_| {
        passes += 1;
        true
    })
    .await
    .unwrap();
    assert_eq!((passes, favorite().await), (3, false));

    let mut conn = bench.pool.acquire().await.unwrap();
    let left = mutation::pending(&mut conn, 1000).await.unwrap();
    drop(conn);
    assert_eq!(left.len() as i64, BATCH + 1);
    assert!(left
        .iter()
        .all(|entry| entry.mutation.edited_playlist() == Some("server-playlist")));
    push(&bench).await;
    push(&bench).await;
    let mut expected = vec!["b", "c"];
    expected.resize(2 + BATCH as usize, "d");
    assert_eq!(server.holds(), expected);
    assert_eq!(shown(&bench, "server-playlist").await, expected);
}

/// The server takes a change, its answer is lost, and it says no when asked
/// again. Its journal says it took it, and has the last word.
#[tokio::test]
async fn the_journal_overrules_a_refusal() {
    let (bench, server) = settled_abc().await;
    fail_next(&server, [Hiccup::AnswerLost, Hiccup::Refused]);
    add(&bench, "d").await;
    assert!(push(&bench).await.stopped_early);
    assert_eq!(push(&bench).await.failed, 1);
    let refused = Some(mutation::PlaylistRefusal::Change);
    assert_eq!(refusal_of(&bench).await, refused);

    echo(&bench, &server).await;

    assert_eq!(refusal_of(&bench).await, None);
    assert_eq!(shown(&bench, "server-playlist").await, ["a", "b", "c", "d"]);
}

/// The same of a creation, whose other part was given up with it: the playlist
/// is there after all, and says that something of it was refused.
#[tokio::test]
async fn a_creation_refused_after_it_was_made_reads_as_refused_in_part() {
    let (bench, server) = playlist_bench(false).await;
    fail_next(&server, [Hiccup::AnswerLost, Hiccup::Refused]);
    let tracks = some_tracks(500);
    queue_playlist(&bench, &tracks).await;
    assert!(push(&bench).await.stopped_early);
    assert_eq!(push(&bench).await.failed, 2);
    let creation = Some(mutation::PlaylistRefusal::Creation);
    assert_eq!(refusal_of(&bench).await, creation);

    echo(&bench, &server).await;

    let made = server.holds();
    assert!(made.len() < tracks.len());
    assert_eq!(shown(&bench, "server-playlist").await, made);
    let in_part = Some(mutation::PlaylistRefusal::Change);
    assert_eq!(refusal_of(&bench).await, in_part);
}

/// An answer that does not say what the playlist holds still settles the
/// change it answers.
#[tokio::test]
async fn an_answer_without_the_tracks_is_an_answer() {
    let (bench, server) = settled_abc().await;
    fail_next(&server, [Hiccup::Terse]);
    add(&bench, "d").await;

    let report = push(&bench).await;

    assert_eq!((report.sent, report.failed), (1, 0));
    assert_eq!(shown(&bench, "server-playlist").await, ["a", "b", "c", "d"]);
}

/// `a` then `b` are taken out, and the server refuses the first. The second
/// says "the first of the list", which is `a` there: it is given up too, while
/// `e`, appended after them, goes. What is shown is what the server holds.
#[tokio::test]
async fn a_refused_edit_takes_the_positions_behind_it_along() {
    let (bench, server) = settled_abc().await;
    fail_next(&server, [Hiccup::Refused]);
    remove(&bench, 0).await;
    remove(&bench, 0).await;
    add(&bench, "e").await;

    let report = push(&bench).await;

    assert_eq!((report.sent, report.failed), (1, 2));
    assert_eq!(server.holds(), ["a", "b", "c", "e"]);
    assert_eq!(shown(&bench, "server-playlist").await, ["a", "b", "c", "e"]);
    assert_eq!(
        refusal_of(&bench).await,
        Some(mutation::PlaylistRefusal::Change)
    );

    // Made on what the server holds, the same gesture goes through.
    remove(&bench, 0).await;
    assert_eq!(push(&bench).await.failed, 0);
    assert_eq!(server.holds(), ["b", "c", "e"]);
}

/// The refusal comes, and the server goes away before saying what it holds:
/// nothing is given up on until it does.
#[tokio::test]
async fn a_refusal_waits_for_the_list_it_leaves() {
    let (bench, server) = settled_abc().await;
    fail_next(&server, [Hiccup::Refused, Hiccup::Down, Hiccup::Refused]);
    add(&bench, "d").await;

    let report = push(&bench).await;
    assert_eq!((report.failed, report.waiting), (0, true));
    let mut conn = bench.pool.acquire().await.unwrap();
    assert_eq!(mutation::pending(&mut conn, 10).await.unwrap().len(), 1);
    drop(conn);

    // An answer that says nothing of the playlist is not one that says it is
    // gone, nor is a refusal to say, and a journal that never rests does not
    // hold the queue.
    for unread in [Hiccup::Garbled, Hiccup::Refused] {
        fail_next(&server, [unread]);
        let report = push(&bench).await;
        assert_eq!((report.failed, report.waiting), (0, true));
        fail_next(&server, [Hiccup::Refused]);
    }
    *server.crossed.lock().unwrap() = Some((bench.pool.clone(), usize::MAX));
    let report = push(&bench).await;
    assert_eq!((report.failed, report.waiting), (0, true));
    server.held.lock().unwrap().truncate(3);
    fail_next(&server, [Hiccup::Refused]);

    // Another device's change, told while the list is read, is in it.
    *server.crossed.lock().unwrap() = Some((bench.pool.clone(), 1));
    assert_eq!(push(&bench).await.failed, 1);
    assert_eq!(shown(&bench, "server-playlist").await, ["a", "b", "c", "x"]);
}

/// A pass that ends on an error still says what it settled before.
#[tokio::test]
async fn a_pass_cut_by_an_error_still_tells_the_playlist_it_created() {
    let (bench, _server) = playlist_bench(false).await;
    let queued = queue_playlist(&bench, &some_tracks(500)).await;
    // What waits is emptied as soon as the creation is out of the queue.
    sqlx::query(
        "CREATE TRIGGER emptied AFTER DELETE ON remote_mutation
          WHEN OLD.kind = 'create_playlist'
         BEGIN DELETE FROM remote_mutation; END",
    )
    .execute(&bench.pool)
    .await
    .unwrap();

    let mut report = DrainReport::default();
    let pass = run_pass(
        bench.state,
        PROFILE,
        &bench.client().await,
        &mut Reached::default(),
        &mut report,
    )
    .await;

    assert!(pass.is_err());
    assert!(report.playlists_settled);
    assert_eq!(report.created[0].placeholder, queued.local_id);
    // Emptied is not sent.
    assert_eq!(
        state_of(&bench, &queued.operations).await,
        mutation::GroupState::PartlyRefused
    );
}

/// The page can be open under the server's identifier before the creation's
/// answer gets here, and take an edit there: it comes after those queued under
/// the placeholder, which were made first.
#[tokio::test]
async fn an_edit_made_before_the_creation_is_answered_is_listed_once() {
    let (bench, server) = playlist_bench(false).await;
    fail_next(&server, [Hiccup::AnswerLost, Hiccup::Down]);
    let mut expected = some_tracks(500);
    queue_playlist(&bench, &expected).await;
    assert!(push(&bench).await.stopped_early);
    // A snapshot brings it, and names no operation.
    let mut conn = bench.pool.acquire().await.unwrap();
    let first = server.holds();
    projection::apply_change(
        &mut conn,
        &serde_json::from_value(serde_json::json!({
            "cursor": 1, "entity_type": "playlist", "entity_id": "server-playlist",
            "action": "upsert", "changed_at": 1,
            "payload": { "id": "server-playlist", "name": "Mix", "track_ids": first },
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    binding::mark_bootstrapped(&mut conn, 1).await.unwrap();
    drop(conn);
    add(&bench, "b").await;
    expected.push("b".into());
    // The rest of the tracks still waits under the placeholder, and would come
    // before `b` on the server: the position of `b` here is another track's.
    let position = shown(&bench, "server-playlist").await.len() - 1;
    assert!(position < expected.len() - 1);
    let removed =
        crate::remote::write::remove_playlist_track(bench.state, "server-playlist", position, "b");
    assert!(removed.await.is_err());

    push(&bench).await;
    push(&bench).await;

    assert_eq!(shown(&bench, "server-playlist").await, expected);
    assert_eq!(server.holds(), expected);
    let last = expected.len() - 1;
    let removed =
        crate::remote::write::remove_playlist_track(bench.state, "server-playlist", last, "b");
    assert!(removed.await.unwrap());
    push(&bench).await;
    assert_eq!(server.holds(), expected[..last]);
}

/// Take out what the page lists at `position`, through the gesture itself.
async fn take_out(bench: &Bench, position: usize) {
    let track = shown(bench, "server-playlist").await[position].clone();
    let done = crate::remote::write::remove_playlist_track(
        bench.state,
        "server-playlist",
        position,
        &track,
    );
    assert!(done.await.unwrap());
}

/// Move what the page lists at `from`, through the gesture itself.
async fn move_track(bench: &Bench, from: usize, to: usize) {
    let track = shown(bench, "server-playlist").await[from].clone();
    let done =
        crate::remote::write::reorder_playlist(bench.state, "server-playlist", from, to, &track);
    assert!(done.await.unwrap());
}

async fn queue_len(bench: &Bench) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM remote_mutation")
        .fetch_one(&bench.pool)
        .await
        .unwrap()
}

/// The playlists the user is told another device changed first.
async fn told(bench: &Bench) -> Vec<String> {
    let mut conn = bench.pool.acquire().await.unwrap();
    let told = overtaken::list(&mut conn, PROFILE).await.unwrap();
    assert!(told.iter().all(|playlist| playlist.profile_id == PROFILE));
    told.into_iter().map(|playlist| playlist.name).collect()
}

/// What the page closes the one notice there is with.
async fn notice_id(bench: &Bench) -> String {
    let mut conn = bench.pool.acquire().await.unwrap();
    let [only] = &overtaken::list(&mut conn, PROFILE).await.unwrap()[..] else {
        panic!("one notice a playlist");
    };
    only.notice_id.clone()
}

/// Nothing was done, nothing is left to send, the page shows what the server
/// holds, and the user is told of a change made elsewhere, not of a refusal.
async fn assert_overtaken(bench: &Bench, server: &Playlists, report: &DrainReport) {
    assert_eq!((report.failed, report.playlists_settled), (0, true));
    assert_eq!(told(bench).await, ["Mix"]);
    assert_eq!(queue_len(bench).await, 0);
    assert_eq!(refusal_of(bench).await, None);
    assert_eq!(shown(bench, "server-playlist").await, server.shows());
}

/// Another device takes the first track out while a removal waits: the position
/// is another track's by then, or past the end. No other track goes, whether
/// the journal was read before the push or not.
#[tokio::test]
async fn a_removal_another_device_overtook_takes_out_no_other_track() {
    for position in [0, 1, 2] {
        for heard_first in [false, true] {
            let (bench, server) = settled_abc().await;
            take_out(&bench, position).await;
            server.elsewhere(|held| {
                held.remove(0);
            });
            if heard_first {
                echo(&bench, &server).await;
                assert_eq!(shown(&bench, "server-playlist").await, ["b", "c"]);
            }

            let report = push(&bench).await;

            assert_eq!(server.holds(), ["b", "c"]);
            assert_overtaken(&bench, &server, &report).await;
            // The same gesture, on the list as it is now.
            take_out(&bench, 0).await;
            push(&bench).await;
            assert_eq!(server.holds(), ["c"]);
        }
    }
}

/// The same of a move, which used to send the whole list: what another device
/// added or took out meanwhile was undone.
#[tokio::test]
async fn a_move_another_device_overtook_moves_no_other_track() {
    for from in [0, 1, 2] {
        for heard_first in [false, true] {
            let (bench, server) = settled_abc().await;
            move_track(&bench, from, (from + 1) % 3).await;
            server.elsewhere(|held| {
                held.remove(0);
            });
            if heard_first {
                echo(&bench, &server).await;
                assert_eq!(shown(&bench, "server-playlist").await, ["b", "c"]);
            }

            let report = push(&bench).await;

            assert_eq!(server.holds(), ["b", "c"]);
            assert_overtaken(&bench, &server, &report).await;
        }
    }
    // What does not shift the track is no reason to refuse, and is kept.
    let (bench, server) = settled_abc().await;
    move_track(&bench, 2, 0).await;
    server.elsewhere(|held| held.push("x".into()));
    assert_eq!(push(&bench).await.sent, 1);
    assert_eq!(server.holds(), ["c", "a", "b", "x"]);
    assert_eq!(shown(&bench, "server-playlist").await, ["c", "a", "b", "x"]);
}

/// The push that learns of it can run with no page to tell: the notice waits
/// for one, once a playlist, until the user has read it.
#[tokio::test]
async fn an_overtaken_playlist_is_told_until_it_is_dismissed() {
    let (bench, server) = settled_abc().await;
    for _ in 0..2 {
        take_out(&bench, 0).await;
        server.elsewhere(|held| held.rotate_left(1));
        push(&bench).await;
        assert_eq!(told(&bench).await, ["Mix"]);
    }

    // Another change is lost between the notice being shown and closed: what
    // was read is closed, not what came after it.
    let read = notice_id(&bench).await;
    take_out(&bench, 0).await;
    server.elsewhere(|held| held.rotate_left(1));
    push(&bench).await;
    let mut conn = bench.pool.acquire().await.unwrap();
    overtaken::dismiss(&mut conn, &read).await.unwrap();
    assert_eq!(told(&bench).await, ["Mix"]);
    let last = notice_id(&bench).await;
    overtaken::dismiss(&mut conn, &last).await.unwrap();
    assert!(told(&bench).await.is_empty());

    // Of a playlist that is gone there is nothing left to say.
    overtaken::note(&mut conn, "server-playlist", "o1")
        .await
        .unwrap();
    sqlx::query("DELETE FROM remote_playlist WHERE remote_id = 'server-playlist'")
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(told(&bench).await.is_empty());

    // It was not read either: a playlist that comes back, its deletion refused
    // or the list rebuilt from the server, brings its notice with it.
    let snapshot = serde_json::from_value(serde_json::json!({
        "cursor": 1, "playlists": [{ "id": "server-playlist", "name": "Mix" }],
    }))
    .unwrap();
    projection::apply_snapshot(&mut conn, &snapshot)
        .await
        .unwrap();
    assert_eq!(told(&bench).await, ["Mix"]);
}

/// Two accounts can list one playlist, which is public on the server. A notice
/// is told under the name its own account knows, however close the next one
/// signs in.
#[tokio::test]
async fn a_notice_is_never_told_of_the_next_accounts_playlist() {
    let bench = Bench::on(axum::Router::new()).await;
    let pool = bench.pool.clone();
    // As the app opens it: a reader and a writer do not wait for each other.
    sqlx::query("PRAGMA journal_mode = WAL")
        .execute(&pool)
        .await
        .unwrap();
    let switching = tokio::spawn(async move {
        for turn in 0..=400 {
            let mut tx = pool.begin().await.unwrap();
            overtaken::clear(&mut tx).await.unwrap();
            sqlx::query("INSERT OR REPLACE INTO remote_playlist (remote_id, name) VALUES ('p', ?)")
                .bind(if turn % 2 == 0 { "mine" } else { "theirs" })
                .execute(&mut *tx)
                .await
                .unwrap();
            if turn % 2 == 0 {
                overtaken::note(&mut tx, "p", "o1").await.unwrap();
            }
            tx.commit().await.unwrap();
        }
    });
    while !switching.is_finished() {
        let told = told(&bench).await;
        assert!(told.iter().all(|name| name == "mine"), "{told:?}");
    }
    switching.await.unwrap();
    assert_eq!(told(&bench).await, ["mine"]);
}

/// The edits behind the one that was overtaken, in the pass that had read them
/// all together: each that names its track is judged on it, the old kind goes
/// with the first though the server would take it, and an append and another
/// change are sent.
#[tokio::test]
async fn an_overtaken_edit_takes_along_the_positions_without_a_track_only() {
    let (bench, server) = settled_abc().await;
    take_out(&bench, 2).await;
    take_out(&bench, 1).await;
    queue_old_edit(&bench, &[], &[0]).await;
    add(&bench, "d").await;
    move_track(&bench, 1, 0).await;
    rename(&bench, "Mix").await;
    queue_favorite(&bench.pool, "a").await;
    server.elsewhere(|held| held[2] = "x".into());
    echo(&bench, &server).await;
    assert_eq!(
        shown(&bench, "server-playlist").await,
        ["a", "x", "d"],
        "what the server will hold"
    );

    let report = push(&bench).await;

    // Not `d` first: it was moved from where `x` is.
    assert_eq!(server.holds(), ["a", "x", "d"]);
    // The favourite is not something this server knows.
    assert_eq!((report.sent, report.failed), (3, 1));
    assert_eq!(told(&bench).await, ["Mix"]);
    assert_eq!(refusal_of(&bench).await, None);
    assert_eq!(shown(&bench, "server-playlist").await, ["a", "x", "d"]);
}

/// Made on the list the journal corrected, where the overtaken edit in front no
/// longer shows: nothing is wrong with these, and they are sent.
#[tokio::test]
async fn an_edit_made_on_the_corrected_list_is_not_dropped_with_the_overtaken_one() {
    let (bench, server) = settled_abc().await;
    take_out(&bench, 0).await;
    server.elsewhere(|held| held[0] = "x".into());
    echo(&bench, &server).await;
    assert_eq!(shown(&bench, "server-playlist").await, ["x", "b", "c"]);
    take_out(&bench, 1).await;
    move_track(&bench, 1, 0).await;
    assert_eq!(shown(&bench, "server-playlist").await, ["c", "x"]);
    echo(&bench, &server).await;
    assert_eq!(
        shown(&bench, "server-playlist").await,
        ["c", "x"],
        "still to send, so still shown"
    );

    let report = push(&bench).await;

    assert_eq!((report.sent, report.failed), (2, 0));
    assert_eq!(server.holds(), ["c", "x"]);
    assert_eq!(shown(&bench, "server-playlist").await, ["c", "x"]);
    assert_eq!(told(&bench).await, ["Mix"]);
    assert_eq!(queue_len(&bench).await, 0);
}

/// However many go with the overtaken one, those the pass had read are passed
/// over, not taken for a queue emptied by another account.
#[tokio::test]
async fn thousands_dropped_behind_an_overtaken_edit_do_not_end_the_pass() {
    let (bench, server) = settled_abc().await;
    take_out(&bench, 0).await;
    queue_old_edit(&bench, &[], &[0]).await;
    add(&bench, "d").await;
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 4200)
         INSERT INTO remote_mutation (operation_id, kind, payload, created_at)
         SELECT 'old-' || i, m.kind, m.payload, m.created_at
           FROM n, (SELECT * FROM remote_mutation
                     WHERE json_array_length(payload, '$.remove_indexes') > 0) AS m",
    )
    .execute(&bench.pool)
    .await
    .unwrap();
    assert_eq!(queue_len(&bench).await, 4203);
    server.elsewhere(|held| held[0] = "x".into());

    let report = push(&bench).await;

    assert_eq!((report.sent, report.failed), (1, 0));
    assert_eq!(server.holds(), ["x", "b", "c", "d"]);
    assert_eq!(queue_len(&bench).await, 0);
}

/// The request names one track, whatever the length of the playlist.
#[tokio::test]
async fn a_track_moves_in_a_playlist_of_any_length() {
    for count in [980, 10_000] {
        let (bench, server) = playlist_bench(false).await;
        let mut order = some_tracks(count);
        settled_playlist(&bench, &order).await;
        let before = server.seen.lock().unwrap().len();

        for (from, to) in [(0, count - 1), (count - 1, 5), (700, 200)] {
            move_track(&bench, from, to).await;
            let track = order.remove(from);
            order.insert(to, track);
        }
        assert_eq!(shown(&bench, "server-playlist").await, order);
        assert_eq!(push(&bench).await.sent, 3);

        assert_eq!(server.holds(), order);
        assert_eq!(shown(&bench, "server-playlist").await, order);
        let seen = server.seen.lock().unwrap()[before..].to_vec();
        assert!(seen.iter().all(|(called, size)| {
            called == "POST /api/v2/playlists/server-playlist/move" && *size < 100
        }));
    }
}

/// The server takes a removal then a move, each answer is lost, and another
/// device changes the playlist before they are asked again. They are done once,
/// and asking again is no conflict.
#[tokio::test]
async fn a_guarded_edit_whose_answer_was_lost_is_done_once() {
    for journal_first in [false, true] {
        let (bench, server) = settled_abc().await;
        for step in 0..2 {
            fail_next(&server, [Hiccup::AnswerLost]);
            if step == 0 {
                take_out(&bench, 0).await;
            } else {
                move_track(&bench, 0, 1).await;
            }
            assert!(push(&bench).await.stopped_early);
            server.elsewhere(|held| held.insert(0, format!("x{step}")));
            if journal_first {
                echo(&bench, &server).await;
                assert_eq!(queue_len(&bench).await, 0);
            }
            let report = push(&bench).await;
            assert_eq!(report.sent, usize::from(!journal_first));
            assert_eq!(report.failed, 0);
            assert!(told(&bench).await.is_empty());
            assert_eq!(shown(&bench, "server-playlist").await, server.holds());
            echo(&bench, &server).await;
        }
        assert_eq!(server.holds(), ["x1", "b", "x0", "c"]);
    }
}

/// Made on a playlist the server has not named yet, whose tracks take several
/// requests: they go behind those, under the name the creation brings, whether
/// its answer does or the journal.
#[tokio::test]
async fn edits_made_under_a_placeholder_reach_the_playlist_it_became() {
    use crate::remote::write::{remove_playlist_track, reorder_playlist};
    for lost in [false, true] {
        let (bench, server) = playlist_bench(false).await;
        let mut order = some_tracks(980);
        let local = queue_playlist(&bench, &order).await.local_id;
        assert!(remove_playlist_track(bench.state, &local, 900, &order[900])
            .await
            .unwrap());
        order.remove(900);
        assert!(reorder_playlist(bench.state, &local, 950, 3, &order[950])
            .await
            .unwrap());
        let track = order.remove(950);
        order.insert(3, track);
        assert_eq!(shown(&bench, &local).await, order);
        if lost {
            fail_next(&server, [Hiccup::AnswerLost]);
            assert!(push(&bench).await.stopped_early);
            echo(&bench, &server).await;
            assert_eq!(shown(&bench, "server-playlist").await, order);
        }

        let report = push(&bench).await;

        assert_eq!(report.failed, 0);
        assert!(told(&bench).await.is_empty());
        assert_eq!(server.holds(), order);
        assert_eq!(shown(&bench, "server-playlist").await, order);
        assert_eq!(queue_len(&bench).await, 0);
    }
}

/// Deleted before it was sent, it leaves no edit behind; its creation refused,
/// its edits are refused with it, and the playlist says so.
#[tokio::test]
async fn edits_under_a_placeholder_share_its_fate() {
    use crate::remote::write::{delete_playlist_in_tx, remove_playlist_track, reorder_playlist};
    let refuse = axum::Router::new().fallback(|| async { axum::http::StatusCode::NOT_FOUND });
    let bench = Bench::on(refuse).await;
    for sent in [false, true] {
        let tracks = ["a", "b", "c"].map(str::to_owned);
        let local = queue_playlist(&bench, &tracks).await.local_id;
        let removed = remove_playlist_track(bench.state, &local, 0, "a").await;
        let moved = reorder_playlist(bench.state, &local, 0, 1, "b").await;
        assert!(removed.unwrap() && moved.unwrap());
        if sent {
            assert_eq!(push(&bench).await.failed, 3);
            let creation = Some(mutation::PlaylistRefusal::Creation);
            assert_eq!(refusal_of(&bench).await, creation);
        }
        let mut conn = bench.pool.acquire().await.unwrap();
        delete_playlist_in_tx(&mut conn, &local).await.unwrap();
        drop(conn);
        assert_eq!(queue_len(&bench).await, 0);
    }
}

/// Queue the entry an earlier version wrote for a removal or a move: these
/// bytes, which this one no longer writes.
async fn queue_old_edit(bench: &Bench, add: &[&str], remove_indexes: &[usize]) {
    let payload = serde_json::json!({
        "kind": "update_playlist", "playlist_id": "server-playlist",
        "name": null, "comment": null, "public": null,
        "add": add, "remove_indexes": remove_indexes, "clear_comment": false,
    });
    sqlx::query(
        "INSERT INTO remote_mutation (operation_id, kind, payload, created_at)
         VALUES (?, 'update_playlist', ?, 4000000000000)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(payload.to_string())
    .execute(&bench.pool)
    .await
    .unwrap();
}

/// A removal and a move an earlier version left in the queue go as they are,
/// and what is asked since comes behind them.
#[tokio::test]
async fn removals_and_moves_queued_before_the_update_still_go() {
    let (bench, server) = settled_abc().await;
    queue_old_edit(&bench, &[], &[0]).await;
    queue_old_edit(&bench, &["c", "b"], &[0, 1]).await;
    let mut conn = bench.pool.acquire().await.unwrap();
    projection::list_playlist(&mut conn, "server-playlist", server.holds())
        .await
        .unwrap();
    drop(conn);
    assert_eq!(shown(&bench, "server-playlist").await, ["c", "b"]);
    add(&bench, "d").await;
    move_track(&bench, 2, 0).await;
    take_out(&bench, 1).await;

    let report = push(&bench).await;

    assert_eq!((report.sent, report.failed), (5, 0));
    assert_eq!(server.holds(), ["d", "b"]);
    assert_eq!(shown(&bench, "server-playlist").await, ["d", "b"]);

    // Two positions in one request, highest last, as thousands were sent.
    let (bench, server) = settled_abc().await;
    queue_old_edit(&bench, &[], &[2, 0]).await;
    assert_eq!(push(&bench).await.sent, 1);
    assert_eq!(server.holds(), ["b"]);
}

/// The journal names a track whose file is gone from the server's disk, and the
/// server counts positions without it. The page then lists one track more than
/// the server shows: its positions are refused, never another track taken, and
/// the refusal brings the list the server shows.
#[tokio::test]
async fn a_track_the_server_hides_shifts_no_removal_onto_another() {
    let (bench, server) = settled_abc().await;
    server.elsewhere(|held| held.insert(0, "h".into()));
    echo(&bench, &server).await;
    server.hidden.lock().unwrap().push("h".into());
    assert_eq!(shown(&bench, "server-playlist").await, ["h", "a", "b", "c"]);
    take_out(&bench, 2).await;

    let report = push(&bench).await;

    assert_overtaken(&bench, &server, &report).await;
    assert_eq!(server.holds(), ["h", "a", "b", "c"]);
    take_out(&bench, 1).await;
    move_track(&bench, 1, 0).await;
    assert_eq!(push(&bench).await.sent, 2);
    assert_eq!(server.shows(), ["c", "a"]);
    assert!(server.holds().contains(&"h".to_owned()));
}

/// A server from before these routes answers 404 to them, as it does for a
/// playlist that is gone. The playlist is read again, and it is there: it stays,
/// with its list, and says that a change was refused.
#[tokio::test]
async fn a_server_without_the_route_loses_no_playlist() {
    let (bench, server) = playlist_bench(true).await;
    settled_playlist(&bench, &["a", "b", "c"].map(str::to_owned)).await;
    take_out(&bench, 0).await;
    move_track(&bench, 0, 1).await;

    let report = push(&bench).await;

    assert_eq!(report.failed, 2);
    assert!(told(&bench).await.is_empty());
    assert_eq!(server.holds(), ["a", "b", "c"]);
    assert_eq!(shown(&bench, "server-playlist").await, ["a", "b", "c"]);
    assert_eq!(
        refusal_of(&bench).await,
        Some(mutation::PlaylistRefusal::Change)
    );
}

async fn refusal_of(bench: &Bench) -> Option<mutation::PlaylistRefusal> {
    let mut conn = bench.pool.acquire().await.unwrap();
    let playlists = crate::remote::read::playlists(&mut conn).await.unwrap();
    assert_eq!(playlists.len(), 1);
    playlists[0].refusal
}

/// A part the server refuses is not a playlist that arrived, nor one it
/// refused: creating it again would make a second one.
#[tokio::test]
async fn a_playlist_refused_in_part_reads_as_such() {
    let (bench, _server) = playlist_bench(true).await;
    let queued = queue_playlist(&bench, &some_tracks(500)).await;
    assert_eq!(refusal_of(&bench).await, None);

    let report = push(&bench).await;

    assert_eq!((report.sent, report.failed), (1, 1));
    assert_eq!(
        state_of(&bench, &queued.operations).await,
        mutation::GroupState::PartlyRefused
    );
    assert_eq!(
        refusal_of(&bench).await,
        Some(mutation::PlaylistRefusal::Change)
    );
}

/// It will never be sent, so it must not read as waiting, even once the
/// refusal was dismissed. Deleting it leaves no refusal behind to count.
#[tokio::test]
async fn a_playlist_the_server_refuses_to_create_reads_as_refused() {
    let refuse = axum::Router::new().fallback(|| async { axum::http::StatusCode::NOT_FOUND });
    let bench = Bench::on(refuse).await;
    let queued = queue_playlist(&bench, &["gone".to_owned()]).await;
    assert_eq!(refusal_of(&bench).await, None);

    assert!(push(&bench).await.playlists_settled);

    assert_eq!(
        state_of(&bench, &queued.operations).await,
        mutation::GroupState::Refused
    );
    let creation = Some(mutation::PlaylistRefusal::Creation);
    assert_eq!(refusal_of(&bench).await, creation);

    let mut conn = bench.pool.acquire().await.unwrap();
    let failed = "SELECT count(*) FROM remote_mutation WHERE failed_at IS NOT NULL";
    let failed_now: i64 = sqlx::query_scalar(failed)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(failed_now, 1);
    crate::remote::write::delete_playlist_in_tx(&mut conn, &queued.local_id)
        .await
        .unwrap();
    let failed_now: i64 = sqlx::query_scalar(failed)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(failed_now, 0);
    drop(conn);

    queue_playlist(&bench, &["gone".to_owned()]).await;
    push(&bench).await;
    let mut conn = bench.pool.acquire().await.unwrap();
    mutation::discard_failed(&mut conn).await.unwrap();
    drop(conn);
    assert_eq!(refusal_of(&bench).await, creation);
}

/// A dismissed refusal leaves the queue as an accepted change does. Whoever
/// still waits for the outcome must not take one for the other.
#[tokio::test]
async fn a_dismissed_refusal_does_not_read_as_sent() {
    let (bench, _server) = playlist_bench(true).await;
    let queued = queue_playlist(&bench, &some_tracks(500)).await;
    push(&bench).await;
    let mut conn = bench.pool.acquire().await.unwrap();
    assert_eq!(mutation::discard_failed(&mut conn).await.unwrap(), 1);
    drop(conn);

    assert_eq!(
        state_of(&bench, &queued.operations).await,
        mutation::GroupState::PartlyRefused
    );
}

/// A version that sent a playlist whole left its creation refused, too long
/// for the server. It is given up for good: no later pass sends it, and the
/// copy the user makes since is the only playlist the server gets.
#[tokio::test]
async fn a_creation_once_refused_never_comes_back_beside_its_copy() {
    let (bench, server) = playlist_bench(false).await;
    let tracks = some_tracks(980);
    let mut tx = bench.pool.begin().await.unwrap();
    let whole = Mutation::CreatePlaylist {
        local_id: mutation::new_placeholder(),
        name: "Mix".into(),
        track_ids: tracks.clone(),
    };
    mutation::enqueue(&mut tx, &whole).await.unwrap();
    tx.commit().await.unwrap();
    let report = push(&bench).await;
    assert_eq!((report.sent, report.failed), (0, 1));

    for _ in 0..2 {
        let report = push(&bench).await;
        assert_eq!((report.sent, report.failed), (0, 0));
    }
    assert_eq!(server.seen.lock().unwrap().len(), 1);

    settled_playlist(&bench, &tracks).await;
    push(&bench).await;

    assert_eq!(*server.held.lock().unwrap(), tracks);
    let creations = |seen: &[(String, usize)]| {
        seen.iter()
            .filter(|(call, _)| call == "POST /api/v2/playlists")
            .count()
    };
    assert_eq!(creations(&server.seen.lock().unwrap()), 2);
    let kept: (i64, i64) = sqlx::query_as(
        "SELECT count(*), coalesce(sum(failed_at IS NOT NULL), 0) FROM remote_mutation",
    )
    .fetch_one(&bench.pool)
    .await
    .unwrap();
    assert_eq!(kept, (1, 1));
}
