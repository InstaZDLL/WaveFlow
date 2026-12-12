use anyhow::Result;
use reqwest::Method;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use super::{decode, endpoint, segment, Client};

pub(crate) const PAGE_SIZE: usize = 60;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Tab {
    #[default]
    Albums,
    Artists,
    Tracks,
    Playlists,
}

impl Tab {
    pub const ALL: [Self; 4] = [Self::Albums, Self::Artists, Self::Tracks, Self::Playlists];

    pub fn label(self) -> &'static str {
        match self {
            Self::Albums => "Albums",
            Self::Artists => "Artists",
            Self::Tracks => "Tracks",
            Self::Playlists => "Playlists",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Route {
    Browse(Tab),
    Search(String),
    Album(String),
    Artist(String),
    Playlist(String),
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Library {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Album {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub artist_id: Option<String>,
    pub artwork_hash: Option<String>,
    pub year: Option<i64>,
    #[serde(default)]
    pub song_count: usize,
    #[serde(default)]
    pub songs: Vec<Song>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Artist {
    pub id: String,
    pub name: String,
    pub artwork_hash: Option<String>,
    #[serde(default)]
    pub album_count: Option<usize>,
    #[serde(default)]
    pub albums: Vec<Album>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Playlist {
    pub id: String,
    pub owner_id: Option<String>,
    pub name: String,
    pub comment: Option<String>,
    #[serde(default)]
    pub public: bool,
    #[serde(default)]
    pub song_count: usize,
    #[serde(default)]
    pub songs: Vec<Song>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Song {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub artist_id: Option<String>,
    pub album: Option<String>,
    pub album_id: Option<String>,
    pub artwork_hash: Option<String>,
    pub duration_ms: Option<i64>,
    pub track: Option<i64>,
    pub suffix: Option<String>,
    pub bit_depth: Option<i64>,
}

impl Song {
    pub fn duration(&self) -> u64 {
        self.duration_ms.unwrap_or_default().max(0) as u64
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Search {
    #[serde(default)]
    pub albums: Vec<Album>,
    #[serde(default)]
    pub artists: Vec<Artist>,
    #[serde(default)]
    pub songs: Vec<Song>,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Records {
    Albums(Vec<Album>),
    Artists(Vec<Artist>),
    Tracks(Vec<Song>),
    Playlists(Vec<Playlist>),
    Search(Search),
    Album(Album),
    Artist(Artist),
    Playlist(Playlist),
}

impl Records {
    pub fn pageable(&self) -> bool {
        matches!(self, Self::Albums(_) | Self::Artists(_) | Self::Tracks(_))
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Albums(items) => items.len(),
            Self::Artists(items) => items.len(),
            Self::Tracks(items) => items.len(),
            _ => 0,
        }
    }

    pub fn append(&mut self, page: Self) {
        match (self, page) {
            (Self::Albums(all), Self::Albums(mut items)) => all.append(&mut items),
            (Self::Artists(all), Self::Artists(mut items)) => all.append(&mut items),
            (Self::Tracks(all), Self::Tracks(mut items)) => all.append(&mut items),
            _ => (),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Bookmark {
    pub position_ms: u64,
    pub song: BookmarkSong,
}

#[derive(Deserialize)]
pub(crate) struct BookmarkSong {
    pub id: String,
}

impl Client {
    pub(super) fn libraries(&self) -> Result<Vec<Library>> {
        super::super::on_network(self.catalogue_get("/api/v2/libraries", &[]), 25)
    }

    pub fn bookmarks(&self) -> Result<Vec<Bookmark>> {
        super::super::on_network(self.catalogue_get("/api/v2/bookmarks", &[]), 25)
    }

    pub(super) fn catalogue(
        &self,
        route: &Route,
        library: Option<&str>,
        offset: usize,
    ) -> Result<Records> {
        super::super::on_network(
            async {
                let offset = offset.to_string();
                let limit = PAGE_SIZE.to_string();
                let mut page = vec![("offset", offset.as_str()), ("limit", limit.as_str())];
                if let Some(id) = library {
                    page.push(("library_id", id));
                }
                let records = match route {
                    Route::Browse(Tab::Albums) => {
                        Records::Albums(self.catalogue_get("/api/v2/albums", &page).await?)
                    }
                    Route::Browse(Tab::Artists) => {
                        Records::Artists(self.catalogue_get("/api/v2/artists", &page).await?)
                    }
                    Route::Browse(Tab::Tracks) => {
                        Records::Tracks(self.catalogue_get("/api/v2/songs", &page).await?)
                    }
                    Route::Browse(Tab::Playlists) => Records::Playlists(
                        self.catalogue_get(
                            "/api/v2/playlists",
                            &[("summary", "true"), ("include_public", "true")],
                        )
                        .await?,
                    ),
                    Route::Search(query) => {
                        page.push(("q", query));
                        Records::Search(self.catalogue_get("/api/v2/search", &page).await?)
                    }
                    Route::Album(id) => Records::Album(
                        self.catalogue_get(&format!("/api/v2/albums/{}", segment(id)?), &[])
                            .await?,
                    ),
                    Route::Artist(id) => Records::Artist(
                        self.catalogue_get(&format!("/api/v2/artists/{}", segment(id)?), &[])
                            .await?,
                    ),
                    Route::Playlist(id) => Records::Playlist(
                        self.catalogue_get(&format!("/api/v2/playlists/{}", segment(id)?), &[])
                            .await?,
                    ),
                };
                Ok(records)
            },
            28,
        )
    }

    pub(super) async fn catalogue_get<T: DeserializeOwned>(
        &self,
        route: &str,
        query: &[(&str, &str)],
    ) -> Result<T> {
        let mut url = endpoint(&self.base, route);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        decode(self.request_url(Method::GET, url, None, 12).await?).await
    }
}
