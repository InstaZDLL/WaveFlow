//! Joining a session: discovery, the connection, the replica, requests.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::Serialize;
use tauri::{AppHandle, Manager};
use tokio::sync::oneshot;
use waveflow_core::lan::address::PeerFilter;
use waveflow_core::lan::cert::Fingerprint;
use waveflow_core::lan::client;
use waveflow_core::lan::code::Code;
use waveflow_core::lan::mdns::{Browser, Event};
use waveflow_core::wavesync::frame::{Frame, ReadFailure, ReadRequest};
use waveflow_core::wavesync::wire::{decode_host, GuestMessage, HostMessage, Outcome, WireError};
use waveflow_core::wavesync::{
    Action, EntryId, Op, ParticipantId, Refusal, Replica, Secret, Sequenced, PROTOCOL_VERSION,
};

use tokio_tungstenite::tungstenite::Message;

use super::{
    display_name, join_error, refusal_error, refuse_offline, text, write_loop, EndReason, Session,
    Tx, WaveSync, ANSWER_TIMEOUT, CONTEXT, SERVICE,
};
use crate::error::{AppError, AppResult, ShownKind};

/// The most own tracks remembered: every one the host can hold of a guest's
/// (its cap on them) and the played part the session shows.
const MAX_OWN_KEPT: usize =
    waveflow_core::wavesync::MAX_UPCOMING + waveflow_core::wavesync::MAX_PLAYED_KEPT;

/// Reads of this machine's tracks the host may have in flight here.
const MAX_SERVING: usize = 8;

/// One of the host's reads of this machine's tracks being served, within
/// [`MAX_SERVING`]; given back when dropped. Covers are counted apart
/// ([`super::covers::CoverSlot`]).
struct Serving(Arc<AtomicUsize>);

impl Serving {
    fn take(serving: &Arc<AtomicUsize>) -> Option<Self> {
        if serving.fetch_add(1, Ordering::AcqRel) >= MAX_SERVING {
            serving.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(Arc::clone(serving)))
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// How long discovery listens before answering.
const DISCOVERY: Duration = Duration::from_millis(2_500);

/// Most sessions discovery lists: a LAN has a handful, and a network that
/// answers with more is not one to list in full.
const MAX_DISCOVERED: usize = 12;

/// How long the host may say nothing before the connection is taken for
/// dropped: it answers a ping every 2 s, so this is several answers lost,
/// a Wi-Fi gone without the socket being closed.
const HOST_SILENCE: Duration = Duration::from_secs(10);

/// How long a guest whose connection dropped tries to come back before the
/// session is lost for it (lot 7).
const COME_BACK_FOR: Duration = Duration::from_secs(5 * 60);

/// The first wait between two tries to come back, doubled up to the last.
const COME_BACK_FIRST_WAIT: Duration = Duration::from_secs(1);
const COME_BACK_LONGEST_WAIT: Duration = Duration::from_secs(10);

/// Where the host was reached, for coming back to it: the address that
/// answered, its certificate, and the address rule of the join.
#[derive(Debug, Clone)]
pub(super) struct Link {
    pub addr: SocketAddr,
    pub pin: Fingerprint,
    pub filter: PeerFilter,
    /// The host's other addresses the join knew (an invitation's, the
    /// advertisement's), tried after `addr` when coming back: over a VPN,
    /// which multicast does not cross, they are all there is to try.
    pub others: Vec<SocketAddr>,
}

type HostStream = futures::stream::SplitStream<
    tokio_tungstenite::WebSocketStream<waveflow_core::lan::client::ClientStream>,
>;

pub(super) struct GuestSide {
    tx: Tx,
    /// Where the host is, for coming back after a drop.
    link: Link,
    /// What the host gave this machine to come back with, once let in.
    /// Never logged: `Secret` prints as a placeholder.
    token: Option<Secret>,
    /// Since when the connection is lost and being made again.
    pub reconnecting: Option<Instant>,
    /// `None` until the host has let this machine in.
    pub replica: Option<Replica>,
    pub me: Option<ParticipantId>,
    next_request: u32,
    waiting: HashMap<u32, oneshot::Sender<Outcome>>,
    /// Following the host's playback: the clock, the track loaded here.
    pub follow: super::follow::FollowState,
    /// This library's tracks in the shared queue, which the host reads from
    /// here (lot 4).
    pub own: HashMap<EntryId, super::entries::OwnTrack>,
    /// Those this machine asked to add and the host has not confirmed yet:
    /// kept while ops for other changes arrive before theirs.
    pub pending_own: HashSet<EntryId>,
    /// The own tracks in the order they were added, the oldest first: which
    /// to forget first once there are more than the host can hold.
    pub own_order: std::collections::VecDeque<EntryId>,
    /// The host's reads of them still being served.
    serving: Arc<AtomicUsize>,
    /// The covers of them the host asked for still being served.
    serving_covers: Arc<AtomicUsize>,
    /// The covers of the entries this machine does not own (lot 6).
    pub covers: super::covers::CoverStore,
    /// The host's offer to host the session, while it is answered (lot 7).
    pub hand_over: Option<super::handover::Offered>,
}

/// The entries `ops` take out of the queue.
fn removed(ops: &[Sequenced]) -> Vec<EntryId> {
    ops.iter()
        .filter_map(|s| match &s.op {
            Op::EntryRemoved { entry } => Some(*entry),
            _ => None,
        })
        .collect()
}

/// Forget `entries` of this machine's tracks: a read of one is refused.
fn revoke(
    own: &mut HashMap<EntryId, super::entries::OwnTrack>,
    pending: &mut HashSet<EntryId>,
    entries: impl IntoIterator<Item = EntryId>,
) {
    for entry in entries {
        own.remove(&entry);
        pending.remove(&entry);
    }
}

impl GuestSide {
    /// Queue `message` for the host.
    pub fn send(&self, message: tokio_tungstenite::tungstenite::Message) {
        let _ = self.tx.send(message);
    }

    /// Stop serving `entries`: they were taken out of the queue, which is
    /// not the same as being outside the part of it the session shows.
    pub(super) fn revoke_own(&mut self, entries: impl IntoIterator<Item = EntryId>) {
        revoke(&mut self.own, &mut self.pending_own, entries);
    }

    /// Forget the own tracks that left the queue, but not those still on
    /// their way into it.
    ///
    /// One missing from the replica may only be outside the part of the
    /// host's queue the session shows: the host keeps a guest's tracks
    /// beyond it, and asks for their bytes when their turn comes. Nothing
    /// says when one is gone for good, so they are forgotten only past the
    /// most the host can hold of them, the oldest first.
    fn prune_own(&mut self) {
        let Some(replica) = self.replica.as_ref() else {
            return;
        };
        let state = replica.state();
        // Pending until the host's queue shows it: its answer comes before
        // the op that adds it, and the host may read it in between.
        self.pending_own
            .retain(|entry| state.index_of(*entry).is_none());
        let mut excess = self.own.len().saturating_sub(MAX_OWN_KEPT);
        let mut kept = std::collections::VecDeque::with_capacity(self.own_order.len());
        while let Some(entry) = self.own_order.pop_front() {
            if !self.own.contains_key(&entry) {
                continue;
            }
            if excess > 0 && !self.pending_own.contains(&entry) && state.index_of(entry).is_none() {
                self.own.remove(&entry);
                excess -= 1;
                continue;
            }
            kept.push_back(entry);
        }
        self.own_order = kept;
    }

    /// The host asks for bytes of one of this machine's tracks: read them off
    /// the session's lock and send them back.
    fn serve(&self, request: ReadRequest) {
        let tx = self.tx.clone();
        let fail = |failure| {
            let _ = tx.send(Message::binary(
                Frame::Fail {
                    req: request.req,
                    failure,
                }
                .encode(),
            ));
        };
        let Some(own) = self.own.get(&request.entry).cloned() else {
            fail(ReadFailure::Gone);
            return;
        };
        if request.offset > own.size {
            fail(ReadFailure::OutOfRange);
            return;
        }
        let span = u64::from(request.len).min(own.size - request.offset);
        let Some(slot) = Serving::take(&self.serving) else {
            fail(ReadFailure::Unavailable);
            return;
        };
        tauri::async_runtime::spawn_blocking(move || {
            let _slot = slot;
            let frame = match super::stream::read_file_span(
                &super::stream::ServedFile {
                    path: own.path,
                    size: own.size,
                    modified: own.modified,
                },
                request.offset,
                span,
            ) {
                Ok(bytes) => Frame::Data {
                    req: request.req,
                    bytes,
                },
                Err(failure) => Frame::Fail {
                    req: request.req,
                    failure,
                },
            };
            let _ = tx.send(Message::binary(frame.encode()));
        });
    }

    /// Turn the host's offer down, or give it up: a listener opened for it
    /// closes.
    pub(super) fn decline_hand_over(&mut self) {
        if let Some(offered) = self.hand_over.take() {
            self.send(text(&GuestMessage::HandOverDeclined {
                offer: offered.offer(),
            }));
        }
    }

    /// Whether this machine is ready to host the session the host offered:
    /// let in, and listening.
    pub(super) fn ready_to_host(&self) -> bool {
        self.replica.is_some()
            && self.me.is_some()
            && matches!(self.hand_over, Some(super::handover::Offered::Ready(..)))
    }

    /// The listener opened to host the session offered.
    pub(super) fn take_opened(&mut self) -> Option<Box<super::host::Opened>> {
        match self.hand_over.take() {
            Some(super::handover::Offered::Ready(_, opened)) => Some(opened),
            other => {
                self.hand_over = other;
                None
            }
        }
    }

    /// This machine hosts the session from now on (lot 7): the old host's
    /// connection and reads end, what the player holds of its track plays
    /// on, and the next track the old host's transition prepared is taken
    /// back, with the transition.
    pub(super) fn release_for_hosting(&mut self, app: &AppHandle) {
        self.tx.cut();
        if let Some(port) = self.follow.port.take() {
            super::stream::close(&port);
        }
        if let Some(engine) = app.try_state::<Arc<crate::audio::AudioEngine>>() {
            super::next::release(engine.shared());
            if let Some(prepared) = self.follow.prepared.take() {
                let _ = engine.send(crate::audio::engine::AudioCmd::ClearNextTrack {
                    after: prepared.after_track,
                });
            }
        }
        self.follow.handed.clear();
    }

    /// Say goodbye to the host; dropping the side closes the connection.
    pub fn leave(&self) {
        let _ = self.tx.send(text(&GuestMessage::Request {
            req: 0,
            action: Action::Leave,
        }));
    }
}

/// A session another machine advertises.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Discovered {
    /// The session's name, as its host advertises it.
    pub name: String,
    /// The host's name.
    pub host: String,
    /// Where to join it.
    pub address: String,
    pub fingerprint: Option<String>,
}

impl WaveSync {
    /// The sessions advertised on the network, after listening a moment.
    pub async fn discover(&self, app: &AppHandle) -> AppResult<Vec<Discovered>> {
        refuse_offline()?;
        let filter = PeerFilter::for_this_machine(super::allow_private_vpn(app).await);
        // Offline mode may have come on while the setting was read.
        refuse_offline()?;
        // A host advertises every address it has, a VPN's or a virtual
        // adapter's included. The one to use is on this machine's own subnet,
        // and among several, on the subnet of its best interface
        // ([`best_first`]).
        let own = match self.lock().session.as_ref() {
            Some(Session::Host(side)) => Some(side.fingerprint.to_string()),
            _ => None,
        };
        let mut browser = Browser::start(SERVICE).map_err(|e| {
            tracing::warn!(error = %e, "wavesync: discovery did not start");
            AppError::shown(
                ShownKind::WavesyncUnreachable,
                "Sessions cannot be looked for on this network.",
            )
        })?;
        let mut found: BTreeMap<String, (Discovered, Vec<SocketAddr>)> = BTreeMap::new();
        let _ = tokio::time::timeout(DISCOVERY, async {
            while let Some(event) = browser.next().await {
                match event {
                    Event::Found(service) => {
                        let mut addresses: Vec<SocketAddr> = service
                            .addresses
                            .iter()
                            .copied()
                            .filter(|a| filter.admits(a.ip()))
                            .collect();
                        best_first(&mut addresses);
                        let Some(&addr) = addresses.first() else {
                            continue;
                        };
                        let fingerprint = service.txt.get("fp").cloned();
                        if fingerprint.is_some() && fingerprint == own {
                            continue;
                        }
                        if found.len() >= MAX_DISCOVERED && !found.contains_key(&service.fullname) {
                            continue;
                        }
                        let field = |key: &str| {
                            waveflow_core::wavesync::clean_name(
                                service.txt.get(key).map(String::as_str).unwrap_or_default(),
                            )
                        };
                        found.insert(
                            service.fullname.clone(),
                            (
                                Discovered {
                                    name: field("sn"),
                                    host: field("hn"),
                                    address: addr.to_string(),
                                    fingerprint,
                                },
                                addresses,
                            ),
                        );
                    }
                    Event::Lost { fullname } => {
                        found.remove(&fullname);
                    }
                }
            }
        })
        .await;
        let mut alternatives = self
            .alternatives
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        alternatives.clear();
        Ok(found
            .into_values()
            .map(|(discovered, mut addresses)| {
                let shown = addresses.remove(0);
                if !addresses.is_empty() {
                    alternatives.insert(shown, addresses);
                }
                discovered
            })
            .collect())
    }

    /// Join the session at `target` (an address with its port, or an
    /// invitation link) with `code`, under `name`.
    pub async fn join(
        &self,
        app: &AppHandle,
        target: &str,
        fingerprint: Option<&str>,
        code: Option<&str>,
        name: &str,
    ) -> AppResult<super::View> {
        refuse_offline()?;
        let name = display_name(name)?;
        let switching = super::after_profile_switch(app).await?;
        let asked = {
            let inner = self.lock();
            if inner.session.is_some() {
                return Err(already());
            }
            inner.generation
        };
        drop(switching);
        let target = parse_target(target)?;
        let pin = match fingerprint.filter(|f| !f.is_empty()) {
            Some(f) => Some(f.parse::<Fingerprint>().map_err(|_| invalid_address())?),
            None => target.fingerprint,
        };
        let code = code
            .filter(|c| !c.trim().is_empty())
            .or(target.code.as_deref())
            .and_then(Code::parse)
            .ok_or_else(|| {
                AppError::shown(
                    ShownKind::WavesyncInvalidCode,
                    "That is not a WaveSync code.",
                )
            })?;
        let filter = PeerFilter::for_this_machine(super::allow_private_vpn(app).await);
        // A session found on the network may answer on another of the
        // addresses it advertised (a stale IPv4 in the cache, a live IPv6),
        // and an invitation names every address its host has (its LAN's, a
        // private VPN's): those are tried in turn ([`client::in_turn`]) when
        // one is not the host's answer, and only under the certificate the
        // advertisement or the invitation named, so no other machine can
        // stand in.
        let mut candidates = vec![target.addr];
        if pin.is_some() {
            candidates.extend(target.alternatives.iter().copied());
            if let Some(more) = self
                .alternatives
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&target.addr)
            {
                candidates.extend(more.iter().copied());
            }
        }
        // Offline mode coming on stops the addresses in turn: none more is
        // tried (`Closed` ends them), and the user is told it is offline
        // mode rather than that the host did not answer.
        let code = &code;
        let (joined, reached) = client::in_turn(&candidates, |addr| async move {
            if crate::offline::is_offline() {
                return Err(client::JoinError::Closed);
            }
            client::join(addr, pin, code, CONTEXT, filter).await
        })
        .await;
        refuse_offline()?;
        let joined = joined.map_err(join_error)?;
        let mut others: Vec<SocketAddr> = Vec::new();
        for addr in candidates {
            if addr != reached && !others.contains(&addr) {
                others.push(addr);
            }
        }
        let link = Link {
            addr: reached,
            pin: joined.fingerprint,
            filter,
            others,
        };

        let (sink, stream) = joined.socket.split();
        let (tx, rx) = super::outbox::channel();
        let port = super::stream::ReadPort::new(tx.clone());
        let generation = {
            let mut inner = self.lock();
            if inner.session.is_some() {
                return Err(already());
            }
            // Offline mode may have come on during the exchange, or a profile
            // switch ended "the session" meanwhile: then the connection goes
            // with this scope.
            refuse_offline()?;
            if inner.generation != asked {
                return Err(no_session());
            }
            inner.generation += 1;
            inner.last_end = None;
            let covers = super::covers::CoverStore::new(
                &app.state::<crate::state::AppState>().paths.cache_root,
                inner.generation,
            );
            inner.session = Some(Session::Guest(Box::new(GuestSide {
                tx: tx.clone(),
                link,
                token: None,
                reconnecting: None,
                replica: None,
                me: None,
                next_request: 1,
                waiting: HashMap::new(),
                follow: {
                    let mut follow = super::follow::FollowState::new();
                    follow.port = Some(std::sync::Arc::clone(&port));
                    follow
                },
                own: HashMap::new(),
                own_order: std::collections::VecDeque::new(),
                pending_own: HashSet::new(),
                serving: Arc::default(),
                serving_covers: Arc::default(),
                covers,
                hand_over: None,
            })));
            // In the same critical section as the session, so a join that
            // ended meanwhile cannot put back its port over a newer one.
            super::stream::install(port);
            inner.generation
        };
        tauri::async_runtime::spawn(write_loop(sink, rx));
        let _ = tx.send(text(&GuestMessage::Join {
            protocol: PROTOCOL_VERSION,
            name,
        }));
        tauri::async_runtime::spawn(run(app.clone(), generation, stream, tx.cut_watch()));
        super::follow::spawn(app, generation);
        tracing::info!("wavesync: joined a host, waiting to be let in");
        self.emit(app);
        Ok(self.view())
    }

    /// Ask the host of session `generation` for `action` and wait for its
    /// answer. `Ok(false)` when no answer came in time: the host may still
    /// have applied it.
    pub(super) async fn request(&self, generation: u64, action: Action) -> AppResult<bool> {
        let (req, answer) = {
            let mut inner = self.lock();
            if inner.generation != generation {
                return Err(no_session());
            }
            let Some(Session::Guest(side)) = inner.session.as_mut() else {
                return Err(no_session());
            };
            if side.replica.is_none() {
                return Err(AppError::shown(
                    ShownKind::WavesyncNotAllowed,
                    "The host has not let this machine in yet.",
                ));
            }
            // Nothing would carry it: said now rather than after the wait.
            if side.reconnecting.is_some() {
                return Err(AppError::shown(
                    ShownKind::WavesyncReconnecting,
                    "The connection to the host is being restored.",
                ));
            }
            let req = side.next_request;
            side.next_request += 1;
            let (send, receive) = oneshot::channel();
            side.waiting.insert(req, send);
            let _ = side.tx.send(text(&GuestMessage::Request { req, action }));
            (req, receive)
        };
        match tokio::time::timeout(ANSWER_TIMEOUT, answer).await {
            Ok(Ok(Outcome::Applied { .. })) => Ok(true),
            Ok(Ok(Outcome::Refused { reason })) => Err(refusal_error(reason)),
            // The session ended under the request: its channel went with it.
            Ok(Err(_)) => Err(no_session()),
            Err(_) => {
                // Cleaned in the session that sent it: a newer one may have a
                // request under the same number.
                self.with_guest(generation, |side| side.waiting.remove(&req));
                Ok(false)
            }
        }
    }

    /// Whether the session running is still the one `generation` names, and
    /// a joined one; then `f` on it.
    pub(super) fn with_guest<R>(
        &self,
        generation: u64,
        f: impl FnOnce(&mut GuestSide) -> R,
    ) -> Option<R> {
        let mut inner = self.lock();
        if inner.generation != generation {
            return None;
        }
        match inner.session.as_mut() {
            Some(Session::Guest(side)) => Some(f(side)),
            _ => None,
        }
    }

    /// End the joined session `generation` for `reason`, if it still runs.
    fn guest_ended(&self, app: &AppHandle, generation: u64, reason: EndReason) {
        let ended = {
            let mut inner = self.lock();
            if inner.generation != generation || !matches!(inner.session, Some(Session::Guest(_))) {
                false
            } else {
                if let Some(Session::Guest(side)) = inner.session.take() {
                    super::follow::stop(app, &side.follow);
                }
                inner.generation += 1;
                inner.last_end = Some(reason);
                true
            }
        };
        if ended {
            tracing::info!(?reason, "wavesync: the joined session ended");
            self.emit(app);
        }
    }
}

fn already() -> AppError {
    AppError::shown(
        ShownKind::WavesyncAlreadyInSession,
        "A WaveSync session is already running.",
    )
}

fn no_session() -> AppError {
    AppError::shown(
        ShownKind::WavesyncNoSession,
        "No WaveSync session is running.",
    )
}

fn invalid_address() -> AppError {
    AppError::shown(
        ShownKind::WavesyncInvalidAddress,
        "That is not an address with its port, nor a WaveSync invitation.",
    )
}

/// What to join: an address, and what an invitation adds to it.
#[derive(Debug, PartialEq)]
pub(super) struct Target {
    pub addr: SocketAddr,
    pub fingerprint: Option<Fingerprint>,
    pub code: Option<String>,
    /// The host's other addresses, tried in turn when `addr` does not
    /// answer (an invitation's `alt`).
    pub alternatives: Vec<SocketAddr>,
}

/// `192.168.1.20:43399`, `[fd00::2]:43399`, or an invitation
/// `wavesync://192.168.1.20:43399/?fp=<hex>&code=<CODE>&alt=100.101.1.2:43399`.
/// Only IP literals with their port: a host name would be a DNS lookup
/// nobody asked for. An `alt` that is not one is refused like the address.
/// Read by hand rather than through a URL parser, which would drop a port it
/// takes for its scheme's default.
pub(super) fn parse_target(target: &str) -> AppResult<Target> {
    let target = target.trim();
    let Some(rest) = target.strip_prefix("wavesync://") else {
        let addr = target
            .parse::<SocketAddr>()
            .map_err(|_| invalid_address())?;
        return Ok(Target {
            addr,
            fingerprint: None,
            code: None,
            alternatives: Vec::new(),
        });
    };
    let (authority, query) = match rest.split_once('?') {
        Some((authority, query)) => (authority, query),
        None => (rest, ""),
    };
    let addr = authority
        .trim_end_matches('/')
        .parse::<SocketAddr>()
        .map_err(|_| invalid_address())?;
    let mut fingerprint = None;
    let mut code = None;
    let mut alternatives = Vec::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "fp" => fingerprint = Some(value.parse().map_err(|_| invalid_address())?),
            "code" => code = Some(value.into_owned()),
            // Bounded like the invitation that writes them: a pasted link
            // does not make a join try a hundred addresses.
            "alt" if alternatives.len() < MAX_ALTERNATIVES => {
                let alt: SocketAddr = value.parse().map_err(|_| invalid_address())?;
                if alt != addr && !alternatives.contains(&alt) {
                    alternatives.push(alt);
                }
            }
            _ => {}
        }
    }
    Ok(Target {
        addr,
        fingerprint,
        code,
        alternatives,
    })
}

/// Most other addresses an invitation is read with.
const MAX_ALTERNATIVES: usize = 3;

/// The invitation for a host reachable at `addresses`, the first to try
/// first; `None` without an address.
pub(super) fn invitation(
    addresses: &[SocketAddr],
    fingerprint: &Fingerprint,
    code: &Code,
) -> Option<String> {
    let (first, others) = addresses.split_first()?;
    let mut link = format!(
        "wavesync://{first}/?fp={fingerprint}&code={}",
        code.as_str()
    );
    for alt in others.iter().take(MAX_ALTERNATIVES) {
        link.push_str(&format!("&alt={alt}"));
    }
    Some(link)
}

/// The joined session `generation`'s connection, read until the session
/// ends: each time it drops, the guest comes back on a new one (lot 7).
async fn run(
    app: AppHandle,
    generation: u64,
    mut stream: HostStream,
    mut cut: super::outbox::CutWatch,
) {
    while read_loop(&app, generation, &mut stream, &cut).await {
        match come_back(&app, generation).await {
            Some((next, next_cut)) => {
                stream = next;
                cut = next_cut;
            }
            None => return,
        }
    }
}

/// Read the host's messages; `true` when the connection dropped while the
/// session went on, `false` once the session is over.
async fn read_loop(
    app: &AppHandle,
    generation: u64,
    stream: &mut HostStream,
    cut: &super::outbox::CutWatch,
) -> bool {
    let ws = app.state::<WaveSync>();
    loop {
        // A host that stops reading what this machine serves it is cut off
        // by the writer, and one that says nothing for a while is taken for
        // gone: either way the connection dropped.
        let next = tokio::select! {
            next = tokio::time::timeout(HOST_SILENCE, stream.next()) => next.ok().flatten(),
            () = cut.until_cut() => None,
        };
        let frame = match next {
            None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
            Some(Ok(Message::Text(t))) => t,
            Some(Ok(Message::Binary(bytes))) => {
                // The host asking for one of this machine's tracks, or
                // answering one of the decoder's reads.
                let handled = ws.with_guest(generation, |side| match Frame::decode(&bytes) {
                    Ok(Frame::Read(request)) => {
                        side.serve(request);
                        None
                    }
                    Ok(Frame::Cover { req, entry }) => {
                        let source = side
                            .own
                            .get(&entry)
                            .and_then(|own| own.cover.as_ref())
                            .map(|cover| super::covers::Source::Own(cover.path.clone()));
                        let slot = super::covers::CoverSlot::take(&side.serving_covers);
                        super::covers::serve(side.tx.clone(), req, source, slot);
                        None
                    }
                    _ => side.follow.port.clone(),
                });
                match handled {
                    None => return false,
                    Some(Some(port)) => port.answer(&bytes),
                    Some(None) => {}
                }
                continue;
            }
            Some(Ok(_)) => continue,
        };
        let message = match decode_host(frame.as_str()) {
            Ok(message) => message,
            // A host of the same protocol sends nothing this side cannot
            // read: a type it does not know, or a frame past the cap, is a
            // part of the session missed, and following on would show a
            // queue that is not the host's (wire.rs's rule).
            Err(WireError::Unsupported(_) | WireError::TooLarge) => {
                ws.guest_ended(app, generation, EndReason::Diverged);
                return false;
            }
            Err(WireError::Malformed) => continue,
        };
        let next = ws.with_guest(generation, |side| on_message(side, message));
        match next {
            None => return false,
            Some(Next::Changed) => ws.emit(app),
            Some(Next::Quiet) => {}
            Some(Next::End(reason)) => {
                ws.guest_ended(app, generation, reason);
                return false;
            }
            // The session has a new host: this machine goes to it.
            Some(Next::Reconnect) => {
                ws.emit(app);
                break;
            }
            // The session is this machine's to host.
            Some(Next::TakeOver(handed)) => {
                super::handover::take_over(app, generation, *handed).await;
                return false;
            }
        }
    }
    true
}

/// Why coming back did not work this time.
enum Back {
    /// The host answered no: the session is over for this machine.
    Refused(EndReason),
    /// Nobody answered as the host: tried again.
    NotThere,
}

/// The connection to the host of session `generation` dropped: try to come
/// back with the token, the last op applied and the host's certificate, for
/// [`COME_BACK_FOR`]. Meanwhile the decoder's reads wait, the host's anchor
/// is still followed from the clock, and the panel says it. `None` once the
/// session is over, for good or because coming back failed.
async fn come_back(
    app: &AppHandle,
    generation: u64,
) -> Option<(HostStream, super::outbox::CutWatch)> {
    let ws = app.state::<WaveSync>();
    let back = ws.with_guest(generation, |side| {
        // The old socket may still be open, gone silent: its writer stops.
        side.tx.cut();
        // An offer to host the session does not outlive the connection it
        // came on: a listener opened for it closes.
        side.hand_over = None;
        // A guest not let in yet has nothing to come back with: it joins
        // again, with the code.
        let (Some(token), Some(me), Some(_)) = (side.token.clone(), side.me, side.replica.as_ref())
        else {
            return None;
        };
        if let Some(port) = &side.follow.port {
            port.suspend();
        }
        side.reconnecting = Some(Instant::now());
        Some((side.link.clone(), token, me))
    })?;
    let Some((mut link, token, me)) = back else {
        ws.guest_ended(app, generation, EndReason::HostLeft);
        return None;
    };
    ws.emit(app);
    tracing::info!("wavesync: the connection to the host dropped; coming back");
    let started = Instant::now();
    let mut wait = COME_BACK_FIRST_WAIT;
    // Every address of the host known when the connection dropped, the one
    // it was on first: kept in the rotation however many others are tried.
    let known: Vec<SocketAddr> = std::iter::once(link.addr)
        .chain(link.others.iter().copied())
        .collect();
    // The host's other addresses, tried one after the other before waiting
    // again: first those the join knew, then those it advertises.
    let mut others: std::collections::VecDeque<SocketAddr> = link.others.iter().copied().collect();
    loop {
        // Checked before every try, an address of `others` included.
        if started.elapsed() >= COME_BACK_FOR {
            ws.guest_ended(app, generation, EndReason::HostLeft);
            return None;
        }
        // Asked again each time: the session may have ended meanwhile (the
        // user left, offline mode, a profile switch).
        let after = ws
            .with_guest(generation, |side| side.replica.as_ref().map(Replica::seq))?
            .unwrap_or_default();
        let tried = if crate::offline::is_offline() {
            Err(Back::NotThere)
        } else {
            resume(&link, &token, me, after, || {
                ws.with_guest(generation, |_| ()).is_some()
            })
            .await
        };
        match tried {
            Ok((tx, stream)) => {
                // The address it is back on first, the others still known.
                link.others = known.iter().copied().filter(|a| *a != link.addr).collect();
                let installed = ws.with_guest(generation, |side| {
                    side.tx = tx.clone();
                    if let Some(port) = &side.follow.port {
                        port.relink(tx.clone());
                    }
                    side.link = link.clone();
                    side.reconnecting = None;
                });
                if installed.is_none() {
                    tx.cut();
                    return None;
                }
                tracing::info!("wavesync: back in the session");
                ws.emit(app);
                let cut = tx.cut_watch();
                return Some((stream, cut));
            }
            Err(Back::Refused(reason)) => {
                ws.guest_ended(app, generation, reason);
                return None;
            }
            Err(Back::NotThere) => {
                if let Some(next) = others.pop_front() {
                    link.addr = next;
                    continue;
                }
                // The host may have another address now: its advertisement
                // says it, under the same certificate. Not looked for offline,
                // nor for a session that ended meanwhile.
                let live = ws.with_guest(generation, |_| ()).is_some();
                if live && !crate::offline::is_offline() {
                    let mut found = rediscover(link.pin, link.filter).await;
                    for addr in &known {
                        if !found.contains(addr) {
                            found.push(*addr);
                        }
                    }
                    // The address just tried comes last: tried again only
                    // after the others.
                    if let Some(at) = found.iter().position(|a| *a == link.addr) {
                        let tried = found.remove(at);
                        found.push(tried);
                    }
                    if let Some(first) = found.first().copied() {
                        link.addr = first;
                        others = found.into_iter().skip(1).collect();
                    }
                }
            }
        }
        // Never past the time it has to come back.
        tokio::time::sleep(wait.min(COME_BACK_FOR.saturating_sub(started.elapsed()))).await;
        wait = (wait * 2).min(COME_BACK_LONGEST_WAIT);
    }
}

/// One try at coming back: the host's certificate pinned, then `resume`
/// with the token, unless the session ended while the connection was made
/// (`live`), so a guest that left meanwhile is not taken back by the host.
/// The new connection's sending half and its messages once the host took it
/// back.
async fn resume(
    link: &Link,
    token: &Secret,
    me: ParticipantId,
    after: u64,
    live: impl Fn() -> bool,
) -> Result<(Tx, HostStream), Back> {
    let joined = client::reconnect(link.addr, link.pin, link.filter)
        .await
        .map_err(|e| {
            tracing::debug!(error = %e, "wavesync: the host does not answer yet");
            Back::NotThere
        })?;
    if !live() {
        return Err(Back::NotThere);
    }
    let (sink, mut stream) = joined.socket.split();
    let (tx, rx) = super::outbox::channel();
    tauri::async_runtime::spawn(write_loop(sink, rx));
    let _ = tx.send(text(&GuestMessage::Resume {
        protocol: PROTOCOL_VERSION,
        participant: me,
        token: token.clone(),
        after,
    }));
    let first = tokio::time::timeout(ANSWER_TIMEOUT, super::next_text(&mut stream))
        .await
        .ok()
        .flatten();
    match first.as_deref().map(decode_host) {
        Some(Ok(HostMessage::Resumed { protocol })) if protocol == PROTOCOL_VERSION => {
            Ok((tx, stream))
        }
        Some(Ok(HostMessage::Refused { reason })) => {
            tx.cut();
            Err(Back::Refused(match reason {
                Refusal::SessionEnded => EndReason::HostEnded,
                // Removed while away: it is not in the session any more.
                Refusal::UnknownParticipant => EndReason::Removed,
                Refusal::ProtocolMismatch => EndReason::Incompatible,
                _ => EndReason::HostLeft,
            }))
        }
        _ => {
            tx.cut();
            Err(Back::NotThere)
        }
    }
}

/// The addresses the host whose certificate is `pin` advertises now that
/// this machine may connect to, the best first; none when it is not found.
async fn rediscover(pin: Fingerprint, filter: PeerFilter) -> Vec<SocketAddr> {
    let Ok(mut browser) = Browser::start(SERVICE) else {
        return Vec::new();
    };
    let wanted = pin.to_string();
    tokio::time::timeout(DISCOVERY, async {
        while let Some(event) = browser.next().await {
            let Event::Found(service) = event else {
                continue;
            };
            if service.txt.get("fp") != Some(&wanted) {
                continue;
            }
            let mut addresses: Vec<SocketAddr> = service
                .addresses
                .iter()
                .copied()
                .filter(|a| filter.admits(a.ip()))
                .collect();
            best_first(&mut addresses);
            if !addresses.is_empty() {
                return addresses;
            }
        }
        Vec::new()
    })
    .await
    .unwrap_or_default()
}

/// Sort a host's advertised addresses, the one to use first: on the subnet
/// of this machine's best interface, in the order DLNA ranks them (a private
/// physical network first), IPv4 before IPv6, loopback last.
fn best_first(addresses: &mut [SocketAddr]) {
    let local = crate::dlna::lan_addrs();
    let rank = |ip: std::net::IpAddr| match ip {
        std::net::IpAddr::V4(v4) => local
            .iter()
            .position(|l| l.contains(v4))
            .unwrap_or(usize::MAX),
        std::net::IpAddr::V6(_) => usize::MAX,
    };
    addresses.sort_by_key(|a| (rank(a.ip()), a.ip().is_loopback(), a.is_ipv6()));
}

enum Next {
    Changed,
    Quiet,
    End(EndReason),
    /// The host handed the session to another guest: come back to that one.
    Reconnect,
    /// The host handed the session to this machine.
    TakeOver(Box<super::handover::Handed>),
}

fn on_message(side: &mut GuestSide, message: HostMessage) -> Next {
    match message {
        HostMessage::Welcome {
            protocol,
            you,
            token,
            snapshot,
        } => {
            if protocol != PROTOCOL_VERSION {
                return Next::End(EndReason::Incompatible);
            }
            match Replica::from_snapshot(snapshot) {
                Ok(replica) => {
                    side.replica = Some(replica);
                    side.me = Some(you);
                    side.token = token;
                    tracing::info!(participant = %you, "wavesync: let in");
                    Next::Changed
                }
                Err(_) => Next::End(EndReason::Diverged),
            }
        }
        HostMessage::Refused { reason } => Next::End(match reason {
            Refusal::ProtocolMismatch => EndReason::Incompatible,
            Refusal::SessionFull => EndReason::Full,
            Refusal::SessionEnded => EndReason::HostEnded,
            _ => EndReason::Refused,
        }),
        HostMessage::Ops { ops } => {
            let Some(replica) = side.replica.as_mut() else {
                return Next::Quiet;
            };
            for op in &ops {
                if replica.apply(op).is_err() {
                    return Next::End(EndReason::Diverged);
                }
            }
            let state = replica.state();
            if state.has_ended() {
                return Next::End(EndReason::HostEnded);
            }
            if side.me.is_some_and(|me| state.participant(me).is_none()) {
                return Next::End(EndReason::Removed);
            }
            // Taken out of the queue, by anyone: the host reads them no more.
            side.revoke_own(removed(&ops));
            side.prune_own();
            Next::Changed
        }
        HostMessage::Snapshot { snapshot } => match Replica::from_snapshot(snapshot) {
            Ok(replica) => {
                side.replica = Some(replica);
                side.prune_own();
                Next::Changed
            }
            Err(_) => Next::End(EndReason::Diverged),
        },
        HostMessage::Answer { req, outcome } => {
            if let Some(waiting) = side.waiting.remove(&req) {
                let _ = waiting.send(outcome);
            }
            Next::Quiet
        }
        // Only the first message of a connection that comes back, which
        // `resume` reads itself.
        HostMessage::Resumed { .. } => Next::Quiet,
        HostMessage::Pong { sent_ms, host_ms } => {
            side.follow.pong(sent_ms, host_ms);
            Next::Quiet
        }
        HostMessage::Unsupported { .. } => Next::Quiet,
        HostMessage::HandOverOffer { offer } => {
            if side.replica.is_none() || side.hand_over.is_some() {
                return Next::Quiet;
            }
            side.hand_over = Some(super::handover::Offered::Asked(offer));
            tracing::info!("wavesync: the host offers this machine the session");
            Next::Changed
        }
        HostMessage::HandOverWithdrawn { offer } => {
            // Only the offer it names: a listener opened for it closes.
            if side.hand_over.as_ref().map(|o| o.offer()) != Some(offer) {
                return Next::Quiet;
            }
            side.hand_over = None;
            tracing::info!("wavesync: the offer to host the session was withdrawn");
            Next::Changed
        }
        HostMessage::HandOverTo {
            next_participant,
            approval,
            tokens,
            revoked,
        } => {
            // Handed only to a guest that said it was ready: anything else is
            // not this session's.
            if !side.ready_to_host() {
                return Next::End(EndReason::Diverged);
            }
            Next::TakeOver(Box::new(super::handover::Handed {
                next_participant,
                approval,
                tokens,
                revoked,
            }))
        }
        HostMessage::HandedOver { place } => {
            // A place that cannot be read: the connection closing next ends
            // the session for this machine as the host leaving does.
            let Some((pin, addresses)) = super::handover::read_place(&place) else {
                return Next::Quiet;
            };
            side.link.pin = pin;
            side.link.addr = addresses[0];
            side.link.others = addresses[1..].to_vec();
            // Another host, another clock.
            side.follow.new_clock();
            // Nothing more goes to the old host: a request is refused as
            // during any reconnection from here on.
            side.reconnecting = Some(Instant::now());
            tracing::info!("wavesync: the session has a new host");
            Next::Reconnect
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use waveflow_core::wavesync::{Anchor, Op};

    fn own(track_id: i64) -> super::super::entries::OwnTrack {
        super::super::entries::OwnTrack {
            track_id,
            path: PathBuf::from(format!("{track_id}.flac")),
            size: 10,
            modified: None,
            cover: None,
        }
    }

    /// A track taken out of the queue is served no more, whoever took it
    /// out; one only gone from the part the session shows still is.
    #[test]
    fn an_entry_taken_out_is_no_longer_served() {
        let (taken, kept, waiting) = (
            EntryId::from_bytes([1; 16]),
            EntryId::from_bytes([2; 16]),
            EntryId::from_bytes([3; 16]),
        );
        let mut mine: HashMap<EntryId, _> =
            [(taken, own(1)), (kept, own(2)), (waiting, own(3))].into();
        let mut pending: HashSet<EntryId> = [taken, waiting].into();
        let ops = [
            Sequenced {
                seq: 1,
                op: Op::EntryRemoved { entry: taken },
            },
            Sequenced {
                seq: 2,
                op: Op::Transport {
                    cursor: 0,
                    anchor: Anchor {
                        entry: Some(kept),
                        position_ms: 0,
                        at_ms: 0,
                        playing: true,
                    },
                },
            },
        ];
        assert_eq!(removed(&ops), vec![taken]);
        revoke(&mut mine, &mut pending, removed(&ops));
        assert!(!mine.contains_key(&taken));
        assert!(!pending.contains(&taken));
        assert!(mine.contains_key(&kept) && mine.contains_key(&waiting));
        assert!(pending.contains(&waiting));
    }
}
