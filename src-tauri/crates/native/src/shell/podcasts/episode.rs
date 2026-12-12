use std::time::{Duration, Instant};

use gpui::{div, point, prelude::*, px, AnyElement, Context, Div, FontWeight};

use super::{episode_download, notice, section, EpisodeAction, Shell, Theme, ViewId};
use crate::{
    assets::icons,
    online::podcasts::Episode,
    ui::{artwork, icon, icon_button, pill, tracked, StudioStyled as _},
};

const CUES_PER_PAGE: usize = 60;
const SCROLL_PAUSE: Duration = Duration::from_secs(5);

pub(in crate::shell) fn render_episode(
    shell: &Shell,
    channel_id: &str,
    episode_id: &str,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let channel = shell
        .settings
        .podcast_channels
        .iter()
        .find(|item| item.id == channel_id);
    let back = div()
        .id("podcast-episode-back")
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .typeset(13., 20., FontWeight::MEDIUM)
        .text_color(theme.studio.ink_3)
        .hover(|el| el.text_color(theme.studio.ink))
        .child(icon(icons::ARROW_LEFT, 14.))
        .child(channel.map_or_else(|| "Podcasts".to_owned(), |item| item.title.clone()))
        .on_click(cx.listener({
            let channel = channel.map(|item| item.id.clone());
            move |shell, _, _, cx| {
                let view = channel
                    .clone()
                    .map_or(ViewId::Podcasts, ViewId::PodcastChannel);
                shell.go(view, cx);
            }
        }));
    let page = div()
        .flex()
        .flex_col()
        .gap(px(24.))
        .flex_1()
        .min_w(px(300.))
        .child(div().flex().child(back));
    let Some((channel, episode)) = channel.and_then(|channel| {
        channel
            .episodes
            .iter()
            .find(|item| item.id == episode_id)
            .map(|episode| (channel, episode))
    }) else {
        return page
            .child("This episode is no longer available.")
            .into_any_element();
    };
    let key = (channel.id.clone(), episode.id.clone());
    let current = is_current(shell, &key);
    let sounding = current && shell.player.playing;
    let downloaded = is_downloaded(episode);
    let blocked = is_blocked(shell, current, downloaded);
    let position = if current {
        shell.player.position_ms
    } else {
        episode.position
    };
    let duration = if current {
        shell.player.duration_ms
    } else {
        episode.duration
    };
    let progress = if duration > 0 && position > 0 && !episode.played {
        Some((position as f32 / duration as f32).min(1.))
    } else {
        None
    };
    let play_label = if sounding {
        "Pause"
    } else if episode.played {
        "Play again"
    } else if position > 0 {
        "Resume"
    } else {
        "Listen"
    };
    let detail = [
        episode.season.map(|value| format!("S{value}")),
        episode.number.map(|value| format!("E{value}")),
        episode
            .release
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|date| {
                date.with_timezone(&chrono::Local)
                    .format("%b %d, %Y")
                    .to_string()
            }),
        (duration > 0).then(|| {
            format!(
                "{}{}",
                super::super::Player::clock(if progress.is_some() {
                    duration.saturating_sub(position)
                } else {
                    duration
                }),
                if progress.is_some() { " left" } else { "" }
            )
        }),
        downloaded.then(|| "Downloaded".into()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let details = &shell.podcasts.details;
    let controls = div()
        .mt(px(12.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(
            pill(
                "podcast-episode-play",
                play_label,
                if sounding { icons::PAUSE } else { icons::PLAY },
                true,
                theme,
            )
            .rounded_full()
            .h(px(36.))
            .px(px(16.))
            .when(blocked, |el| el.opacity(0.45))
            .on_click(cx.listener({
                let key = key.clone();
                move |shell, _, _, cx| {
                    shell.request_episode(&key.0, &key.1, EpisodeAction::Play, cx)
                }
            })),
        )
        .children((!episode.transcripts.is_empty()).then(|| {
            pill(
                "podcast-episode-transcript",
                "Transcript",
                icons::FILE_TEXT,
                details.transcript_open,
                theme,
            )
            .rounded_full()
            .h(px(38.))
            .px(px(16.))
            .when(!details.transcript_open, |el| {
                el.bg(gpui::transparent_black())
            })
            .on_click(cx.listener(|shell, _, _, cx| {
                let details = &mut shell.podcasts.details;
                details.transcript_open = !details.transcript_open;
                if details.transcript_open {
                    shell.player.panel = None;
                    if details.transcript.is_none() {
                        shell.fetch_podcast_transcript(cx);
                    }
                }
                cx.notify();
            }))
        }))
        .child(episode_download(shell, &key, episode, theme, cx))
        .child(
            icon_button("podcast-episode-played", icons::CHECK, 36., 16., theme)
                .aria_label(if episode.played {
                    "Mark unplayed"
                } else {
                    "Mark played"
                })
                .when(episode.played, |el| el.text_color(theme.studio.accent_text))
                .on_click(cx.listener({
                    let key = key.clone();
                    move |shell, _, _, cx| shell.mark_podcast_episode(&key.0, &key.1, cx)
                })),
        );
    let page = page
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .gap(px(24.))
                .child(
                    artwork(
                        episode.cover.as_deref().or(channel.cover.as_deref()),
                        176.,
                        16.,
                        icons::PODCAST,
                        theme,
                    )
                    .bg(theme.studio.tone_strong),
                )
                .child(
                    div()
                        .min_w(px(220.))
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(div().child(tracked(
                            "EPISODE",
                            1.,
                            theme.studio.ink_3.into(),
                            10.,
                            16.,
                            FontWeight::BOLD,
                        )))
                        .child(
                            div()
                                .typeset(30., 36., FontWeight::BOLD)
                                .text_color(theme.studio.ink)
                                .child(episode.title.clone()),
                        )
                        .children((!detail.is_empty()).then(|| hint(detail, theme)))
                        .children(progress.map(|fraction| {
                            div()
                                .mt(px(6.))
                                .w_full()
                                .max_w(px(384.))
                                .h(px(3.))
                                .rounded_full()
                                .bg(theme.studio.tone_strong)
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative(fraction))
                                        .bg(theme.studio.accent)
                                        .rounded_full(),
                                )
                        }))
                        .child(controls)
                        .children(episode.description.as_ref().map(|text| {
                            div()
                                .mt(px(12.))
                                .max_w(px(768.))
                                .typeset(14., 23., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_2)
                                .child(text.clone())
                        })),
                ),
        )
        .children(notice(shell, theme))
        .child(chapters(shell, &key, current, blocked, theme, cx));
    div()
        .mx_auto()
        .w_full()
        .max_w(px(1440.))
        .child(page)
        .into_any_element()
}

fn is_current(shell: &Shell, key: &(String, String)) -> bool {
    shell
        .player
        .podcast
        .as_ref()
        .is_some_and(|item| item.channel == key.0 && item.episode == key.1)
}

fn is_downloaded(episode: &Episode) -> bool {
    episode.audio.as_ref().is_some_and(|path| path.is_file())
}

fn is_blocked(shell: &Shell, current: bool, downloaded: bool) -> bool {
    !current && !downloaded && shell.settings.offline
}

fn hint(label: impl Into<gpui::SharedString>, theme: &Theme) -> Div {
    div()
        .typeset(13., 20., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .child(label.into())
}

pub(in crate::shell) fn playing_chapters(
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Option<Div> {
    let episode = shell.player.podcast.as_ref()?;
    let state = shell
        .podcasts
        .playing_chapters
        .as_ref()
        .filter(|state| state.key.0 == episode.channel && state.key.1 == episode.episode)?;
    let block = div()
        .mt(px(24.))
        .pt(px(16.))
        .border_t_1()
        .border_color(theme.studio.line)
        .child(tracked(
            "CHAPTERS",
            1.,
            theme.studio.ink_3,
            10.,
            15.,
            FontWeight::BOLD,
        ));
    let Some(result) = state.result.as_ref() else {
        return Some(block.child(hint("Loading chapters…", theme)));
    };
    if result.chapters.is_empty() {
        return result.failure.map(|failure| {
            block.child(hint(failure, theme)).child(
                pill(
                    "now-playing-chapter-retry",
                    "Retry",
                    icons::REFRESH_CW,
                    false,
                    theme,
                )
                .on_click(cx.listener(|shell, _, _, cx| shell.fetch_playing_chapters(true, cx))),
            )
        });
    }
    let active = result
        .chapters
        .partition_point(|chapter| chapter.start_ms <= shell.player.position_ms)
        .checked_sub(1);
    Some(
        block.child(
            div()
                .id("now-playing-chapter-list")
                .mt(px(8.))
                .max_h(px(244.))
                .overflow_y_scroll()
                .children(result.chapters.iter().enumerate().map(|(index, chapter)| {
                    seek_row(
                        format!("now-playing-chapter-{index}"),
                        &state.key,
                        Some(chapter.start_ms),
                        chapter.title.clone(),
                        None,
                        active == Some(index),
                        false,
                        true,
                        theme,
                        cx,
                    )
                })),
        ),
    )
}

fn chapters(
    shell: &Shell,
    key: &(String, String),
    current: bool,
    blocked: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let details = &shell.podcasts.details;
    let panel = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(section("Chapters", theme));
    if details.chapter_job.is_some() {
        return panel.child(hint("Loading chapters…", theme));
    }
    let result = details.chapters.as_ref();
    if let Some(chapters) = result
        .map(|value| &value.chapters)
        .filter(|list| !list.is_empty())
    {
        let position = shell.player.position_ms;
        let active = current
            .then(|| {
                chapters
                    .partition_point(|chapter| chapter.start_ms <= position)
                    .checked_sub(1)
            })
            .flatten();
        return panel.child(
            div()
                .flex()
                .flex_col()
                .children(chapters.iter().enumerate().map(|(index, chapter)| {
                    seek_row(
                        format!("podcast-chapter-{index}"),
                        key,
                        Some(chapter.start_ms),
                        chapter.title.clone(),
                        None,
                        active == Some(index),
                        blocked,
                        true,
                        theme,
                        cx,
                    )
                })),
        );
    }
    let failure = result.and_then(|value| value.failure);
    if failure.is_none() && result.is_some() {
        return panel.child(hint("No chapters for this episode.", theme));
    }
    panel.child(
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(hint(
                failure.unwrap_or(if shell.settings.offline {
                    "Chapter files can be loaded when you are online."
                } else {
                    "Chapters are unavailable."
                }),
                theme,
            ))
            .child(
                pill(
                    "podcast-chapter-retry",
                    "Retry",
                    icons::REFRESH_CW,
                    false,
                    theme,
                )
                .on_click(cx.listener(|shell, _, _, cx| shell.fetch_podcast_chapters(true, cx))),
            ),
    )
}

pub(in crate::shell) fn render_transcript(
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Option<AnyElement> {
    let key = shell.podcasts.details.key.as_ref()?;
    let episode = shell
        .settings
        .podcast_channels
        .iter()
        .find(|channel| channel.id == key.0)?
        .episodes
        .iter()
        .find(|episode| episode.id == key.1)?;
    let current = is_current(shell, key);
    let blocked = is_blocked(shell, current, is_downloaded(episode));
    Some(transcript(shell, key, current, blocked, theme, cx).into_any_element())
}

fn transcript(
    shell: &Shell,
    key: &(String, String),
    current: bool,
    blocked: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let details = &shell.podcasts.details;
    let panel = div()
        .w(px(320.))
        .flex_shrink_0()
        .h_full()
        .flex()
        .flex_col()
        .border_l_1()
        .border_color(theme.studio.line)
        .bg(theme.studio.surface)
        .child(
            div()
                .px(px(24.))
                .h(px(74.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(theme.studio.line)
                .child(tracked(
                    "TRANSCRIPT",
                    1.4,
                    theme.studio.ink_3.into(),
                    14.,
                    20.,
                    FontWeight::BOLD,
                ))
                .child(
                    icon_button("close-podcast-transcript", icons::X, 28., 16., theme).on_click(
                        cx.listener(|shell, _, _, cx| {
                            shell.close_panel(cx);
                        }),
                    ),
                ),
        );
    if details.transcript_job.is_some() {
        return panel.child(hint("Loading transcript…", theme).p(px(16.)));
    }
    let transcript = match details.transcript.as_ref() {
        Some(Ok(transcript)) => transcript,
        answer => {
            let label = match answer {
                Some(Err(error)) => error.as_str(),
                _ if shell.settings.offline => "Connect to the Internet to load the transcript.",
                _ => "The transcript is unavailable.",
            };
            return panel.child(
                div()
                    .p(px(16.))
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(8.))
                    .child(hint(label.to_owned(), theme))
                    .child(
                        pill(
                            "podcast-transcript-retry",
                            "Retry",
                            icons::REFRESH_CW,
                            false,
                            theme,
                        )
                        .on_click(
                            cx.listener(|shell, _, _, cx| shell.fetch_podcast_transcript(cx)),
                        ),
                    ),
            );
        }
    };
    let active = current
        .then(|| transcript.at(shell.player.position_ms))
        .flatten();
    let following = details.transcript_page.is_none()
        && details
            .transcript_manual_scroll
            .is_none_or(|moved| moved.elapsed() >= SCROLL_PAUSE);
    let lines = &transcript.lines;
    let pages = lines.len().div_ceil(CUES_PER_PAGE);
    let last = details.transcript_last_cue.get();
    let page = details
        .transcript_page
        .or_else(|| if following { active } else { last }.map(|index| index / CUES_PER_PAGE))
        .unwrap_or_default()
        .min(pages.saturating_sub(1));
    let from = page * CUES_PER_PAGE;
    if following && active != last {
        details.transcript_last_cue.set(active);
        if let Some(index) = active {
            details.transcript_scroll.scroll_to_item(index - from);
        }
    }
    panel
        .children(
            (!current && !blocked && !transcript.times.is_empty()).then(|| {
                div()
                    .px(px(24.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(theme.studio.line)
                    .typeset(12., 16., FontWeight::NORMAL)
                    .text_color(theme.studio.ink_3)
                    .child("Click a line to start playing the episode at that moment.")
            }),
        )
        .child(
            div()
                .id("podcast-transcript-cues")
                .flex_1()
                .min_h_0()
                .py(px(10.))
                .overflow_y_scroll()
                .track_scroll(&details.transcript_scroll)
                .on_scroll(cx.listener(|shell, _, _, _| {
                    shell.podcasts.details.transcript_manual_scroll = Some(Instant::now());
                }))
                .children(lines.iter().enumerate().skip(from).take(CUES_PER_PAGE).map(
                    |(index, line)| {
                        seek_row(
                            format!("podcast-transcript-cue-{index}"),
                            key,
                            line.start_ms,
                            line.text.clone(),
                            line.speaker.clone(),
                            active == Some(index),
                            blocked,
                            false,
                            theme,
                            cx,
                        )
                    },
                )),
        )
        .children((pages > 1 || active.is_some()).then(|| {
            div()
                .px(px(10.))
                .py(px(8.))
                .flex()
                .items_center()
                .justify_between()
                .border_t_1()
                .border_color(theme.studio.line)
                .children((pages > 1).then(|| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            icon_button(
                                "podcast-transcript-prev",
                                icons::CHEVRON_LEFT,
                                26.,
                                14.,
                                theme,
                            )
                            .when(page == 0, |el| el.opacity(0.4))
                            .on_click(cx.listener(
                                move |shell, _, _, cx| {
                                    let details = &mut shell.podcasts.details;
                                    details.transcript_page = Some(page.saturating_sub(1));
                                    details.transcript_scroll.set_offset(point(px(0.), px(0.)));
                                    cx.notify();
                                },
                            )),
                        )
                        .child(hint(format!("{} / {pages}", page + 1), theme))
                        .child(
                            icon_button(
                                "podcast-transcript-next",
                                icons::CHEVRON_RIGHT,
                                26.,
                                14.,
                                theme,
                            )
                            .when(page + 1 == pages, |el| el.opacity(0.4))
                            .on_click(cx.listener(
                                move |shell, _, _, cx| {
                                    let details = &mut shell.podcasts.details;
                                    details.transcript_page = Some((page + 1).min(pages - 1));
                                    details.transcript_scroll.set_offset(point(px(0.), px(0.)));
                                    cx.notify();
                                },
                            )),
                        )
                }))
                .children(active.map(|_| {
                    pill(
                        "podcast-transcript-current",
                        "Back to playback",
                        icons::PLAY,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, _, cx| {
                        let details = &mut shell.podcasts.details;
                        details.transcript_page = None;
                        details.transcript_last_cue.set(None);
                        details.transcript_manual_scroll = None;
                        cx.notify();
                    }))
                }))
        }))
}

#[allow(clippy::too_many_arguments)]
fn seek_row(
    id: String,
    key: &(String, String),
    at: Option<u64>,
    text: String,
    speaker: Option<String>,
    active: bool,
    blocked: bool,
    show_time: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let row = div()
        .px(px(if show_time { 8. } else { 24. }))
        .py(px(8.))
        .flex()
        .items_start()
        .gap(px(12.))
        .when(show_time, |el| {
            el.rounded(px(10.)).border_l_1().border_color(if active {
                theme.studio.accent
            } else {
                gpui::transparent_black().into()
            })
        })
        .when(active, |el| {
            el.bg(if show_time {
                theme.studio.tone
            } else {
                theme.studio.accent_soft
            })
        })
        .children(at.filter(|_| show_time).map(|ms| {
            hint(super::super::Player::clock(ms), theme)
                .w(px(52.))
                .flex_shrink_0()
        }))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .typeset(if show_time { 14. } else { 16. }, 20., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .when(active, |el| {
                    el.text_color(if show_time {
                        theme.studio.ink
                    } else {
                        theme.studio.accent_text
                    })
                    .font_weight(FontWeight::SEMIBOLD)
                })
                .children(speaker.map(|name| hint(name, theme)))
                .child(text),
        );
    let Some(at) = at.filter(|_| !blocked) else {
        return row.into_any_element();
    };
    let key = key.clone();
    row.id(id)
        .cursor_pointer()
        .hover(|el| el.bg(theme.studio.tone))
        .on_click(cx.listener(move |shell, _, _, cx| {
            shell.request_episode(&key.0, &key.1, EpisodeAction::Seek(at), cx);
        }))
        .into_any_element()
}
