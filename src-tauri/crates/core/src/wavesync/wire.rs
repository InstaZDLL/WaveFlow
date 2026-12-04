//! The control messages, as text frames of JSON.
//!
//! Every message is an object whose `type` names it. A peer that receives a
//! `type` it does not know answers [`HostMessage::Unsupported`] (or a guest
//! ends its part, the frame past [`MAX_TEXT_FRAME`] likewise) rather than
//! skipping it: a newer peer must learn that it was not understood. A text
//! frame is read only up to [`MAX_TEXT_FRAME`]; anything but an object is
//! malformed, whatever it holds.

use serde::{Deserialize, Serialize};

use super::{
    Action, EntryId, ParticipantId, Refusal, Secret, Sequenced, Snapshot, PROTOCOL_VERSION,
};

/// Largest text frame read, in bytes, under the WebSocket's own cap
/// ([`crate::lan::MAX_MESSAGE_BYTES`]). A full queue's snapshot fits, its
/// text at the caps of every entry and in any script: the entries' text is
/// cut to what JSON writes of it, and a test holds the two together.
pub const MAX_TEXT_FRAME: usize = 1536 * 1024;

/// What a guest sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuestMessage {
    /// The first message of a new participant, once the code exchange has
    /// succeeded: the name to show, and the protocol spoken.
    Join { protocol: u32, name: String },
    /// The first message of a participant coming back: who it was, the
    /// token it was given, the last op it applied.
    Resume {
        protocol: u32,
        participant: ParticipantId,
        token: Secret,
        after: u64,
    },
    /// An action, numbered by the guest so it can match the answer.
    Request { req: u32, action: Action },
    /// A clock probe: the guest's clock when it was sent.
    Ping { sent_ms: u64 },
    /// The host's offer `offer` to hand the session over is turned down
    /// (lot 7).
    HandOverDeclined { offer: u64 },
    /// The offer `offer` is taken: this guest listens at `place`, ready to
    /// host. An answer to an offer that no longer stands is ignored.
    HandOverReady { offer: u64, place: Place },
}

/// Where a session's new host listens (lot 7): the fingerprint of its
/// certificate in hex, its port and its addresses, the best first. Hostile
/// input like any other: the app reads the fingerprint and bounds the
/// addresses before it uses them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub fingerprint: String,
    pub port: u16,
    pub addresses: Vec<std::net::Ipv4Addr>,
}

/// A guest's token as the host keeps it, handed to the next host with the
/// session (lot 7): the hash, in hex, never the token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandedToken {
    pub participant: ParticipantId,
    pub hash: Secret,
}

/// What the host sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage {
    /// Admitted. `token` is sent once, on a first admission, and never
    /// again; the host keeps only its hash.
    Welcome {
        protocol: u32,
        you: ParticipantId,
        token: Option<Secret>,
        snapshot: Snapshot,
    },
    /// A returning participant's token was good: what it missed follows,
    /// as [`Self::Ops`] or [`Self::Snapshot`], or nothing when it missed
    /// nothing. Its number and token stay what they were.
    Resumed { protocol: u32 },
    /// Not admitted, or no longer.
    Refused { reason: Refusal },
    /// Ops, in sequence: the next ones, or those a reconnection missed.
    Ops { ops: Vec<Sequenced> },
    /// Start again from this.
    Snapshot { snapshot: Snapshot },
    /// The answer to a request: the last op it made (`seq`), or why not.
    Answer {
        req: u32,
        #[serde(flatten)]
        outcome: Outcome,
    },
    /// A clock probe's answer: the guest's time it echoes, the host's now.
    Pong { sent_ms: u64, host_ms: u64 },
    /// A message whose `type` the host does not know.
    Unsupported { kind: String },
    /// The host offers this guest to host the session in its place (lot 7):
    /// [`GuestMessage::HandOverReady`] or [`GuestMessage::HandOverDeclined`]
    /// answers it, naming the same `offer`.
    HandOverOffer { offer: u64 },
    /// The offer `offer` stands no more: its time ran out, or the session
    /// changed.
    HandOverWithdrawn { offer: u64 },
    /// The session is this guest's to host from now on: the ops that made
    /// it the host came before. What the old host kept comes with it: the
    /// tokens' hashes that let the others back in, the number the next
    /// participant gets, whether joining waits for an approval, and the
    /// entry ids no longer in the queue, which are never taken again
    /// ([`Host::revoked`](super::Host::revoked)).
    HandOverTo {
        next_participant: u32,
        approval: bool,
        tokens: Vec<HandedToken>,
        revoked: Vec<EntryId>,
    },
    /// The session has a new host, at `place`: this guest comes back to it
    /// as it would after a dropped connection.
    HandedOver { place: Place },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// Done; `seq` is the last op it produced, or the current one when it
    /// changed nothing.
    Applied {
        seq: u64,
    },
    Refused {
        reason: Refusal,
    },
}

/// Why a text frame was not read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    #[error("the frame is larger than {MAX_TEXT_FRAME} bytes")]
    TooLarge,
    /// A well-formed message of a type this build does not know. The type is
    /// cut to a few characters: it is the peer's text.
    #[error("unsupported message type")]
    Unsupported(String),
    #[error("malformed message")]
    Malformed,
}

/// Message types a guest may send, for telling a malformed message from an
/// unknown one.
const GUEST_TYPES: &[&str] = &[
    "join",
    "resume",
    "request",
    "ping",
    "hand_over_declined",
    "hand_over_ready",
];
const HOST_TYPES: &[&str] = &[
    "welcome",
    "resumed",
    "refused",
    "ops",
    "snapshot",
    "answer",
    "pong",
    "unsupported",
    "hand_over_offer",
    "hand_over_withdrawn",
    "hand_over_to",
    "handed_over",
];

/// Longest message type echoed back in [`HostMessage::Unsupported`].
const MAX_KIND_CHARS: usize = 32;

pub fn decode_guest(text: &str) -> Result<GuestMessage, WireError> {
    decode(text, GUEST_TYPES)
}

pub fn decode_host(text: &str) -> Result<HostMessage, WireError> {
    decode(text, HOST_TYPES)
}

pub fn encode<T: Serialize>(message: &T) -> String {
    // Infallible for these types: no map has a non-string key, no float is
    // serialised as anything JSON cannot hold (a NaN gain becomes null).
    serde_json::to_string(message).unwrap_or_default()
}

fn decode<T: for<'de> Deserialize<'de>>(text: &str, known: &[&str]) -> Result<T, WireError> {
    if text.len() > MAX_TEXT_FRAME {
        return Err(WireError::TooLarge);
    }
    // An object or nothing: serde would read `["teleport"]` as a message
    // whose fields come in order, and take it for a type unknown.
    if !text.trim_start().starts_with('{') {
        return Err(WireError::Malformed);
    }
    match serde_json::from_str::<T>(text) {
        Ok(message) => Ok(message),
        Err(_) => {
            #[derive(Deserialize)]
            struct Kind {
                #[serde(rename = "type")]
                kind: String,
            }
            match serde_json::from_str::<Kind>(text) {
                Ok(Kind { kind }) if !known.contains(&kind.as_str()) => Err(
                    WireError::Unsupported(kind.chars().take(MAX_KIND_CHARS).collect()),
                ),
                _ => Err(WireError::Malformed),
            }
        }
    }
}

/// Whether a peer announcing `protocol` can take part.
pub fn check_protocol(protocol: u32) -> Result<(), Refusal> {
    if protocol == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(Refusal::ProtocolMismatch)
    }
}
