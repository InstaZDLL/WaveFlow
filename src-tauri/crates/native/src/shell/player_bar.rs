use gpui::{
    div, prelude::*, px, AnyElement, ClickEvent, Context, Div, FontWeight, Pixels, ScrollHandle,
    Stateful,
};

use super::{listening::ListeningTab, Menu, Panel, Player, Repeat, Shell, WHITE};
use crate::{
    assets::icons,
    library::Track,
    theme::Theme,
    ui::{icon, icon_button, StudioStyled as _},
};

pub fn render(
    shell: &Shell,
    theme: &Theme,
    viewport_height: Pixels,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let player = &shell.player;
    let track = shell.track();
    let radio = player.radio.as_ref();
    let source = cx.weak_entity();
    let accent = theme.accent_mode(5, 5);
    let quality = track.and_then(quality_name);
    let remote_song = shell.server_song();
    let muted = player.volume == 0;
    let surface = theme.preset.player_surface();
    div()
        .w_full()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .relative()
        .bg(surface)
        .border_t_1()
        .border_color(theme.studio.line)
        .child(
            div()
                .h(px(96.))
                .px(px(16.))
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .id("player-cover")
                                .mr(px(12.))
                                .cursor_pointer()
                                .on_click(cx.listener(|shell, _, window, cx| {
                                    shell.open_immersive(ListeningTab::Lyrics, window, cx)
                                }))
                                .child(crate::ui::artwork(
                                    shell.playing_cover(),
                                    56.,
                                    12.,
                                    if radio.is_some() {
                                        icons::RADIO
                                    } else {
                                        icons::EIGHTH_NOTE
                                    },
                                    theme,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .mr(px(12.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_color(theme.zinc_mode(8, 1))
                                        .typeset(14., 20., FontWeight::SEMIBOLD)
                                        .child(shell.playing_title()),
                                )
                                .child(
                                    div()
                                        .text_color(theme.studio.ink_3)
                                        .typeset(11., 16.5, FontWeight::NORMAL)
                                        .child(if let Some(track) = track {
                                            super::artist_links::credits(
                                                "player-artist",
                                                &track.artist,
                                                theme,
                                                false,
                                                cx,
                                            )
                                        } else if let Some(song) = remote_song {
                                            super::remote_music::player_artist(song, theme, cx)
                                        } else {
                                            div().truncate().child(shell.playing_artist())
                                        }),
                                )
                                .children(remote_song.and_then(|song| {
                                    song.suffix.as_ref().map(|suffix| {
                                        let format = suffix.to_uppercase();
                                        let label = song.bit_depth.map_or_else(
                                            || format.clone(),
                                            |depth| format!("{format} · {depth}-bit"),
                                        );
                                        div()
                                            .typeset(10., 15., FontWeight::BOLD)
                                            .text_color(theme.studio.ink_3)
                                            .child(label)
                                    })
                                }))
                                .children(quality.map(|label| {
                                    div()
                                        .typeset(10., 15., FontWeight::BOLD)
                                        .text_color(theme.studio.ink_3)
                                        .child(label.to_uppercase())
                                })),
                        )
                        .children(player.current().map(|id| {
                            icon_button("player-like", icons::HEART, 34., 18., theme)
                                .rounded_full()
                                .text_color(if shell.liked(id) {
                                    gpui::rgb(0xf6339a)
                                } else {
                                    theme.zinc(6)
                                })
                                .on_click(
                                    cx.listener(move |shell, _, _, cx| shell.toggle_like(id, cx)),
                                )
                        }))
                        .children(remote_song.map(|song| {
                            super::remote_music::player_favorite(shell, song, theme, cx)
                        })),
                )
                .child(
                    div()
                        .w(gpui::relative(1. / 3.))
                        .max_w(px(448.))
                        .min_w(px(224.))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(20.))
                                .mb(px(6.))
                                .child(
                                    icon_button("shuffle", icons::SHUFFLE, 20., 20., theme)
                                        .when(radio.is_some(), |el| {
                                            el.opacity(0.4).cursor_default()
                                        })
                                        .when(player.shuffled, |el| el.text_color(accent))
                                        .on_click(
                                            cx.listener(|shell, _, _, cx| shell.toggle_shuffle(cx)),
                                        ),
                                )
                                .child(
                                    icon_button("previous", icons::SKIP_BACK, 20., 20., theme)
                                        .when(radio.is_some(), |el| {
                                            el.opacity(0.4).cursor_default()
                                        })
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.skip(true, false, cx)
                                        })),
                                )
                                .child(
                                    icon_button(
                                        "play-pause",
                                        if player.playing {
                                            icons::PAUSE
                                        } else {
                                            icons::PLAY
                                        },
                                        40.,
                                        20.,
                                        theme,
                                    )
                                    .rounded_full()
                                    .bg(accent)
                                    .text_color(WHITE)
                                    .on_click(cx.listener(|shell, _, _, cx| shell.toggle_play(cx))),
                                )
                                .child(
                                    icon_button("next", icons::SKIP_FORWARD, 20., 20., theme)
                                        .when(radio.is_some(), |el| {
                                            el.opacity(0.4).cursor_default()
                                        })
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.skip(false, false, cx)
                                        })),
                                )
                                .child(
                                    icon_button("repeat", icons::REPEAT, 20., 20., theme)
                                        .when(radio.is_some(), |el| {
                                            el.opacity(0.4).cursor_default()
                                        })
                                        .relative()
                                        .when(player.repeat != Repeat::Off, |el| {
                                            el.text_color(accent)
                                        })
                                        .children((player.repeat == Repeat::One).then(|| {
                                            div()
                                                .absolute()
                                                .right_0()
                                                .bottom_0()
                                                .typeset(9., 10., FontWeight::BOLD)
                                                .bg(surface)
                                                .child("1")
                                        }))
                                        .on_click(
                                            cx.listener(|shell, _, _, cx| shell.cycle_repeat(cx)),
                                        ),
                                ),
                        )
                        .child(if radio.is_some() {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .typeset(11., 16., FontWeight::BOLD)
                                .text_color(accent)
                                .child(icon(icons::RADIO, 13.))
                                .child("LIVE RADIO")
                        } else {
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .typeset(12., 16., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(
                                    div()
                                        .w(px(40.))
                                        .text_right()
                                        .child(Player::clock(player.position_ms)),
                                )
                                .child(seek_rail(player.progress(), theme, cx).flex_1())
                                .child(div().w(px(40.)).child(Player::clock(player.duration_ms)))
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .child(panel_button(
                            Panel::Lyrics,
                            "lyrics",
                            icons::MIC_VOCAL,
                            36.,
                            shell,
                            theme,
                            cx,
                        ))
                        .child(panel_button(
                            Panel::Queue,
                            "queue",
                            icons::MENU,
                            36.,
                            shell,
                            theme,
                            cx,
                        ))
                        .child(
                            transport_toggle(
                                "device",
                                icons::MONITOR_SPEAKER,
                                34.,
                                shell.menu == Some(Menu::Device),
                                true,
                                theme,
                            )
                            .on_click(cx.listener(|shell, _, _, cx| shell.toggle_device_menu(cx))),
                        )
                        .child(
                            transport_toggle(
                                "more-player",
                                icons::ELLIPSIS,
                                36.,
                                shell.menu == Some(Menu::More),
                                false,
                                theme,
                            )
                            .on_click(
                                cx.listener(|shell, _, _, cx| shell.toggle_menu(Menu::More, cx)),
                            ),
                        )
                        .child(super::volume::wheel_group(
                            div()
                                .w(px(176.))
                                .min_w(px(56.))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    icon_button(
                                        "mute",
                                        if muted {
                                            icons::VOLUME_X
                                        } else {
                                            icons::VOLUME_2
                                        },
                                        20.,
                                        20.,
                                        theme,
                                    )
                                    .on_click(cx.listener(|shell, _, _, cx| shell.mute(cx))),
                                )
                                .child(
                                    super::volume::rail(
                                        "player-volume",
                                        player.volume,
                                        16.,
                                        accent,
                                        theme.zinc_mode(3, 7),
                                        &source,
                                    )
                                    .flex_1(),
                                )
                                .child(
                                    div()
                                        .w(px(40.))
                                        .text_right()
                                        .typeset(12., 16., FontWeight::NORMAL)
                                        .text_color(theme.studio.ink_3)
                                        .child(format!("{} %", player.volume)),
                                ),
                            &source,
                        ))
                        .child(
                            icon_button(
                                "mini-player",
                                icons::PICTURE_IN_PICTURE_2,
                                32.,
                                20.,
                                theme,
                            )
                            .on_click(cx.listener(|shell, _, _, cx| shell.open_mini(cx))),
                        )
                        .child(
                            icon_button("immersive-player", icons::MAXIMIZE_2, 32., 20., theme)
                                .on_click(cx.listener(|shell, _, window, cx| {
                                    shell.open_immersive(ListeningTab::Lyrics, window, cx)
                                })),
                        ),
                ),
        )
        .children(track.map(|track| quality_bar(track, shell, theme, cx)))
        .children(menu(shell, theme, cx))
        .children(super::pipeline::render(shell, theme, viewport_height, cx))
}

// A rail uses the element's actual bounds so clicks work at any window size.
fn seek_rail(fraction: f32, theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    let handle = ScrollHandle::new();
    let bg = theme.zinc_mode(3, 7);
    let accent = theme.accent_mode(5, 5);
    div()
        .id("seek")
        .track_scroll(&handle)
        .min_w_0()
        .h(px(16.))
        .flex()
        .items_center()
        .cursor_pointer()
        .on_click(cx.listener(move |shell, event: &ClickEvent, _, cx| {
            let bounds = handle.bounds();
            if bounds.size.width <= px(0.) {
                return;
            }
            let fraction =
                ((event.position().x - bounds.origin.x) / bounds.size.width).clamp(0., 1.);
            shell.seek(fraction, cx);
        }))
        .child(
            div()
                .w_full()
                .h(px(6.))
                .rounded_full()
                .overflow_hidden()
                .bg(bg)
                .child(
                    div()
                        .w(gpui::relative(fraction))
                        .h_full()
                        .bg(accent)
                        .rounded_full(),
                ),
        )
}

fn panel_button(
    panel: Panel,
    name: &'static str,
    path: &'static str,
    width: f32,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    transport_toggle(
        name,
        path,
        width,
        shell.player.panel == Some(panel),
        false,
        theme,
    )
    .on_click(cx.listener(move |shell, _, _, cx| shell.toggle_panel(panel, cx)))
}

fn transport_toggle(
    id: &'static str,
    glyph: &'static str,
    width: f32,
    active: bool,
    outline: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let tone = if active {
        theme.studio.accent_soft
    } else {
        theme.studio.tone_strong
    };
    let ink = if active {
        theme.studio.accent_text
    } else {
        theme.studio.ink
    };
    div()
        .id(id)
        .w(px(width))
        .h(px(width))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .cursor_pointer()
        .text_color(if active { ink } else { theme.studio.ink_3 })
        .when(outline, |el| {
            el.border_1().border_color(if active {
                theme.studio.accent
            } else {
                gpui::rgba(0)
            })
        })
        .when(active && outline, |el| el.bg(theme.studio.accent_soft))
        .hover(move |el| el.bg(tone).text_color(ink))
        .child(icon(glyph, 20.))
}

pub(super) fn quality_name(track: &Track) -> Option<&'static str> {
    if matches!(track.codec.as_deref(), Some("DSD" | "DSF" | "DFF")) {
        Some("DSD")
    } else if track.lossless() {
        if track.sample_rate.unwrap_or(0) > 48_000 || track.bit_depth.unwrap_or(0) >= 24 {
            Some("Hi-Res")
        } else {
            Some("Lossless")
        }
    } else {
        None
    }
}

pub(super) fn quality_badge(label: &'static str, theme: &Theme) -> Div {
    let color = theme.accent_mode(7, 3);
    div()
        .flex_shrink_0()
        .px(px(7.))
        .py(px(1.))
        .rounded_full()
        .border_1()
        .border_color(theme.accent_mode(5, 5).opacity(0.6))
        .text_color(color)
        .typeset(10., 14., FontWeight::BOLD)
        .child(label)
}

pub(super) fn figures(track: &Track) -> String {
    let mut items = Vec::new();
    if let Some(codec) = &track.codec {
        items.push(codec.to_string());
    }
    if let Some(depth) = track.bit_depth {
        items.push(format!("{depth}-bit"));
    }
    if let Some(rate) = track.sample_rate {
        items.push(format!("{} kHz", rate as f64 / 1000.));
    }
    items.join(" · ")
}

fn quality_bar(
    track: &Track,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let output_rate = if shell.player.reference {
        Some(48_000)
    } else {
        shell
            .player
            .output
            .as_ref()
            .and_then(|output| output.sample_rate())
    };
    let adapted =
        output_rate.is_some_and(|rate| track.sample_rate.is_some_and(|source| rate != source));
    div()
        .id("quality-details")
        .h(px(24.))
        .px(px(16.))
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .border_t_1()
        .border_color(theme.zinc_mode(1, 8).opacity(0.45))
        .text_color(theme.studio.ink_3)
        .typeset(11., 16.5, FontWeight::NORMAL)
        .cursor_pointer()
        .on_hover(cx.listener(|shell, hovered: &bool, _, cx| {
            shell.set_pipeline_hover(super::pipeline::Region::Strip, *hovered, cx);
        }))
        .on_click(cx.listener(|shell, _, _, cx| {
            if shell.menu == Some(Menu::Pipeline) {
                shell.pipeline.dismiss();
            }
            shell.toggle_menu(Menu::Pipeline, cx);
        }))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .children(quality_name(track).map(|q| quality_badge(q, theme)))
                .child(figures(track))
                .children(output_rate.map(|rate| {
                    div()
                        .ml(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(icons::AUDIO_WAVEFORM, 12.).text_color(gpui::rgb(0x51a2ff)))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.zinc_mode(8, 2))
                                .child(if adapted {
                                    "Adapted to the output"
                                } else {
                                    "System output"
                                }),
                        )
                        .child(format!("· {} kHz", rate as f64 / 1000.))
                })),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .child("Details")
                .child(icon(icons::CHEVRON_UP, 12.)),
        )
}

fn menu(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Option<AnyElement> {
    let content = match shell.menu? {
        Menu::Device => super::player_menus::devices(shell, theme, cx).into_any_element(),
        Menu::More => super::player_menus::more(shell, theme, cx).into_any_element(),
        _ => return None,
    };
    Some(
        div()
            .id("transport-popup")
            .occlude()
            .on_mouse_down_out(
                cx.listener(|shell, event: &gpui::MouseDownEvent, window, cx| {
                    if matches!(shell.menu, Some(Menu::Device | Menu::More))
                        && event.button == gpui::MouseButton::Left
                        && event.position.y < window.viewport_size().height - px(121.)
                    {
                        shell.menu = None;
                        cx.notify();
                    }
                }),
            )
            .absolute()
            .right(px(match shell.menu {
                Some(Menu::Device) => 246.,
                Some(Menu::More) => 210.,
                _ => 16.,
            }))
            .bottom_full()
            .w(px(match shell.menu {
                Some(Menu::Device) => 368.,
                Some(Menu::More) => 287.,
                _ => 236.,
            }))
            .p(px(5.))
            .shadow_lg()
            .bg(theme.studio.surface)
            .border_1()
            .border_color(theme.studio.line_strong)
            .rounded(px(10.))
            .typeset(14., 20., FontWeight::MEDIUM)
            .text_color(theme.studio.ink)
            .child(content)
            .into_any_element(),
    )
}
