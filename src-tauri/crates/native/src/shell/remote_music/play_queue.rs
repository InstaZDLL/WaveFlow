use std::sync::Arc;

use gpui::{div, prelude::*, px, Context, Div, FontWeight};

use super::Shell;
use crate::{
    assets::icons,
    online::server::play_queue::SavedQueue,
    theme::Theme,
    ui::{pill, StudioStyled as _},
};

#[derive(Default)]
pub(super) struct Transfer {
    pub revision: u64,
    busy: bool,
    message: Option<String>,
}

impl Shell {
    fn transfer_server_queue(&mut self, save: bool, cx: &mut Context<Self>) {
        let Some(client) = self
            .server_client()
            .cloned()
            .filter(|_| !self.settings.offline)
        else {
            return;
        };
        let transfer = &mut self.server_music.queue_transfer;
        if transfer.busy {
            return;
        }
        let snapshot = if save {
            let Some(playback) = &self.player.remote else {
                return;
            };
            let ids = playback
                .order
                .iter()
                .map(|&index| playback.songs[index].id.clone())
                .collect::<Vec<_>>();
            let position = self
                .player
                .output
                .as_ref()
                .map_or(self.player.position_ms, |output| output.position());
            let duration = playback.song().duration();
            let position = if duration > 0 {
                position.min(duration)
            } else {
                position
            };
            Some((ids, playback.song().id.clone(), playback.cursor, position))
        } else {
            None
        };
        transfer.busy = true;
        transfer.message = None;
        let revision = transfer.revision;
        let generation = self.server_music.artwork_generation;
        let playback_client = client.clone();
        cx.spawn(async move |this, cx| {
            let response = cx
                .background_executor()
                .spawn(async move {
                    if let Some((ids, current, index, position)) = snapshot {
                        let ids = ids.iter().map(String::as_str).collect::<Vec<_>>();
                        client.publish_play_queue(&ids, &current, index, position)?;
                        Ok(None)
                    } else {
                        client
                            .saved_play_queue()?
                            .filter(|queue| !queue.songs.is_empty())
                            .map(Some)
                            .ok_or_else(|| anyhow::anyhow!("There is no saved server queue."))
                    }
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.server_music.artwork_generation != generation {
                    return;
                }
                let transfer = &mut shell.server_music.queue_transfer;
                transfer.busy = false;
                match response {
                    Ok(Some(queue)) if revision == transfer.revision && !shell.settings.offline => {
                        let SavedQueue {
                            songs,
                            current,
                            current_index,
                            position_ms,
                        } = queue;
                        let index = current.as_ref().and_then(|id| {
                            current_index
                                .filter(|&index| {
                                    songs.get(index).is_some_and(|song| song.id == *id)
                                })
                                .or_else(|| songs.iter().position(|song| song.id == *id))
                        });
                        let position = index.map_or(0, |_| position_ms.max(0) as u64);
                        let cursor = index.unwrap_or(0);
                        let hashes = songs
                            .iter()
                            .filter_map(|song| song.artwork_hash.clone())
                            .collect();
                        let order = (0..songs.len()).collect();
                        shell.player.shuffled = false;
                        shell.install_server_playback(
                            playback_client,
                            Arc::new(songs),
                            order,
                            cursor,
                        );
                        shell.start_server_cursor_at(cursor, position, cx);
                        shell.fetch_server_covers(hashes, cx);
                    }
                    Ok(Some(_)) => (),
                    Ok(None) => transfer.message = Some("Play queue saved to the server.".into()),
                    Err(error) => transfer.message = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

pub(in crate::shell) fn controls(
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Option<Div> {
    shell.server_client()?;
    let state = &shell.server_music.queue_transfer;
    let enabled = !shell.settings.offline && !state.busy;
    Some(
        div()
            .px(px(24.))
            .py(px(10.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .border_b_1()
            .border_color(theme.studio.line)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(shell.player.remote.is_some().then(|| {
                        pill(
                            "publish-server-queue",
                            "Save to server",
                            icons::UPLOAD,
                            false,
                            theme,
                        )
                        .typeset(12., 16., FontWeight::MEDIUM)
                        .when(!enabled, |el| el.opacity(0.45).cursor_default())
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if enabled {
                                shell.transfer_server_queue(true, cx);
                            }
                        }))
                    }))
                    .child(
                        pill(
                            "resume-server-queue",
                            "Resume saved queue",
                            icons::DOWNLOAD,
                            false,
                            theme,
                        )
                        .typeset(12., 16., FontWeight::MEDIUM)
                        .when(!enabled, |el| el.opacity(0.45).cursor_default())
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if enabled {
                                shell.transfer_server_queue(false, cx);
                            }
                        })),
                    ),
            )
            .children(state.busy.then(|| {
                div()
                    .typeset(12., 16., FontWeight::NORMAL)
                    .child("Contacting the server…")
            }))
            .children(state.message.as_ref().map(|message| {
                div()
                    .typeset(12., 16., FontWeight::NORMAL)
                    .child(message.clone())
            })),
    )
}
