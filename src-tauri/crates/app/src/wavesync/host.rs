//! Hosting a session: the listener, the admission, the guests' requests.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Instant;

use futures::StreamExt;
use tauri::{AppHandle, Manager};
use tokio::sync::mpsc;
use waveflow_core::lan::address::PeerFilter;
use waveflow_core::lan::cert::{Fingerprint, Identity};
use waveflow_core::lan::code::Code;
use waveflow_core::lan::listener::{Accepted, Admission, Config, Incoming, Listener};
use waveflow_core::lan::mdns::Advertisement;
use waveflow_core::lan::token::{self, TokenHash};
use waveflow_core::lan::HANDSHAKE_TIMEOUT;
use waveflow_core::wavesync::wire::{
    check_protocol, decode_guest, GuestMessage, HandedToken, HostMessage, Outcome, Place, WireError,
};
use waveflow_core::wavesync::{
    clean_name, Action, CatchUp, EntryId, Host, ParticipantId, ParticipantState, Refusal, Role,
    Secret, Sequenced, PROTOCOL_VERSION,
};

use std::sync::Arc;
use tokio_tungstenite::tungstenite::Message;

use waveflow_core::wavesync::frame::Frame;
use waveflow_core::wavesync::{Entry, Position};

use super::stream::ReadPort;

use super::{
    display_name, next_text, refusal_error, refuse_offline, text, write_loop, EndReason, Session,
    Tx, WaveSync, CONTEXT, SERVICE,
};
use crate::error::{AppError, AppResult, ShownKind};

/// What a returning guest's token starts with.
const TOKEN_PREFIX: &str = "wst_";

/// Connections that proved the code and are not let in yet (their `join` on
/// its way, or the host's approval awaited): the listener's handshake slot is
/// given back once the code is proved, so this is what bounds the sockets,
/// the memory and the approval panel a peer that knows the code can take.
const MAX_UNADMITTED: usize = 4;

/// The number of the next request awaiting the host's approval, counted
/// for the whole process rather than per session: an approval clicked on a
/// request of a session that ended can never name one of the next.
static NEXT_REQUEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// Most addresses an invitation names: the one to try first, then the
/// others a guest tries when that one does not answer.
const MAX_INVITED: usize = 4;

/// How long a connection that proved the code has to send its `join`.
const JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a guest's connection may say nothing before it is taken for
/// dropped. A guest pings every 2 s, so this is several pings lost: a Wi-Fi
/// gone without closing the socket, which no read would ever report.
const GUEST_SILENCE: std::time::Duration = std::time::Duration::from_secs(20);

/// How long a guest offered the session has to take it (lot 7).
const HAND_OVER_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The number of the next offer to hand the session over, for the process:
/// the end of an offer's wait names that offer and no later one.
static NEXT_OFFER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The host's offer to hand the session to a guest, waiting for its answer.
pub(super) struct Offer {
    pub to: ParticipantId,
    name: String,
    number: u64,
}

/// A listener opened for a session hosted here: by its start, or by a guest
/// getting ready to take a session over (lot 7).
pub(super) struct Opened {
    listener: Listener,
    incoming: mpsc::Receiver<Incoming>,
    advertisement: Option<Advertisement>,
    fingerprint: Fingerprint,
    code: Code,
    port: u16,
    addresses: Vec<Ipv4Addr>,
}

impl Opened {
    /// Where the guests of a session handed over find it.
    pub(super) fn place(&self) -> Place {
        Place {
            fingerprint: self.fingerprint.to_string(),
            port: self.port,
            addresses: self.addresses.clone(),
        }
    }

    /// Whether a guest has an address to come to.
    pub(super) fn reachable(&self) -> bool {
        !self.addresses.is_empty()
    }

    /// Advertise the session named `session_name`, hosted by `host_shown`
    /// (names already cleaned), once it is hosted here: a guest getting
    /// ready to take one over is not found before it has it.
    pub(super) fn advertise(&mut self, session_name: &str, host_shown: &str) {
        let fingerprint = self.fingerprint.to_string();
        self.advertisement = Advertisement::start(
            SERVICE,
            self.port,
            &[
                ("v", "1"),
                ("fp", fingerprint.as_str()),
                ("sn", session_name),
                ("hn", host_shown),
            ],
        )
        .map_err(|e| tracing::warn!(error = %e, "wavesync: not advertised"))
        .ok();
    }
}

/// Open the listener of a session hosted here: a certificate made for it, a
/// code, and the addresses an invitation names. Not advertised yet
/// ([`Opened::advertise`]).
pub(super) async fn open(app: &AppHandle) -> AppResult<Opened> {
    let start_failed = |e: &dyn std::fmt::Display| {
        tracing::warn!(error = %e, "wavesync: the listener did not start");
        AppError::shown(
            ShownKind::WavesyncStartFailed,
            "The session could not start on this network.",
        )
    };
    let identity = Identity::generate().map_err(|e| start_failed(&e))?;
    let allow_private_vpn = super::allow_private_vpn(app).await;
    let (listener, incoming) = Listener::start(
        &identity,
        Config {
            context: CONTEXT.into(),
            allow_private_vpn,
            port: 0,
            handshake_timeout: HANDSHAKE_TIMEOUT,
        },
    )
    .await
    .map_err(|e| start_failed(&e))?;
    let code = Code::generate();
    listener.set_code(Some(code.clone()));
    let port = listener.port();
    let fingerprint = identity.fingerprint();
    // Those a guest may connect to: private ones, and the VPN's only when
    // allowed and this machine is on one (the filter's own rule).
    let filter = PeerFilter::for_this_machine(allow_private_vpn);
    let addresses = invited(
        crate::dlna::lan_addrs()
            .into_iter()
            .map(|a| a.ip)
            .filter(|ip| filter.admits((*ip).into()))
            .collect(),
    );
    Ok(Opened {
        listener,
        incoming,
        advertisement: None,
        fingerprint,
        code,
        port,
        addresses,
    })
}

pub(super) struct HostSide {
    pub host: Host,
    listener: Listener,
    _advertisement: Option<Advertisement>,
    pub fingerprint: Fingerprint,
    pub code: Code,
    pub approval: bool,
    pub conns: HashMap<u64, Conn>,
    next_conn: u64,
    /// This library's tracks in the queue, by the entry that names them.
    pub own: HashMap<EntryId, i64>,
    pub wrong_codes: u32,
    /// What each guest let in was given to come back with, as its hash
    /// only: kept while the guest is in the session, connected or not, so
    /// that a dropped connection can resume (lot 7).
    tokens: HashMap<ParticipantId, TokenHash>,
    /// The tokens of guests no longer in the session (removed while away,
    /// or left): one presented again is told it is not in the session, which
    /// only its holder can learn, rather than taken for a stranger.
    gone_tokens: HashMap<ParticipantId, TokenHash>,
    started: Instant,
    pub started_at_ms: i64,
    pub ever_joined: bool,
    pub port: u16,
    /// This machine's addresses a guest may join at, the best first: the
    /// invitation names them (the private VPN's too when it is allowed).
    pub addresses: Vec<Ipv4Addr>,
    /// The host's play queue as the session shows it.
    pub mirrored: super::mirror::Mirrored,
    /// The guests' tracks placed in it (lot 4).
    pub guests: super::guests::GuestTracks,
    /// Where the bytes of a guest's tracks are asked for: its connection.
    pub guest_ports: HashMap<ParticipantId, Arc<ReadPort>>,
    /// Wakes the mirror when the queue changed here rather than in the
    /// library (a guest's add or removal).
    pub mirror_wake: Option<Arc<tokio::sync::Notify>>,
    /// Set when what the mirror knows of the tracks may be out of date (the
    /// library changed, or a file it serves could not be read as described):
    /// it describes them again from the database.
    pub mirror_redescribe: Arc<std::sync::atomic::AtomicBool>,
    /// The guests' covers, for their tracks the host plays (lot 6).
    pub covers: super::covers::CoverStore,
    /// The offer to hand the session to a guest, while it waits (lot 7).
    pub offer: Option<Offer>,
    /// The guest the last offer went to, by name, when it did not take the
    /// session: the panel says so until the next offer.
    pub hand_over_failed: Option<String>,
}

pub(super) struct Conn {
    tx: Tx,
    pub state: ConnState,
    /// Ranged reads of this guest's still being served.
    reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Covers this guest asked for still being served, counted apart.
    covers: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The host's reads of this guest's own tracks, once it is let in.
    port: Option<Arc<ReadPort>>,
}

pub(super) enum ConnState {
    /// Proved the code, its `join` not read yet.
    Joining,
    /// Waiting for the host's approval.
    Pending {
        request: u32,
        name: String,
    },
    Admitted {
        participant: ParticipantId,
    },
}

impl HostSide {
    /// A session hosted here on `opened`, hosted from `host`'s state; the
    /// listener's connections, for [`accept_loop`].
    pub(super) fn new(
        host: Host,
        opened: Opened,
        approval: bool,
        covers: super::covers::CoverStore,
    ) -> (Self, mpsc::Receiver<Incoming>) {
        let side = Self {
            host,
            listener: opened.listener,
            _advertisement: opened.advertisement,
            fingerprint: opened.fingerprint,
            code: opened.code,
            approval,
            conns: HashMap::new(),
            next_conn: 0,
            own: HashMap::new(),
            wrong_codes: 0,
            tokens: HashMap::new(),
            gone_tokens: HashMap::new(),
            started: Instant::now(),
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            ever_joined: false,
            port: opened.port,
            addresses: opened.addresses,
            mirrored: Default::default(),
            guests: Default::default(),
            guest_ports: HashMap::new(),
            mirror_wake: None,
            mirror_redescribe: Arc::default(),
            covers,
            offer: None,
            hand_over_failed: None,
        };
        (side, opened.incoming)
    }

    /// Keep the tokens a session handed over came with (lot 7): the hashes
    /// the old host kept, one that cannot be read left out.
    pub(super) fn keep_tokens(&mut self, handed: &[HandedToken]) {
        for token in handed {
            if let Some(hash) = TokenHash::from_hex(token.hash.expose()) {
                self.tokens.insert(token.participant, hash);
            }
        }
    }

    /// The connection of `participant`, once let in.
    fn conn_of(&self, participant: ParticipantId) -> Option<&Conn> {
        self.conns
            .values()
            .find(|c| matches!(c.state, ConnState::Admitted { participant: p } if p == participant))
    }

    /// Offer the session to the guest `to` (lot 7): it answers within
    /// [`HAND_OVER_WAIT`], or the offer is withdrawn. One offer at a time, to
    /// a guest whose connection is up. The offer's number, for its wait.
    fn offer_hand_over(&mut self, to: ParticipantId) -> Result<u64, Refusal> {
        if self.offer.is_some() {
            return Err(Refusal::NotAllowed);
        }
        let participant = self
            .host
            .state()
            .participant(to)
            .ok_or(Refusal::UnknownParticipant)?;
        if participant.role != Role::Guest || participant.state == ParticipantState::Away {
            return Err(Refusal::NotAllowed);
        }
        let name = participant.name.clone();
        let conn = self.conn_of(to).ok_or(Refusal::NotAllowed)?;
        let number = NEXT_OFFER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        conn.tx
            .send(text(&HostMessage::HandOverOffer { offer: number }))
            .map_err(|_| Refusal::NotAllowed)?;
        self.offer = Some(Offer { to, name, number });
        self.hand_over_failed = None;
        tracing::info!(participant = %to, "wavesync: the session offered to a guest");
        Ok(number)
    }

    /// The offer came to nothing (declined, unanswered, the guest gone): the
    /// session stays here, and the panel says the guest could not take it.
    /// `tell` withdraws it from the guest, which may still be asking.
    fn offer_failed(&mut self, tell: bool) {
        let Some(offer) = self.offer.take() else {
            return;
        };
        if tell {
            if let Some(conn) = self.conn_of(offer.to) {
                let _ = conn.tx.send(text(&HostMessage::HandOverWithdrawn {
                    offer: offer.number,
                }));
            }
        }
        tracing::info!(participant = %offer.to, "wavesync: the guest did not take the session");
        self.hand_over_failed = Some(offer.name);
    }

    /// The wait of offer `number` is over: withdrawn if it still waits.
    fn offer_expired(&mut self, number: u64) -> bool {
        if self.offer.as_ref().is_some_and(|o| o.number == number) {
            self.offer_failed(true);
            true
        } else {
            false
        }
    }

    /// Whether `offer`, from `participant`'s connection, names the offer
    /// waiting, made to that guest.
    fn answers_offer(&self, participant: Option<ParticipantId>, offer: u64) -> bool {
        self.offer
            .as_ref()
            .is_some_and(|o| Some(o.to) == participant && o.number == offer)
    }

    /// The guest offered the session can no longer take it: away, gone, or
    /// its connection lost.
    fn check_offer(&mut self) {
        let Some(to) = self.offer.as_ref().map(|o| o.to) else {
            return;
        };
        let present = self
            .host
            .state()
            .participant(to)
            .is_some_and(|p| p.state != ParticipantState::Away);
        if !present || self.conn_of(to).is_none() {
            self.offer_failed(false);
        }
    }

    /// The guest offered the session is ready at `place`: the session is
    /// its from now on (lot 7). The ops that make it the host and see this
    /// one leave go to everyone; the new host is handed the tokens, so the
    /// others can come back to it; the others are told where it is, and a
    /// connection not let in yet is told the session is over here. `false`
    /// when `offer` is not the one waiting, or the guest's connection `conn`
    /// that answered it is not its connection any more (either ended
    /// meanwhile), and, the offer failed, when the session could not be
    /// handed.
    fn hand_over(&mut self, offer: u64, conn: u64, place: &Place) -> bool {
        let Some(waiting) = self.offer.as_ref() else {
            return false;
        };
        let answered_here = matches!(
            self.conns.get(&conn).map(|c| &c.state),
            Some(ConnState::Admitted { participant }) if *participant == waiting.to
        );
        if waiting.number != offer || !answered_here {
            return false;
        }
        let Some(offer) = self.offer.take() else {
            return false;
        };
        let to = offer.to;
        let ops = match self.host.hand_over(to) {
            Ok(ops) => ops,
            Err(reason) => {
                tracing::debug!(?reason, "wavesync: the session could not be handed over");
                self.offer = Some(offer);
                self.offer_failed(true);
                return false;
            }
        };
        self.broadcast(&ops, None);
        let tokens: Vec<HandedToken> = self
            .tokens
            .iter()
            .filter(|(participant, _)| **participant != to)
            .map(|(participant, hash)| HandedToken {
                participant: *participant,
                hash: Secret::new(hash.to_hex()),
            })
            .collect();
        let handed = text(&HostMessage::HandOverTo {
            next_participant: self.host.next_participant(),
            approval: self.approval,
            tokens,
            revoked: self.host.revoked(),
        });
        let elsewhere = text(&HostMessage::HandedOver {
            place: place.clone(),
        });
        let over = text(&HostMessage::Refused {
            reason: Refusal::SessionEnded,
        });
        for conn in self.conns.values() {
            let message = match conn.state {
                ConnState::Admitted { participant } if participant == to => handed.clone(),
                ConnState::Admitted { .. } => elsewhere.clone(),
                _ => over.clone(),
            };
            let _ = conn.tx.send(message);
        }
        tracing::info!(participant = %to, "wavesync: the session handed to a guest");
        true
    }

    /// Where the cover of `entry` a guest asks for comes from: this
    /// library's artwork, or the guest who owns the track.
    pub(super) fn cover_source(&self, entry: EntryId) -> Option<super::covers::Source> {
        // A played entry's cover too: the panel still lists it.
        let state = self.host.state();
        if state.has_ended() {
            return None;
        }
        let shown = state.queue().get(state.index_of(entry)?)?;
        shown.cover.as_ref()?;
        match self.mirrored.covers.get(&entry) {
            Some(path) => Some(super::covers::Source::Own(path.clone())),
            None if self.mirrored.paths.contains_key(&entry) => None,
            None => self
                .present_port(shown.owner)
                .map(|port| super::covers::Source::Relay(Arc::clone(port), entry)),
        }
    }

    /// The port to a guest that is here: none for one away, whose port is
    /// kept suspended for when it comes back and would hold a read until
    /// then. What plays is read through `guest_ports` itself, to wait for it.
    pub(super) fn present_port(&self, owner: ParticipantId) -> Option<&Arc<ReadPort>> {
        let here = self
            .host
            .state()
            .participant(owner)
            .is_some_and(|p| p.state != ParticipantState::Away);
        here.then(|| self.guest_ports.get(&owner)).flatten()
    }

    /// The invitation link: every address a guest may join at, the
    /// certificate and the code.
    pub(super) fn invitation(&self) -> Option<String> {
        let addresses: Vec<SocketAddr> = self
            .addresses
            .iter()
            .map(|ip| SocketAddr::from((*ip, self.port)))
            .collect();
        super::guest::invitation(&addresses, &self.fingerprint, &self.code)
    }

    pub fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Send `ops` to every admitted guest but `except`.
    pub(super) fn broadcast(&self, ops: &[Sequenced], except: Option<u64>) {
        if ops.is_empty() {
            return;
        }
        let message = text(&HostMessage::Ops { ops: ops.to_vec() });
        for (id, conn) in &self.conns {
            if Some(*id) != except && matches!(conn.state, ConnState::Admitted { .. }) {
                let _ = conn.tx.send(message.clone());
            }
        }
    }

    /// Apply the host's own `action`.
    pub fn act(&mut self, action: Action) -> Result<Vec<Sequenced>, Refusal> {
        let now = self.now_ms();
        let me = self.host.host_id();
        let ops = self.host.handle(me, action, now)?;
        self.broadcast(&ops, None);
        self.forget_removed();
        Ok(ops)
    }

    /// Drop the connections of participants the session no longer has, and
    /// the host's own entries that left the queue.
    fn forget_removed(&mut self) {
        let state = self.host.state();
        self.conns.retain(|_, conn| match conn.state {
            ConnState::Admitted { participant, .. } => state.participant(participant).is_some(),
            _ => true,
        });
        self.own.retain(|entry, _| state.index_of(*entry).is_some());
        let left: Vec<ParticipantId> = self
            .tokens
            .keys()
            .copied()
            .filter(|participant| state.participant(*participant).is_none())
            .collect();
        for participant in left {
            if let Some(hash) = self.tokens.remove(&participant) {
                self.gone_tokens.insert(participant, hash);
            }
        }
        // A guest gone for good takes along the tracks it had still to play:
        // nobody can read them any more. Its port, kept while it was away,
        // is closed, so a read still waiting for it fails now; its tracks
        // name it all the same if it has none.
        let gone: std::collections::BTreeSet<ParticipantId> = self
            .guest_ports
            .keys()
            .copied()
            .chain(self.guests.items.iter().map(|item| item.entry.owner))
            .filter(|p| state.participant(*p).is_none())
            .collect();
        for participant in gone {
            self.guests.drop_owner(participant);
            if let Some(port) = self.guest_ports.remove(&participant) {
                super::stream::close(&port);
            }
        }
        self.check_offer();
        self.wake_mirror();
    }

    /// A guest's own tracks, admitted and placed in the host's play queue.
    pub fn add_guest_tracks(
        &mut self,
        from: ParticipantId,
        entries: Vec<Entry>,
        position: Position,
    ) -> Result<(), Refusal> {
        let port = self
            .guest_ports
            .get(&from)
            .cloned()
            .ok_or(Refusal::UnknownParticipant)?;
        // The guests' tracks are kept here, beyond the window the session
        // shows: the cap is on them.
        if self.guests.items.len() + entries.len() > waveflow_core::wavesync::MAX_UPCOMING {
            return Err(Refusal::QueueFull);
        }
        let admitted = self.host.admit_entries(from, entries)?;
        for entry in &admitted {
            super::stream::route(entry.id, Arc::clone(&port));
        }
        let count = admitted.len();
        self.guests.insert(admitted, position);
        self.wake_mirror();
        tracing::info!(participant = %from, count, "wavesync: a guest added tracks");
        Ok(())
    }

    /// Take a guest's track out, for its owner or the host: whether it was
    /// the one playing (the caller moves the queue on).
    pub fn remove_guest_track(
        &mut self,
        from: ParticipantId,
        entry: EntryId,
    ) -> Result<bool, Refusal> {
        let Some(owner) = self
            .guests
            .items
            .iter()
            .find(|i| i.entry.id == entry)
            .map(|i| i.entry.owner)
        else {
            // One of the host's own rows: its queue's, not the session's to
            // take out.
            return Err(if self.host.state().index_of(entry).is_some() {
                Refusal::NotAllowed
            } else {
                Refusal::EntryGone
            });
        };
        self.host.may_remove(from, owner)?;
        let playing = self.guests.playing.is_some_and(|p| p.entry == entry);
        if !playing {
            self.guests.remove(entry);
        }
        self.wake_mirror();
        Ok(playing)
    }

    /// Have the mirror publish the queue now.
    pub fn wake_mirror(&self) {
        if let Some(wake) = &self.mirror_wake {
            wake.notify_one();
        }
    }

    /// Have the mirror describe the tracks again, then publish.
    pub fn redescribe(&self) {
        self.mirror_redescribe
            .store(true, std::sync::atomic::Ordering::Release);
        self.wake_mirror();
    }

    /// Tell every guest the session is over and let them go.
    pub fn end(&mut self) {
        let ops = self.host.end();
        self.broadcast(&ops, None);
        self.conns.clear();
        self.tokens.clear();
        self.gone_tokens.clear();
        self.guests.clear();
        for (_, port) in self.guest_ports.drain() {
            super::stream::close(&port);
        }
        super::guests::set_next_is_a_guests(false);
    }

    /// Let the guest of `conn` in: its number, its token, the state.
    fn admit(&mut self, conn: u64, name: &str) {
        let admitted = self.host.admit(name);
        let Some(entry) = self.conns.get_mut(&conn) else {
            return;
        };
        match admitted {
            Ok((participant, ops)) => {
                let token = token::generate(TOKEN_PREFIX);
                entry.state = ConnState::Admitted { participant };
                self.tokens.insert(participant, TokenHash::of(&token));
                let port = ReadPort::new(entry.tx.clone());
                entry.port = Some(Arc::clone(&port));
                self.guest_ports.insert(participant, port);
                let _ = entry.tx.send(text(&HostMessage::Welcome {
                    protocol: PROTOCOL_VERSION,
                    you: participant,
                    token: Some(Secret::new(token)),
                    snapshot: self.host.snapshot(),
                }));
                self.broadcast(&ops, Some(conn));
                self.ever_joined = true;
                tracing::info!(%participant, "wavesync: a guest joined");
            }
            Err(reason) => {
                let _ = entry.tx.send(text(&HostMessage::Refused { reason }));
                self.conns.remove(&conn);
            }
        }
    }

    /// A guest coming back on `tx` with the token it was given (lot 7): no
    /// code, no approval. The token is checked against the one kept for
    /// that participant; then the guest is sent what it missed, takes its
    /// place again, and its tracks are read through the new connection, by
    /// the port they were read through before (a source of one of them that
    /// is open holds it). The connection the host still held for it, if it
    /// never saw that one drop, is cut.
    fn resume(
        &mut self,
        tx: &Tx,
        participant: ParticipantId,
        presented: &Secret,
        after: u64,
    ) -> Result<u64, Refusal> {
        check_token(&self.tokens, &self.gone_tokens, participant, presented)?;
        let (catch_up, ops) = self.host.resume(participant, after)?;
        let stale: Vec<u64> = self
            .conns
            .iter()
            .filter(|(_, c)| matches!(c.state, ConnState::Admitted { participant: p } if p == participant))
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            if let Some(old) = self.conns.remove(&id) {
                old.tx.cut();
            }
        }
        // An offer made to it went with the connection it was sent on: the
        // guest forgot it when that one dropped.
        if self.offer.as_ref().is_some_and(|o| o.to == participant) {
            self.offer_failed(false);
        }
        // Suspended first, for a connection whose drop the host never saw:
        // a read in flight on it is asked again on this one.
        if let Some(port) = self.guest_ports.get(&participant) {
            port.suspend();
        }
        // In this order, under the session's lock: the catch-up before any
        // op broadcast after it, so the guest's replica meets them in turn.
        // And before any read goes out on the new connection: the guest
        // reads nothing but text until it has `resumed`, and a read woken by
        // the port joined to it, which takes no lock of the session's, would
        // be dropped there and wait out its time.
        let _ = tx.send(text(&HostMessage::Resumed {
            protocol: PROTOCOL_VERSION,
        }));
        match catch_up {
            CatchUp::UpToDate => {}
            CatchUp::Ops(ops) => {
                let _ = tx.send(text(&HostMessage::Ops { ops }));
            }
            CatchUp::Snapshot(snapshot) => {
                let _ = tx.send(text(&HostMessage::Snapshot { snapshot }));
            }
        }
        let port = match self.guest_ports.get(&participant) {
            Some(port) => {
                port.relink(tx.clone());
                Arc::clone(port)
            }
            None => ReadPort::new(tx.clone()),
        };
        for item in self
            .guests
            .items
            .iter()
            .filter(|i| i.entry.owner == participant)
        {
            super::stream::route(item.entry.id, Arc::clone(&port));
        }
        self.guest_ports.insert(participant, Arc::clone(&port));
        let conn = self.next_conn;
        self.next_conn += 1;
        self.conns.insert(
            conn,
            Conn {
                tx: tx.clone(),
                state: ConnState::Admitted { participant },
                reads: Default::default(),
                covers: Default::default(),
                port: Some(port),
            },
        );
        self.broadcast(&ops, None);
        self.wake_mirror();
        tracing::info!(%participant, "wavesync: a guest came back");
        Ok(conn)
    }
}

/// Whether `presented` is the token `participant` was given. A participant
/// the session no longer keeps a token for (it left, it was removed, it
/// never was) has none that matches.
/// The addresses an invitation names out of those a guest may connect to,
/// best first: at most [`MAX_INVITED`], a VPN's among them when there is one,
/// since a guest that reaches this machine only over the VPN has nothing
/// else to try, however many local adapters rank before it.
fn invited(admitted: Vec<Ipv4Addr>) -> Vec<Ipv4Addr> {
    let shared = |ip: &Ipv4Addr| {
        waveflow_core::lan::address::kind((*ip).into()) == waveflow_core::lan::address::Kind::Shared
    };
    let vpn = admitted.iter().copied().find(shared);
    let mut kept: Vec<Ipv4Addr> = admitted.into_iter().take(MAX_INVITED).collect();
    if let Some(vpn) = vpn {
        if !kept.iter().any(shared) {
            kept.pop();
            kept.push(vpn);
        }
    }
    kept
}

/// Whether `presented` lets `participant` come back: its own token while it
/// is in the session; the token of one no longer in it is told so
/// (`unknown_participant`, which ends that guest's session as removed); any
/// other is not allowed, which tells a stranger nothing.
fn check_token(
    tokens: &HashMap<ParticipantId, TokenHash>,
    gone: &HashMap<ParticipantId, TokenHash>,
    participant: ParticipantId,
    presented: &Secret,
) -> Result<(), Refusal> {
    if token_matches(tokens, participant, presented) {
        Ok(())
    } else if token_matches(gone, participant, presented) {
        Err(Refusal::UnknownParticipant)
    } else {
        Err(Refusal::NotAllowed)
    }
}

fn token_matches(
    tokens: &HashMap<ParticipantId, TokenHash>,
    participant: ParticipantId,
    presented: &Secret,
) -> bool {
    tokens
        .get(&participant)
        .is_some_and(|hash| hash.matches(presented.expose()))
}

impl WaveSync {
    /// Open a session hosted here.
    pub async fn start(
        &self,
        app: &AppHandle,
        name: &str,
        host_name: &str,
        approval: bool,
    ) -> AppResult<super::View> {
        refuse_offline()?;
        let host_name = display_name(host_name)?;
        let name = display_name(name)?;
        let switching = super::after_profile_switch(app).await?;
        let asked = {
            let inner = self.lock();
            if inner.session.is_some() {
                return Err(AppError::shown(
                    ShownKind::WavesyncAlreadyInSession,
                    "A WaveSync session is already running.",
                ));
            }
            inner.generation
        };
        drop(switching);
        let host = Host::new(&name, &host_name, 0).map_err(super::refusal_error)?;
        let host_shown = host.state().participants()[0].name.clone();
        let mut opened = open(app).await?;
        opened.advertise(host.state().name(), &host_shown);
        let port = opened.port;

        let generation = {
            let mut inner = self.lock();
            if inner.session.is_some() {
                return Err(AppError::shown(
                    ShownKind::WavesyncAlreadyInSession,
                    "A WaveSync session is already running.",
                ));
            }
            // Offline mode may have come on while the listener started, or a
            // profile switch ended "the session" meanwhile: then nothing is
            // installed, and the listener and the advertisement go with this
            // scope.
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
            let (side, incoming) = HostSide::new(host, opened, approval, covers);
            inner.session = Some(Session::Host(Box::new(side)));
            // Under the session's lock, as its end gives it back: an end
            // that came in between cannot leave it held.
            super::hold_time(app);
            (inner.generation, incoming)
        };
        let (generation, incoming) = generation;
        tracing::info!(port, "wavesync: hosting");
        tauri::async_runtime::spawn(accept_loop(app.clone(), generation, incoming));
        super::mirror::spawn(app, generation);
        self.emit(app);
        Ok(self.view())
    }

    /// Draw a new code; the old one opens nothing from now on.
    pub fn new_code(&self, app: &AppHandle) -> AppResult<()> {
        {
            let mut inner = self.lock();
            let Some(Session::Host(side)) = inner.session.as_mut() else {
                return Err(no_session());
            };
            side.code = Code::generate();
            side.listener.set_code(Some(side.code.clone()));
        }
        self.emit(app);
        Ok(())
    }

    /// Let in, or turn away, the guest asking under `request`.
    pub fn approve(&self, app: &AppHandle, request: u32, accept: bool) -> AppResult<()> {
        {
            let mut inner = self.lock();
            let Some(Session::Host(side)) = inner.session.as_mut() else {
                return Err(no_session());
            };
            let found = side.conns.iter().find_map(|(id, conn)| match &conn.state {
                ConnState::Pending { request: r, name } if *r == request => {
                    Some((*id, name.clone()))
                }
                _ => None,
            });
            let Some((conn, name)) = found else {
                return Ok(());
            };
            if accept {
                side.admit(conn, &name);
            } else if let Some(entry) = side.conns.remove(&conn) {
                let _ = entry.tx.send(text(&HostMessage::Refused {
                    reason: Refusal::NotAllowed,
                }));
            }
        }
        self.emit(app);
        Ok(())
    }

    /// Let every guest control the playback, or only the host.
    pub fn set_rights(&self, app: &AppHandle, everyone_controls_playback: bool) -> AppResult<()> {
        self.host_act(
            app,
            Action::SetRights {
                rights: waveflow_core::wavesync::Rights {
                    everyone_controls_playback,
                },
            },
        )
    }

    /// Offer the session to the guest `participant` (lot 7): it has
    /// [`HAND_OVER_WAIT`] to take it, after which the offer is withdrawn.
    pub fn offer_hand_over(&self, app: &AppHandle, participant: u32) -> AppResult<()> {
        let (generation, number) = {
            let mut inner = self.lock();
            let generation = inner.generation;
            let Some(Session::Host(side)) = inner.session.as_mut() else {
                return Err(no_session());
            };
            let number = side
                .offer_hand_over(ParticipantId(participant))
                .map_err(refusal_error)?;
            (generation, number)
        };
        self.emit(app);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(HAND_OVER_WAIT).await;
            let ws = app.state::<WaveSync>();
            if ws.with_host(generation, |side| side.offer_expired(number)) == Some(true) {
                ws.emit(&app);
            }
        });
        Ok(())
    }

    /// Forget that the last offer was not taken, once the panel said it.
    pub fn dismiss_hand_over(&self, app: &AppHandle) {
        if self
            .with_host_now(|side| side.hand_over_failed.take())
            .flatten()
            .is_some()
        {
            self.emit(app);
        }
    }

    /// The guest offered the session is ready at `place`, answering `offer`:
    /// the session is handed to it, and this machine's part ends as it would
    /// at its end, with nothing sent to end it for the others. Whether it
    /// was handed: not when that offer no longer waits.
    fn complete_hand_over(
        &self,
        app: &AppHandle,
        generation: u64,
        offer: u64,
        conn: u64,
        place: &Place,
    ) -> bool {
        let handed = {
            let mut inner = self.lock();
            if inner.generation != generation {
                return false;
            }
            let Some(Session::Host(side)) = inner.session.as_mut() else {
                return false;
            };
            if side.hand_over(offer, conn, place) {
                if let Some(Session::Host(mut side)) = inner.session.take() {
                    // The session's end here: every connection is let go once
                    // what it was sent is written.
                    side.end();
                    super::release_time(app);
                }
                inner.generation += 1;
                inner.last_end = Some(EndReason::HandedOver);
                true
            } else {
                false
            }
        };
        if handed {
            tracing::info!("wavesync: session ended here, handed over");
        }
        self.emit(app);
        handed
    }

    /// Send a guest away for good.
    pub fn remove_participant(&self, app: &AppHandle, participant: u32) -> AppResult<()> {
        self.host_act(
            app,
            Action::RemoveParticipant {
                participant: ParticipantId(participant),
            },
        )
    }

    /// The host's own action, applied and broadcast.
    pub(super) fn host_act(&self, app: &AppHandle, action: Action) -> AppResult<()> {
        {
            let mut inner = self.lock();
            let Some(Session::Host(side)) = inner.session.as_mut() else {
                return Err(no_session());
            };
            side.act(action).map_err(refusal_error)?;
        }
        self.emit(app);
        Ok(())
    }

    /// Whether the session running is still the one `generation` names, and
    /// a hosted one; then `f` on it.
    /// `f` on the hosted session running now, if one is.
    pub(super) fn with_host_now<R>(&self, f: impl FnOnce(&mut HostSide) -> R) -> Option<R> {
        let mut inner = self.lock();
        match inner.session.as_mut() {
            Some(Session::Host(side)) => Some(f(side)),
            _ => None,
        }
    }

    pub(super) fn with_host<R>(
        &self,
        generation: u64,
        f: impl FnOnce(&mut HostSide) -> R,
    ) -> Option<R> {
        let mut inner = self.lock();
        if inner.generation != generation {
            return None;
        }
        match inner.session.as_mut() {
            Some(Session::Host(side)) => Some(f(side)),
            _ => None,
        }
    }
}

fn no_session() -> AppError {
    AppError::shown(
        ShownKind::WavesyncNoSession,
        "No WaveSync session is running.",
    )
}

pub(super) async fn accept_loop(
    app: AppHandle,
    generation: u64,
    mut incoming: mpsc::Receiver<Incoming>,
) {
    while let Some(event) = incoming.recv().await {
        let ws = app.state::<WaveSync>();
        match event {
            Incoming::WrongCode { total } => {
                if ws
                    // Notices may arrive out of order: the count never goes back.
                    .with_host(generation, |side| {
                        side.wrong_codes = side.wrong_codes.max(total);
                    })
                    .is_none()
                {
                    return;
                }
                ws.emit(&app);
            }
            // Both a guest proving the code and one coming back with its
            // token (whose first message is `resume`, judged in `serve`).
            Incoming::Accepted(accepted) => {
                tauri::async_runtime::spawn(serve(app.clone(), generation, *accepted));
            }
        }
    }
}

/// Whether a session holding `conns` takes one more connection not let in
/// yet ([`MAX_UNADMITTED`]); the guests let in do not count.
fn room_for_one_more(conns: &HashMap<u64, Conn>) -> bool {
    conns
        .values()
        .filter(|c| !matches!(c.state, ConnState::Admitted { .. }))
        .count()
        < MAX_UNADMITTED
}

type GuestStream = futures::stream::SplitStream<
    tokio_tungstenite::WebSocketStream<waveflow_core::lan::listener::ServerStream>,
>;

/// One guest's connection, from its first message to its last.
async fn serve(app: AppHandle, generation: u64, accepted: Accepted) {
    let (sink, mut stream) = accepted.socket.split();
    let (tx, rx) = super::outbox::channel();
    tauri::async_runtime::spawn(write_loop(sink, rx));
    let ws = app.state::<WaveSync>();
    let conn = match accepted.admission {
        Admission::Code => join(&ws, generation, &tx, &mut stream).await,
        Admission::Unverified { first } => come_back(&ws, generation, &tx, &first),
    };
    let Some(conn) = conn else {
        return;
    };
    let cut = tx.cut_watch();
    drop(tx);
    ws.emit(&app);

    loop {
        // A guest that stops reading what it is sent is cut off by its
        // writer, and one that says nothing for a while is taken for gone;
        // either way it is gone as if its connection had dropped.
        let next = tokio::select! {
            next = tokio::time::timeout(GUEST_SILENCE, stream.next()) => next.ok().flatten(),
            () = cut.until_cut() => None,
        };
        let frame = match next {
            None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
            Some(Ok(Message::Text(t))) => t,
            Some(Ok(Message::Binary(bytes))) => {
                // A ranged read of what plays or of what follows.
                let admitted = ws.with_host(generation, |side| {
                    side.conns.get(&conn).and_then(|c| match c.state {
                        ConnState::Admitted { .. } => Some((
                            c.tx.clone(),
                            c.reads.clone(),
                            c.covers.clone(),
                            c.port.clone(),
                        )),
                        _ => None,
                    })
                });
                match (admitted, Frame::decode(&bytes)) {
                    (None, _) => break,
                    (Some(Some((tx, reads, _, _))), Ok(Frame::Read(request))) => {
                        super::mirror::serve_read(&app, generation, tx, &reads, request);
                    }
                    (Some(Some((tx, _, covers, _))), Ok(Frame::Cover { req, entry })) => {
                        let source = ws
                            .with_host(generation, |side| side.cover_source(entry))
                            .flatten();
                        let slot = super::covers::CoverSlot::take(&covers);
                        super::covers::serve(tx, req, source, slot);
                    }
                    // The bytes of one of this guest's own tracks, which the
                    // host asked for.
                    (Some(Some((_, _, _, Some(port)))), Ok(_)) => port.answer(&bytes),
                    (Some(_), _) => {}
                }
                continue;
            }
            Some(Ok(_)) => continue,
        };
        let handled = ws.with_host(generation, |side| on_message(side, conn, frame.as_str()));
        match handled {
            None | Some(Flow::Close) => break,
            Some(Flow::Changed) => ws.emit(&app),
            Some(Flow::Quiet) => {}
            Some(Flow::HandOver { offer, place }) => {
                // The guest's connection goes on when the offer it answered
                // ended meanwhile.
                if ws.complete_hand_over(&app, generation, offer, conn, &place) {
                    break;
                }
            }
            Some(Flow::Control { tx, req, action }) => {
                // Carried out by the host's own player; the mirror publishes
                // what came of it.
                let outcome = match super::control::carry_out(&app, action).await {
                    Ok(()) => Outcome::Applied {
                        seq: ws
                            .with_host(generation, |side| side.host.seq())
                            .unwrap_or_default(),
                    },
                    Err(err) => {
                        tracing::debug!(%err, "wavesync: a guest's control failed");
                        Outcome::Refused {
                            reason: Refusal::NothingToPlay,
                        }
                    }
                };
                let _ = tx.send(text(&HostMessage::Answer { req, outcome }));
            }
        }
    }

    let gone = ws.with_host(generation, |side| {
        let Some(entry) = side.conns.remove(&conn) else {
            return true;
        };
        // A connection gone silent may still hold its socket: its writer
        // stops now rather than after its stall.
        entry.tx.cut();
        if let ConnState::Admitted { participant, .. } = entry.state {
            let ops = side.host.connection_lost(participant);
            side.broadcast(&ops, None);
            // Its tracks stay, marked away, and so does its port, which the
            // decoder's source of one of them may hold: suspended, so it lets
            // go of the connection that is gone (whose writer it no longer
            // keeps going), a read in flight on it is asked again, and one
            // waits for the guest to come back within its own timeout.
            if let Some(port) = side.guest_ports.get(&participant) {
                port.suspend();
            }
            tracing::info!(%participant, "wavesync: a guest's connection dropped");
        }
        side.check_offer();
        true
    });
    if gone.is_some() {
        ws.emit(&app);
    }
}

/// A guest proving the code: its `join`, then the host's approval or
/// straight in. The connection's number once it is kept, `None` once it
/// is turned away or gone.
async fn join(ws: &WaveSync, generation: u64, tx: &Tx, stream: &mut GuestStream) -> Option<u64> {
    // Counted from here, before its `join` is read: past the connections not
    // let in yet that a session holds, the newcomer is turned away.
    let Some(conn) = ws
        .with_host(generation, |side| {
            if !room_for_one_more(&side.conns) {
                return None;
            }
            let conn = side.next_conn;
            side.next_conn += 1;
            side.conns.insert(
                conn,
                Conn {
                    tx: tx.clone(),
                    state: ConnState::Joining,
                    reads: Default::default(),
                    covers: Default::default(),
                    port: None,
                },
            );
            Some(conn)
        })
        .flatten()
    else {
        let _ = tx.send(text(&HostMessage::Refused {
            reason: Refusal::SessionFull,
        }));
        return None;
    };
    let forget = |ws: &WaveSync| {
        ws.with_host(generation, |side| side.conns.remove(&conn));
    };

    let first = tokio::time::timeout(JOIN_TIMEOUT, next_text(stream))
        .await
        .ok()
        .flatten();
    let refused = |reason| {
        let _ = tx.send(text(&HostMessage::Refused { reason }));
    };
    let name = match first.as_deref().map(decode_guest) {
        Some(Ok(GuestMessage::Join { protocol, name })) => match check_protocol(protocol) {
            // Cleaned here, as the session will keep it, so that the name the
            // host approves is the name it admits.
            Ok(()) => clean_name(&name),
            Err(reason) => {
                refused(reason);
                forget(ws);
                return None;
            }
        },
        // Closed, or no `join` in time.
        None => {
            forget(ws);
            return None;
        }
        Some(_) => {
            refused(Refusal::NotAllowed);
            forget(ws);
            return None;
        }
    };
    if name.is_empty() {
        refused(Refusal::InvalidName);
        forget(ws);
        return None;
    }

    let still_there = ws.with_host(generation, |side| {
        if !side.conns.contains_key(&conn) {
            return false;
        }
        if side.approval {
            let request = NEXT_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some(entry) = side.conns.get_mut(&conn) {
                entry.state = ConnState::Pending { request, name };
            }
        } else {
            side.admit(conn, &name);
        }
        true
    });
    if still_there != Some(true) {
        return None;
    }
    Some(conn)
}

/// A guest coming back with its token, whose first message the listener
/// handed over unverified: in at once if the token is the participant's,
/// turned away otherwise.
fn come_back(ws: &WaveSync, generation: u64, tx: &Tx, first: &str) -> Option<u64> {
    let refused = |reason| -> Option<u64> {
        let _ = tx.send(text(&HostMessage::Refused { reason }));
        None
    };
    let Ok(GuestMessage::Resume {
        protocol,
        participant,
        token,
        after,
    }) = decode_guest(first)
    else {
        return refused(Refusal::NotAllowed);
    };
    if let Err(reason) = check_protocol(protocol) {
        return refused(reason);
    }
    match ws.with_host(generation, |side| {
        side.resume(tx, participant, &token, after)
    }) {
        Some(Ok(conn)) => Some(conn),
        Some(Err(reason)) => {
            tracing::debug!(%participant, ?reason, "wavesync: a guest could not come back");
            refused(reason)
        }
        None => refused(Refusal::SessionEnded),
    }
}

enum Flow {
    Changed,
    Quiet,
    Close,
    /// A guest's transport request the session allows, for the host's
    /// player to carry out once the lock is released.
    Control {
        tx: super::Tx,
        req: u32,
        action: Action,
    },
    /// The guest offered the session is ready to host it, at `place`,
    /// answering the offer `offer`.
    HandOver {
        offer: u64,
        place: Place,
    },
}

/// A text frame from the guest of `conn`.
fn on_message(side: &mut HostSide, conn: u64, frame: &str) -> Flow {
    let Some(entry) = side.conns.get(&conn) else {
        return Flow::Close;
    };
    let tx = entry.tx.clone();
    let participant = match entry.state {
        ConnState::Admitted { participant, .. } => Some(participant),
        _ => None,
    };
    match decode_guest(frame) {
        Ok(GuestMessage::Ping { sent_ms }) => {
            let _ = tx.send(text(&HostMessage::Pong {
                sent_ms,
                host_ms: side.now_ms(),
            }));
            Flow::Quiet
        }
        Ok(GuestMessage::Request { req, action }) => {
            let Some(participant) = participant else {
                let _ = tx.send(text(&HostMessage::Answer {
                    req,
                    outcome: Outcome::Refused {
                        reason: Refusal::NotAllowed,
                    },
                }));
                return Flow::Quiet;
            };
            match action {
                // The host's player is the session's: a guest's transport
                // goes to it, when the session lets guests control it.
                Action::Play { .. }
                | Action::Pause
                | Action::Seek { .. }
                | Action::Next
                | Action::Previous => {
                    return match side.host.may_control(participant) {
                        Ok(()) => Flow::Control { tx, req, action },
                        Err(reason) => {
                            let _ = tx.send(text(&HostMessage::Answer {
                                req,
                                outcome: Outcome::Refused { reason },
                            }));
                            Flow::Quiet
                        }
                    };
                }
                // A guest's own tracks go into the host's play queue, in
                // their place among the host's rows (lot 4).
                Action::Add { entries, position } => {
                    let outcome = match side.add_guest_tracks(participant, entries, position) {
                        Ok(()) => Outcome::Applied {
                            seq: side.host.seq(),
                        },
                        Err(reason) => Outcome::Refused { reason },
                    };
                    let _ = tx.send(text(&HostMessage::Answer { req, outcome }));
                    return Flow::Changed;
                }
                Action::Remove { entry } => {
                    return match side.remove_guest_track(participant, entry) {
                        Ok(playing) => {
                            if playing {
                                // What plays left the queue: everyone moves on.
                                Flow::Control {
                                    tx,
                                    req,
                                    action: Action::Next,
                                }
                            } else {
                                let _ = tx.send(text(&HostMessage::Answer {
                                    req,
                                    outcome: Outcome::Applied {
                                        seq: side.host.seq(),
                                    },
                                }));
                                Flow::Changed
                            }
                        }
                        Err(reason) => {
                            let _ = tx.send(text(&HostMessage::Answer {
                                req,
                                outcome: Outcome::Refused { reason },
                            }));
                            Flow::Quiet
                        }
                    };
                }
                Action::Move { .. } => {
                    let _ = tx.send(text(&HostMessage::Answer {
                        req,
                        outcome: Outcome::Refused {
                            reason: Refusal::NotAllowed,
                        },
                    }));
                    return Flow::Quiet;
                }
                _ => {}
            }
            let leaving = matches!(action, Action::Leave);
            let now = side.now_ms();
            let outcome = match side.host.handle(participant, action, now) {
                Ok(ops) => {
                    side.broadcast(&ops, None);
                    side.forget_removed();
                    Outcome::Applied {
                        seq: side.host.seq(),
                    }
                }
                Err(reason) => Outcome::Refused { reason },
            };
            let _ = tx.send(text(&HostMessage::Answer { req, outcome }));
            if leaving {
                side.conns.remove(&conn);
                tracing::info!(%participant, "wavesync: a guest left");
                return Flow::Close;
            }
            Flow::Changed
        }
        Ok(GuestMessage::Join { .. } | GuestMessage::Resume { .. }) => {
            let _ = tx.send(text(&HostMessage::Refused {
                reason: Refusal::NotAllowed,
            }));
            Flow::Close
        }
        // An answer to the offer to host the session, from the guest it went
        // to and naming it; anyone else's, or one to an offer that ended,
        // changes nothing.
        Ok(GuestMessage::HandOverDeclined { offer }) => {
            if !side.answers_offer(participant, offer) {
                return Flow::Quiet;
            }
            side.offer_failed(false);
            Flow::Changed
        }
        Ok(GuestMessage::HandOverReady { offer, place }) => {
            if !side.answers_offer(participant, offer) {
                return Flow::Quiet;
            }
            match super::handover::read_place(&place) {
                Some(_) => Flow::HandOver { offer, place },
                None => {
                    side.offer_failed(true);
                    Flow::Changed
                }
            }
        }
        Err(WireError::Unsupported(kind)) => {
            let _ = tx.send(text(&HostMessage::Unsupported { kind }));
            Flow::Quiet
        }
        Err(_) => Flow::Close,
    }
}

#[cfg(test)]
mod unadmitted_tests {
    use super::*;

    fn conn(state: ConnState) -> Conn {
        let (tx, _rx) = super::super::outbox::channel();
        Conn {
            tx,
            state,
            reads: Default::default(),
            covers: Default::default(),
            port: None,
        }
    }

    /// The invitation keeps a place for the VPN's address however many
    /// local ones rank before it, and changes nothing without one.
    #[test]
    fn an_invitation_names_the_vpn_address_past_the_local_ones() {
        let ip = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let local = [
            "192.168.1.20",
            "10.5.0.2",
            "192.168.237.1",
            "10.0.2.1",
            "172.16.0.9",
        ];
        let mut admitted: Vec<Ipv4Addr> = local.iter().map(|s| ip(s)).collect();
        assert_eq!(invited(admitted.clone()), admitted[..MAX_INVITED].to_vec());
        admitted.push(ip("100.101.1.2"));
        let kept = invited(admitted);
        assert_eq!(kept.len(), MAX_INVITED);
        assert_eq!(kept[0], ip("192.168.1.20"), "the best stays first");
        assert_eq!(kept[MAX_INVITED - 1], ip("100.101.1.2"));
        // Already among the first: nothing moves.
        let early = vec![ip("192.168.1.20"), ip("100.101.1.2"), ip("10.5.0.2")];
        assert_eq!(invited(early.clone()), early);
    }

    /// Coming back takes the token the participant was given, and nothing
    /// else: not another participant's, not a fresh one, not once the
    /// session has forgotten it (lot 7).
    #[test]
    fn only_the_token_a_guest_was_given_brings_it_back() {
        let given = token::generate(TOKEN_PREFIX);
        let mut tokens = HashMap::new();
        tokens.insert(ParticipantId(2), TokenHash::of(&given));
        tokens.insert(
            ParticipantId(3),
            TokenHash::of(&token::generate(TOKEN_PREFIX)),
        );
        assert!(token_matches(
            &tokens,
            ParticipantId(2),
            &Secret::new(given.clone())
        ));
        assert!(
            !token_matches(&tokens, ParticipantId(3), &Secret::new(given.clone())),
            "another participant's number"
        );
        assert!(!token_matches(
            &tokens,
            ParticipantId(2),
            &Secret::new(token::generate(TOKEN_PREFIX))
        ));
        assert!(!token_matches(&tokens, ParticipantId(2), &Secret::new("")));
        assert!(!token_matches(
            &tokens,
            ParticipantId(2),
            &Secret::new(given[..given.len() - 1].to_string())
        ));
        let hash = tokens.remove(&ParticipantId(2)).unwrap();
        assert!(
            !token_matches(&tokens, ParticipantId(2), &Secret::new(given.clone())),
            "gone from the session"
        );

        // Removed while away: told so with its own token, and only with it.
        let mut gone = HashMap::new();
        gone.insert(ParticipantId(2), hash);
        assert_eq!(
            check_token(
                &tokens,
                &gone,
                ParticipantId(2),
                &Secret::new(given.clone())
            ),
            Err(Refusal::UnknownParticipant)
        );
        assert_eq!(
            check_token(
                &tokens,
                &gone,
                ParticipantId(2),
                &Secret::new(token::generate(TOKEN_PREFIX))
            ),
            Err(Refusal::NotAllowed),
            "a stranger learns nothing"
        );
        assert_eq!(
            check_token(&tokens, &gone, ParticipantId(9), &Secret::new(given)),
            Err(Refusal::NotAllowed)
        );
    }

    #[test]
    fn connections_not_let_in_are_bounded_and_the_guests_do_not_count() {
        let mut conns = HashMap::new();
        for id in 0..MAX_UNADMITTED as u64 {
            assert!(room_for_one_more(&conns));
            let state = if id % 2 == 0 {
                ConnState::Joining
            } else {
                ConnState::Pending {
                    request: id as u32,
                    name: "N".into(),
                }
            };
            conns.insert(id, conn(state));
        }
        assert!(!room_for_one_more(&conns), "one past the bound");
        // A guest let in frees nothing and takes nothing.
        conns.insert(
            100,
            conn(ConnState::Admitted {
                participant: ParticipantId(2),
            }),
        );
        assert!(!room_for_one_more(&conns));
        conns.remove(&0);
        assert!(
            room_for_one_more(&conns),
            "a join that ended gives its room back"
        );
    }
}
