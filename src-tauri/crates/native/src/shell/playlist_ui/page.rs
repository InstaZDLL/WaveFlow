use super::{detail, tile, Overlay, PlaylistId, Shell, ViewId};
use crate::{
    assets::icons,
    library::Library,
    theme::{Theme, ThemeMode},
    ui::{cover, icon, icon_button, pill, tracked, StudioStyled as _},
};
use gpui::{
    div, linear_color_stop, linear_gradient, prelude::*, px, uniform_list, AnyElement, Context,
    Div, FontWeight, MouseButton, Rgba, StyledImage,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub(in crate::shell) fn covers<'a>(library: &'a Library, paths: &[PathBuf]) -> Vec<&'a Path> {
    let mut covers = Vec::new();
    for path in paths {
        if let Some(art) = library
            .track_at(path)
            .and_then(|i| library.tracks[i].cover.as_deref())
        {
            if !covers.contains(&art) {
                covers.push(art);
                if covers.len() == 4 {
                    break;
                }
            }
        }
    }
    covers
}

pub(in crate::shell) fn artwork(covers: &[&Path], size: f32, theme: &Theme) -> Div {
    if covers.len() < 4 {
        return covers.first().map_or_else(
            || tile(size, size * 0.39, theme),
            |path| cover(Some(path), size, 12., theme),
        );
    }
    let radius = px(if size < 60. { 8. } else { 12. });
    let half = px(size / 2.);
    div()
        .size(px(size))
        .flex_shrink_0()
        .overflow_hidden()
        .rounded(radius)
        .flex()
        .flex_col()
        .children(covers.chunks_exact(2).enumerate().map(|(y, row)| {
            div()
                .flex()
                .children(row.iter().enumerate().map(|(x, path)| {
                    gpui::img(*path)
                        .size(half)
                        .object_fit(gpui::ObjectFit::Cover)
                        .when(x == 0 && y == 0, |image| image.rounded_tl(radius))
                        .when(x == 1 && y == 0, |image| image.rounded_tr(radius))
                        .when(x == 0 && y == 1, |image| image.rounded_bl(radius))
                        .when(x == 1 && y == 1, |image| image.rounded_br(radius))
                }))
        }))
}

pub(in crate::shell) fn list_artwork(
    list: &crate::playlists::Playlist,
    library: &Library,
    size: f32,
    theme: &Theme,
) -> Div {
    if let Some(path) = list.look.cover.as_deref() {
        return cover(Some(path), size, if size < 60. { 8. } else { 12. }, theme);
    }
    let generated = covers(library, &list.tracks);
    if generated.is_empty() {
        super::visuals::icon_tile(&list.look, size, size * 0.38)
    } else {
        artwork(&generated, size, theme)
    }
}

pub(in crate::shell) fn collection(
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(
                    pill(
                        "library-import-playlist",
                        "Import playlist",
                        icons::UPLOAD,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, _, cx| shell.import_playlist(cx))),
                )
                .child(
                    pill(
                        "library-new-playlist",
                        "New playlist",
                        icons::PLUS,
                        true,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, window, cx| shell.new_playlist(window, cx))),
                ),
        )
        .children(shell.settings.playlists.is_empty().then(|| {
            super::super::views::empty(
                icons::LIST_MUSIC,
                "No playlists yet",
                "Create a playlist or import an M3U file to get started.",
                theme,
            )
        }))
        .children(shell.settings.playlists.iter().map(|list| {
            let id = list.id;
            let hover = theme.studio.tone_strong;
            div()
                .id(("library-playlist", id))
                .p(px(10.))
                .rounded(px(10.))
                .flex()
                .items_center()
                .gap(px(12.))
                .bg(theme.studio.tone)
                .hover(move |el| el.bg(hover))
                .cursor_pointer()
                .child(list_artwork(list, &shell.library, 42., theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .typeset(14., 20., FontWeight::SEMIBOLD)
                                .child(list.name.clone()),
                        )
                        .child(detail(
                            super::super::views::count(list.tracks.len(), "track"),
                            theme,
                        )),
                )
                .child(icon(icons::CHEVRON_RIGHT, 15.))
                .on_click(cx.listener(move |shell, _, _, cx| shell.go(ViewId::Playlist(id), cx)))
        }))
        .into_any_element()
}

pub(in crate::shell) fn view(
    shell: &Shell,
    id: PlaylistId,
    theme: &Theme,
    width: f32,
    height: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let Some(list) = shell.settings.playlist(id) else {
        return super::super::views::empty(
            icons::LIST_MUSIC,
            "Playlist not found",
            "This playlist is no longer in your library.",
            theme,
        )
        .into_any_element();
    };
    let rows: Arc<Vec<_>> = Arc::new(
        list.tracks
            .iter()
            .map(|path| shell.library.track_at(path))
            .collect(),
    );
    let queue: Arc<Vec<_>> = Arc::new(rows.iter().copied().flatten().collect());
    let minutes = queue
        .iter()
        .map(|&id| shell.library.tracks[id].duration)
        .sum::<u64>()
        / 60_000;
    let missing = rows.len() - queue.len();
    let art = list_artwork(
        list,
        &shell.library,
        if width < 620. { 128. } else { 192. },
        theme,
    );
    let dark = theme.mode() == ThemeMode::Dark;
    let ink = if dark {
        super::super::WHITE
    } else {
        gpui::rgb(0x171717).into()
    };
    let color = list
        .look
        .color
        .map(|color| gpui::rgb(color).into())
        .or_else(|| shell.playlist_ui.accent.map(|(_, color)| color));
    let backdrop = playlist_backdrop(color, dark);
    let has_audio = !queue.is_empty();
    let btn_ink = if dark {
        super::super::WHITE.opacity(0.86)
    } else {
        theme.studio.ink
    };
    let play = pill("playlist-play", "Play", icons::PLAY, true, theme)
        .h(px(40.))
        .px(px(17.))
        .rounded_full()
        .bg(gpui::rgb(0x8e44ff))
        .when(!has_audio, |el| el.opacity(0.52).cursor_default())
        .when(has_audio, |el| {
            el.on_click(cx.listener({
                let queue = queue.clone();
                move |shell, _, _, cx| {
                    shell.player.shuffled = false;
                    shell.play_queue(queue.to_vec(), queue[0], cx);
                }
            }))
        });
    let actions = div()
        .flex()
        .items_center()
        .gap(px(12.))
        .flex_shrink_0()
        .pb(px(4.))
        .child(play)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(3.))
                .p(px(4.))
                .rounded(px(12.))
                .border_1()
                .border_color(ink.opacity(0.15))
                .bg(theme.studio.surface.opacity(0.5))
                .child(
                    icon_button("playlist-shuffle", icons::SHUFFLE, 35., 18., theme)
                        .text_color(btn_ink)
                        .when(!has_audio, |el| el.opacity(0.45).cursor_default())
                        .when(has_audio, |el| {
                            el.on_click(cx.listener({
                                let queue = queue.clone();
                                move |shell, _, _, cx| {
                                    shell.player.shuffled = true;
                                    shell.play_queue(queue.to_vec(), queue[0], cx);
                                }
                            }))
                        }),
                )
                .child(
                    icon_button("playlist-edit", icons::PENCIL, 35., 18., theme)
                        .text_color(btn_ink)
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.edit_playlist(id, window, cx);
                        })),
                )
                .child(
                    icon_button("playlist-export", icons::CLOUD_DOWNLOAD, 35., 18., theme)
                        .text_color(btn_ink)
                        .on_click(
                            cx.listener(move |shell, _, _, cx| shell.export_playlist(id, cx)),
                        ),
                )
                .child(
                    icon_button("playlist-copy-list", icons::SHARE_2, 35., 18., theme)
                        .text_color(btn_ink)
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if let Some(list) = shell.settings.playlist(id) {
                                let mut text = list.name.clone();
                                for index in shell.library.matching_paths(&list.tracks) {
                                    let track = &shell.library.tracks[index];
                                    text.push_str(&format!(
                                        "\n{} — {}",
                                        track.artist_display(),
                                        track.title
                                    ));
                                }
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                                shell.playlist_feedback(
                                    "Playlist track list copied, without file paths.".into(),
                                    cx,
                                );
                            }
                        })),
                )
                .child(
                    icon_button("playlist-delete", icons::TRASH, 35., 18., theme)
                        .text_color(btn_ink)
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.playlist_overlay(Overlay::Delete(id), window, cx)
                        })),
                ),
        );
    let info = div()
        .flex_1()
        .min_w_0()
        .text_color(ink)
        .pb(px(4.))
        .child(tracked(
            if list.smart.is_some() {
                "SMART PLAYLIST"
            } else {
                "PLAYLIST"
            },
            0.95,
            ink.opacity(0.85),
            10.,
            15.,
            FontWeight::BOLD,
        ))
        .child(
            div()
                .pt(px(4.))
                .pb(px(10.))
                .truncate()
                .typeset(
                    if width < 780. { 34. } else { 48. },
                    60.,
                    FontWeight::EXTRA_BOLD,
                )
                .child(list.name.clone()),
        )
        .children(
            list.smart
                .as_ref()
                .map(|rule| detail(rule.summary(), theme).text_color(ink.opacity(0.85))),
        )
        .children((!list.description.is_empty()).then(|| {
            div()
                .truncate()
                .pb(px(8.))
                .text_color(ink.opacity(0.85))
                .typeset(14., 20., FontWeight::NORMAL)
                .child(list.description.clone())
        }))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_color(ink.opacity(0.85))
                .typeset(14., 20., FontWeight::NORMAL)
                .child(icon(icons::EIGHTH_NOTE, 16.))
                .child(super::super::views::count(list.tracks.len(), "track"))
                .child(if minutes < 60 {
                    format!("·  {minutes} min")
                } else {
                    format!("·  {} h {} min", minutes / 60, minutes % 60)
                })
                .children((missing > 0).then(|| format!("·  {missing} unavailable"))),
        );
    let hero = div()
        .flex()
        .items_end()
        .gap(px(24.))
        .px(px(if width < 820. { 4. } else { 32. }))
        .pt(px(44.))
        .pb(px(20.))
        .relative()
        .when(width < 865., |el| el.flex_wrap())
        .child(art)
        .child(info)
        .child(actions);
    div()
        .relative()
        .flex()
        .flex_col()
        .pb(px(40.))
        .child(backdrop)
        .child(hero)
        .child(
            div()
                .relative()
                .flex()
                .justify_end()
                .mt(px(16.))
                .mb(px(32.))
                .children((!list.tracks.is_empty()).then(|| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(12.))
                        .h(px(34.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme.studio.line)
                        .bg(theme.studio.tone_strong)
                        .typeset(14., 20., FontWeight::MEDIUM)
                        .child(icon(icons::ARROW_UP_DOWN, 14.))
                        .child(if list.smart.is_some() {
                            "Automatic order"
                        } else {
                            "Custom order"
                        })
                }))
                .children(list.tracks.is_empty().then(|| {
                    pill(
                        "playlist-browse-library",
                        "Browse library",
                        icons::EIGHTH_NOTE,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, _, cx| {
                        shell.go(ViewId::Library(super::super::LibraryTab::Tracks), cx)
                    }))
                })),
        )
        .child(div().relative().child(if rows.is_empty() {
            super::super::views::empty(
                icons::LIST_MUSIC,
                "This playlist is empty",
                "Open a track’s menu in your library and choose Add to playlist.",
                theme,
            )
            .into_any_element()
        } else {
            table(shell, id, rows, queue, width, height, theme, cx)
        }))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn table(
    shell: &Shell,
    playlist: PlaylistId,
    rows: Arc<Vec<Option<usize>>>,
    queue: Arc<Vec<usize>>,
    width: f32,
    height: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let current = shell.player.current();
    let show_album = width > 760.;
    let gutter = if width >= 1000. { 88. } else { 34. };
    let labels =
        |label: &'static str| tracked(label, 0.8, theme.studio.ink_2, 10., 15., FontWeight::BOLD);
    let header = div()
        .h(px(40.))
        .flex()
        .items_center()
        .gap(px(20.))
        .px(px(20.))
        .border_b_1()
        .border_color(theme.studio.line)
        .child(
            div()
                .w(px(gutter))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .child(labels("#")),
        )
        .child(div().w(px(40.)).flex_shrink_0())
        .child(div().flex_1().min_w_0().child(labels("TITLE")))
        .child(div().flex_1().min_w_0().child(labels("ARTIST")))
        .children(show_album.then(|| div().flex_1().min_w_0().child(labels("ALBUM"))))
        .child(
            div()
                .w(px(62.))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .text_color(theme.studio.ink_2)
                .child(icon(icons::CLOCK, 13.)),
        )
        .child(div().w(px(28.)).flex_shrink_0());
    let theme = theme.clone();
    let count = rows.len();
    let list = uniform_list(
        ("playlist-tracks", playlist),
        count,
        cx.processor(move |shell, range: std::ops::Range<usize>, _, cx| {
            range
                .filter_map(|index| rows.get(index).copied().map(|track| (index, track)))
                .map(|(index, track)| {
                    let Some(playlist_data) = shell.settings.playlist(playlist) else {
                        return div().h(px(56.)).into_any_element();
                    };
                    let Some(path) = playlist_data.tracks.get(index) else {
                        return div().h(px(56.)).into_any_element();
                    };
                    let mutable_slot = playlist_data.smart.is_none().then_some((playlist, index));
                    let metadata = track.and_then(|id| shell.library.tracks.get(id));
                    let playing = track.is_some() && track == current;
                    let ink = if playing {
                        theme.studio.accent_text
                    } else {
                        theme.studio.ink
                    };
                    let hover = theme.studio.tone;
                    let row = div()
                        .id(("playlist-row", index))
                        .group("playlist-row")
                        .h(px(56.))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(20.))
                        .px(px(20.))
                        .relative()
                        .border_b_1()
                        .border_color(theme.studio.line.opacity(0.65))
                        .text_color(ink)
                        .typeset(14., 20., FontWeight::NORMAL)
                        .when(playing, |el| el.bg(theme.studio.accent_soft.opacity(0.28)))
                        .hover(move |el| el.bg(hover))
                        .child(
                            div()
                                .w(px(gutter))
                                .flex_shrink_0()
                                .flex()
                                .justify_end()
                                .text_color(if playing { ink } else { theme.studio.ink_3 })
                                .child(if playing {
                                    icon(icons::BARS, 14.).into_any_element()
                                } else {
                                    div().child((index + 1).to_string()).into_any_element()
                                }),
                        )
                        .child(cover(
                            metadata.and_then(|t| t.cover.as_deref()),
                            40.,
                            6.,
                            &theme,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .overflow_hidden()
                                .when(playing, |el| el.font_weight(FontWeight::SEMIBOLD))
                                .child(div().min_w_0().truncate().child(
                                    metadata.map(|t| t.title.clone()).unwrap_or_else(|| {
                                        path.file_stem()
                                            .unwrap_or_default()
                                            .to_string_lossy()
                                            .into_owned()
                                    }),
                                ))
                                .children(
                                    metadata
                                        .and_then(super::super::player_bar::quality_name)
                                        .map(|label| {
                                            super::super::player_bar::quality_badge(label, &theme)
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.studio.ink_3)
                                .child(metadata.map_or_else(
                                    || "Not in library".into(),
                                    crate::library::Track::artist_display,
                                )),
                        )
                        .children(show_album.then(|| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.studio.ink_3)
                                .child(metadata.map_or_else(String::new, |t| t.album.clone()))
                        }))
                        .child(
                            div()
                                .w(px(62.))
                                .flex_shrink_0()
                                .text_right()
                                .text_color(theme.studio.ink_3)
                                .child(metadata.map_or_else(
                                    || "—".into(),
                                    |t| super::super::Player::clock(t.duration),
                                )),
                        )
                        .child(div().w(px(28.)).flex_shrink_0().children(track.map(|id| {
                            icon_button(("playlist-like", index), icons::HEART, 27., 14., &theme)
                                .text_color(if shell.liked(id) {
                                    gpui::rgb(0xf6339a).into()
                                } else {
                                    theme.studio.ink_3
                                })
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    cx.stop_propagation();
                                    shell.toggle_like(id, cx);
                                }))
                        })))
                        .when(playlist_data.smart.is_none(), |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .left(px(12.))
                                    .flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .p(px(1.))
                                    .rounded(px(6.))
                                    .bg(theme.studio.surface)
                                    .opacity(0.)
                                    .group_hover("playlist-row", |el| el.opacity(1.))
                                    .when(width < 1000., |el| el.left(px(5.)))
                                    .children((index > 0).then(|| {
                                        icon_button(
                                            ("playlist-up", index),
                                            icons::CHEVRON_UP,
                                            22.,
                                            14.,
                                            &theme,
                                        )
                                        .on_click(
                                            cx.listener(move |shell, _, _, cx| {
                                                cx.stop_propagation();
                                                shell.move_playlist_track(playlist, index, -1, cx);
                                            }),
                                        )
                                    }))
                                    .children((index + 1 < count).then(|| {
                                        icon_button(
                                            ("playlist-down", index),
                                            icons::CHEVRON_DOWN,
                                            22.,
                                            14.,
                                            &theme,
                                        )
                                        .on_click(
                                            cx.listener(move |shell, _, _, cx| {
                                                cx.stop_propagation();
                                                shell.move_playlist_track(playlist, index, 1, cx);
                                            }),
                                        )
                                    }))
                                    .child(
                                        icon_button(
                                            ("playlist-remove", index),
                                            icons::X,
                                            22.,
                                            13.,
                                            &theme,
                                        )
                                        .on_click(
                                            cx.listener(move |shell, _, _, cx| {
                                                cx.stop_propagation();
                                                shell.remove_playlist_track(playlist, index, cx);
                                            }),
                                        ),
                                    ),
                            )
                        });
                    if let Some(id) = track {
                        let queue = queue.clone();
                        row.cursor_pointer()
                            .on_click(cx.listener(move |shell, event: &gpui::ClickEvent, _, cx| {
                                if shell.settings.single_click_play || event.click_count() >= 2 {
                                    shell.play_queue(queue.to_vec(), id, cx);
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(
                                    move |shell, event: &gpui::MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        shell.track_menu(
                                            event.position,
                                            id,
                                            mutable_slot,
                                            window,
                                            cx,
                                        );
                                    },
                                ),
                            )
                            .into_any_element()
                    } else {
                        row.into_any_element()
                    }
                })
                .collect::<Vec<_>>()
        }),
    )
    .w_full()
    .h(px((56. * count as f32).min((height - 340.).max(224.))));
    div()
        .flex()
        .flex_col()
        .child(header)
        .child(list)
        .into_any_element()
}

pub(in crate::shell) fn vibrant(covers: &[PathBuf]) -> Option<Rgba> {
    let mut bins = [(0., [0.; 3]); 8];
    for cover in covers.iter().take(if covers.len() >= 4 { 4 } else { 1 }) {
        let Ok(image) = image::open(cover) else {
            continue;
        };
        let sample = image.thumbnail(32, 32).into_rgba8();
        for pixel in sample.pixels() {
            let [r, g, b, a] = pixel.0;
            let max = f32::from(r.max(g).max(b));
            let chroma = max - f32::from(r.min(g).min(b));
            if a < 128 || chroma < 40. || max < 64. {
                continue;
            }
            let [r, g, b] = [r, g, b].map(f32::from);
            let sector = if max == r {
                (g - b) / chroma
            } else if max == g {
                (b - r) / chroma + 2.
            } else {
                (r - g) / chroma + 4.
            };
            let hue = (sector * 60. + 22.5).rem_euclid(360.);
            let (score, total) = &mut bins[(hue / 45.) as usize];
            let weight = chroma * max / 255.;
            *score += weight;
            for (sum, value) in total.iter_mut().zip([r, g, b]) {
                *sum += value * weight;
            }
        }
    }
    let (score, accum) = bins.into_iter().max_by(|a, b| f32::total_cmp(&a.0, &b.0))?;
    (score > 0.).then(|| {
        let [r, g, b] = accum.map(|value| value / (score * 255.));
        Rgba { r, g, b, a: 1. }
    })
}

pub(in crate::shell) fn playlist_backdrop(color: Option<Rgba>, dark: bool) -> Div {
    let (top, deep) = gradient_colors(color, dark);
    let header_depth = 370.;
    let fade = 300.;
    let a = Rgba::from(top);
    let b = Rgba::from(deep);
    let middle = Rgba {
        r: (a.r + b.r) / 2.,
        g: (a.g + b.g) / 2.,
        b: (a.b + b.b) / 2.,
        a: 1.,
    }
    .into();
    let cuts = [1., 0.72, 0.4, 0.14, 0.];
    let segment = |y, height, from: gpui::Hsla, to: gpui::Hsla| {
        div()
            .absolute()
            .top(px(y))
            .left_0()
            .right_0()
            .h(px(height))
            .bg(linear_gradient(
                180.,
                linear_color_stop(from, 0.),
                linear_color_stop(to, 1.),
            ))
    };
    div()
        .absolute()
        .top(px(-32.))
        .left(px(-32.))
        .right(px(-32.))
        .h(px(header_depth + fade))
        .child(segment(0., header_depth / 2., top, middle))
        .child(segment(header_depth / 2., header_depth / 2., middle, deep))
        .children(cuts.windows(2).enumerate().map(|(i, cut)| {
            segment(
                header_depth + i as f32 * fade / 4.,
                fade / 4.,
                deep.opacity(cut[0]),
                deep.opacity(cut[1]),
            )
        }))
}

fn gradient_colors(color: Option<Rgba>, dark: bool) -> (gpui::Hsla, gpui::Hsla) {
    let color = gpui::Hsla::from(color.unwrap_or_else(|| gpui::rgb(0x8e44ff).into()));
    let saturation = color.s.clamp(0.35, 0.8);
    let tint = |l| gpui::Hsla {
        h: color.h,
        s: saturation,
        l,
        a: 1.,
    };
    if dark {
        let mut l = color.l.clamp(0.55, 0.72);
        // Limit the luminance at the first label so the coloured header
        // doesn't wash white text out on cyan or yellow artwork.
        for _ in 0..36 {
            let mix = Rgba::from(tint(l * 0.6 + (l - 0.28).max(0.08) * 0.4));
            let luminance = |r: f32, g: f32, b: f32| {
                let channels = [r, g, b].map(|c| {
                    if c <= 0.04045 {
                        c / 12.92
                    } else {
                        ((c + 0.055) / 1.055).powf(2.4)
                    }
                });
                channels[0] * 0.2126 + channels[1] * 0.7152 + channels[2] * 0.0722
            };
            let ground = luminance(mix.r, mix.g, mix.b);
            let ink = luminance(
                0.85 + 0.15 * mix.r,
                0.85 + 0.15 * mix.g,
                0.85 + 0.15 * mix.b,
            );
            if (ink + 0.05) / (ground + 0.05) >= 3. {
                break;
            }
            l -= 0.01;
        }
        (tint(l), tint((l - 0.28).max(0.08)))
    } else {
        (tint(0.76), tint(0.94))
    }
}
