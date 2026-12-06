//! The host's half: turning requests into ops, and keeping the log.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use super::wire::{encode, HostMessage, MAX_TEXT_FRAME};
use super::{
    Anchor, Entry, EntryId, Op, Participant, ParticipantId, ParticipantState, Position, Refusal,
    Rights, Role, Sequenced, SessionState, Snapshot, Transition, LOG_KEPT, MAX_PARTICIPANTS,
    MAX_PLAYED_KEPT, MAX_UPCOMING,
};

/// A restart counts as going back to the start of the track. Earlier
/// entries have been played and are no longer readable, so there is no
/// previous track to go to.
const RESTART_MS: u64 = 0;

/// What a participant asks the host to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// Add tracks the sender owns. Guests add at the end; the host anywhere.
    Add {
        entries: Vec<Entry>,
        position: Position,
    },
    /// Take an entry out: the sender's own, or any for the host. Removing
    /// what plays skips it for everyone.
    Remove {
        entry: EntryId,
    },
    /// Host only.
    Move {
        entry: EntryId,
        position: Position,
    },
    /// Play `entry`, or resume what is paused, or start the queue.
    Play {
        entry: Option<EntryId>,
    },
    Pause,
    Seek {
        position_ms: u64,
    },
    Next,
    /// Back to the start of what plays.
    Previous,
    /// The host's own player finished `entry`. Host only; ignored when
    /// `entry` no longer plays, so a late report never skips twice.
    ///
    /// Two plays of the same entry are not told apart here (it ended, then a
    /// restart arrived before the report): the app sends the report only for
    /// the load it belongs to, which its load intent names. A play counter
    /// in the report would instead stall the session whenever the report and
    /// the counter disagreed.
    Ended {
        entry: EntryId,
    },
    /// The sender's own row: listening, buffering or not following. Only the
    /// host marks anyone away, when their connection drops.
    SetState {
        state: ParticipantState,
    },
    /// Host only.
    SetRights {
        rights: Rights,
    },
    /// Host only: send a participant away for good.
    RemoveParticipant {
        participant: ParticipantId,
    },
    /// A guest leaving on purpose. The host ends the session instead.
    Leave,
    /// Host only.
    EndSession,
}

/// What a participant that reconnects is sent.
#[derive(Debug, Clone, PartialEq)]
pub enum CatchUp {
    /// It has everything.
    UpToDate,
    /// The ops it missed, in order.
    Ops(Vec<Sequenced>),
    /// Too much was missed, or what it claims to have is not what the host
    /// sent: start again from this.
    Snapshot(Snapshot),
}

/// Most revoked entry ids a host hands over with the session: about
/// 640 KiB of a hand-over message, far more than a session of a few days
/// adds.
pub const MAX_REVOKED_HANDED: usize = 16_384;

/// A session, as its host holds it.
#[derive(Debug, Clone)]
pub struct Host {
    state: SessionState,
    seq: u64,
    log: VecDeque<Sequenced>,
    host: ParticipantId,
    next_participant: u32,
    /// Every entry id the session has seen, removed ones included: an id is
    /// never readable again once it has been revoked.
    seen: HashSet<EntryId>,
    /// Set once this host handed the session to a guest: it takes nothing
    /// more (lot 7).
    handed_over: bool,
}

impl Host {
    /// Open a session named `name`, hosted by `host_name`, at `now_ms` of the
    /// host's clock.
    pub fn new(name: &str, host_name: &str, now_ms: u64) -> Result<Self, Refusal> {
        let name = super::clean_name(name);
        let host_name = super::clean_name(host_name);
        if name.is_empty() || host_name.is_empty() {
            return Err(Refusal::InvalidName);
        }
        let host = ParticipantId(1);
        let state = SessionState::new(
            name,
            Participant {
                id: host,
                name: host_name,
                role: Role::Host,
                state: ParticipantState::Listening,
            },
            now_ms,
        );
        Ok(Self {
            state,
            seq: 0,
            log: VecDeque::new(),
            host,
            next_participant: 2,
            seen: HashSet::new(),
            handed_over: false,
        })
    }

    /// Host the session `snapshot` holds, which its host handed to `me`
    /// (lot 7): the state and its sequence go on from there, so a guest
    /// coming back with the last op it applied is up to date. The log
    /// starts empty, and a guest further behind starts again from a
    /// snapshot. `next_participant` is the old host's next number, so no
    /// number of someone who left is given again (an entry of theirs may
    /// still play); `revoked` are the ids the old host saw that are no
    /// longer in the queue ([`Self::revoked`]), so none is taken again.
    ///
    /// Refused unless the state names `me` its host, once it has ended, and
    /// with more than [`MAX_REVOKED_HANDED`] revoked ids, which no host
    /// sends: one it kept a part of could take an id of the rest again.
    pub fn take_over(
        snapshot: Snapshot,
        me: ParticipantId,
        next_participant: u32,
        revoked: impl IntoIterator<Item = EntryId>,
    ) -> Result<Self, Refusal> {
        let Snapshot { seq, state } = snapshot;
        if state.has_ended() {
            return Err(Refusal::SessionEnded);
        }
        match state.participant(me) {
            Some(p) if p.role == Role::Host => {}
            Some(_) => return Err(Refusal::NotAllowed),
            None => return Err(Refusal::UnknownParticipant),
        }
        let highest = state
            .participants()
            .iter()
            .map(|p| p.id.0)
            .max()
            .unwrap_or(0);
        let revoked: Vec<EntryId> = revoked.into_iter().take(MAX_REVOKED_HANDED + 1).collect();
        if revoked.len() > MAX_REVOKED_HANDED {
            return Err(Refusal::NotAllowed);
        }
        let seen = state.queue().iter().map(|e| e.id).chain(revoked).collect();
        Ok(Self {
            state,
            seq,
            log: VecDeque::new(),
            host: me,
            next_participant: next_participant.max(highest.saturating_add(1)),
            seen,
            handed_over: false,
        })
    }

    /// Restart the session's clock on this host's, after [`Self::take_over`]:
    /// the anchor the old host left counts in its clock, which this host
    /// does not share, so a guest reading it on this one would put the
    /// playback back where it was when that anchor was taken. `anchor` is
    /// what this host's player does now, on its own clock; the cursor moves
    /// to its entry when that one is the anchor's or comes after it, and
    /// otherwise (its player holds none of the queue) nothing plays as of
    /// `anchor.at_ms` until its player is read again. Written as one
    /// `Transport`, before any guest comes back, so each finds it first.
    pub fn restart_clock(&mut self, anchor: Anchor) -> Vec<Sequenced> {
        if self.live().is_err() {
            return Vec::new();
        }
        let current = self.state.cursor();
        let (cursor, anchor) = match anchor.entry.and_then(|e| self.state.index_of(e)) {
            Some(at) if at >= current => {
                let duration_ms = self.state.queue()[at].duration_ms;
                (
                    at,
                    Anchor {
                        position_ms: anchor.position_ms.min(duration_ms),
                        ..anchor
                    },
                )
            }
            _ => (current, Anchor::idle(anchor.at_ms)),
        };
        self.commit(vec![Op::Transport { cursor, anchor }])
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    /// The last op made; 0 before the first.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The host's own participant id.
    pub fn host_id(&self) -> ParticipantId {
        self.host
    }

    /// The number the next participant let in would get.
    pub fn next_participant(&self) -> u32 {
        self.next_participant
    }

    /// The entry ids this session saw that are no longer in its queue
    /// (removed, or played and trimmed): what a host handing the session
    /// over passes on, so the next one never takes them again either. A
    /// session with more than [`MAX_REVOKED_HANDED`] is not handed over.
    pub fn revoked(&self) -> Vec<EntryId> {
        let queued: HashSet<EntryId> = self.state.queue().iter().map(|e| e.id).collect();
        self.seen
            .iter()
            .filter(|id| !queued.contains(id))
            .copied()
            .collect()
    }

    fn revoked_count(&self) -> usize {
        let queued = self
            .state
            .queue()
            .iter()
            .filter(|e| self.seen.contains(&e.id))
            .count();
        self.seen.len() - queued
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            seq: self.seq,
            state: self.state.clone(),
        }
    }

    /// Let someone in, once the code and the host's approval are settled (the
    /// app's part). They start from [`Self::snapshot`] taken after this.
    pub fn admit(&mut self, name: &str) -> Result<(ParticipantId, Vec<Sequenced>), Refusal> {
        self.live()?;
        let name = super::clean_name(name);
        if name.is_empty() {
            return Err(Refusal::InvalidName);
        }
        if self.state.participants().len() >= MAX_PARTICIPANTS {
            return Err(Refusal::SessionFull);
        }
        // A number taken over from another host may be the last there is,
        // or one already given: never wrapped round, never given twice.
        let id = ParticipantId(self.next_participant);
        let next = self.next_participant.checked_add(1);
        let Some(next) = next.filter(|_| self.state.participant(id).is_none()) else {
            return Err(Refusal::SessionFull);
        };
        self.next_participant = next;
        let ops = self.commit(vec![Op::ParticipantJoined {
            participant: Participant {
                id,
                name,
                role: Role::Guest,
                state: ParticipantState::Listening,
            },
        }]);
        Ok((id, ops))
    }

    /// A guest's connection dropped: they are away, and their entries are
    /// skipped until they come back. What plays keeps playing from what the
    /// listeners already hold; the host's player reports its end as usual.
    pub fn connection_lost(&mut self, who: ParticipantId) -> Vec<Sequenced> {
        self.set_state(who, ParticipantState::Away)
    }

    /// The same guest is back, on a new connection the app authenticated.
    pub fn reconnected(&mut self, who: ParticipantId) -> Vec<Sequenced> {
        self.set_state(who, ParticipantState::Listening)
    }

    /// A guest coming back on a new connection with the token the app has
    /// checked (lot 7): what it missed since `after`, the last op it
    /// applied, then the ops that mark it present again. The caller sends
    /// the catch-up to that connection first and broadcasts the ops after
    /// it, to everyone, the returning guest included, so its replica meets
    /// them in order.
    ///
    /// Refused when the session ended, when `who` is not in it any more (it
    /// left on purpose or was removed: decision 13, it does not come back as
    /// the same participant), and for the host, who has no connection.
    pub fn resume(
        &mut self,
        who: ParticipantId,
        after: u64,
    ) -> Result<(CatchUp, Vec<Sequenced>), Refusal> {
        self.live()?;
        let participant = self
            .state
            .participant(who)
            .ok_or(Refusal::UnknownParticipant)?;
        if participant.role != Role::Guest {
            return Err(Refusal::NotAllowed);
        }
        let catch_up = self.catch_up(after);
        Ok((catch_up, self.reconnected(who)))
    }

    fn set_state(&mut self, who: ParticipantId, state: ParticipantState) -> Vec<Sequenced> {
        match self.state.participant(who) {
            Some(p) if p.role == Role::Guest && p.state != state && self.live().is_ok() => self
                .commit(vec![Op::ParticipantStateChanged {
                    participant: who,
                    state,
                }]),
            _ => Vec::new(),
        }
    }

    /// What a participant that has applied every op up to `after` is missing.
    pub fn catch_up(&self, after: u64) -> CatchUp {
        self.catch_up_within(after, MAX_TEXT_FRAME)
    }

    /// [`Self::catch_up`], with ops that come to more than `limit` bytes of
    /// one message sent as a snapshot instead: each op fits a frame, not
    /// every run of them, and a frame past the limit ends the connection,
    /// while a snapshot is bounded to fit one.
    pub(crate) fn catch_up_within(&self, after: u64, limit: usize) -> CatchUp {
        if after == self.seq {
            return CatchUp::UpToDate;
        }
        // The log holds ops `oldest..=seq`; `after` must be at most one
        // before the oldest for the rest to follow on.
        let oldest = self.log.front().map_or(self.seq + 1, |s| s.seq);
        if after > self.seq || after + 1 < oldest {
            return CatchUp::Snapshot(self.snapshot());
        }
        let ops: Vec<Sequenced> = self.log.iter().filter(|s| s.seq > after).cloned().collect();
        // Measured as the message that carries them; a resumption is rare
        // and the log short, so the copy costs little.
        if encode(&HostMessage::Ops { ops: ops.clone() }).len() > limit {
            return CatchUp::Snapshot(self.snapshot());
        }
        CatchUp::Ops(ops)
    }

    /// Answer a request from `from` at `now_ms` of the host's clock: the ops
    /// it made, possibly none, or why not.
    pub fn handle(
        &mut self,
        from: ParticipantId,
        action: Action,
        now_ms: u64,
    ) -> Result<Vec<Sequenced>, Refusal> {
        self.live()?;
        let sender = self
            .state
            .participant(from)
            .ok_or(Refusal::UnknownParticipant)?;
        let is_host = sender.role == Role::Host;
        let away = sender.state == ParticipantState::Away;
        let controls = is_host || self.state.rights().everyone_controls_playback;

        let ops = match action {
            Action::Add { entries, position } => {
                if !is_host && position != Position::End {
                    return Err(Refusal::NotAllowed);
                }
                if away {
                    return Err(Refusal::NotAllowed);
                }
                self.add(from, entries, position)?
            }
            Action::Remove { entry } => {
                let owner = self.state.queue()[self.index(entry)?].owner;
                if !is_host && owner != from {
                    return Err(Refusal::NotAllowed);
                }
                self.remove(entry, now_ms)
            }
            Action::Move { entry, position } => {
                if !is_host {
                    return Err(Refusal::NotAllowed);
                }
                let index = self.index(entry)?;
                if index < self.state.next_slot() || position == Position::After(entry) {
                    return Err(Refusal::NotAllowed);
                }
                if let Position::After(after) = position {
                    let at = self.index(after)?;
                    if at < self.state.cursor() {
                        return Err(Refusal::EntryGone);
                    }
                }
                vec![Op::EntryMoved { entry, position }]
            }
            Action::Play { entry } => {
                if !controls {
                    return Err(Refusal::NotAllowed);
                }
                self.play(entry, now_ms)?
            }
            Action::Pause => {
                if !controls {
                    return Err(Refusal::NotAllowed);
                }
                let anchor = self.state.anchor();
                if anchor.entry.is_none() || !anchor.playing {
                    Vec::new()
                } else {
                    // Not past the end: a pause that arrives after the
                    // track ended, before its end was reported, stops on its
                    // last millisecond.
                    let duration = self.state.current().map_or(0, |e| e.duration_ms);
                    self.transport(
                        self.state.cursor(),
                        anchor.entry,
                        anchor.position_at(now_ms).min(duration),
                        now_ms,
                        false,
                    )
                }
            }
            Action::Seek { position_ms } => {
                if !controls {
                    return Err(Refusal::NotAllowed);
                }
                let current = self.state.current().ok_or(Refusal::NothingToPlay)?;
                let position = position_ms.min(current.duration_ms);
                let anchor = self.state.anchor();
                self.transport(
                    self.state.cursor(),
                    anchor.entry,
                    position,
                    now_ms,
                    anchor.playing,
                )
            }
            Action::Next => {
                if !controls {
                    return Err(Refusal::NotAllowed);
                }
                self.advance(now_ms, true)
            }
            Action::Previous => {
                if !controls {
                    return Err(Refusal::NotAllowed);
                }
                let anchor = self.state.anchor();
                if anchor.entry.is_none() {
                    return Err(Refusal::NothingToPlay);
                }
                self.transport(
                    self.state.cursor(),
                    anchor.entry,
                    RESTART_MS,
                    now_ms,
                    anchor.playing,
                )
            }
            Action::Ended { entry } => {
                if !is_host {
                    return Err(Refusal::NotAllowed);
                }
                if self.state.anchor().entry != Some(entry) {
                    Vec::new()
                } else {
                    let playing = self.state.anchor().playing;
                    self.advance(now_ms, playing)
                }
            }
            Action::SetState { state } => {
                // Away is the host's to set and to clear: a message still in
                // flight from a connection the host saw drop does not bring
                // its sender back, only `reconnected` does.
                if state == ParticipantState::Away || away {
                    return Err(Refusal::NotAllowed);
                }
                if self.state.participant(from).map(|p| p.state) == Some(state) {
                    Vec::new()
                } else {
                    vec![Op::ParticipantStateChanged {
                        participant: from,
                        state,
                    }]
                }
            }
            Action::SetRights { rights } => {
                if !is_host {
                    return Err(Refusal::NotAllowed);
                }
                if rights == self.state.rights() {
                    Vec::new()
                } else {
                    vec![Op::RightsChanged { rights }]
                }
            }
            Action::RemoveParticipant { participant } => {
                if !is_host || participant == self.host {
                    return Err(Refusal::NotAllowed);
                }
                if self.state.participant(participant).is_none() {
                    return Err(Refusal::UnknownParticipant);
                }
                self.depart(participant, true)
            }
            Action::Leave => {
                if is_host {
                    return Err(Refusal::NotAllowed);
                }
                self.depart(from, false)
            }
            Action::EndSession => {
                if !is_host {
                    return Err(Refusal::NotAllowed);
                }
                vec![Op::Ended]
            }
        };
        Ok(self.commit(ops))
    }

    /// Publish the host's own play queue as it stands now: `entries` in play
    /// order, `cursor` on what plays (or on the next to play when nothing
    /// does), `anchor` what the host's player is doing. During a session the
    /// host's play queue is the session's (RFC-010 decision 3), so this is
    /// how the queue changes: one `Transport` when only the playback moved
    /// forward, one `Mirror` when the queue changed or went back, nothing
    /// when neither did. The caller keeps an entry's id for the same queue
    /// row from one call to the next, so that a guest reading it carries on
    /// through a reorder.
    pub fn mirror(&mut self, entries: Vec<Entry>, cursor: usize, anchor: Anchor) -> Vec<Sequenced> {
        if self.live().is_err() {
            return Vec::new();
        }
        let me = self.host;
        // A repeated id is kept once, the cursor following the entry it was on.
        let mut first: HashMap<EntryId, usize> = HashMap::new();
        let mut kept = Vec::with_capacity(entries.len());
        let mut cursor_at = None;
        for (i, entry) in entries.into_iter().enumerate() {
            let at = *first.entry(entry.id).or_insert_with(|| {
                kept.push(entry);
                kept.len() - 1
            });
            if i == cursor {
                cursor_at = Some(at);
            }
        }
        let cursor = cursor_at.unwrap_or(kept.len());
        // Too long a queue is cut around the cursor: the played entries the
        // state keeps before it, then what plays and what follows, at most
        // `MAX_UPCOMING` of those, whatever room the played part left.
        let start = cursor.saturating_sub(MAX_PLAYED_KEPT);
        let cap = (cursor - start) + MAX_UPCOMING;
        // A guest's entry keeps its owner while the owner is in the session
        // (it was admitted by `admit_entries`); every other entry is the
        // host's.
        let entries: Vec<Entry> = kept
            .into_iter()
            .skip(start)
            .take(cap)
            .map(|e| {
                let owner = if self.state.participant(e.owner).is_some() {
                    e.owner
                } else {
                    me
                };
                e.mirrored(owner)
            })
            .collect();
        let cursor = (cursor - start).min(entries.len());
        let anchor = match (anchor.entry, entries.get(cursor)) {
            (None, _) => Anchor::idle(anchor.at_ms),
            (Some(id), Some(e)) if e.id == id => Anchor {
                position_ms: anchor.position_ms.min(e.duration_ms),
                ..anchor
            },
            _ => Anchor::idle(anchor.at_ms),
        };
        // Every id published is taken: a guest's entry may never come to
        // stand for one of the host's rows.
        self.seen.extend(entries.iter().map(|e| e.id));
        let same_entries = self.state.queue() == entries.as_slice();
        let op = if same_entries && cursor >= self.state.cursor() {
            if self.state.cursor() == cursor && self.state.anchor() == anchor {
                return Vec::new();
            }
            Op::Transport { cursor, anchor }
        } else {
            Op::Mirror {
                entries,
                cursor,
                anchor,
            }
        };
        self.commit(vec![op])
    }

    /// Publish how the host's player now goes from one track to the next;
    /// nothing when it did not change. A transition prepared after an entry
    /// the queue no longer has is dropped.
    pub fn set_transition(&mut self, mut transition: Transition) -> Vec<Sequenced> {
        if self.live().is_err() {
            return Vec::new();
        }
        if transition
            .next
            .is_some_and(|n| self.state.index_of(n.after).is_none())
        {
            transition.next = None;
        }
        // Nor a next entry the queue does not hold.
        if let Some(next) = transition.next.as_mut() {
            if next.entry.is_some_and(|e| self.state.index_of(e).is_none()) {
                next.entry = None;
            }
        }
        if transition == self.state.transition() {
            return Vec::new();
        }
        self.commit(vec![Op::TransitionChanged { transition }])
    }

    /// Whether `from` may play, pause, seek or skip: the host, or anyone
    /// when the host lets everyone control the playback. The host's player
    /// carries the request out, and [`Self::mirror`] publishes the result.
    pub fn may_control(&self, from: ParticipantId) -> Result<(), Refusal> {
        self.live()?;
        let sender = self
            .state
            .participant(from)
            .ok_or(Refusal::UnknownParticipant)?;
        if sender.role == Role::Host || self.state.rights().everyone_controls_playback {
            Ok(())
        } else {
            Err(Refusal::NotAllowed)
        }
    }

    /// A guest's tracks for the shared queue (lot 4): cleaned and checked as
    /// any entry from a peer, owned by `from`, their ids never taken before.
    /// The host's app places them in its play queue; [`Self::mirror`]
    /// publishes them with their owner. Nothing is applied here.
    pub fn admit_entries(
        &mut self,
        from: ParticipantId,
        entries: Vec<Entry>,
    ) -> Result<Vec<Entry>, Refusal> {
        self.live()?;
        let sender = self
            .state
            .participant(from)
            .ok_or(Refusal::UnknownParticipant)?;
        if sender.state == ParticipantState::Away {
            return Err(Refusal::NotAllowed);
        }
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        if self.state.upcoming().len() + entries.len() > MAX_UPCOMING {
            return Err(Refusal::QueueFull);
        }
        let mut ids = HashSet::new();
        let mut admitted = Vec::with_capacity(entries.len());
        for entry in entries {
            // Nor an id the queue shows now: the host's own rows are not in
            // `seen` until `mirror` publishes them.
            if self.seen.contains(&entry.id)
                || self.state.index_of(entry.id).is_some()
                || !ids.insert(entry.id)
            {
                return Err(Refusal::DuplicateEntry);
            }
            admitted.push(entry.admitted(from)?);
        }
        self.seen.extend(ids);
        Ok(admitted)
    }

    /// Whether `from` may take out an entry `owner` added: its owner, or the
    /// host (decision 6).
    pub fn may_remove(&self, from: ParticipantId, owner: ParticipantId) -> Result<(), Refusal> {
        self.live()?;
        let sender = self
            .state
            .participant(from)
            .ok_or(Refusal::UnknownParticipant)?;
        if sender.role == Role::Host || owner == from {
            Ok(())
        } else {
            Err(Refusal::NotAllowed)
        }
    }

    /// End the session from the host's side, whatever the reason (the host
    /// quit, offline mode came on). Nothing once it was handed over: the
    /// session goes on with its new host.
    pub fn end(&mut self) -> Vec<Sequenced> {
        if self.state.has_ended() || self.handed_over {
            return Vec::new();
        }
        self.commit(vec![Op::Ended])
    }

    /// Hand the session to the guest `to` (lot 7): it hosts from now on,
    /// and this host leaves as a guest leaving on purpose does (decision
    /// 13), the entries it still had to play going with it and the one
    /// playing finishing from what the listeners hold. `to` must be a guest
    /// whose connection is up. Every op is sent before the old host lets
    /// go, so a replica meets them in order; afterwards nothing is taken
    /// here.
    pub fn hand_over(&mut self, to: ParticipantId) -> Result<Vec<Sequenced>, Refusal> {
        self.live()?;
        let participant = self
            .state
            .participant(to)
            .ok_or(Refusal::UnknownParticipant)?;
        if participant.role != Role::Guest || participant.state == ParticipantState::Away {
            return Err(Refusal::NotAllowed);
        }
        let old = self.host;
        // Built before the change of host: the old host's entries are read
        // from the state they are in.
        let leaving = self.depart(old, false);
        // More revoked ids than the next host is handed, counting those the
        // departure removes: refused rather than let one of them be taken
        // again there.
        let removed = leaving
            .iter()
            .filter(|op| matches!(op, Op::EntryRemoved { .. }))
            .count();
        if self.revoked_count() + removed > MAX_REVOKED_HANDED {
            return Err(Refusal::NotAllowed);
        }
        let mut ops = vec![Op::HostChanged { participant: to }];
        ops.extend(leaving);
        let out = self.commit(ops);
        self.host = to;
        self.handed_over = true;
        Ok(out)
    }

    fn live(&self) -> Result<(), Refusal> {
        if self.state.has_ended() || self.handed_over {
            Err(Refusal::SessionEnded)
        } else {
            Ok(())
        }
    }

    fn index(&self, entry: EntryId) -> Result<usize, Refusal> {
        self.state.index_of(entry).ok_or(Refusal::EntryGone)
    }

    fn add(
        &mut self,
        owner: ParticipantId,
        entries: Vec<Entry>,
        position: Position,
    ) -> Result<Vec<Op>, Refusal> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        if self.state.upcoming().len() + entries.len() > MAX_UPCOMING {
            return Err(Refusal::QueueFull);
        }
        if let Position::After(after) = position {
            if self.index(after)? < self.state.cursor() {
                return Err(Refusal::EntryGone);
            }
        }
        let mut ids = HashSet::new();
        let mut admitted = Vec::with_capacity(entries.len());
        for entry in entries {
            if self.seen.contains(&entry.id) || !ids.insert(entry.id) {
                return Err(Refusal::DuplicateEntry);
            }
            admitted.push(entry.admitted(owner)?);
        }
        self.seen.extend(ids);
        Ok(vec![Op::EntriesAdded {
            entries: admitted,
            position,
        }])
    }

    /// Ops removing `entry`; removing what plays moves on to the next
    /// playable entry, keeping the play / pause state.
    fn remove(&self, entry: EntryId, now_ms: u64) -> Vec<Op> {
        let anchor = self.state.anchor();
        let mut ops = vec![Op::EntryRemoved { entry }];
        if anchor.entry == Some(entry) {
            let mut after = self.state.clone();
            // Infallible: the entry was just found in this same state.
            let _ = after.apply(&ops[0]);
            ops.push(next_transport(
                &after,
                after.cursor(),
                now_ms,
                anchor.playing,
            ));
        }
        ops
    }

    fn play(&self, entry: Option<EntryId>, now_ms: u64) -> Result<Vec<Op>, Refusal> {
        let anchor = self.state.anchor();
        match entry {
            Some(entry) => {
                let index = self.index(entry)?;
                if index < self.state.cursor() {
                    return Err(Refusal::EntryGone);
                }
                if !self.owner_present(&self.state.queue()[index]) {
                    return Err(Refusal::NothingToPlay);
                }
                Ok(self.transport(index, Some(entry), 0, now_ms, true))
            }
            None if anchor.entry.is_some() => {
                if anchor.playing {
                    return Ok(Vec::new());
                }
                // A paused entry whose owner has gone away or left cannot be
                // resumed: its bytes may stop at any point. Resuming moves on
                // to the next entry that can play, as the end of it would.
                let resumable = self
                    .state
                    .current()
                    .is_some_and(|current| self.owner_present(current));
                if !resumable {
                    return match self.playable_from(self.state.next_slot()) {
                        Some(_) => Ok(self.advance(now_ms, true)),
                        None => Err(Refusal::NothingToPlay),
                    };
                }
                Ok(self.transport(
                    self.state.cursor(),
                    anchor.entry,
                    anchor.position_ms,
                    now_ms,
                    true,
                ))
            }
            None => match self.playable_from(self.state.cursor()) {
                Some(index) => {
                    let id = self.state.queue()[index].id;
                    Ok(self.transport(index, Some(id), 0, now_ms, true))
                }
                None => Err(Refusal::NothingToPlay),
            },
        }
    }

    /// Move to the next playable entry after what plays, or stop at the end.
    fn advance(&self, now_ms: u64, playing: bool) -> Vec<Op> {
        vec![next_transport(
            &self.state,
            self.state.next_slot(),
            now_ms,
            playing,
        )]
    }

    fn transport(
        &self,
        cursor: usize,
        entry: Option<EntryId>,
        position_ms: u64,
        now_ms: u64,
        playing: bool,
    ) -> Vec<Op> {
        vec![Op::Transport {
            cursor,
            anchor: Anchor {
                entry,
                position_ms,
                at_ms: now_ms,
                playing: playing && entry.is_some(),
            },
        }]
    }

    fn playable_from(&self, from: usize) -> Option<usize> {
        playable_from(&self.state, from)
    }

    fn owner_present(&self, entry: &Entry) -> bool {
        owner_present(&self.state, entry)
    }

    /// Ops for `who` leaving for good: the entries they still had to play go
    /// with them; one already playing finishes from what the listeners hold.
    fn depart(&self, who: ParticipantId, removed: bool) -> Vec<Op> {
        let current = self.state.anchor().entry;
        let mut ops: Vec<Op> = self
            .state
            .upcoming()
            .iter()
            .filter(|e| e.owner == who && Some(e.id) != current)
            .map(|e| Op::EntryRemoved { entry: e.id })
            .collect();
        ops.push(Op::ParticipantLeft {
            participant: who,
            removed,
        });
        ops
    }

    /// Number `ops`, apply them and keep them in the log. They were built
    /// from the current state, so applying cannot fail; if it ever did, the
    /// op is dropped rather than broadcast, so no replica is told something
    /// the host does not hold.
    fn commit(&mut self, ops: Vec<Op>) -> Vec<Sequenced> {
        let mut out = Vec::with_capacity(ops.len());
        for op in ops {
            if self.state.apply(&op).is_err() {
                debug_assert!(false, "the host built an op it cannot apply: {op:?}");
                continue;
            }
            self.seq += 1;
            let sequenced = Sequenced { seq: self.seq, op };
            self.log.push_back(sequenced.clone());
            if self.log.len() > LOG_KEPT {
                self.log.pop_front();
            }
            out.push(sequenced);
        }
        out
    }
}

/// Whether `entry`'s owner is in the session and connected.
fn owner_present(state: &SessionState, entry: &Entry) -> bool {
    state
        .participant(entry.owner)
        .is_some_and(|p| p.state != ParticipantState::Away)
}

/// The first entry at or after `from` whose owner is present.
fn playable_from(state: &SessionState, from: usize) -> Option<usize> {
    (from..state.queue().len()).find(|&i| owner_present(state, &state.queue()[i]))
}

/// The transport to the first playable entry at or after `from`, or to the
/// end of the queue with nothing playing. Entries skipped on the way count
/// as played.
fn next_transport(state: &SessionState, from: usize, now_ms: u64, playing: bool) -> Op {
    match playable_from(state, from) {
        Some(index) => Op::Transport {
            cursor: index,
            anchor: Anchor {
                entry: Some(state.queue()[index].id),
                position_ms: 0,
                at_ms: now_ms,
                playing,
            },
        },
        None => Op::Transport {
            cursor: state.queue().len(),
            anchor: Anchor::idle(now_ms),
        },
    }
}
