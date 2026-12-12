use chrono::{DateTime, Local};
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Window};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    assets::icons,
    theme::Theme,
    ui::{artwork, icon, icon_button, pill, StudioStyled as _},
};

use super::{Confirm, Job, ServerEpisode, Shell, ViewId};

pub(super) fn episode_name(episode: &ServerEpisode) -> String {
    title(&episode.title, "Untitled episode")
}

fn title(value: &str, fallback: &str) -> String {
    if value.trim().is_empty() {
        fallback.to_owned()
    } else {
        value.to_owned()
    }
}

pub(in crate::shell) fn connection(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let state = &shell.podcasts.server;
    let online = !shell.settings.offline && !shell.settings.transient;
    let signing = state.login.is_some();
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(super::super::section("WaveFlow server", theme))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .p(px(18.))
                .rounded(px(16.))
                .border_1()
                .border_color(theme.studio.line)
                .bg(theme.studio.tone)
                .child(label(
                    "Connect this profile to browse your server library and shared podcasts.",
                    theme,
                ))
                .child(if let Some(client) = &state.client {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(icon(icons::DATABASE, 16.))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .typeset(14., 20., FontWeight::SEMIBOLD)
                                        .child(client.username().to_owned()),
                                )
                                .child(label(client.base().to_owned(), theme)),
                        )
                        .child(
                            pill(
                                "waveflow-server-signout",
                                "Sign out",
                                icons::LOG_OUT,
                                false,
                                theme,
                            )
                            .on_click(
                                cx.listener(|shell, _, _, cx| shell.sign_out_podcast_server(cx)),
                            ),
                        )
                } else {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(field(false, online && !signing, shell, theme, cx))
                        .child(if signing {
                            pill(
                                "waveflow-server-cancel",
                                "Cancel sign-in",
                                icons::X,
                                false,
                                theme,
                            )
                            .on_click(cx.listener(
                                |shell, _, _, cx| {
                                    if let Some(cancel) = shell.podcasts.server.login.take() {
                                        cancel.store(true, super::Relaxed);
                                    }
                                    cx.notify();
                                },
                            ))
                        } else {
                            pill(
                                "waveflow-server-login",
                                "Sign in with browser",
                                icons::ARROW_UP_RIGHT,
                                true,
                                theme,
                            )
                            .when(!online, |el| el.opacity(0.45))
                            .on_click(cx.listener(
                                move |shell, _, _, cx| {
                                    if online {
                                        shell.sign_in_podcast_server(cx);
                                    }
                                },
                            ))
                        })
                })
                .children(signing.then(|| label("Complete sign-in in your browser.", theme)))
                .children(
                    (!online && !shell.settings.transient)
                        .then(|| label("The server is paused in offline mode.", theme)),
                )
                .children(state.notice.as_ref().map(|text| label(text.clone(), theme))),
        )
}

pub(in crate::shell) fn section(
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Option<Div> {
    let state = &shell.podcasts.server;
    let overview = state.overview.as_ref()?;
    let can_manage = state.manager();
    let busy = state.busy;
    Some(div().flex().flex_col().gap(px(10.)).pt(px(6.))
        .child(div().flex().items_center().justify_between().gap(px(8.))
            .child(super::super::section("On your server", theme))
            .children(can_manage.then(|| div().flex().items_center().gap(px(8.))
                .child(refresh(busy, theme, cx))
                .child(pill("server-podcasts-add", "Subscribe on the server", icons::PLUS, false, theme)
                    .h(px(40.)).rounded_full().when(busy, |el| el.opacity(0.45))
                    .on_click(cx.listener(|shell, _, window, cx| {
                        let state = &mut shell.podcasts.server;
                        if state.busy { return; }
                        if state.feed.take().is_none() {
                            state.feed = Some(String::new());
                            state.focus.focus(window, cx);
                        }
                        cx.notify();
                    }))))))
        .children((can_manage && state.feed.is_some()).then(|| {
            div().flex().flex_col().gap(px(8.)).p(px(16.))
                .rounded(px(14.)).border_1().border_color(theme.studio.line).bg(theme.studio.tone)
                .child(div().typeset(14., 20., FontWeight::SEMIBOLD).child("Subscribe on the server"))
                .child(div().flex().items_center().gap(px(8.))
                    .child(field(true, !busy, shell, theme, cx))
                    .child(pill("server-podcasts-subscribe", "Subscribe", icons::PLUS, true, theme)
                        .h(px(40.)).rounded_full().when(busy, |el| el.opacity(0.45))
                        .on_click(cx.listener(|shell, _, window, cx| submit(shell, true, window, cx)))))
                .child(label("The server reads the RSS feed before adding it for everyone on the server.", theme))
        }))
        .children(state.notice.as_ref().map(|text| label(text.clone(), theme)))
        .children(overview.channels.is_empty().then(|| label("There are no podcasts on this server yet.", theme)))
        .children(overview.channels.iter().map(|channel| {
            let id = channel.id.clone();
            div().id(gpui::SharedString::from(format!("server-channel-{id}")))
                .w_full().p(px(8.)).flex().items_center().gap(px(16.)).cursor_pointer()
                .hover(|style| style.bg(theme.studio.tone))
                .child(artwork(state.cover(channel.artwork_hash.as_deref()), 56., 9., icons::PODCAST, theme))
                .child(div().flex_1().min_w_0()
                    .child(div().truncate().typeset(16., 22., FontWeight::SEMIBOLD).child(title(&channel.title, "Untitled podcast")))
                    .child(label(count(channel.episode_count), theme)))
                .child(chip("Server", Some(icons::DATABASE), theme))
                .on_click(cx.listener(move |shell, _, _, cx| shell.go(ViewId::ServerPodcastChannel(id.clone()), cx)))
        })))
}

pub(in crate::shell) fn channel_page(
    shell: &Shell,
    id: &str,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let state = &shell.podcasts.server;
    let channel = state.channel.as_ref().filter(|channel| channel.id == id);
    let manager = state.manager();
    let enabled = state.client.is_some() && !shell.settings.offline;
    let active = shell.player.podcast.as_ref().filter(|item| item.server);
    let playing = shell.player.playing;
    let mut page = div()
        .w_full()
        .max_w(px(1440.))
        .mx_auto()
        .flex()
        .flex_col()
        .gap(px(24.))
        .child(
            div().flex().child(
                pill(
                    "server-channel-back",
                    "All channels",
                    icons::ARROW_LEFT,
                    false,
                    theme,
                )
                .h(px(21.))
                .px(px(0.))
                .border_0()
                .bg(theme.studio.canvas)
                .on_click(cx.listener(|shell, _, _, cx| shell.go(ViewId::Podcasts, cx))),
            ),
        )
        .children(state.notice.as_ref().map(|text| label(text.clone(), theme)));
    if !enabled {
        return page
            .child(label(
                "Connect to the WaveFlow server to view this podcast.",
                theme,
            ))
            .into_any_element();
    }
    if let Some(error) = &state.channel_error {
        let id = id.to_owned();
        return page
            .child(label(error.clone(), theme))
            .child(
                div().flex().child(
                    pill(
                        "server-channel-retry",
                        "Try again",
                        icons::REFRESH_CW,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.run_podcast_server_job(Job::Channel(id.clone()), cx)
                    })),
                ),
            )
            .into_any_element();
    }
    let Some(channel) = channel else {
        return page
            .child(label("Loading podcast from the server…", theme))
            .into_any_element();
    };
    let mut metadata = count(channel.episode_count);
    if let Some(time) = channel
        .refreshed_at
        .and_then(DateTime::from_timestamp_millis)
    {
        metadata.push_str(&format!(
            " · Checked {}",
            time.with_timezone(&Local).format("%b %d, %Y %H:%M")
        ));
    }
    let episodes = channel.episodes.as_deref().unwrap_or_default();
    let next = active
        .and_then(|item| {
            episodes
                .iter()
                .find(|episode| item.episode == episode.id && episode.is_stored())
        })
        .or_else(|| {
            episodes
                .iter()
                .find(|episode| episode.is_stored() && episode.position_ms.unwrap_or_default() > 0)
        })
        .or_else(|| episodes.iter().find(|episode| episode.is_stored()));
    let busy = state.busy;
    let id = channel.id.clone();
    page = page.child(
        div()
            .flex()
            .items_start()
            .gap(px(24.))
            .child(artwork(
                state.cover(channel.artwork_hash.as_deref()),
                176.,
                16.,
                icons::PODCAST,
                theme,
            ))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(label("PODCAST", theme))
                            .child(chip("Server", Some(icons::DATABASE), theme)),
                    )
                    .child(
                        div()
                            .typeset(36., 42., FontWeight::BOLD)
                            .text_color(theme.studio.ink)
                            .child(title(&channel.title, "Untitled podcast")),
                    )
                    .child(label(metadata, theme))
                    .children(channel.description.as_ref().map(|description| {
                        description_text(
                            format!("channel-{}", channel.id),
                            description,
                            3,
                            240,
                            shell,
                            theme,
                            cx,
                        )
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .pt(px(6.))
                            .children(next.cloned().map(|episode| {
                                let current = active.is_some_and(|item| item.episode == episode.id);
                                let sounding = current && playing;
                                let name = if sounding {
                                    "Pause"
                                } else if current || episode.position_ms.unwrap_or_default() > 0 {
                                    "Resume"
                                } else {
                                    "Listen"
                                };
                                pill(
                                    "server-channel-play",
                                    name,
                                    if sounding { icons::PAUSE } else { icons::PLAY },
                                    true,
                                    theme,
                                )
                                .rounded_full()
                                .on_click(cx.listener(
                                    move |shell, _, _, cx| shell.play_server_podcast(&episode, cx),
                                ))
                            }))
                            .children(manager.then(|| refresh(busy, theme, cx)))
                            .children(manager.then(|| {
                                pill(
                                    "server-channel-unsubscribe",
                                    "Unsubscribe",
                                    icons::TRASH,
                                    false,
                                    theme,
                                )
                                .rounded_full()
                                .when(busy, |el| el.opacity(0.45))
                                .on_click(cx.listener(
                                    move |shell, _, window, cx| {
                                        confirm_removal(
                                            shell,
                                            Confirm::Channel(id.clone()),
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                            })),
                    ),
            ),
    );
    if channel.error.is_some() {
        page = page.child(label("The server could not refresh this feed.", theme));
    }
    page.child(
        div()
            .flex()
            .flex_col()
            .gap(px(0.))
            .children(
                episodes
                    .is_empty()
                    .then(|| label("There are no episodes on the server.", theme)),
            )
            .children(
                episodes
                    .iter()
                    .filter(|episode| episode.status != "deleted")
                    .map(|episode| episode_row(shell, episode, theme, cx)),
            ),
    )
    .into_any_element()
}

fn episode_row(
    shell: &Shell,
    episode: &ServerEpisode,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> gpui::Stateful<Div> {
    let state = &shell.podcasts.server;
    let id = episode.id.clone();
    let play = episode.clone();
    let busy = state.busy;
    let stored = episode.is_stored();
    let current = shell
        .player
        .podcast
        .as_ref()
        .filter(|item| item.server && item.episode == id);
    let playing = current.is_some() && shell.player.playing;
    let progress = if current.is_some() {
        shell.player.position_ms
    } else {
        episode.position_ms.unwrap_or_default().max(0) as u64
    };
    let duration = episode.duration_ms.unwrap_or_default().max(0) as u64;
    let mut meta = Vec::new();
    if let Some(date) = episode
        .published_at
        .and_then(DateTime::from_timestamp_millis)
    {
        meta.push(date.with_timezone(&Local).format("%b %d, %Y").to_string());
    }
    if duration > 0 {
        meta.push(super::super::super::Player::clock(if progress > 0 {
            duration.saturating_sub(progress)
        } else {
            duration
        }));
    }
    let label_text = match episode.status.as_str() {
        "completed" => None,
        "downloading" => Some("Downloading"),
        "error" => Some("Download failed"),
        _ => Some("Not stored"),
    };
    let forget_id = id.clone();
    let download_id = id.clone();
    div()
        .id(gpui::SharedString::from(format!(
            "server-podcast-episode-{id}"
        )))
        .w_full()
        .flex()
        .items_start()
        .gap(px(14.))
        .px(px(8.))
        .py(px(14.))
        .rounded(px(12.))
        .border_b_1()
        .border_color(theme.studio.line)
        .when(current.is_some(), |el| el.bg(theme.studio.tone))
        .hover(|el| el.bg(theme.studio.tone))
        .child(
            icon_button(
                gpui::SharedString::from(format!("server-episode-play-{id}")),
                if playing { icons::PAUSE } else { icons::PLAY },
                40.,
                16.,
                theme,
            )
            .rounded_full()
            .bg(theme.studio.tone)
            .when(!stored, |el| el.opacity(0.4))
            .on_click(cx.listener(move |shell, _, _, cx| shell.play_server_podcast(&play, cx))),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .typeset(15., 20., FontWeight::SEMIBOLD)
                        .child(episode_name(episode)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .children((!meta.is_empty()).then(|| label(meta.join(" · "), theme)))
                        .children(label_text.map(|status| chip(status, None, theme))),
                )
                .children(episode.description.as_ref().map(|text| {
                    description_text(format!("episode-{id}"), text, 2, 160, shell, theme, cx)
                }))
                .children((progress > 0 && duration > 0).then(|| {
                    div()
                        .mt(px(4.))
                        .h(px(3.))
                        .w(px(384.))
                        .max_w_full()
                        .bg(theme.studio.line)
                        .rounded_full()
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(theme.studio.accent)
                                .w(gpui::relative((progress as f32 / duration as f32).min(1.))),
                        )
                })),
        )
        .children((stored && progress > 0 && current.is_none()).then(|| {
            pill(
                gpui::SharedString::from(format!("server-episode-forget-{id}")),
                "Forget position",
                icons::UNDO,
                false,
                theme,
            )
            .when(busy, |el| el.opacity(0.45))
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.run_podcast_server_job(Job::Forget(forget_id.clone()), cx)
            }))
        }))
        .children(
            (state.manager() && matches!(episode.status.as_str(), "new" | "error")).then(|| {
                pill(
                    gpui::SharedString::from(format!("server-episode-download-{id}")),
                    "Download on server",
                    icons::DOWNLOAD,
                    false,
                    theme,
                )
                .when(busy, |el| el.opacity(0.45))
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.run_podcast_server_job(Job::Download(download_id.clone()), cx)
                }))
            }),
        )
        .children(state.manager().then(|| {
            pill(
                gpui::SharedString::from(format!("server-episode-delete-{id}")),
                "Delete from server",
                icons::TRASH,
                false,
                theme,
            )
            .when(busy, |el| el.opacity(0.45))
            .on_click(cx.listener(move |shell, _, window, cx| {
                confirm_removal(shell, Confirm::Episode(id.clone()), window, cx);
            }))
        }))
}

fn description_text(
    id: String,
    description: &str,
    lines: usize,
    expand_after: usize,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let expanded = shell.podcasts.server.expanded_descriptions.contains(&id);
    div()
        .max_w(px(768.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(label(description.to_owned(), theme).when(!expanded, |el| el.line_clamp(lines)))
        .children(
            (description.chars().take(expand_after + 1).count() > expand_after).then(|| {
                div()
                    .id(gpui::SharedString::from(format!("server-description-{id}")))
                    .cursor_pointer()
                    .text_color(theme.studio.accent_text)
                    .typeset(13., 18., FontWeight::SEMIBOLD)
                    .child(if expanded { "Show less" } else { "Show more" })
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        let expanded = &mut shell.podcasts.server.expanded_descriptions;
                        if !expanded.remove(&id) {
                            expanded.insert(id.clone());
                        }
                        cx.notify();
                    }))
            }),
        )
}

fn confirm_removal(
    shell: &mut Shell,
    confirm: Confirm,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    let state = &mut shell.podcasts.server;
    if !state.busy && state.manager() {
        state.confirm = Some(confirm);
        state.focus.focus(window, cx);
        cx.notify();
    }
}

fn cancel_removal(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) {
    shell.podcasts.server.confirm = None;
    shell.focus.focus(window, cx);
    cx.notify();
}

pub(in crate::shell) fn confirmation(
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Option<AnyElement> {
    let confirm = shell.podcasts.server.confirm.clone()?;
    let (header, detail) = match &confirm {
        Confirm::Channel(_) => (
            "Unsubscribe from this podcast?",
            "The channel and its stored episodes will be removed for everyone on the server.",
        ),
        Confirm::Episode(_) => (
            "Delete this episode?",
            "The episode and its stored file will be removed for everyone on the server.",
        ),
    };
    let panel = div()
        .p(px(24.))
        .max_w(px(448.))
        .w_full()
        .rounded(px(16.))
        .border_1()
        .border_color(theme.studio.line)
        .bg(theme.studio.tone)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(div().typeset(16., 22., FontWeight::SEMIBOLD).child(header))
        .child(label(detail, theme))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(
                    pill(
                        "server-podcast-confirm-cancel",
                        "Cancel",
                        icons::X,
                        false,
                        theme,
                    )
                    .on_click(
                        cx.listener(|shell, _, window, cx| cancel_removal(shell, window, cx)),
                    ),
                )
                .child(
                    pill(
                        "server-podcast-confirm",
                        "Remove from server",
                        icons::TRASH,
                        true,
                        theme,
                    )
                    .bg(gpui::rgb(0xbd3043))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        cancel_removal(shell, window, cx);
                        shell.run_podcast_server_job(
                            match &confirm {
                                Confirm::Channel(id) => Job::Unsubscribe(id.clone()),
                                Confirm::Episode(id) => Job::Delete(id.clone()),
                            },
                            cx,
                        );
                    })),
                ),
        );
    Some(
        gpui::deferred(
            div()
                .id("server-podcast-confirmation")
                .absolute()
                .inset_0()
                .occlude()
                .track_focus(&shell.podcasts.server.focus)
                .bg(gpui::rgba(0x000000b3))
                .flex()
                .items_center()
                .justify_center()
                .child(panel)
                .on_key_down(
                    cx.listener(|shell, event: &gpui::KeyDownEvent, window, cx| {
                        cx.stop_propagation();
                        if event.keystroke.key == "escape" {
                            cancel_removal(shell, window, cx);
                        }
                    }),
                ),
        )
        .with_priority(12)
        .into_any_element(),
    )
}

fn refresh(busy: bool, theme: &Theme, cx: &mut Context<Shell>) -> gpui::Stateful<Div> {
    pill(
        "server-podcasts-refresh",
        "Check on the server",
        icons::REFRESH_CW,
        false,
        theme,
    )
    .rounded_full()
    .h(px(40.))
    .when(busy, |el| el.opacity(0.45))
    .on_click(cx.listener(|shell, _, _, cx| shell.run_podcast_server_job(Job::Refresh, cx)))
}

fn field(
    feed: bool,
    enabled: bool,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> gpui::Stateful<Div> {
    let state = &shell.podcasts.server;
    let input = if feed {
        state.feed.as_deref().unwrap_or_default()
    } else {
        &state.server_draft
    };
    div()
        .id("server-podcast-address")
        .track_focus(&state.focus)
        .flex_1()
        .min_w_0()
        .h(px(40.))
        .px(px(12.))
        .flex()
        .items_center()
        .cursor_text()
        .rounded(px(10.))
        .bg(theme.studio.field)
        .border_1()
        .border_color(theme.studio.line_strong)
        .child(
            div()
                .truncate()
                .typeset(14., 20., FontWeight::NORMAL)
                .text_color(if input.is_empty() {
                    theme.studio.ink_3
                } else {
                    theme.studio.ink_2
                })
                .child(if input.is_empty() {
                    "https://".into()
                } else {
                    input.to_owned()
                }),
        )
        .on_click(cx.listener(move |shell, _, window, cx| {
            if enabled {
                shell.podcasts.server.focus.focus(window, cx);
            }
        }))
        .on_key_down(
            cx.listener(move |shell, event: &gpui::KeyDownEvent, window, cx| {
                cx.stop_propagation();
                if !enabled {
                    return;
                }
                let key = &event.keystroke;
                if key.key == "enter" {
                    submit(shell, feed, window, cx);
                    return;
                }
                let input = if feed {
                    shell.podcasts.server.feed.get_or_insert_with(String::new)
                } else {
                    &mut shell.podcasts.server.server_draft
                };
                let command = key.modifiers.control || key.modifiers.platform;
                match key.key.as_str() {
                    "a" if command => input.clear(),
                    "v" if command => {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            input.extend(
                                text.trim()
                                    .chars()
                                    .filter(|ch| !ch.is_control())
                                    .take(4096_usize.saturating_sub(input.len())),
                            );
                        }
                    }
                    "backspace" => {
                        if let Some((index, _)) = input.grapheme_indices(true).next_back() {
                            input.truncate(index);
                        }
                    }
                    _ if !command && input.len() < 4096 => {
                        if let Some(text) = &key.key_char {
                            input.extend(text.chars().filter(|ch| !ch.is_control()));
                        }
                    }
                    _ => (),
                }
                cx.notify();
            }),
        )
}

fn submit(shell: &mut Shell, feed: bool, window: &mut Window, cx: &mut Context<Shell>) {
    if feed {
        if let Some(address) = shell
            .podcasts
            .server
            .feed
            .as_ref()
            .filter(|feed| !feed.trim().is_empty())
        {
            shell.focus.focus(window, cx);
            shell.run_podcast_server_job(Job::Subscribe(address.clone()), cx);
        }
    } else {
        shell.focus.focus(window, cx);
        shell.sign_in_podcast_server(cx);
    }
}

fn count(n: i64) -> String {
    format!("{n} {}", if n == 1 { "episode" } else { "episodes" })
}

fn label(text: impl Into<gpui::SharedString>, theme: &Theme) -> Div {
    div()
        .typeset(13., 18., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .child(text.into())
}

fn chip(text: &'static str, glyph: Option<&'static str>, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .px(px(7.))
        .rounded_full()
        .border_1()
        .border_color(theme.studio.line)
        .typeset(11., 16., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .children(glyph.map(|glyph| icon(glyph, 11.)))
        .child(text)
}
