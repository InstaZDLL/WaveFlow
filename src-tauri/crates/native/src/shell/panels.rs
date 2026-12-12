use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight};
use waveflow_core::lyrics::Format;

use super::{artist_links, lyrics_view, Panel, Shell, ViewId};
use crate::{
    assets::icons,
    library::LyricsLocalization,
    theme::{Theme, ThemeMode},
    ui::{artwork, cover, icon, icon_button, tracked, StudioStyled as _},
};

pub fn render(
    shell: &Shell,
    panel: Panel,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let title = match panel {
        Panel::Queue => "Play queue",
        Panel::Lyrics => "LYRICS",
        Panel::NowPlaying => "NOW PLAYING",
    };
    let current = shell.track();
    let player = &shell.player;
    let podcast = player.podcast.is_some();
    let remaining = if podcast {
        1
    } else if let Some(remote) = &player.remote {
        remote.remaining()
    } else {
        player.order.len().saturating_sub(player.cursor)
    };
    let lyrics = panel == Panel::Lyrics;
    let now = panel == Panel::NowPlaying;
    let uppercase = lyrics || now;
    let mut header = div()
        .flex()
        .w_full()
        .h(px(if lyrics { 80. } else { 78. }))
        .flex_shrink_0()
        .when(now, |el| el.items_center())
        .when(!now, |el| el.items_start().pt(px(24.)))
        .justify_between()
        .px(px(24.))
        .border_b_1()
        .border_color(theme.studio.line)
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(tracked(
                    title,
                    if uppercase { 1.4 } else { 0. },
                    if uppercase {
                        theme.studio.ink_3
                    } else {
                        theme.studio.ink
                    },
                    if uppercase { 14. } else { 20. },
                    if uppercase { 20. } else { 28. },
                    FontWeight::BOLD,
                ))
                .children((!now).then(|| {
                    div()
                        .when(panel == Panel::Queue, |el| el.mt(px(4.)))
                        .truncate()
                        .typeset(12., 16., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(if panel == Panel::Queue {
                            super::views::count(
                                remaining,
                                if podcast { "episode" } else { "track" },
                            )
                        } else {
                            current.map_or(String::new(), |track| track.title.clone())
                        })
                })),
        );
    let mut buttons = div().flex().items_center().gap(px(4.)).flex_shrink_0();
    if panel == Panel::Queue && !podcast && player.remote.is_none() {
        buttons = buttons.child(
            icon_button("save-queue", icons::SAVE, 34., 18., theme).on_click(
                cx.listener(|shell, _, window, cx| shell.save_queue_as_playlist(window, cx)),
            ),
        );
    }
    if lyrics {
        let mode = shell.settings.lyrics_localization;
        if let Some((current, next)) = player
            .lyrics
            .as_ref()
            .and_then(|document| lyrics_view::localization_control(document, mode))
        {
            let label = match next {
                LyricsLocalization::Off => "Turn off lyric localization",
                LyricsLocalization::Romanization => "Show romanization",
                LyricsLocalization::Translation => "Show translation",
            };
            buttons = buttons.child(
                icon_button("lyrics-localization", icons::LANGUAGES, 24., 16., theme)
                    .aria_label(label)
                    .when(current != LyricsLocalization::Off, |button| {
                        button.text_color(theme.studio.accent_text)
                    })
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.settings.lyrics_localization = next;
                        shell.save();
                        cx.notify();
                    })),
            );
        }
        buttons = buttons
            .children(current.map(|_| {
                icon_button("lyrics-edit", icons::PENCIL, 24., 16., theme)
                    .aria_label("Edit lyrics")
                    .on_click(
                        cx.listener(|shell, _, window, cx| shell.open_lyrics_editor(window, cx)),
                    )
            }))
            .child(
                icon_button("lyrics-copy", icons::SHARE_2, 24., 14., theme).on_click(cx.listener(
                    |shell, _, _, cx| {
                        if let Some(document) = &shell.player.lyrics {
                            let text = document
                                .lines
                                .iter()
                                .map(|line| line.text())
                                .collect::<Vec<_>>()
                                .join("\n");
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                        }
                    },
                )),
            )
            .child(
                icon_button("lyrics-enlarge", icons::MAXIMIZE_2, 24., 14., theme)
                    .on_click(cx.listener(|_, _, window, _| window.toggle_fullscreen())),
            );
    }
    buttons = buttons.child(
        icon_button(
            "close-panel",
            icons::X,
            if uppercase { 24. } else { 36. },
            if uppercase { 14. } else { 20. },
            theme,
        )
        .on_click(cx.listener(|shell, _, _, cx| shell.close_panel(cx))),
    );
    header = header.child(buttons);

    div()
        .w(px(320.))
        .h_full()
        .min_h_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .border_l_1()
        .border_color(theme.studio.line)
        .bg(theme.studio.surface)
        .child(header)
        .children(
            (panel == Panel::Queue)
                .then(|| super::remote_music::queue_controls(shell, theme, cx))
                .flatten(),
        )
        .child(match panel {
            Panel::Queue => queue(shell, theme, cx),
            Panel::Lyrics => lyrics_panel(shell, theme, cx),
            Panel::NowPlaying => now_playing(shell, theme, cx),
        })
}

fn queue(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    if let Some(body) = super::remote_music::queue_panel(shell, theme, &cx.weak_entity()) {
        return body;
    }
    let player = &shell.player;
    let remaining = player.order.get(player.cursor + 1..).unwrap_or(&[]);
    let mut body = div()
        .id("queue-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(24.))
        .pt(px(16.));
    if let Some(episode) = &player.podcast {
        return body
            .child(caption("NOW PLAYING".into(), theme))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(artwork(
                        episode.cover.as_deref(),
                        48.,
                        8.,
                        icons::RADIO,
                        theme,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .typeset(14., 20., FontWeight::SEMIBOLD)
                                    .child(episode.title.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .typeset(12., 17., FontWeight::NORMAL)
                                    .text_color(theme.studio.ink_3)
                                    .child(episode.show.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .mt(px(20.))
                    .text_color(theme.studio.ink_3)
                    .child("Nothing in the queue"),
            )
            .into_any_element();
    }
    if let Some(id) = player.current() {
        body = body
            .child(caption("NOW PLAYING".to_owned(), theme))
            .child(queue_row(shell, id, player.cursor, true, theme, cx))
            .child(div().h(px(20.)));
    }
    if !remaining.is_empty() {
        body = body
            .child(caption(
                format!(
                    "UP NEXT · {}",
                    super::views::count(remaining.len(), "track").to_uppercase()
                ),
                theme,
            ))
            .children(remaining.iter().enumerate().map(|(index, &id)| {
                queue_row(shell, id, player.cursor + index + 1, false, theme, cx)
            }));
    } else {
        body = body.child(
            div()
                .py(px(16.))
                .typeset(14., 20., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child("Nothing in the queue"),
        );
    }
    body.into_any_element()
}

fn caption(label: String, theme: &Theme) -> Div {
    div().pl(px(4.)).mb(px(8.)).child(tracked(
        label,
        1.,
        theme.studio.ink_3,
        10.,
        15.,
        FontWeight::BOLD,
    ))
}

fn queue_row(
    shell: &Shell,
    id: usize,
    cursor: usize,
    current: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let track = &shell.library.tracks[id];
    let tone = theme.studio.tone;
    div()
        .id(("queue-row", cursor))
        .flex()
        .items_center()
        .px(px(8.))
        .h(px(56.))
        .gap(px(8.))
        .rounded(px(8.))
        .cursor_pointer()
        .hover(move |s| s.bg(tone))
        .when(!current, |el| el.pl(px(34.)))
        .when(current, |el| el.bg(gpui::rgba(0x004f3b33)))
        .on_click(cx.listener(move |shell, event: &gpui::ClickEvent, _, cx| {
            if event.click_count() >= 1 {
                shell.listening_history.begin_play();
                shell.start_track(cursor, 0, true);
                cx.notify();
            }
        }))
        .child(cover(track.cover.as_deref(), 40., 6., theme))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .truncate()
                        .typeset(
                            14.,
                            20.,
                            if current {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            },
                        )
                        .text_color(if current {
                            theme.studio.accent_text
                        } else {
                            theme.zinc_mode(8, 2)
                        })
                        .child(track.title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .typeset(12., 16., FontWeight::NORMAL)
                        .text_color(theme.zinc(5))
                        .child(track.artist_display()),
                ),
        )
}

fn lyrics_panel(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let body = if let Some(document) = &shell.player.lyrics {
        let cursor = lyrics_view::Cursor::new(document, shell.player.position_ms);
        let mode = shell.settings.lyrics_localization;
        let surface = lyrics_view::Surface::Panel;
        shell
            .player
            .lyrics_panel_scroll
            .track(
                surface,
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(px(surface.gap(cursor.synced)))
                    .py(px(if cursor.synced { 144. } else { 16. }))
                    .px(px(24.))
                    .children(document.lines.iter().enumerate().map(|(index, line)| {
                        lyrics_view::row(surface, index, line, &cursor, shell, theme)
                            .id(("line", index))
                            .when_some(line.effective_begin(), |row, begin| {
                                row.cursor_pointer().on_click(cx.listener(
                                    move |shell, _, _, cx| {
                                        let duration = shell.player.duration_ms.max(1);
                                        shell.seek(begin as f32 / duration as f32, cx);
                                    },
                                ))
                            })
                    })),
                document,
                cursor.active,
                shell.settings.follow_lyrics(),
                mode,
            )
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .text_color(theme.studio.ink_3)
            .typeset(14., 20., FontWeight::NORMAL)
            .child(if shell.lyrics_controls.is_pending() {
                "Loading lyrics…"
            } else {
                "No lyrics for this track"
            })
            .into_any_element()
    };
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(body)
        .children(shell.track().map(|_| lyrics_footer(shell, theme, cx)))
        .into_any_element()
}

fn lyrics_footer(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let format = shell
        .player
        .lyrics_format
        .map(|format| match format {
            Format::Ttml => "TTML",
            Format::EnhancedLrc => "WORD",
            _ => "",
        })
        .filter(|format| !format.is_empty());
    let pending = shell.lyrics_controls.is_pending();
    div()
        .flex_shrink_0()
        .px(px(16.))
        .h(px(58.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(4.))
        .border_t_1()
        .border_color(theme.studio.line)
        .typeset(12., 16., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .child(
                    div().min_w_0().truncate().child(
                        shell
                            .player
                            .lyrics_source
                            .clone()
                            .unwrap_or_else(|| "Lyrics".into()),
                    ),
                )
                .when_some(format, |bar, format| {
                    let pink = theme.mode() == ThemeMode::Dark;
                    bar.child(
                        div()
                            .flex_shrink_0()
                            .rounded(px(4.))
                            .px(px(6.))
                            .typeset(10., 18., FontWeight::SEMIBOLD)
                            .bg(gpui::rgb(if pink { 0x3b1327 } else { 0xfce7f3 }))
                            .text_color(gpui::rgb(if pink { 0xf9a8d4 } else { 0xbe185d }))
                            .child(format),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(px(4.))
                .child(
                    icon_button("lyrics-open", icons::UPLOAD, 26., 14., theme)
                        .aria_label("Import lyrics")
                        .when(pending, |button| button.opacity(0.5))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            if !shell.lyrics_controls.is_pending() {
                                shell.import_lyrics(cx);
                            }
                        })),
                )
                .child(
                    icon_button("lyrics-reload", icons::REFRESH_CCW, 26., 14., theme)
                        .aria_label("Reload lyrics")
                        .when(pending, |button| button.opacity(0.5))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            if !shell.lyrics_controls.is_pending() {
                                shell.reload_lyrics(cx);
                            }
                        })),
                )
                .children(shell.player.lyrics.is_some().then(|| {
                    icon_button("lyrics-clear", icons::TRASH, 26., 14., theme)
                        .aria_label("Clear lyrics")
                        .when(pending, |button| button.opacity(0.5))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            if !shell.lyrics_controls.is_pending() {
                                shell.clear_lyrics(cx);
                            }
                        }))
                })),
        )
}

fn now_playing(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    if let Some(body) = super::remote_music::now_playing(shell, theme, cx) {
        return body;
    }
    let content = div()
        .id("now-playing-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(px(24.));
    if let Some(episode) = &shell.player.podcast {
        let view = ViewId::PodcastEpisode {
            channel: episode.channel.clone(),
            episode: episode.episode.clone(),
        };
        return content
            .child(artwork(
                episode.cover.as_deref(),
                271.,
                16.,
                icons::DISC,
                theme,
            ))
            .child(
                div()
                    .id("now-playing-episode")
                    .mt(px(24.))
                    .typeset(20., 25., FontWeight::BOLD)
                    .text_color(theme.studio.ink)
                    .line_clamp(2)
                    .cursor_pointer()
                    .hover(|style| style.underline())
                    .child(episode.title.clone())
                    .on_click(cx.listener(move |shell, _, _, cx| shell.go(view.clone(), cx))),
            )
            .child(
                div()
                    .mt(px(6.))
                    .typeset(14., 20., FontWeight::NORMAL)
                    .text_color(theme.studio.ink_3)
                    .child(artist_links::link(
                        "now-playing-podcast",
                        episode.show.clone(),
                        ViewId::PodcastChannel(episode.channel.clone()),
                        theme.studio.accent_text,
                        cx,
                    )),
            )
            .children(super::podcasts::playing_chapters(shell, theme, cx))
            .into_any_element();
    }
    let Some((id, track)) = shell.player.current().zip(shell.track()) else {
        if let Some(station) = &shell.player.radio {
            return content
                .child(artwork(None, 271., 16., icons::RADIO, theme))
                .child(
                    div()
                        .mt(px(24.))
                        .typeset(20., 28., FontWeight::BOLD)
                        .child(station.title.clone()),
                )
                .child(div().text_color(theme.studio.ink_3).child("Live radio"))
                .into_any_element();
        }
        return content
            .text_color(theme.studio.ink_3)
            .child("Nothing playing")
            .into_any_element();
    };

    let accent = theme.studio.accent_text;
    let hover = theme.studio.tone;
    let next = shell
        .player
        .next_cursor(true)
        .and_then(|cursor| shell.player.order.get(cursor))
        .and_then(|&next| shell.library.tracks.get(next));
    let name = track.primary_artist();
    let section = |label| tracked(label, 1., theme.studio.ink_3, 10., 15., FontWeight::BOLD);
    let separator = || {
        div()
            .mt(px(24.))
            .pt(px(16.))
            .border_t_1()
            .border_color(theme.studio.line)
    };
    content
        .child(cover(track.cover.as_deref(), 271., 16., theme))
        .child(
            div()
                .mt(px(24.))
                .typeset(20., 28., FontWeight::BOLD)
                .text_color(theme.studio.ink)
                .child(track.title.clone()),
        )
        .child(
            div()
                .mt(px(2.))
                .typeset(14., 20., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(artist_links::credits(
                    "now-playing-artist",
                    &track.artist,
                    theme,
                    false,
                    cx,
                )),
        )
        .child(
            div()
                .mt(px(4.))
                .flex()
                .typeset(12., 16., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(if let Some(album) = shell.library.album_for(id) {
                    artist_links::link(
                        "now-playing-album",
                        track.album.clone(),
                        ViewId::Album(album),
                        accent,
                        cx,
                    )
                    .into_any_element()
                } else {
                    div().child(track.album.clone()).into_any_element()
                }),
        )
        .child(
            div()
                .id("now-playing-radio")
                .mt(px(24.))
                .h(px(42.))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .rounded_full()
                .border_1()
                .border_color(theme.studio.line_strong)
                .typeset(14., 20., FontWeight::SEMIBOLD)
                .text_color(theme.studio.ink)
                .cursor_pointer()
                .hover(move |style| style.bg(hover).text_color(accent))
                .child(icon(icons::RADIO, 16.))
                .child("Start radio")
                .on_click(cx.listener(move |shell, _, _, cx| shell.local_track_radio(id, cx))),
        )
        .children(next.map(|track| {
            separator()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .child(section("NEXT IN QUEUE"))
                        .child(
                            div()
                                .id("now-playing-open-queue")
                                .typeset(11., 16., FontWeight::SEMIBOLD)
                                .text_color(accent)
                                .cursor_pointer()
                                .hover(|style| style.underline())
                                .child("Open queue")
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    shell.toggle_panel(Panel::Queue, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .mt(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(cover(track.cover.as_deref(), 48., 6., theme))
                        .child(
                            div()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .typeset(14., 20., FontWeight::MEDIUM)
                                        .text_color(theme.studio.ink)
                                        .child(track.title.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .typeset(12., 16., FontWeight::NORMAL)
                                        .text_color(theme.studio.ink_3)
                                        .child(track.artist_display()),
                                ),
                        ),
                )
        }))
        .child(
            separator()
                .child(section("ABOUT THE ARTIST"))
                .child(
                    div()
                        .mt(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .typeset(14., 20., FontWeight::SEMIBOLD)
                        .text_color(theme.studio.ink)
                        .child(artist_links::avatar(shell, name, 56., 20., theme))
                        .child(artist_links::link(
                            "now-playing-about-artist",
                            name.to_owned(),
                            ViewId::Artist(name.to_owned()),
                            accent,
                            cx,
                        )),
                )
                .child(
                    div()
                        .mt(px(12.))
                        .typeset(12., 16., FontWeight::NORMAL)
                        .italic()
                        .text_color(theme.studio.ink_3)
                        .child("No biography available."),
                ),
        )
        .into_any_element()
}
