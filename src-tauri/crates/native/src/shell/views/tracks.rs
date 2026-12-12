use gpui::{div, prelude::*, px, uniform_list, AnyElement, Context, Div, FontWeight, MouseButton};
use std::sync::Arc;

use super::super::{Player, Shell, Sort, ViewId};
use crate::{
    assets::icons,
    theme::Theme,
    ui::{cover, icon, tracked, StudioStyled as _},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    Library,
    Album,
    Artist,
    Liked,
}

pub fn table(
    shell: &Shell,
    ids: Arc<Vec<usize>>,
    layout: Layout,
    narrow: bool,
    available: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    if ids.is_empty() {
        return super::empty(
            icons::EIGHTH_NOTE,
            "No tracks",
            "Add a folder to populate the library.",
            theme,
        )
        .mt(px(44.))
        .into_any_element();
    }
    let current = shell.player.current();
    let compact = shell.compact;
    let album = layout == Layout::Album;
    let artist = layout == Layout::Artist;
    let library = layout == Layout::Library;
    let show_rating = library && !narrow;
    let show_album = artist || show_rating || layout == Layout::Liked;
    let show_length = !library || !narrow;
    let title = ["#", "Title", "Artist", "Album", "Rating", "Length"];
    let line = theme.studio.line;
    let header = div()
        .h(px(42.))
        .flex()
        .items_center()
        .gap(px(16.))
        .px(px(20.))
        .flex_shrink_0()
        .border_b_1()
        .border_color(line)
        .when(!album, |el| el.bg(theme.studio.surface))
        .child(
            div()
                .w(px(48.))
                .flex_shrink_0()
                .text_right()
                .typeset(11., 16.5, FontWeight::SEMIBOLD)
                .text_color(theme.studio.ink_3)
                .child(title[0]),
        )
        .when(!album && !compact, |el| {
            el.child(div().w(px(44.)).flex_shrink_0())
        })
        .child(
            header_label(
                title[1],
                Sort::Title,
                layout != Layout::Liked,
                shell,
                theme,
                cx,
            )
            .flex_1()
            .min_w_0(),
        )
        .when(!artist, |el| {
            el.child(
                header_label(
                    title[2],
                    Sort::Artist,
                    layout != Layout::Liked,
                    shell,
                    theme,
                    cx,
                )
                .flex_1()
                .min_w_0()
                .when(layout != Layout::Liked, |col| {
                    col.max_w(px(if album { 640. } else { 200. }))
                }),
            )
        })
        .when(show_album, |el| {
            el.child(
                header_label(
                    title[3],
                    Sort::Album,
                    layout != Layout::Liked,
                    shell,
                    theme,
                    cx,
                )
                .flex_1()
                .min_w_0()
                .when(library, |col| col.max_w(px(200.))),
            )
        })
        .when(show_rating, |el| {
            el.child(
                div()
                    .w(px(112.))
                    .text_color(theme.studio.ink_3)
                    .child(tracked(
                        "RATING",
                        0.66,
                        theme.studio.ink_3,
                        11.,
                        16.5,
                        FontWeight::SEMIBOLD,
                    )),
            )
        })
        .when(show_length, |el| {
            el.child(if layout == Layout::Liked {
                div()
                    .w(px(80.))
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .text_color(theme.studio.ink_3)
                    .child(icon(icons::CLOCK, 14.))
                    .into_any_element()
            } else {
                header_label(
                    title[5],
                    Sort::Length,
                    layout != Layout::Liked,
                    shell,
                    theme,
                    cx,
                )
                .w(px(80.))
                .flex_shrink_0()
                .justify_end()
                .into_any_element()
            })
        })
        .child(div().w(px(32.)).flex_shrink_0())
        .when(library, |el| el.child(div().w(px(88.)).flex_shrink_0()));

    let view_id = shell.view_revision;
    let row_height = if compact {
        38.
    } else if album {
        53.
    } else {
        56.
    };
    let content_height = (ids.len() as f32 * row_height).min((available - 42.).max(row_height));
    let list = uniform_list(
        ("track-list", view_id),
        ids.len(),
        cx.processor({
            let theme = theme.clone();
            move |shell, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|n| ids.get(n).copied().map(|id| (n, id)))
                    .map(|(n, id)| {
                        let row_theme = &theme;
                        let track = &shell.library.tracks[id];
                        let is_playing = current == Some(id);
                        let liked = shell.liked(id);
                        let stars = shell
                            .settings
                            .ratings
                            .get(&track.path)
                            .copied()
                            .unwrap_or(0);

                        let ink = if is_playing {
                            row_theme.studio.accent_text
                        } else {
                            row_theme.zinc_mode(8, 2)
                        };
                        let tone = row_theme.studio.tone;
                        let play_ids = ids.clone();
                        let album_index = shell.library.album_for(id);
                        let light = theme.mode() == crate::theme::ThemeMode::Light;
                        let background = if light {
                            gpui::rgb(0xff_ffff)
                        } else {
                            gpui::rgb(0x1d_1d1f)
                        };
                        div()
                            .id(("track", id))
                            .group("library-track-row")
                            .h(px(row_height))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .px(px(20.))
                            .border_b_1()
                            .border_color(line.opacity(0.6))
                            .bg(if is_playing {
                                if light {
                                    gpui::rgb(0xec_fdf5)
                                } else {
                                    background.blend(gpui::rgba(0x004f3b33))
                                }
                            } else {
                                background
                            })
                            .hover(move |s| s.bg(tone))
                            .cursor_pointer()
                            .on_click(cx.listener(move |shell, event: &gpui::ClickEvent, _, cx| {
                                if shell.settings.single_click_play || event.click_count() >= 2 {
                                    shell.play_queue(play_ids.to_vec(), id, cx);
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(
                                    move |shell, event: &gpui::MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        shell.track_menu(event.position, id, None, window, cx);
                                    },
                                ),
                            )
                            .child(
                                div()
                                    .id(("row-play", id))
                                    .w(px(48.))
                                    .flex_shrink_0()
                                    .flex()
                                    .justify_end()
                                    .items_center()
                                    .typeset(14., 20., FontWeight::NORMAL)
                                    .text_color(if is_playing {
                                        ink
                                    } else {
                                        row_theme.studio.ink_3
                                    })
                                    .on_click(cx.listener({
                                        let play_ids = ids.clone();
                                        move |shell, _, _, cx| {
                                            cx.stop_propagation();
                                            shell.play_queue(play_ids.to_vec(), id, cx);
                                        }
                                    }))
                                    .child(if is_playing {
                                        div().child(icon(icons::BARS, 14.))
                                    } else {
                                        div().child(
                                            (if album && track.number > 0 {
                                                track.number as usize
                                            } else {
                                                n + 1
                                            })
                                            .to_string(),
                                        )
                                    }),
                            )
                            .when(!album && !compact, |el| {
                                el.child(div().w(px(44.)).flex_shrink_0().child(cover(
                                    track.cover.as_deref(),
                                    40.,
                                    6.,
                                    row_theme,
                                )))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .overflow_hidden()
                                    .typeset(
                                        14.,
                                        20.,
                                        if is_playing {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        },
                                    )
                                    .text_color(ink)
                                    .child(div().min_w_0().truncate().child(track.title.clone()))
                                    .children(super::super::player_bar::quality_name(track).map(
                                        |label| {
                                            super::super::player_bar::quality_badge(
                                                label, row_theme,
                                            )
                                        },
                                    )),
                            )
                            .when(!artist, |el| {
                                el.child(
                                    div()
                                        .id(("artist", id))
                                        .flex_1()
                                        .min_w_0()
                                        .when(layout != Layout::Liked, |col| {
                                            col.max_w(px(if album { 640. } else { 200. }))
                                        })
                                        .typeset(14., 20., FontWeight::NORMAL)
                                        .text_color(row_theme.zinc(5))
                                        .child(super::super::artist_links::credits(
                                            "track-artist",
                                            &track.artist,
                                            row_theme,
                                            false,
                                            cx,
                                        )),
                                )
                            })
                            .when(show_album, |el| {
                                el.child(
                                    div()
                                        .id(("album-cell", id))
                                        .flex_1()
                                        .min_w_0()
                                        .when(library, |col| col.max_w(px(200.)))
                                        .truncate()
                                        .typeset(14., 20., FontWeight::NORMAL)
                                        .text_color(row_theme.zinc(5))
                                        .on_click(cx.listener(move |shell, _, _, cx| {
                                            if let Some(index) = album_index {
                                                cx.stop_propagation();
                                                shell.go(ViewId::Album(index), cx);
                                            }
                                        }))
                                        .child(track.album.clone()),
                                )
                            })
                            .when(show_rating, |el| {
                                el.child(
                                    div()
                                        .w(px(112.))
                                        .flex_shrink_0()
                                        .flex()
                                        .gap(px(4.))
                                        .text_color(row_theme.zinc(6))
                                        .children((0..5).map(|i| {
                                            div()
                                                .when(i < stars, |el| {
                                                    el.text_color(gpui::rgb(0xffc933))
                                                })
                                                .child(icon(icons::STAR, 14.))
                                        })),
                                )
                            })
                            .when(show_length, |el| {
                                el.child(
                                    div()
                                        .w(px(80.))
                                        .flex_shrink_0()
                                        .text_right()
                                        .typeset(14., 20., FontWeight::NORMAL)
                                        .text_color(row_theme.studio.ink_3)
                                        .child(Player::clock(track.duration)),
                                )
                            })
                            .child(
                                div()
                                    .id(("like-cell", id))
                                    .w(px(32.))
                                    .flex_shrink_0()
                                    .flex()
                                    .justify_center()
                                    .items_center()
                                    .text_color(if liked {
                                        gpui::rgb(0xf6339a)
                                    } else {
                                        row_theme.zinc(6)
                                    })
                                    .child(icon(icons::HEART, 14.))
                                    .on_click(cx.listener(move |shell, _, _, cx| {
                                        cx.stop_propagation();
                                        shell.toggle_like(id, cx);
                                    })),
                            )
                            .when(library, |el| {
                                el.child(
                                    div().w(px(88.)).flex_shrink_0().flex().justify_end().child(
                                        super::super::super::ui::icon_button(
                                            ("library-track-actions", id),
                                            icons::ELLIPSIS,
                                            29.,
                                            17.,
                                            row_theme,
                                        )
                                        .opacity(0.)
                                        .group_hover("library-track-row", |el| el.opacity(1.))
                                        .on_click(cx.listener(
                                            move |shell, event: &gpui::ClickEvent, window, cx| {
                                                cx.stop_propagation();
                                                shell.track_menu(
                                                    event.position(),
                                                    id,
                                                    None,
                                                    window,
                                                    cx,
                                                );
                                            },
                                        )),
                                    ),
                                )
                            })
                    })
                    .collect::<Vec<_>>()
            }
        }),
    )
    .h(px(content_height))
    .w_full();

    div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(12.))
        .overflow_hidden()
        .border_1()
        .border_color(line)
        .child(header)
        .child(list)
        .into_any_element()
}

fn header_label(
    title: &'static str,
    sort: Sort,
    sortable: bool,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> gpui::Stateful<Div> {
    let active = sortable && shell.sort == sort;
    div()
        .id(title)
        .flex()
        .items_center()
        .gap(px(4.))
        .child(tracked(
            title.to_uppercase(),
            0.66,
            if active {
                theme.zinc_mode(8, 2)
            } else {
                theme.studio.ink_3
            },
            11.,
            16.5,
            FontWeight::SEMIBOLD,
        ))
        .children(active.then(|| icon(icons::ARROW_UP, 11.).text_color(theme.studio.ink_3)))
        .when(sortable, |el| {
            el.cursor_pointer()
                .on_click(cx.listener(move |shell, _, _, cx| shell.select_sort(sort, cx)))
        })
}
