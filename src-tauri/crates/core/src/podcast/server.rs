//! Podcast responses shared by the desktop clients.

use serde::{Deserialize, Serialize};

const INVALID_FEED: &str = "invalid_feed";
const UNNAMED_FAILURE: &str = "unavailable";
const STORED: &str = "completed";

/// A channel on the server. Feed addresses are separate from the channel presented to a listener.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ServerChannel {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    /// The cover in the server's artwork store, fetched by hash.
    pub artwork_hash: Option<String>,
    /// Why the server's last fetch of the feed failed, as a word.
    #[serde(default, deserialize_with = "stored_word")]
    pub error: Option<String>,
    pub refreshed_at: Option<i64>,
    pub episode_count: i64,
    /// On a read of one channel, newest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episodes: Option<Vec<ServerEpisode>>,
}

/// An episode on the server, and this account's position in it. Declares no address.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ServerEpisode {
    pub id: String,
    pub channel_id: String,
    pub channel_title: String,
    pub artwork_hash: Option<String>,
    pub title: String,
    pub description: Option<String>,
    pub published_at: Option<i64>,
    pub duration_ms: Option<i64>,
    /// `new`, `downloading`, `completed`, `error` or `deleted`. Only `completed`
    /// plays: the server downloads, and never relays.
    pub status: String,
    /// Why its download failed, as a word.
    #[serde(default, deserialize_with = "stored_word")]
    pub error: Option<String>,
    pub size: Option<i64>,
    pub content_type: Option<String>,
    /// Where this account stopped, from its bookmark. `None` is an episode never
    /// started and one finished alike: the server keeps no played state.
    pub position_ms: Option<i64>,
}

impl ServerEpisode {
    pub fn is_stored(&self) -> bool {
        self.status == STORED
    }
}

/// The answer to `GET /api/v2/podcasts`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ServerOverview {
    pub enabled: bool,
    pub can_manage: bool,
    pub channels: Vec<ServerChannel>,
}

/// A feed refusal's reason, when it is one the list holds. `destination_refused` is
/// the server's own: it reached a host its rules forbid.
pub fn feed_word(reason: &str) -> &str {
    if is_feed_word(reason) {
        reason
    } else {
        INVALID_FEED
    }
}

fn is_feed_word(word: &str) -> bool {
    let is_status = word.strip_prefix("http_").is_some_and(|status| {
        status.len() == 3 && status.bytes().all(|byte| byte.is_ascii_digit())
    });
    is_status
        || matches!(
            word,
            "destination_refused"
                | "address_refused"
                | "too_many_redirects"
                | "too_large"
                | "unreached"
                | "invalid_feed"
        )
}

/// The `error` of a channel or an episode, as it comes in. Off the list it is a server's
/// failure nobody here can name, and not a bad feed, since a download fails here too.
/// At the door, so that no answer carries the text on to the webview, whichever request
/// brought it.
fn stored_word<'de, D>(answer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let word = Option::<String>::deserialize(answer)?;
    Ok(word.map(|word| {
        if is_feed_word(&word) || matches!(word.as_str(), "quota_exceeded" | "not_audio") {
            word
        } else {
            UNNAMED_FAILURE.to_owned()
        }
    }))
}
