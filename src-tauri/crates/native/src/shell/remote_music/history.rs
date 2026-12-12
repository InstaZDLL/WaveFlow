use std::collections::{BTreeSet, HashSet};

use gpui::Context;

use super::{Shell, ViewId};
use crate::online::server::{catalogue::Song, history::History, music_actions::Change};

#[derive(Default)]
pub(in crate::shell) struct State {
    pub snapshot: History,
    pub loading: bool,
    pub cached: bool,
    pub error: Option<String>,
    revision: u64,
}

impl State {
    pub(super) fn clear(&mut self) {
        let revision = self.revision.wrapping_add(1);
        *self = Self {
            revision,
            ..Self::default()
        };
    }
}

pub(in crate::shell) struct Row<'a> {
    pub song: Option<&'a Song>,
    track_id: &'a str,
    pub played_at: i64,
    pub pending: bool,
}

#[derive(Default)]
pub(super) struct ListenProgress {
    heard_ms: u64,
    started_at: Option<i64>,
    submitted: bool,
}

impl ListenProgress {
    fn record(&mut self, elapsed: u64, duration: u64, now: i64) -> Option<i64> {
        if self.submitted || elapsed == 0 || duration < 30_000 {
            return None;
        }
        let start = *self
            .started_at
            .get_or_insert(now.saturating_sub(i64::try_from(elapsed).unwrap_or(i64::MAX)));
        self.heard_ms = self.heard_ms.saturating_add(elapsed);
        // Match the eligibility rule used by Tauri's scrobbler.
        if self.heard_ms < (duration / 2).min(240_000) {
            return None;
        }
        self.submitted = true;
        Some(start)
    }
}

impl Shell {
    pub(in crate::shell) fn credit_server_history(&mut self, elapsed: u64, cx: &mut Context<Self>) {
        if !self.player.playing || elapsed == 0 {
            return;
        }
        let Some(playback) = &mut self.player.remote else {
            return;
        };
        let duration = self.player.duration_ms;
        let Some(played_at) =
            playback
                .listen
                .record(elapsed, duration, chrono::Utc::now().timestamp_millis())
        else {
            return;
        };
        let song = Box::new(playback.song().clone());
        if let Err(error) = self.enqueue_music_change(Change::Listen { song, played_at }, cx) {
            self.notice = Some(format!("Could not save the server listen: {error}"));
        }
    }

    pub(in crate::shell) fn refresh_server_history(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.server_client().cloned() else {
            return;
        };
        let offline = self.settings.offline;
        let state = &mut self.server_music.history;
        state.loading = true;
        state.error = None;
        state.revision = state.revision.wrapping_add(1);
        let revision = state.revision;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.read_music_history(offline) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                let state = &mut shell.server_music.history;
                if state.revision != revision {
                    return;
                }
                state.loading = false;
                match result {
                    Ok((history, cached)) => {
                        let hashes = history
                            .songs
                            .values()
                            .filter_map(|song| song.artwork_hash.clone())
                            .collect();
                        state.snapshot = history;
                        state.cached = cached;
                        shell.fetch_server_covers(hashes, cx);
                    }
                    Err(error) => state.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn confirm_server_listen(
        &mut self,
        song: Song,
        played_at: i64,
        cx: &mut Context<Self>,
    ) {
        let hashes = song.artwork_hash.iter().cloned().collect::<BTreeSet<_>>();
        let state = &mut self.server_music.history;
        state.snapshot.confirm(song, played_at);
        // An in-flight history response could have been taken before the
        // server accepted this listen.
        if state.loading {
            state.revision = state.revision.wrapping_add(1);
            state.loading = false;
            if *self.view() == ViewId::Recent {
                self.refresh_server_history(cx);
            }
        }
        if *self.view() == ViewId::Recent {
            self.fetch_server_covers(hashes, cx);
        }
    }

    pub(in crate::shell) fn server_recent_track_count(&self) -> usize {
        self.server_history_rows()
            .into_iter()
            .map(|row| row.track_id)
            .collect::<HashSet<_>>()
            .len()
    }

    pub(in crate::shell) fn server_history_rows(&self) -> Vec<Row<'_>> {
        let history = &self.server_music.history.snapshot;
        let mut rows = history
            .listens
            .iter()
            .map(|listen| Row {
                song: history.songs.get(&listen.track_id),
                track_id: &listen.track_id,
                played_at: listen.played_at,
                pending: false,
            })
            .collect::<Vec<_>>();
        if let Some(queue) = self.server_music.actions.queue() {
            let skip = usize::from(queue.rejected.is_some());
            for entry in queue.entries().iter().skip(skip) {
                if let Change::Listen { song, played_at } = &entry.change {
                    if !history.contains(&song.id, *played_at) {
                        rows.push(Row {
                            song: Some(song),
                            track_id: &song.id,
                            played_at: *played_at,
                            pending: true,
                        });
                    }
                }
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::ListenProgress;

    #[test]
    fn a_listen_is_credited_once_per_play_at_the_threshold() {
        let mut state = ListenProgress::default();
        assert_eq!(state.record(8_000, 40_000, 9_000), None);
        assert_eq!(state.record(0, 40_000, 100_000), None);
        assert_eq!(state.record(12_000, 40_000, 112_000), Some(1_000));
        assert_eq!(state.record(30_000, 40_000, 142_000), None);
    }

    #[test]
    fn short_tracks_and_long_tracks_use_the_tauri_scrobble_limits() {
        assert_eq!(
            ListenProgress::default().record(29_999, 29_999, 30_000),
            None
        );
        assert_eq!(
            ListenProgress::default().record(240_000, 600_000, 240_040),
            Some(40)
        );
    }
}
