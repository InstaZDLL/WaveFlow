//! WaveSync, the app's half (RFC-010): hosting or joining a session over
//! the LAN listener of [`waveflow_core::lan`], and keeping the interface told.
//!
//! The protocol is the core's ([`waveflow_core::wavesync`]): the host's
//! [`Host`](waveflow_core::wavesync::Host) is the only writer, every guest
//! holds a [`Replica`](waveflow_core::wavesync::Replica). This module owns
//! the rest: the connections, the admission (the code, then the host's
//! approval), the participants' tokens, the tracks of this library put in the
//! queue, and the [`View`] the interface draws from, emitted as
//! [`CHANGED_EVENT`] after every change.
//!
//! ## One playback, the host's
//!
//! During a session the host's own play queue is the shared queue
//! ([`mirror`]): its ordinary gestures feed it. The guests hear what the
//! host plays, streamed from the host by range ([`stream`]) and placed on
//! the host's position ([`follow`]); their own playback steps aside, and
//! their controls go through the host ([`control`]). The guests' own tracks
//! in the queue come in a later step.
//!
//! ## Handing the session over
//!
//! The host may hand the session to a guest ([`handover`], lot 7): the guest
//! accepts, opens a listener of its own, and the host hands it the session
//! with the tokens it kept, then leaves; the other guests come back to the
//! new host as after a dropped connection.
//!
//! ## Locks
//!
//! One `std::sync::Mutex` over the whole state, never held across an await:
//! a connection's messages go out through a channel its writer task drains,
//! so sending is a call, not a wait; the channel counts what waits and cuts
//! a peer that stops reading ([`outbox`]). Every task names the
//! session it belongs to ([`Inner::generation`]); a task of a session that
//! has since ended changes nothing.
//!
//! ## What never reaches the log
//!
//! The code, the tokens, an invitation, a participant's name, a track's
//! title: a line names a participant by its number and an entry by its id
//! ([invariant](../../../../docs/architecture/invariants.md#no-secret-reaches-the-log)).

mod announce;
mod control;
mod covers;
mod entries;
mod follow;
mod guest;
mod guests;
mod handover;
mod host;
mod mirror;
mod next;
mod outbox;
mod stream;
mod view;

pub use control::{
    forward_if_following, guest_control, refuse_own_playback, refuse_time_change, Control,
};
pub use guests::{
    host_handed_off, host_prepare_next, host_turn, next_is_a_guests, note_next_offered, HandOff,
    Turn,
};
pub use next::guest_prepare_next;
pub use stream::{open as open_stream, release_stalled_reads, LOCATOR_SOURCE};

use std::sync::{Mutex, MutexGuard, PoisonError};

use futures::StreamExt;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio_tungstenite::tungstenite::Message;
use waveflow_core::lan::handshake::HandshakeRefusal;
use waveflow_core::wavesync::Refusal;

use crate::error::{AppError, AppResult, ShownKind};

pub use guest::Discovered;
pub use view::View;

/// What the listener is for: a code shown for WaveSync opens nothing else.
pub const CONTEXT: &str = "wavesync";

/// The mDNS service a hosted session is advertised under.
pub const SERVICE: &str = "_wavesync._tcp.local.";

/// Sent with the [`View`] after every change.
pub const CHANGED_EVENT: &str = "wavesync:changed";

/// How long a guest waits for the host to answer a request.
const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The profile setting _Allow private VPN addresses_ (Settings, off by
/// default in `settingsRegistry.ts`).
const VPN_SETTING: &str = "wavesync.allow_private_vpn";

/// Whether the user lets WaveSync use the shared block a private mesh VPN
/// numbers its devices from (RFC-010 decision 1): read from the active
/// profile when a session starts, joins or looks around, so a session keeps
/// the rule it began with. A setting that cannot be read counts as off.
async fn allow_private_vpn(app: &AppHandle) -> bool {
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return false;
    };
    let Ok(pool) = state.require_profile_pool().await else {
        return false;
    };
    let raw: Option<String> = sqlx::query_scalar("SELECT value FROM profile_setting WHERE key = ?")
        .bind(VPN_SETTING)
        .fetch_optional(&*pool)
        .await
        .ok()
        .flatten();
    matches!(raw.as_deref(), Some("true") | Some("1"))
}

/// Why the last session ended, for the interface to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EndReason {
    /// This machine ended the session it hosted.
    Ended,
    /// This machine left the session it had joined.
    Left,
    /// The host ended the session.
    HostEnded,
    /// The connection to the host was lost.
    HostLeft,
    /// The host removed this participant.
    Removed,
    /// The host did not let this participant in.
    Refused,
    /// The host runs another version of WaveSync.
    Incompatible,
    /// The session was full.
    Full,
    /// Offline mode came on.
    Offline,
    /// Another profile became active.
    ProfileChanged,
    /// The host's state and this replica disagreed.
    Diverged,
    /// This machine handed the session it hosted to a guest (lot 7).
    HandedOver,
}

/// The process-wide WaveSync state, managed by Tauri.
#[derive(Default)]
pub struct WaveSync {
    inner: Mutex<Inner>,
    /// The other addresses each session found by the last look around
    /// advertised, keyed by the one shown: a join that cannot reach that one
    /// tries them in turn ([`WaveSync::join`]).
    alternatives: Mutex<std::collections::HashMap<std::net::SocketAddr, Vec<std::net::SocketAddr>>>,
}

#[derive(Default)]
struct Inner {
    session: Option<Session>,
    /// Names the session now running: bumped at every start, join and end,
    /// so a task of an older one can tell.
    generation: u64,
    last_end: Option<EndReason>,
}

enum Session {
    Host(Box<host::HostSide>),
    Guest(Box<guest::GuestSide>),
}

use outbox::{write_loop, Tx};

impl WaveSync {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the interface draws.
    pub fn view(&self) -> View {
        static REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let inner = self.lock();
        let mut view = view::build(&inner);
        view.revision = REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        view
    }

    fn emit(&self, app: &AppHandle) {
        let _ = app.emit(CHANGED_EVENT, self.view());
    }

    /// End whatever runs, for `reason`: offline mode, a profile switch, the
    /// user. Nothing happens when nothing runs.
    pub fn end(&self, app: &AppHandle, reason: EndReason) {
        self.end_session(app, reason, None);
    }

    /// End the session `generation` for `reason`, and none started since.
    pub(super) fn end_if(&self, app: &AppHandle, generation: u64, reason: EndReason) {
        self.end_session(app, reason, Some(generation));
    }

    fn end_session(&self, app: &AppHandle, reason: EndReason, generation: Option<u64>) {
        let ended = {
            let mut inner = self.lock();
            if generation.is_some_and(|g| g != inner.generation) {
                return;
            }
            let had = match inner.session.take() {
                Some(Session::Host(mut side)) => {
                    side.end();
                    release_time(app);
                    true
                }
                Some(Session::Guest(side)) => {
                    side.leave();
                    follow::stop(app, &side.follow);
                    true
                }
                None => false,
            };
            // Bumped even with no session: a start or a join still on its way
            // (the listener starting, the exchange running) installs nothing
            // once offline mode or a profile switch has come in between.
            inner.generation += 1;
            if had {
                inner.last_end = Some(reason);
            }
            had
        };
        if ended {
            tracing::info!(?reason, "wavesync: session ended");
            self.emit(app);
        }
    }

    /// Forget why the last session ended, once the interface has said it.
    pub fn dismiss(&self, app: &AppHandle) {
        self.lock().last_end = None;
        self.emit(app);
    }
}

/// A session plays at 1× and untransposed, on the host as on the guests: its
/// anchor's clock is the source's own time, and a guest at another speed
/// would drift from it and be put back again and again. The user's settings
/// are left as they are and come back with [`release_time`].
fn hold_time(app: &AppHandle) {
    if let Some(engine) = app.try_state::<std::sync::Arc<crate::audio::AudioEngine>>() {
        let shared = engine.shared();
        let before = shared.playback_speed();
        if shared.hold_session_time() {
            crate::audio::decoder::announce_speed(app, before, shared.playback_speed());
        }
    }
}

/// The session is over: this machine's own speed and transposition again.
fn release_time(app: &AppHandle) {
    if let Some(engine) = app.try_state::<std::sync::Arc<crate::audio::AudioEngine>>() {
        let shared = engine.shared();
        let before = shared.playback_speed();
        if shared.release_session_time() {
            crate::audio::decoder::announce_speed(app, before, shared.playback_speed());
        }
    }
}

/// End the session if offline mode just came on: a guest's connection is
/// outbound, and a session is one thing (RFC-010 decision 8).
pub fn offline_changed(app: &AppHandle) {
    if crate::offline::is_offline() {
        if let Some(ws) = app.try_state::<WaveSync>() {
            ws.end(app, EndReason::Offline);
        }
    }
}

/// End the session before another profile becomes active: the entries are
/// the old profile's tracks.
pub fn profile_changing(app: &AppHandle) {
    if let Some(ws) = app.try_state::<WaveSync>() {
        ws.end(app, EndReason::ProfileChanged);
    }
}

/// Wait out a profile switch under way, and keep the next one out until
/// the guard is dropped: the session's generation is read under it, so a
/// session never starts on a profile that is going and runs on the one that
/// comes, and a switch that starts later ends it. Held only while the
/// generation is read, never over the network.
///
/// Refused when no profile is active once the switch is waited out: a
/// session asked for before the profile was closed would otherwise start
/// with no queue to mirror and no tracks to offer.
async fn after_profile_switch(
    app: &AppHandle,
) -> AppResult<Option<tokio::sync::OwnedMutexGuard<()>>> {
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return Ok(None);
    };
    with_a_profile(state.profile_switch_lock.clone(), &state.profile)
        .await
        .map(Some)
}

/// The switch lock, once a profile is active under it.
async fn with_a_profile<P>(
    switch: std::sync::Arc<tokio::sync::Mutex<()>>,
    profile: &tokio::sync::RwLock<Option<P>>,
) -> AppResult<tokio::sync::OwnedMutexGuard<()>> {
    let held = switch.lock_owned().await;
    if profile.read().await.is_none() {
        return Err(AppError::NoActiveProfile);
    }
    Ok(held)
}

fn refuse_offline() -> AppResult<()> {
    if crate::offline::is_offline() {
        return Err(AppError::shown(
            ShownKind::WavesyncOffline,
            "Offline mode is on: WaveSync is off.",
        ));
    }
    Ok(())
}

/// The sentence for a refusal of the host's.
fn refusal_error(reason: Refusal) -> AppError {
    let (kind, message) = match reason {
        Refusal::SessionFull => (ShownKind::WavesyncSessionFull, "The session is full."),
        Refusal::QueueFull => (ShownKind::WavesyncQueueFull, "The queue is full."),
        Refusal::EntryGone => (
            ShownKind::WavesyncEntryGone,
            "That track is no longer in the queue.",
        ),
        Refusal::NotShareable | Refusal::TooLarge | Refusal::InvalidEntry => (
            ShownKind::WavesyncNotShareable,
            "That track cannot be shared.",
        ),
        Refusal::ProtocolMismatch => (
            ShownKind::WavesyncIncompatible,
            "The host runs another version of WaveSync.",
        ),
        Refusal::SessionEnded => (ShownKind::WavesyncNoSession, "The session has ended."),
        Refusal::InvalidName => (ShownKind::WavesyncNameRequired, "A name is needed."),
        Refusal::NotAllowed
        | Refusal::UnknownParticipant
        | Refusal::DuplicateEntry
        | Refusal::NothingToPlay => (
            ShownKind::WavesyncNotAllowed,
            "The session does not allow that.",
        ),
    };
    AppError::shown(kind, message)
}

/// The sentence for a failed join.
fn join_error(error: waveflow_core::lan::client::JoinError) -> AppError {
    use waveflow_core::lan::client::JoinError;
    match error {
        JoinError::NotPrivate => AppError::shown(
            ShownKind::WavesyncNotPrivate,
            "That address is not on the local network.",
        ),
        JoinError::Unreachable | JoinError::TimedOut | JoinError::Tls | JoinError::Closed => {
            AppError::shown(ShownKind::WavesyncUnreachable, "The host does not answer.")
        }
        JoinError::Protocol => AppError::shown(
            ShownKind::WavesyncIncompatible,
            "The host runs another version of WaveSync.",
        ),
        JoinError::FingerprintMismatch => AppError::shown(
            ShownKind::WavesyncFingerprint,
            "The host is not the one the invitation names.",
        ),
        JoinError::CodeRejected => {
            AppError::shown(ShownKind::WavesyncCodeRejected, "The code did not match.")
        }
        JoinError::Refused(reason, wait) => match reason {
            HandshakeRefusal::WrongCode | HandshakeRefusal::Malformed => {
                AppError::shown(ShownKind::WavesyncCodeRejected, "The code did not match.")
            }
            HandshakeRefusal::RetryLater => {
                let seconds = wait.unwrap_or(1_000).div_ceil(1_000).max(1);
                AppError::shown(
                    ShownKind::WavesyncRetryLater,
                    format!("Too many wrong codes: wait {seconds} s."),
                )
                .with_param("seconds", seconds.to_string())
            }
            HandshakeRefusal::Closed => AppError::shown(
                ShownKind::WavesyncClosed,
                "The host is not letting anyone in.",
            ),
            HandshakeRefusal::Expired => AppError::shown(
                ShownKind::WavesyncCodeExpired,
                "The host drew a new code: ask for it.",
            ),
            HandshakeRefusal::Context | HandshakeRefusal::Version => AppError::shown(
                ShownKind::WavesyncIncompatible,
                "The host runs another version of WaveSync.",
            ),
        },
    }
}

/// A JSON message as a text frame.
fn text<T: Serialize>(message: &T) -> Message {
    Message::text(waveflow_core::wavesync::wire::encode(message))
}

/// The next text frame of `stream`, skipping control and binary frames;
/// `None` once it closes.
async fn next_text<S>(stream: &mut S) -> Option<String>
where
    S: futures::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match stream.next().await? {
            Ok(Message::Text(text)) => return Some(text.as_str().to_owned()),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => continue,
        }
    }
}

/// The name a participant shows, or the error for an empty one.
fn display_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::shown(
            ShownKind::WavesyncNameRequired,
            "A name is needed.",
        ));
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests;
