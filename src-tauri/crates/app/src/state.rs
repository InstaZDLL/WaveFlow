use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use sqlx::SqlitePool;
use tauri::AppHandle;
use tokio::sync::{Mutex, Notify, RwLock};
use waveflow_core::plugin::runtime::{PluginRuntime, RuntimeConfig};

use crate::{
    db,
    dlna::DlnaServer,
    error::{AppError, AppResult},
    mpd::MpdServer,
    paths::AppPaths,
};

/// How long a profile switch waits for outstanding leases before it
/// force-closes the previous pool anyway.
///
/// A leaked or genuinely long-running lease (a full library scan holds
/// its pool for minutes) must never wedge profile switching, so the
/// wait is bounded. Hitting the bound degrades to the pre-lease
/// behaviour — the close races whatever is still running — which is
/// exactly the `PoolClosed` window this mechanism exists to shrink, so
/// it is logged at WARN rather than swallowed.
const LEASE_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Refcount of live [`ProfileLease`] handles for one profile epoch.
///
/// Lives behind an `Arc` shared by the [`ActiveProfile`] and every
/// lease it hands out, so a lease keeps the counter reachable even
/// after the profile has been swapped out of [`AppState::profile`].
#[derive(Default)]
struct LeaseTracker {
    active: AtomicUsize,
    idle: Notify,
}

impl LeaseTracker {
    fn acquire(self: &Arc<Self>) -> ProfileLease {
        self.active.fetch_add(1, Ordering::AcqRel);
        ProfileLease {
            tracker: Arc::clone(self),
        }
    }

    /// Resolve once no lease is outstanding. Returns `false` if the
    /// deadline elapsed first.
    async fn wait_idle(&self, timeout: Duration) -> bool {
        tokio::time::timeout(timeout, async {
            loop {
                // `enable()` registers this waiter *before* the count
                // is read. Creating the future is not enough — tokio
                // registers on first poll, so without this a lease
                // dropped between the load and the await would notify
                // nobody and we would block until the timeout.
                let notified = self.idle.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                if self.active.load(Ordering::Acquire) == 0 {
                    return;
                }
                notified.await;
            }
        })
        .await
        .is_ok()
    }
}

/// Keeps a profile's pool open for as long as the holder needs it.
///
/// Handed out by [`AppState::require_profile_pool`] /
/// [`AppState::require_profile_snapshot`] as part of [`ProfilePool`],
/// and released on drop — including on the error paths of a `?`, since
/// that is just an early scope exit.
pub struct ProfileLease {
    tracker: Arc<LeaseTracker>,
}

impl Drop for ProfileLease {
    fn drop(&mut self) {
        if self.tracker.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Last lease out: wake any profile switch parked in
            // `wait_idle`. `notify_waiters` (not `notify_one`) because
            // a switch and a shutdown can both be waiting on the same
            // epoch, and a stored permit would leak to the next
            // acquirer.
            self.tracker.idle.notify_waiters();
        }
    }
}

/// A profile pool plus the lease that keeps it open.
///
/// Derefs to the inner [`SqlitePool`], so it passes anywhere a
/// `&SqlitePool` is expected. sqlx's query methods take a generic
/// `E: Executor` though, and deref coercion does not fire against a
/// type variable — those call sites need an explicit `&*pool`.
pub struct ProfilePool {
    pool: SqlitePool,
    _lease: ProfileLease,
}

impl std::ops::Deref for ProfilePool {
    type Target = SqlitePool;

    fn deref(&self) -> &Self::Target {
        &self.pool
    }
}

impl ProfilePool {
    /// A transaction that holds the profile database's write lock from its
    /// start ([`crate::db::lock_waiters::begin_write`]), in place of the
    /// deferred one the pool's own `begin` opens. Every command that writes
    /// through the leased pool gets it.
    ///
    /// A deferred transaction cannot wait for the lock once it has read: at
    /// its first write, a lock another connection holds fails it at once
    /// with `SQLITE_BUSY`, and a commit another connection made since its
    /// read fails it with `SQLITE_BUSY_SNAPSHOT`. Nearly every command
    /// checks something before it writes (a like reads the like, an
    /// addition to a playlist reads the playlist), and during a scan, which
    /// holds the lock between two files, each of them failed in a few
    /// milliseconds. Holding the lock from the start, the transaction waits
    /// in the busy handler instead, which tells the scan to let it through.
    /// One that only reads holds the lock for its own short span.
    pub async fn begin(&self) -> sqlx::Result<sqlx::Transaction<'static, sqlx::Sqlite>> {
        crate::db::lock_waiters::begin_write(&self.pool).await
    }

    /// Split into the raw pool and its lease.
    ///
    /// For the handful of call sites that must hand an owned
    /// `SqlitePool` to a type living in `waveflow-core` (which knows
    /// nothing about app-layer leases). Keep the returned lease alive
    /// alongside that value — [`Leased`] does exactly that.
    pub fn into_parts(self) -> (SqlitePool, ProfileLease) {
        (self.pool, self._lease)
    }

    /// Give up lease tracking and keep only the pool.
    ///
    /// Reserved for long-lived handles held by a worker for the life of
    /// the process rather than for the span of one command — leasing
    /// those would stall every profile switch until
    /// [`LEASE_DRAIN_TIMEOUT`] for no benefit. Such a handle is back to
    /// the pre-#332 exposure and must tolerate `PoolClosed`.
    ///
    /// The only caller is the DLNA worker, which today keeps serving
    /// from the *previous* profile's (now closed) pool after a switch —
    /// a pre-existing gap, not something the lease changes either way.
    /// See issue #399.
    pub fn into_unleashed(self) -> SqlitePool {
        self.pool
    }
}

/// A value built from a leased pool, carrying the lease with it.
///
/// Derefs to the inner value, so repository helpers can keep returning
/// "a repository" while the lease rides along invisibly and releases
/// when the caller drops it.
pub struct Leased<T> {
    inner: T,
    _lease: ProfileLease,
}

impl<T> Leased<T> {
    pub fn new(inner: T, lease: ProfileLease) -> Self {
        Self {
            inner,
            _lease: lease,
        }
    }
}

impl<T> std::ops::Deref for Leased<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<T> std::ops::DerefMut for Leased<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

/// Active per-profile database. Closed and replaced on profile switch.
pub struct ActiveProfile {
    pub profile_id: i64,
    pub pool: SqlitePool,
    leases: Arc<LeaseTracker>,
}

impl ActiveProfile {
    fn new(profile_id: i64, pool: SqlitePool) -> Self {
        Self {
            profile_id,
            pool,
            leases: Arc::new(LeaseTracker::default()),
        }
    }

    /// An active profile over `pool`, for a test outside this module that
    /// drives a command body against a profile slot of its own.
    #[cfg(test)]
    pub(crate) fn for_test(profile_id: i64, pool: SqlitePool) -> Self {
        Self::new(profile_id, pool)
    }

    /// The pool, leased: for a caller that holds the slot's lock itself.
    pub(crate) fn lease(&self) -> ProfilePool {
        ProfilePool {
            pool: self.pool.clone(),
            _lease: self.leases.acquire(),
        }
    }

    /// Wait for outstanding leases to drain, then close the pool.
    ///
    /// Called only after this epoch has been swapped out of
    /// [`AppState::profile`], so no new lease can be issued against it
    /// and the count is monotonically decreasing.
    async fn close_when_idle(self) {
        if !self.leases.wait_idle(LEASE_DRAIN_TIMEOUT).await {
            tracing::warn!(
                profile_id = self.profile_id,
                outstanding = self.leases.active.load(Ordering::Acquire),
                timeout_secs = LEASE_DRAIN_TIMEOUT.as_secs(),
                "profile leases still held at switch; closing pool anyway",
            );
        }
        self.pool.close().await;
    }
}

/// Application-wide state managed by Tauri.
///
/// Carries:
/// - the resolved filesystem [`AppPaths`]
/// - the always-open global `app.db` pool
/// - an optional, swappable per-profile `data.db` pool
pub struct AppState {
    pub paths: AppPaths,
    /// Why a stored cache location could not be used this session, when
    /// that happened (issue #619). Kept so the Settings card can name
    /// the reason: caches quietly reappearing at the default location
    /// is, from the user side, indistinguishable from them having been
    /// wiped.
    /// Paired with the root it is about, not stored on its own. The
    /// field is a snapshot taken at startup and there is no moment
    /// afterwards that could refresh it -- so a bare reason outlives
    /// the situation it describes: move away from the drive that was
    /// missing and the card would go on reporting a fallback, and
    /// (because a fallback suppresses it) hide the restart the new move
    /// is waiting for. Carrying the root makes the snapshot
    /// self-invalidating: it applies only while that root is still the
    /// chosen one.
    pub cache_root_fallback: Option<(std::path::PathBuf, String)>,
    /// Serializes [`crate::commands::storage::set_cache_location`].
    ///
    /// That command reads the pending-move marker, copies a whole cache
    /// tree, then writes the marker back — a sequence with awaits all
    /// the way through. Two calls with different destinations would both
    /// pass the read, both copy, and the second write would name the
    /// only destination anyone remembers: the first one's copy of the
    /// entire artwork tree would sit on disk with nothing pointing at
    /// it. The frontend's own busy flag does not help, because it
    /// guards a button and not the IPC surface behind it.
    pub cache_move_lock: Arc<tokio::sync::Mutex<()>>,
    pub app_db: SqlitePool,
    pub profile: Arc<RwLock<Option<ActiveProfile>>>,
    /// DLNA / UPnP MediaServer worker. Always present (the worker
    /// thread is spawned at init even when DLNA is disabled) so the
    /// Settings page can call into it without re-spawning.
    pub dlna: DlnaServer,
    /// MPD protocol server (issue #471). Opt-in, off by default.
    pub mpd: MpdServer,
    /// Wake handle of the v1 sync drain task (Phase 1.f.desktop.4a).
    /// CRUD command sites still call `notify()` after `tx.commit()`,
    /// but since the RFC-005 cutover `crate::sync` is the permanent
    /// stub: the handle is a no-op and no task is spawned for it, in
    /// `startup/` or anywhere else. Kept so those call sites compile
    /// unchanged.
    pub drain: Arc<crate::sync::drain::DrainHandle>,
    /// Mutual-exclusion lock around [`crate::sync::drain::drain_once`].
    /// The background task and the `sync_drain_now` Tauri command
    /// share the same `Arc<Mutex<()>>` so a manual user-driven push
    /// never races a periodic tick (would otherwise read the same
    /// `sync_pending_op` rows and double-send — server absorbs the
    /// duplicates via the `operation_id` UNIQUE but the wasted
    /// round-trip + duplicated `total_sent` accounting is avoidable).
    /// Its only holder, the v1 `commands::sync` module, was removed in
    /// the RFC-005 cutover; nothing reads it now, hence the
    /// `dead_code` allow.
    #[allow(dead_code)]
    pub drain_lock: Arc<tokio::sync::Mutex<()>>,
    /// Mutual-exclusion lock around [`crate::sync::backfill::run_backfill`]
    /// (Phase B.2). Holds for the duration of a backfill pass so a
    /// concurrent Tauri command surfaces `AlreadyRunning` instead of
    /// firing a parallel sweep that would race the same digest +
    /// entity fetches. Independent of [`drain_lock`] — a backfill can
    /// trigger drains internally without deadlocking. Unread since the
    /// RFC-005 cutover, like `drain_lock`.
    #[allow(dead_code)]
    pub backfill_lock: Arc<tokio::sync::Mutex<()>>,
    /// Held for the whole of a profile switch — watchers stopped, pool
    /// swapped, watchers and audio settings restored — and by every
    /// other command that changes or relies on which profile is active
    /// (`deactivate_profile`, `delete_profile`, `reset_app`). The steps
    /// of one switch read the active profile between awaits, and the
    /// pre-migration dialog can keep a switch open for as long as the
    /// user takes: a second switch landing in between replaced the
    /// profile while the first one restored the watchers of the one it
    /// was leaving.
    pub profile_switch_lock: Arc<tokio::sync::Mutex<()>>,
    /// Wake handle of the v1 sync WebSocket subscriber (Phase
    /// 1.f.desktop.4b). A no-op since the RFC-005 cutover, like
    /// `drain`: `crate::sync` is the stub and no subscriber task is
    /// spawned. v2's wake-up socket is `crate::remote::socket`, which
    /// does not go through this handle.
    #[allow(dead_code)]
    pub ws: Arc<crate::sync::ws::SubscribeHandle>,
    /// Plugin SDK runtime. One engine + one shared HTTP client per
    /// process; `Clone` is cheap (wraps the inner `Arc`). The offline
    /// probe is wired to [`crate::offline::is_offline`] so plugin
    /// HTTP calls short-circuit on the same flag as Deezer / Last.fm
    /// / LRCLIB.
    pub plugins: PluginRuntime,
    /// Per-plugin serialisation locks. Used by
    /// [`crate::commands::plugins`] to make the manifest-existence
    /// check + the `app_setting` upsert in `set_plugin_enabled`
    /// atomic against a concurrent `uninstall_plugin` for the same
    /// id — otherwise the enable toggle could observe a present
    /// manifest, then the uninstall removes the install dir + drops
    /// the row, then the toggle's INSERT lands as an orphan.
    ///
    /// Held while async work runs, so the inner lock is
    /// `tokio::sync::Mutex`. The map itself is also a tokio mutex
    /// because insertions happen on the async side and we want to
    /// keep the same lock primitive throughout. Map size is bounded
    /// by how many distinct plugin ids the user ever touches in
    /// one session — sub-dozen for v1.5.0, no GC needed.
    pub plugin_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// The active remote play queue, if any (RFC-005). Streams its tracks
    /// by URL rather than from `queue_item`; cleared the moment a library
    /// track or a radio stream takes over. Always present — a stock build
    /// simply never populates it (the command that does is `sync_v2`-gated).
    pub remote_playback: crate::remote_playback::RemotePlayback,
    /// Files played without importing them ([`crate::external_playback`]).
    pub external_playback: crate::external_playback::ExternalPlayback,
    /// A channel's episodes ([`crate::podcast::playback`]).
    pub podcast_playback: crate::podcast::playback::PodcastPlayback,
}

/// Pick the profile to activate on startup.
///
/// Priority: the `app.last_profile_id` setting if it still exists,
/// otherwise the most-recently-used profile. Returns `None` only if the
/// table is genuinely empty (should not happen after `bootstrap` has run
/// `create_default_profile`, but handled defensively).
///
/// A free function rather than a method because two callers ask this
/// question and only one of them has an `AppState`: the startup
/// pre-flight ([`crate::db::schema_guard::preflight`]) runs before the
/// event loop, holding nothing but its own handle on `app.db`. If
/// the two ever disagreed, the pre-flight would vet one profile's
/// database and the app would open another.
pub(crate) async fn resolve_target_profile(app_db: &SqlitePool) -> AppResult<Option<i64>> {
    let last_profile_id: Option<String> =
        sqlx::query_scalar("SELECT value FROM app_setting WHERE key = 'app.last_profile_id'")
            .fetch_optional(app_db)
            .await?;

    if let Some(id_str) = last_profile_id {
        if let Ok(id) = id_str.parse::<i64>() {
            let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM profile WHERE id = ?")
                .bind(id)
                .fetch_optional(app_db)
                .await?;
            if exists.is_some() {
                return Ok(Some(id));
            }
        }
    }

    let fallback: Option<i64> =
        sqlx::query_scalar("SELECT id FROM profile ORDER BY last_used_at DESC LIMIT 1")
            .fetch_optional(app_db)
            .await?;

    Ok(fallback)
}

impl AppState {
    /// A state over `app_db` and no active profile, for a test that drives real
    /// code paths through it: what would otherwise need a running Tauri app.
    /// The DLNA and MPD workers are only spawned, never started.
    #[cfg(all(test, feature = "sync_v2"))]
    pub(crate) async fn for_test(root: std::path::PathBuf, app_db: SqlitePool) -> Self {
        // One set for the test process, never started: each opens files of its
        // own, and the tests leak their states.
        static SHARED: tokio::sync::OnceCell<(DlnaServer, MpdServer, PluginRuntime)> =
            tokio::sync::OnceCell::const_new();
        let (dlna, mpd, plugins) = SHARED
            .get_or_init(|| async {
                // Off the async context, for the reason `init` gives.
                let plugins =
                    tokio::task::spawn_blocking(|| PluginRuntime::new(RuntimeConfig::default()))
                        .await
                        .expect("plugin runtime join")
                        .expect("plugin runtime");
                (DlnaServer::spawn(), MpdServer::spawn(), plugins)
            })
            .await
            .clone();
        Self {
            paths: AppPaths::from_root(root, None),
            cache_root_fallback: None,
            cache_move_lock: Arc::new(tokio::sync::Mutex::new(())),
            app_db,
            profile: Arc::new(RwLock::new(None)),
            dlna,
            mpd,
            drain: Arc::new(crate::sync::drain::DrainHandle),
            drain_lock: Arc::new(tokio::sync::Mutex::new(())),
            backfill_lock: Arc::new(tokio::sync::Mutex::new(())),
            profile_switch_lock: Arc::new(tokio::sync::Mutex::new(())),
            ws: Arc::new(crate::sync::ws::SubscribeHandle),
            plugins,
            plugin_locks: Arc::new(Mutex::new(HashMap::new())),
            remote_playback: crate::remote_playback::RemotePlayback::default(),
            external_playback: crate::external_playback::ExternalPlayback::default(),
            podcast_playback: crate::podcast::playback::PodcastPlayback::default(),
        }
    }

    /// Initialize the application state during Tauri setup.
    ///
    /// Resolves filesystem paths, ensures the root directories exist, opens
    /// `app.db` (running any pending migrations) and runs a bootstrap pass
    /// so the app always starts with **exactly one active profile**:
    ///
    /// 1. If the `profile` table is empty, a "Default" profile is created
    ///    (directory layout + fresh `data.db`).
    /// 2. The `app.last_profile_id` setting is consulted; if it points to a
    ///    still-existing profile, that profile is activated. Otherwise the
    ///    most-recently-used profile is activated as a fallback.
    pub async fn init(handle: &AppHandle) -> AppResult<Self> {
        let paths = AppPaths::from_handle(handle)?;
        // The app-data root has to exist before `app.db` can be opened,
        // and `app.db` has to be open before the cache root can be read
        // out of it (issue #619) — so this is deliberately not the full
        // `ensure_dirs`, which would create the cache tree at the
        // default location a moment before learning it belongs
        // somewhere else.
        std::fs::create_dir_all(&paths.root)?;

        // One-shot cleanup for the 1.5.0 → 1.5.1 transition: before
        // this release, `ensure_bundled_plugins` copied every bundled
        // plugin into `<app-data>/plugins/<id>/` at boot, wasting
        // ~150 KB per id and confusing users who went folder
        // spelunking (issue #280). The new model resolves bundled
        // plugins directly from `BaseDirectory::Resource`, so any
        // leftover writable copy under `<app-data>/plugins/` is dead
        // weight that ALSO shadows the resource copy on case-
        // insensitive filesystems if `list_installed_plugins` is
        // ever extended to prefer sideloaded on a name collision.
        // Drop them. Idempotent: re-running finds nothing to remove.
        // Logged-only on failure — a stuck cleanup must not block
        // the rest of startup.
        if has_valid_bundled_plugins_dir(&paths) {
            if let Err(e) = cleanup_bundled_plugin_leftovers(&paths).await {
                tracing::warn!(%e, "bundled plugin leftover cleanup failed");
            }
        }

        let app_db = db::app_db::open(&paths.app_db).await?;

        // Now that the setting is readable, settle where the caches
        // live and materialise the layout. A stored choice that cannot
        // be used this session (drive unplugged, share offline) falls
        // back to the default without clearing the choice; the reason
        // is kept so the frontend can say so rather than leaving the
        // user to conclude their artwork was deleted.
        let (paths, cache_root_fallback) =
            crate::commands::storage::resolve_cache_root(paths, &app_db).await;
        paths.ensure_dirs()?;
        crate::commands::storage::cleanup_moved_caches(&paths, &app_db).await;

        // Hydrate the global offline-mode flag from app_setting so
        // any outbound HTTP call honours the persisted preference
        // before the user opens Settings. The flag is process-wide
        // (see `crate::offline`) because offline is a network-stack
        // concern, not per-profile.
        let offline_initial: Option<String> =
            sqlx::query_scalar("SELECT value FROM app_setting WHERE key = 'network.offline_mode'")
                .fetch_optional(&app_db)
                .await
                .ok()
                .flatten();
        crate::offline::set(
            offline_initial
                .map(|v| v == "true" || v == "1")
                .unwrap_or(false),
        );

        // Hydrate the Musixmatch opt-in flag from app_setting. Default
        // off (Musixmatch hits a reverse-engineered private endpoint;
        // not authorised by their ToS). Users who want it enable via
        // `app_setting['lyrics.musixmatch_enabled'] = 'true'` until the
        // v1.6 Settings toggle ships.
        let musixmatch_initial: Option<String> = sqlx::query_scalar(
            "SELECT value FROM app_setting WHERE key = 'lyrics.musixmatch_enabled'",
        )
        .fetch_optional(&app_db)
        .await
        .ok()
        .flatten();
        crate::commands::lyrics::set_musixmatch_enabled(
            musixmatch_initial
                .map(|v| v == "true" || v == "1")
                .unwrap_or(false),
        );

        // Plugin runtime — one per process. The offline probe reads
        // the same `crate::offline` atomic Deezer / Last.fm / LRCLIB
        // do, so flipping the user-facing offline switch reaches
        // plugin HTTP without a separate wiring path.
        //
        // MUST run on `spawn_blocking`: `reqwest::blocking::Client::build`
        // spawns its own internal tokio runtime on a sidecar thread,
        // and reqwest panics ("Cannot drop a runtime in a context
        // where blocking is not allowed") when that construction is
        // attempted from inside an outer async context. Tauri's
        // setup callback hosts the entire `AppState::init`, so the
        // direct call here would tank startup. The blocking task
        // returns a `PluginRuntime` we can move back to the async
        // side — clones share the inner Arc, no second-build pain.
        let probe: waveflow_core::plugin::runtime::OfflineProbe =
            Arc::new(crate::offline::is_offline);
        let plugins = tokio::task::spawn_blocking(move || {
            PluginRuntime::new_with_offline_probe(RuntimeConfig::default(), probe)
        })
        .await
        .map_err(|e| AppError::Other(format!("plugin runtime init join: {e}")))?
        .map_err(|e| AppError::Other(format!("plugin runtime init: {e}")))?;

        let state = Self {
            paths,
            cache_root_fallback,
            cache_move_lock: Arc::new(tokio::sync::Mutex::new(())),
            app_db,
            profile: Arc::new(RwLock::new(None)),
            dlna: DlnaServer::spawn(),
            mpd: MpdServer::spawn(),
            // The stub's no-op handle; no task is ever wired to it
            // (see the field). CRUD command sites `notify()` it
            // harmlessly.
            drain: Arc::new(crate::sync::drain::DrainHandle),
            drain_lock: Arc::new(tokio::sync::Mutex::new(())),
            backfill_lock: Arc::new(tokio::sync::Mutex::new(())),
            profile_switch_lock: Arc::new(tokio::sync::Mutex::new(())),
            ws: Arc::new(crate::sync::ws::SubscribeHandle),
            plugins,
            plugin_locks: Arc::new(Mutex::new(HashMap::new())),
            remote_playback: crate::remote_playback::RemotePlayback::default(),
            external_playback: crate::external_playback::ExternalPlayback::default(),
            podcast_playback: crate::podcast::playback::PodcastPlayback::default(),
        };

        state.bootstrap().await?;

        Ok(state)
    }

    /// Ensure at least one profile exists, then activate the most relevant
    /// one. Called once at the end of [`Self::init`].
    async fn bootstrap(&self) -> AppResult<()> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM profile")
            .fetch_one(&self.app_db)
            .await?;

        if count == 0 {
            self.create_default_profile().await?;
        }

        if let Some(profile_id) = self.resolve_target_profile().await? {
            self.activate_profile(profile_id).await?;
        }
        // A database the pre-flight settled for an open that did not come
        // (the remembered profile changed in between) lets go of its lock.
        db::pre_migration_backup::release_unclaimed();

        Ok(())
    }

    /// Create the built-in "Default" profile: DB row, filesystem layout and
    /// a freshly migrated `data.db`. Invoked only on the very first launch.
    async fn create_default_profile(&self) -> AppResult<()> {
        let now = Utc::now().timestamp_millis();

        let insert = sqlx::query(
            "INSERT INTO profile (name, color_id, avatar_hash, data_dir, created_at, last_used_at)
             VALUES (?, 'emerald', NULL, '', ?, ?)",
        )
        .bind("Default")
        .bind(now)
        .bind(now)
        .execute(&self.app_db)
        .await?;

        let profile_id = insert.last_insert_rowid();
        let rel_dir = AppPaths::profile_rel_dir(profile_id);

        sqlx::query("UPDATE profile SET data_dir = ? WHERE id = ?")
            .bind(&rel_dir)
            .bind(profile_id)
            .execute(&self.app_db)
            .await?;

        self.paths.ensure_profile_dirs(profile_id)?;
        let pool =
            db::profile_db::open(&self.paths.profile_db(profile_id), &self.paths.app_db).await?;
        pool.close().await;

        tracing::info!(profile_id, "created default profile");
        Ok(())
    }

    /// Pick the profile to activate on startup. See
    /// [`resolve_target_profile`] — the free function is the
    /// implementation, so the startup pre-flight can ask the same
    /// question without an `AppState`.
    async fn resolve_target_profile(&self) -> AppResult<Option<i64>> {
        resolve_target_profile(&self.app_db).await
    }

    /// Open (or reopen) the per-profile `data.db` for `profile_id`. If a
    /// profile is currently active, its pool is closed first so that WAL
    /// files can be cleanly checkpointed.
    ///
    /// The previous pool is closed **without** the write lock held —
    /// the close first drains outstanding leases (see
    /// [`ActiveProfile::close_when_idle`]) and then waits for in-flight
    /// queries, which can block for a noticeable fraction of a second
    /// on a busy profile switch. Holding the write lock across that
    /// await would freeze every other command that hits
    /// `state.profile.read().await` for the duration.
    ///
    /// Swapping the epoch under the write lock before draining is what
    /// makes the drain terminate: once the old [`ActiveProfile`] is out
    /// of `self.profile`, no further lease can be issued against it.
    pub async fn activate_profile(&self, profile_id: i64) -> AppResult<()> {
        self.activate_profile_with(profile_id, || {}).await
    }

    /// [`Self::activate_profile`], running `on_swap` under the profile's
    /// write lock, in the same step as the swap: what belongs to the
    /// profile being left and lives outside this state (the engine's held
    /// seek, #1129) is gone before anything can read the new profile, and
    /// not while the old pool drains, which can take seconds. Not run when
    /// the activation fails before the swap.
    pub async fn activate_profile_with(
        &self,
        profile_id: i64,
        on_swap: impl FnOnce() + Send,
    ) -> AppResult<()> {
        self.paths.ensure_profile_dirs(profile_id)?;

        let db_path = self.paths.profile_db(profile_id);
        let pool = db::profile_db::open(&db_path, &self.paths.app_db).await?;

        let previous = {
            let mut guard = self.profile.write().await;
            let previous = guard.take();
            *guard = Some(ActiveProfile::new(profile_id, pool));
            // Drop any remote play session *under the same lock* as the
            // swap, so no concurrent `profile.read()` can observe the new
            // profile alongside the previous one's playback state (queue,
            // cursor) (RFC-005). The fallible setup above runs before the
            // lock, so a failed `ensure_profile_dirs` / `open` still leaves
            // the current session intact. The clear only takes the
            // `remote_playback` mutex briefly and never re-enters the
            // profile lock, so the profile→remote_playback order is
            // consistent and deadlock-free.
            self.remote_playback.clear();
            // The files' queue reads the profile's repeat mode and is
            // checked against its library: it goes with the profile too.
            self.external_playback.clear();
            // A channel's episodes are that profile's rows.
            self.podcast_playback.clear();
            // Its shares too: a locator resolved from here on must not
            // reach a share of the profile left, even under the same uuid
            // (#1143). The new profile's own are read by
            // `netlib::reload_active` once the swap is done.
            crate::netlib::profile_changed(Some(profile_id));
            on_swap();
            previous
        };
        // Before the drain, which may take seconds: the new profile's view is up from
        // now on, and must not hear about the old one's downloads.
        crate::podcast::download::profile_changed(profile_id);
        if let Some(previous) = previous {
            // The enrichment pass holds its lease for as long as the
            // library takes; it stops at its next album instead of being
            // waited out (see `stop_for_profile_change`).
            crate::commands::enrichment::stop_for_profile_change();
            previous.close_when_idle().await;
        }
        // Its podcast switch and its channels are not the last one's.
        crate::podcast::schedule::profile_changed();

        Ok(())
    }

    /// Close the active profile pool, if any, leaving no profile active.
    /// Waits for outstanding leases first, same as [`Self::activate_profile`].
    pub async fn deactivate_profile(&self) {
        let previous = {
            let mut guard = self.profile.write().await;
            let previous = guard.take();
            // Same reason as activate_profile: no remote session may outlive
            // the profile whose tracks it points at (RFC-005). Cleared under
            // the profile write lock so the session and the profile go away
            // together; the clear only touches the `remote_playback` mutex,
            // never the profile lock, so the ordering stays deadlock-free.
            self.remote_playback.clear();
            // The files' queue reads the profile's repeat mode and is
            // checked against its library: it goes with the profile too.
            self.external_playback.clear();
            // A channel's episodes are that profile's rows.
            self.podcast_playback.clear();
            // And its shares, which no profile has now.
            crate::netlib::profile_changed(None);
            previous
        };
        if let Some(previous) = previous {
            crate::commands::enrichment::stop_for_profile_change();
            previous.close_when_idle().await;
        }
    }

    /// Return a leased handle on the active profile's pool, or an error
    /// if none is active. The pool is cheap to clone (it's an `Arc`
    /// internally).
    ///
    /// The returned [`ProfilePool`] holds a lease: a concurrent profile
    /// switch will not close this pool while the handle is alive (issue
    /// #332). Keep it alive for as long as you query — binding it to `_`
    /// releases it immediately.
    ///
    /// **The guarantee is time-bounded, not absolute.** The drain gives
    /// up after [`LEASE_DRAIN_TIMEOUT`] and closes the pool anyway, so a
    /// command that holds a lease longer than that across a switch can
    /// still hit `PoolClosed` — it just logs a WARN first. Commands
    /// running well past that (a full library scan) must keep tolerating
    /// the error; what the lease buys is that ordinary multi-step
    /// commands no longer race the close at all.
    #[allow(dead_code)]
    pub async fn require_profile_pool(&self) -> AppResult<ProfilePool> {
        let guard = self.profile.read().await;
        guard
            .as_ref()
            .map(ActiveProfile::lease)
            .ok_or(AppError::NoActiveProfile)
    }

    /// Like [`Self::require_profile_pool`], but refuses to hand out the
    /// lease when `expected` names a profile that is no longer the
    /// active one (issue #485).
    ///
    /// This is the only place that can close the write-to-the-wrong-profile
    /// window. A frontend guard ("is the profile still the one I captured?")
    /// necessarily runs *before* its `invoke` crosses the IPC boundary, so a
    /// `switch_profile` landing in between still redirects the write. Here the
    /// comparison and the lease happen under **one** acquisition of the same
    /// lock `switch_profile` takes to swap the pool, so there is no window at
    /// all: either the profile still matches and the lease pins it open, or the
    /// call fails.
    ///
    /// `expected: None` opts out and behaves exactly like
    /// [`Self::require_profile_pool`] — for callers with no profile in mind
    /// (a fresh user action against whatever is active right now).
    pub async fn require_profile_pool_for(&self, expected: Option<i64>) -> AppResult<ProfilePool> {
        self.require_profile_pool_with_id(expected)
            .await
            .map(|(pool, _)| pool)
    }

    /// [`Self::require_profile_pool_for`], with the id of the profile the
    /// lease belongs to — read under the same lock, so it names the
    /// profile the caller writes into even when `expected` is `None`.
    pub async fn require_profile_pool_with_id(
        &self,
        expected: Option<i64>,
    ) -> AppResult<(ProfilePool, i64)> {
        lease_profile(&self.profile, expected).await
    }

    /// Return the active profile id, or an error if none is active.
    ///
    /// For a caller that needs the id alone, or that pins its pool to it
    /// afterwards through [`Self::require_profile_pool_for`]. A caller
    /// that needs the pool too takes both from
    /// [`Self::require_profile_snapshot`] instead.
    pub async fn require_profile_id(&self) -> AppResult<i64> {
        let guard = self.profile.read().await;
        guard
            .as_ref()
            .map(|p| p.profile_id)
            .ok_or(AppError::NoActiveProfile)
    }

    /// Atomic snapshot of the active profile's `(pool, profile_id)` under
    /// a single lock acquisition. Prefer this over separate
    /// `require_profile_pool` + `require_profile_id` calls when a command
    /// needs both: two separate awaits can straddle a `switch_profile`
    /// and pair one profile's pool with another profile's id (and any
    /// path derived from it, e.g. `profile_artwork_dir`).
    ///
    /// The pool half carries a lease — see [`Self::require_profile_pool`].
    pub async fn require_profile_snapshot(&self) -> AppResult<(ProfilePool, i64)> {
        let guard = self.profile.read().await;
        guard
            .as_ref()
            .map(|p| (p.lease(), p.profile_id))
            .ok_or(AppError::NoActiveProfile)
    }
}

// `BUNDLED_PLUGINS` + `is_bundled_plugin` moved to
// `waveflow_core::plugin` so `PluginPaths` can route bundled ids to
// the resource dir without re-importing app-layer state. Callers
// inside `crate::commands::plugins` now `use waveflow_core::plugin::is_bundled_plugin;`.

/// One-shot cleanup of pre-1.5.1 leftovers: drop any subdir of
/// `<app-data>/plugins/` whose name is in
/// [`waveflow_core::plugin::BUNDLED_PLUGINS`]. Before this release,
/// `ensure_bundled_plugins` copied every bundled .wasm + manifest
/// into the writable app-data tree at boot; the new model resolves
/// them straight from `BaseDirectory::Resource` so those copies are
/// dead weight (~150 KB per id) that ALSO confused users who went
/// folder spelunking (issue #280). Idempotent: a 1.5.1 fresh install
/// finds no leftovers and does nothing.
///
/// FS ops run on `spawn_blocking` — `remove_dir_all` on a multi-MB
/// plugin tree (future bundled plugins with assets, or a Web Radio
/// embedding a SQLite seed) can stretch into double-digit ms and
/// we don't want to tie up a tokio worker during boot.
fn has_valid_bundled_plugins_dir(paths: &AppPaths) -> bool {
    matches!(
        paths.bundled_plugins_dir.as_deref(),
        Some(path) if path.exists() && path.is_dir()
    )
}

async fn cleanup_bundled_plugin_leftovers(paths: &AppPaths) -> AppResult<()> {
    let Some(bundled_root) = paths.bundled_plugins_dir.clone() else {
        return Ok(());
    };
    let plugins_root = paths.plugin_paths().plugins_root;
    tokio::task::spawn_blocking(move || -> AppResult<()> {
        if !(bundled_root.exists() && bundled_root.is_dir()) {
            tracing::warn!(
                path = %bundled_root.display(),
                "bundled plugins resource dir unavailable; preserving app-data bundled plugin fallback",
            );
            return Ok(());
        }
        for id in waveflow_core::plugin::BUNDLED_PLUGINS {
            let leftover = plugins_root.join(id);
            match std::fs::remove_dir_all(&leftover) {
                Ok(()) => {
                    tracing::info!(plugin_id = %id, "removed pre-1.5.1 bundled plugin leftover");
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(AppError::Io(e)),
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| AppError::Other(format!("bundled plugin cleanup join: {e}")))?
}

/// Decide whether a caller that expected `expected` may act on the
/// currently-`active` profile. Split out of
/// [`AppState::require_profile_pool_for`] so the rule is unit-testable —
/// `AppState` needs an `AppHandle` and can't be built in a test.
///
/// Note what this does *not* cover: the value of the check comes from
/// the caller evaluating it while holding the profile lock, which is a
/// property of the call site, not of this function.
fn check_expected_profile(active: Option<i64>, expected: Option<i64>) -> AppResult<()> {
    match expected {
        // No expectation: act on whatever is active.
        None => Ok(()),
        Some(expected) if active == Some(expected) => Ok(()),
        Some(expected) => Err(AppError::ProfileChanged { expected, active }),
    }
}

/// [`AppState::require_profile_pool_with_id`] on the profile slot itself,
/// so a caller that is handed the slot rather than the whole `AppState`
/// — a setting command's body, driven by a test — takes the same check
/// under the same lock.
pub(crate) async fn lease_profile(
    slot: &RwLock<Option<ActiveProfile>>,
    expected: Option<i64>,
) -> AppResult<(ProfilePool, i64)> {
    let guard = slot.read().await;
    check_expected_profile(guard.as_ref().map(|p| p.profile_id), expected)?;
    guard
        .as_ref()
        .map(|p| (p.lease(), p.profile_id))
        .ok_or(AppError::NoActiveProfile)
}

/// Run `f` only while `profile_id` is the active profile (`None`: while
/// none is), under the profile lock a switch takes for writing.
///
/// For a setting that is applied to process-wide state after it was saved
/// into a profile (issue #996): `switch_profile` swaps the pool under the
/// write half of this lock and restores the next profile's settings after
/// it, so either the pool has not been swapped yet and `f` runs before
/// that restore, or it has and `f` is skipped — it never lands on top of
/// the next profile's values. Returns `None` when skipped.
pub(crate) async fn while_profile_is<R>(
    slot: &RwLock<Option<ActiveProfile>>,
    profile_id: Option<i64>,
    f: impl FnOnce() -> R,
) -> Option<R> {
    let guard = slot.read().await;
    (guard.as_ref().map(|p| p.profile_id) == profile_id).then(f)
}

#[cfg(test)]
mod expected_profile_tests;

#[cfg(test)]
mod lease_tests;

#[cfg(test)]
mod transaction_tests;
