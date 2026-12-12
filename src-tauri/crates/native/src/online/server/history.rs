use std::collections::{HashMap, HashSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

use super::{catalogue::Song, segment, Client};

pub(super) const HISTORY_LIMIT: usize = 500;

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Listen {
    pub track_id: String,
    pub played_at: i64,
}

#[derive(Deserialize)]
struct HistoryRow {
    #[serde(flatten)]
    listen: Listen,
    submission: bool,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct History {
    pub listens: Vec<Listen>,
    pub songs: HashMap<String, Song>,
}

impl History {
    pub fn contains(&self, track_id: &str, played_at: i64) -> bool {
        self.listens
            .iter()
            .any(|item| item.track_id == track_id && item.played_at == played_at)
    }

    pub fn confirm(&mut self, song: Song, played_at: i64) {
        if !self.contains(&song.id, played_at) {
            self.listens.push(Listen {
                track_id: song.id.clone(),
                played_at,
            });
            self.listens
                .sort_by_key(|item| std::cmp::Reverse(item.played_at));
            self.listens.truncate(HISTORY_LIMIT);
        }
        self.songs.insert(song.id.clone(), song);
        self.retain_listened_songs();
    }

    fn retain_listened_songs(&mut self) {
        let ids = self
            .listens
            .iter()
            .map(|item| item.track_id.as_str())
            .collect::<HashSet<_>>();
        self.songs.retain(|id, _| ids.contains(id.as_str()));
    }
}

impl Client {
    pub(super) fn fetch_music_history(&self, mut history: History) -> Result<History> {
        super::super::on_network(
            async {
                let limit = HISTORY_LIMIT.to_string();
                let rows: Vec<HistoryRow> = self
                    .catalogue_get("/api/v2/history", &[("limit", &limit)])
                    .await?;
                history.listens = rows
                    .into_iter()
                    .filter(|item| item.submission)
                    .map(|item| item.listen)
                    .collect();
                history.retain_listened_songs();
                let mut ids = HashSet::new();
                for listen in &history.listens {
                    if !history.songs.contains_key(&listen.track_id) {
                        ids.insert(listen.track_id.to_owned());
                    }
                }

                let mut tasks = JoinSet::new();
                let mut ids = ids.into_iter();
                // Keep the dated events even if some tracks are inaccessible or
                // their metadata takes longer to load.
                let _ = tokio::time::timeout(std::time::Duration::from_secs(12), async {
                    loop {
                        while tasks.len() < 8 {
                            let Some(id) = ids.next() else {
                                break;
                            };
                            let client = self.clone();
                            tasks.spawn(async move {
                                let route = format!("/api/v2/tracks/{}", segment(&id).ok()?);
                                client.catalogue_get::<Song>(&route, &[]).await.ok()
                            });
                        }
                        match tasks.join_next().await {
                            Some(Ok(Some(song))) => {
                                history.songs.insert(song.id.clone(), song);
                            }
                            Some(_) => (),
                            None => break,
                        }
                    }
                })
                .await;
                Ok(history)
            },
            50,
        )
    }
}
