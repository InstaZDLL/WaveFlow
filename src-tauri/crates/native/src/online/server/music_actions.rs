use std::collections::{HashMap, HashSet};

use anyhow::{bail, Result};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    catalogue::{Playlist, Song},
    check, decode, endpoint, segment, Client,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Track,
    Album,
    Artist,
}

impl Kind {
    fn route(self) -> &'static str {
        match self {
            Self::Track => "track",
            Self::Album => "album",
            Self::Artist => "artist",
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct Personal {
    favorites: HashSet<(Kind, String)>,
    ratings: HashMap<Kind, HashMap<String, u8>>,
}

impl Personal {
    pub fn favorite(&self, kind: Kind, id: &str) -> bool {
        self.favorites.contains(&(kind, id.to_owned()))
    }

    pub fn rating(&self, kind: Kind, id: &str) -> u8 {
        self.ratings
            .get(&kind)
            .and_then(|ratings| ratings.get(id))
            .copied()
            .unwrap_or_default()
    }

    pub fn update(&mut self, change: Change) {
        match change {
            Change::Favorite(kind, id, true) => {
                self.favorites.insert((kind, id));
            }
            Change::Favorite(kind, id, false) => {
                self.favorites.remove(&(kind, id));
            }
            Change::Rating(kind, id, 0) => {
                if let Some(ratings) = self.ratings.get_mut(&kind) {
                    ratings.remove(&id);
                }
            }
            Change::Rating(kind, id, stars) => {
                self.ratings.entry(kind).or_default().insert(id, stars);
            }
            _ => (),
        }
    }
}

#[derive(Deserialize)]
struct Favorite {
    #[serde(rename = "entity_type")]
    kind: Option<Kind>,
    entity_id: String,
}

#[derive(Deserialize)]
struct Rating {
    #[serde(flatten)]
    entity: Favorite,
    rating: u8,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) enum Change {
    Favorite(Kind, String, bool),
    Rating(Kind, String, u8),
    Create(String, Vec<String>),
    Listen {
        song: Box<Song>,
        played_at: i64,
    },
    Edit {
        id: String,
        name: String,
        comment: String,
        public: bool,
    },
    Add(String, String),
    Move {
        id: String,
        track: String,
        from: usize,
        to: usize,
    },
    Remove {
        id: String,
        track: String,
        position: usize,
    },
    Delete(String),
}

pub(super) enum Reply {
    Applied(Option<Playlist>),
    Rejected(&'static str),
}

impl Change {
    pub fn playlist_id(&self) -> Option<&str> {
        match self {
            Self::Edit { id, .. }
            | Self::Add(id, _)
            | Self::Move { id, .. }
            | Self::Remove { id, .. }
            | Self::Delete(id) => Some(id),
            _ => None,
        }
    }

    pub fn changes_order(&self) -> bool {
        matches!(
            self,
            Self::Add(..) | Self::Move { .. } | Self::Remove { .. } | Self::Delete(_)
        )
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Favorite(..) => "Update favorite",
            Self::Rating(..) => "Update rating",
            Self::Create(..) => "Create playlist",
            Self::Listen { .. } => "Record listen",
            Self::Edit { .. } => "Edit playlist",
            Self::Add(..) => "Add track to playlist",
            Self::Move { .. } => "Move playlist track",
            Self::Remove { .. } => "Remove playlist track",
            Self::Delete(..) => "Delete playlist",
        }
    }
}

impl Client {
    pub(super) fn personal_music(&self) -> Result<Personal> {
        super::super::on_network(
            async {
                let favorites: Vec<Favorite> = self.catalogue_get("/api/v2/favorites", &[]).await?;
                let ratings: Vec<Rating> = self.catalogue_get("/api/v2/ratings", &[]).await?;
                let mut result = Personal::default();
                for row in favorites {
                    if let Some(kind) = row.kind {
                        result.update(Change::Favorite(kind, row.entity_id, true));
                    }
                }
                for row in ratings {
                    if let Some(kind) = row.entity.kind {
                        result.update(Change::Rating(kind, row.entity.entity_id, row.rating));
                    }
                }
                Ok(result)
            },
            52,
        )
    }

    pub(super) fn send_music_change(
        &self,
        change: &Change,
        operation: uuid::Uuid,
    ) -> Result<Reply> {
        let playlist_path =
            |id: &str| -> Result<String> { Ok(format!("/api/v2/playlists/{}", segment(id)?)) };
        let (method, path, body, returns_playlist) = match change {
            Change::Favorite(kind, id, starred) => (
                if *starred {
                    Method::PUT
                } else {
                    Method::DELETE
                },
                format!("/api/v2/favorites/{}/{}", kind.route(), segment(id)?),
                None,
                false,
            ),
            Change::Rating(kind, id, stars) => (
                Method::PUT,
                format!("/api/v2/ratings/{}/{}", kind.route(), segment(id)?),
                Some(json!({"rating": stars})),
                false,
            ),
            Change::Listen { song, played_at } => (
                Method::POST,
                "/api/v2/scrobbles".to_owned(),
                Some(json!({"track_id": song.id, "submission": true, "played_at": played_at})),
                false,
            ),
            Change::Create(name, ids) => (
                Method::POST,
                "/api/v2/playlists".to_owned(),
                Some(json!({"name": name, "track_ids": ids})),
                true,
            ),
            Change::Edit {
                id,
                name,
                comment,
                public,
            } => {
                let mut body = json!({"name": name, "public": public});
                if comment.is_empty() {
                    body["clear"] = json!(["comment"]);
                } else {
                    body["comment"] = json!(comment);
                }
                (Method::PATCH, playlist_path(id)?, Some(body), true)
            }
            Change::Add(id, track) => (
                Method::PATCH,
                playlist_path(id)?,
                Some(json!({"add": [track]})),
                true,
            ),
            Change::Move {
                id,
                track,
                from,
                to,
            } => (
                Method::POST,
                format!("{}/move", playlist_path(id)?),
                Some(json!({"from": from, "to": to, "track_id": track})),
                true,
            ),
            Change::Remove {
                id,
                track,
                position,
            } => (
                Method::POST,
                format!("{}/remove", playlist_path(id)?),
                Some(json!({"position": position, "track_id": track})),
                true,
            ),
            Change::Delete(id) => (Method::DELETE, playlist_path(id)?, None, false),
        };
        super::super::on_network(
            async {
                let response = self
                    .send_url(
                        method,
                        endpoint(&self.base, &path),
                        body,
                        10,
                        Some(operation),
                    )
                    .await?;
                let rejection = match response.status() {
                    StatusCode::CONFLICT => Some("The playlist changed on the server. Review it before making this change again."),
                    StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Some("The server rejected this change."),
                    StatusCode::FORBIDDEN => Some("Your account does not have permission for this change."),
                    StatusCode::NOT_FOUND => Some("The item is no longer available on the server."),
                    StatusCode::TOO_MANY_REQUESTS => {
                        bail!("The server is busy. WaveFlow will try again.")
                    }
                    status if status.is_server_error() => bail!("The server could not save this change."),
                    _ => None,
                };
                if let Some(message) = rejection {
                    return Ok(Reply::Rejected(message));
                }
                let response = check(response).await?;
                if returns_playlist {
                    Ok(Reply::Applied(Some(decode(response).await?)))
                } else {
                    Ok(Reply::Applied(None))
                }
            },
            45,
        )
    }
}
