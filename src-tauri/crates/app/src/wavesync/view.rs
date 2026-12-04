//! What the interface draws, built from the state in one place.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::Serialize;
use waveflow_core::wavesync::{Entry, EntryId, ParticipantState, Role, SessionState};

use super::host::ConnState;
use super::{EndReason, Inner, Session};

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct View {
    /// Counted for the whole process, taken under the lock the view is read
    /// under: of two views, the higher is the later state, however the two
    /// events arrive. The interface keeps the highest.
    pub revision: u64,
    pub status: Status,
    /// `host` or `guest` while a session runs.
    pub role: Option<&'static str>,
    pub ended_reason: Option<EndReason>,
    pub session_name: Option<String>,
    pub me: Option<u32>,
    /// The host's: the code to say aloud, as `ABCD-EFGH`.
    pub code: Option<String>,
    /// The host's: its certificate in four groups, to compare.
    pub fingerprint: Option<String>,
    /// The host's: the link to send to someone who cannot see the session.
    pub invitation: Option<String>,
    pub participants: Vec<ParticipantView>,
    pub queue: Vec<EntryView>,
    /// The host's: who is waiting to be let in.
    pub pending: Vec<PendingView>,
    pub approval: bool,
    pub wrong_codes: u32,
    /// The host's: when the session started (ms since the epoch) and whether
    /// anybody ever joined, for the firewall hint after a minute alone.
    pub started_at_ms: Option<i64>,
    pub ever_joined: bool,
    /// Whether every guest may play, pause, seek and skip for everyone.
    pub everyone_controls_playback: bool,
    /// A guest's: its connection to the host dropped and is being made
    /// again (lot 7).
    pub reconnecting: bool,
    /// The host's: the guest it offered the session to, while the offer
    /// waits (lot 7).
    pub offered_to: Option<u32>,
    /// The host's: the name of the guest the last offer went to, when it did
    /// not take the session.
    pub hand_over_failed: Option<String>,
    /// A guest's: `offered` while the host offers it the session,
    /// `preparing` once it accepted and until the session is its.
    pub hand_over: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    #[default]
    Idle,
    /// Connected, waiting for the host to let this machine in.
    Waiting,
    Active,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantView {
    pub id: u32,
    pub name: String,
    pub host: bool,
    pub me: bool,
    pub state: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryView {
    pub id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: u64,
    pub owner_id: u32,
    pub owner_name: Option<String>,
    pub mine: bool,
    /// The library track, for this machine's own entries only.
    pub track_id: Option<i64>,
    /// `played`, `current`, `upcoming` or `ownerAway`.
    pub state: &'static str,
    /// Whether the guests can hear it: a track on a network share or in DSD
    /// is listed, and not streamed yet.
    pub streamable: bool,
    /// The cover this machine shows for it, a file the webview may read:
    /// its own library's, or the one its owner sent (lot 6).
    pub cover: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingView {
    pub request: u32,
    pub name: String,
}

pub(super) fn build(inner: &Inner) -> View {
    let mut view = View {
        ended_reason: inner.last_end,
        ..View::default()
    };
    match &inner.session {
        None => {}
        Some(Session::Host(side)) => {
            view.status = Status::Active;
            view.role = Some("host");
            let cover_of = |entry: &Entry| match side.mirrored.covers.get(&entry.id) {
                Some(path) => Some(path.clone()),
                None => side.covers.path(entry).map(std::path::Path::to_path_buf),
            };
            fill(
                &mut view,
                side.host.state(),
                Some(side.host.host_id().0),
                &side.own,
                &cover_of,
            );
            view.code = Some(side.code.grouped());
            view.fingerprint = Some(side.fingerprint.short());
            view.invitation = side.invitation();
            let mut pending: Vec<PendingView> = side
                .conns
                .values()
                .filter_map(|conn| match &conn.state {
                    ConnState::Pending { request, name } => Some(PendingView {
                        request: *request,
                        name: name.clone(),
                    }),
                    _ => None,
                })
                .collect();
            pending.sort_by_key(|p| p.request);
            view.pending = pending;
            view.approval = side.approval;
            view.wrong_codes = side.wrong_codes;
            view.started_at_ms = Some(side.started_at_ms);
            view.ever_joined = side.ever_joined;
            view.offered_to = side.offer.as_ref().map(|o| o.to.0);
            view.hand_over_failed = side.hand_over_failed.clone();
        }
        Some(Session::Guest(side)) => {
            view.role = Some("guest");
            view.reconnecting = side.reconnecting.is_some();
            view.hand_over = side.hand_over.as_ref().map(|o| o.shown());
            match &side.replica {
                None => view.status = Status::Waiting,
                Some(replica) => {
                    view.status = Status::Active;
                    let own: HashMap<EntryId, i64> = side
                        .own
                        .iter()
                        .map(|(entry, own)| (*entry, own.track_id))
                        .collect();
                    let cover_of = |entry: &Entry| super::announce::guest_cover(side, entry);
                    fill(
                        &mut view,
                        replica.state(),
                        side.me.map(|p| p.0),
                        &own,
                        &cover_of,
                    );
                }
            }
        }
    }
    view
}

fn fill(
    view: &mut View,
    state: &SessionState,
    me: Option<u32>,
    own: &HashMap<EntryId, i64>,
    cover_of: &dyn Fn(&Entry) -> Option<PathBuf>,
) {
    view.session_name = Some(state.name().to_string());
    view.me = me;
    view.everyone_controls_playback = state.rights().everyone_controls_playback;
    view.participants = state
        .participants()
        .iter()
        .map(|p| ParticipantView {
            id: p.id.0,
            name: p.name.clone(),
            host: p.role == Role::Host,
            me: Some(p.id.0) == me,
            state: match p.state {
                ParticipantState::Listening => "listening",
                ParticipantState::Buffering => "buffering",
                ParticipantState::NotFollowing => "notFollowing",
                ParticipantState::Away => "away",
            },
        })
        .collect();
    let current = state.current().map(|e| e.id);
    view.queue = state
        .queue()
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let owner = state.participant(entry.owner);
            let away = !owner.is_some_and(|o| o.state != ParticipantState::Away);
            EntryView {
                id: entry.id.to_string(),
                title: entry.title.clone(),
                artists: entry.artists.clone(),
                album: entry.album.clone(),
                duration_ms: entry.duration_ms,
                owner_id: entry.owner.0,
                owner_name: owner.map(|o| o.name.clone()),
                mine: Some(entry.owner.0) == me,
                track_id: own.get(&entry.id).copied(),
                state: if index < state.cursor() {
                    "played"
                } else if Some(entry.id) == current {
                    "current"
                } else if away {
                    "ownerAway"
                } else {
                    "upcoming"
                },
                streamable: entry.size > 0,
                cover: cover_of(entry).map(|p| p.display().to_string()),
            }
        })
        .collect();
}
