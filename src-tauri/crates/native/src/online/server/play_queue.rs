use anyhow::{bail, Result};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

use super::{catalogue::Song, Client};

#[derive(Deserialize)]
pub(crate) struct SavedQueue {
    pub songs: Vec<Song>,
    pub current: Option<String>,
    pub current_index: Option<usize>,
    pub position_ms: i64,
}

impl Client {
    pub fn saved_play_queue(&self) -> Result<Option<SavedQueue>> {
        super::super::on_network(self.catalogue_get("/api/v2/queue", &[]), 38)
    }

    pub fn publish_play_queue(
        &self,
        track_ids: &[&str],
        current: &str,
        current_index: usize,
        position_ms: u64,
    ) -> Result<()> {
        let body = json!({
            "track_ids": track_ids,
            "current": current,
            "current_index": current_index,
            "position_ms": position_ms,
            "client": "WaveFlow Native",
        });
        super::super::on_network(
            async {
                let response = self
                    .send_url(
                        Method::PUT,
                        super::endpoint(&self.base, "/api/v2/queue"),
                        Some(body),
                        10,
                        Some(uuid::Uuid::new_v4()),
                    )
                    .await?;
                if !response.status().is_success() {
                    bail!(
                        "The server could not save the play queue ({}).",
                        response.status()
                    );
                }
                Ok(())
            },
            45,
        )
    }
}
