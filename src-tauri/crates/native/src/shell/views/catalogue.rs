use gpui::{div, prelude::*, px, uniform_list, AnyElement, Context, FontWeight};
use std::sync::Arc;

use super::super::{LibraryTab, Menu, Shell, Sort, ViewId};
use super::{count, empty, heading, tile, tracks};
use crate::{
    assets::icons,
    theme::Theme,
    ui::{artwork, cover, icon, icon_button, pill, StudioStyled as _},
};

const TABS: [LibraryTab; 9] = [
    LibraryTab::Tracks,
    LibraryTab::Albums,
    LibraryTab::Artists,
    LibraryTab::Genres,
    LibraryTab::Years,
    LibraryTab::Playlists,
    LibraryTab::Folders,
    LibraryTab::Inventory,
    LibraryTab::Quality,
];

pub fn render(
    shell: &Shell,
    tab: LibraryTab,
    theme: &Theme,
    width: f32,
    height: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let lib = &shell.library;
    let count = match tab {
        LibraryTab::Tracks | LibraryTab::Quality => count(lib.tracks.len(), "track"),
        LibraryTab::Albums => count(lib.albums.len(), "album"),
        LibraryTab::Artists => count(lib.artists.len(), "artist"),
        LibraryTab::Genres => count(lib.genres.len(), "genre"),
        LibraryTab::Years => count(lib.years.len(), "year"),
        LibraryTab::Folders => count(shell.settings.folders.len(), "folder"),
        LibraryTab::Playlists => count(shell.settings.playlists.len(), "playlist"),
        LibraryTab::Inventory => count(lib.rejected, "skipped file"),
    };
    let show_sort = matches!(
        tab,
        LibraryTab::Albums | LibraryTab::Tracks | LibraryTab::Artists
    );
    let narrow = width < 950.;
    let tab_height = if narrow { 59. } else { 39. };
    let tool = |id, glyph, compact| {
        icon_button(id, glyph, 30., 18., theme)
            .when(
                tab == LibraryTab::Tracks && shell.compact == compact,
                |el| el.bg(theme.studio.tone_strong).text_color(theme.studio.ink),
            )
            .when(tab != LibraryTab::Tracks, |el| el.opacity(0.4))
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.compact = compact;
                if !shell.is_open(&ViewId::Library(LibraryTab::Tracks)) {
                    shell.go(ViewId::Library(LibraryTab::Tracks), cx);
                }
                cx.notify();
            }))
    };
    let mut root = div()
        .w_full()
        .flex()
        .flex_col()
        .relative()
        .child(
            div()
                .flex()
                .justify_between()
                .items_start()
                .mb(px(24.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(20.))
                        .child(tile(icons::EIGHTH_NOTE, 80., 16., 40., theme))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(heading("My music", theme))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .text_color(theme.zinc(5))
                                        .typeset(14., 20., FontWeight::NORMAL)
                                        .child(icon(tab.icon(), 16.))
                                        .child(count),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            pill("add-folder", "Add a folder", icons::FOLDER, true, theme)
                                .h(px(36.))
                                .px(px(16.))
                                .rounded(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .on_click(cx.listener(|shell, _, _, cx| shell.choose_folder(cx))),
                        )
                        .child(
                            div()
                                .p(px(4.))
                                .flex()
                                .gap(px(4.))
                                .bg(theme.studio.tone)
                                .rounded(px(12.))
                                .border_1()
                                .border_color(theme.studio.line)
                                .child(
                                    icon_button("rescan", icons::REFRESH_CCW, 34., 18., theme)
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.load_library(None, cx)
                                        })),
                                )
                                .child(
                                    icon_button("deep-rescan", icons::FILE_SEARCH, 34., 18., theme)
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.load_library(None, cx)
                                        })),
                                ),
                        ),
                ),
        )
        .child(
            div()
                .h(px(tab_height))
                .flex()
                .justify_between()
                .border_b_1()
                .border_color(theme.studio.line)
                .child(
                    div()
                        .id("library-tabs")
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_x_scroll()
                        .gap(px(if width < 720. { 16. } else { 23. }))
                        .children(TABS.into_iter().map(|target| {
                            let active = tab == target;
                            div()
                                .id(target.label())
                                .h(px(tab_height - 1.))
                                .flex()
                                .items_start()
                                .gap(px(8.))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_color(if active {
                                    theme.studio.accent_text
                                } else {
                                    theme.zinc(5)
                                })
                                .border_b_2()
                                .border_color(if active {
                                    theme.accent_mode(6, 5)
                                } else {
                                    gpui::Rgba::default()
                                })
                                .typeset(14., 20., FontWeight::MEDIUM)
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.go(ViewId::Library(target), cx)
                                }))
                                .child(icon(target.icon(), 18.).mt(px(1.)))
                                .child(
                                    div()
                                        .when(narrow && target == LibraryTab::Inventory, |el| {
                                            el.w(px(63.)).text_center()
                                        })
                                        .child(target.label()),
                                )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .pl(px(4.))
                        .gap(px(4.))
                        .child(tool("list-view", icons::LAYOUT_LIST, false))
                        .child(tool("compact-view", icons::TEXT_ALIGN_JUSTIFY, true)),
                ),
        );
    if show_sort {
        let title = if tab == LibraryTab::Artists {
            "Name"
        } else {
            match shell.sort {
                Sort::Title => "Title",
                Sort::Artist => "Artist",
                Sort::Album => "Album",
                Sort::Length => "Length",
            }
        };
        root = root.child(
            div().flex().justify_end().pt(px(8.)).pb(px(24.)).child(
                pill("sort-picker", title, icons::ARROW_UP_DOWN, false, theme)
                    .on_click(cx.listener(|shell, _, _, cx| shell.toggle_menu(Menu::Sort, cx)))
                    .child(icon(
                        if shell.descending {
                            icons::CHEVRON_DOWN
                        } else {
                            icons::ARROW_UP
                        },
                        12.,
                    )),
            ),
        );
    } else {
        root = root.child(div().h(px(24.)));
    }
    let grid_height = height - 170. - tab_height;
    let content = match tab {
        LibraryTab::Albums => gallery(shell, false, width, grid_height, theme, cx),
        LibraryTab::Artists => gallery(shell, true, width, grid_height, theme, cx),
        LibraryTab::Tracks => tracks::table(
            shell,
            Arc::new(shell.ordered((0..lib.tracks.len()).collect())),
            tracks::Layout::Library,
            narrow,
            grid_height,
            theme,
            cx,
        ),
        LibraryTab::Genres => groups(shell, false, width, theme, cx),
        LibraryTab::Years => groups(shell, true, width, theme, cx),
        LibraryTab::Folders => folders(shell, width, theme, cx),
        LibraryTab::Quality => tracks::table(
            shell,
            Arc::new(
                shell.ordered(
                    lib.tracks
                        .iter()
                        .enumerate()
                        .filter_map(|(id, track)| track.lossless().then_some(id))
                        .collect(),
                ),
            ),
            tracks::Layout::Library,
            narrow,
            height - 128. - tab_height,
            theme,
            cx,
        ),
        LibraryTab::Playlists => super::super::playlist_ui::collection(shell, theme, cx),
        LibraryTab::Inventory => empty(
            icons::TRIANGLE_EXCLAMATION_POINT,
            "Library scan",
            "Unreadable or unsupported audio files are skipped.",
            theme,
        )
        .mt(px(48.))
        .into_any_element(),
    };
    root.child(content)
        .children((shell.menu == Some(Menu::Sort)).then(|| {
            div()
                .absolute()
                .right_0()
                .top(px(144. + tab_height))
                .w(px(164.))
                .p(px(5.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.studio.line_strong)
                .bg(theme.studio.surface)
                .typeset(14., 20., FontWeight::MEDIUM)
                .children(
                    [
                        (Sort::Title, "Title"),
                        (Sort::Artist, "Artist"),
                        (Sort::Album, "Album"),
                        (Sort::Length, "Length"),
                    ]
                    .into_iter()
                    .map(|(sort, label)| {
                        super::super::topbar::menu_row(label, label, theme).on_click(
                            cx.listener(move |shell, _, _, cx| shell.select_sort(sort, cx)),
                        )
                    }),
                )
        }))
        .into_any_element()
}

fn gallery(
    shell: &Shell,
    artists: bool,
    width: f32,
    available: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let count = if artists {
        shell.library.artists.len()
    } else {
        shell.library.albums.len()
    };
    if count == 0 {
        return empty(
            if artists {
                icons::MIC_VOCAL
            } else {
                icons::DISC
            },
            "Your library is empty",
            "Add a folder to get started.",
            theme,
        )
        .mt(px(48.))
        .into_any_element();
    }
    let columns = ((width + 20.) / 196.).floor().max(1.) as usize;
    let size = (width - (columns - 1) as f32 * 20.) / columns as f32;
    let row_height = if artists {
        size + 68.
    } else if shell.player.panel == Some(super::super::Panel::Queue) {
        (size + 84.5).max(302.)
    } else {
        size + 90.
    };
    let rows = count.div_ceil(columns);
    let revision = shell.view_revision;
    let mut album_order: Vec<_> = (0..shell.library.albums.len()).collect();
    let mut artist_order = shell.library.artists.keys().cloned().collect::<Vec<_>>();
    if shell.sort != Sort::Title {
        album_order.sort_by_key(|&id| {
            let album = &shell.library.albums[id];
            let t = &shell.library.tracks[album.first];
            match shell.sort {
                Sort::Length => (
                    album
                        .tracks
                        .iter()
                        .map(|&id| shell.library.tracks[id].duration)
                        .sum::<u64>(),
                    String::new(),
                ),
                Sort::Artist => (0, t.album_artist.to_lowercase()),
                _ => (0, t.album.to_lowercase()),
            }
        });
    }
    if shell.descending {
        album_order.reverse();
        artist_order.reverse();
    }
    uniform_list(
        ("cover-grid", revision),
        rows,
        cx.processor({
            let theme = theme.clone();
            move |shell, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|row| {
                        div()
                            .w_full()
                            .h(px(row_height))
                            .flex()
                            .items_start()
                            .gap(px(20.))
                            .children((row * columns..((row + 1) * columns).min(count)).map(
                                |index| {
                                    if artists {
                                        let artist = &artist_order[index];
                                        let ids = &shell.library.artists[artist];
                                        let album_count = shell.library.discography(ids).len();
                                        let subtitle = format!(
                                            "{} · {}",
                                            super::count(ids.len(), "track"),
                                            super::count(album_count, "album")
                                        );
                                        gallery_card(
                                            index,
                                            size,
                                            artist,
                                            subtitle,
                                            None,
                                            super::super::artist_links::avatar(
                                                shell,
                                                artist,
                                                size,
                                                size * 0.36,
                                                &theme,
                                            ),
                                            ViewId::Artist(artist.clone()),
                                            true,
                                            &theme,
                                            cx,
                                        )
                                    } else {
                                        let index = album_order[index];
                                        let album = &shell.library.albums[index];
                                        let track = &shell.library.tracks[album.first];
                                        let extra = format!(
                                            "{}{}",
                                            super::count(album.tracks.len(), "track"),
                                            track
                                                .year
                                                .map(|y| format!(" · {y}"))
                                                .unwrap_or_default()
                                        );
                                        gallery_card(
                                            index,
                                            size,
                                            &track.album,
                                            crate::library::credit_display(&track.album_artist),
                                            Some(extra),
                                            cover(track.cover.as_deref(), size, 16., &theme),
                                            ViewId::Album(index),
                                            false,
                                            &theme,
                                            cx,
                                        )
                                    }
                                },
                            ))
                    })
                    .collect::<Vec<_>>()
            }
        }),
    )
    .h(px(
        (rows as f32 * row_height).min(available.max(row_height.min(124.)))
    ))
    .w_full()
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn gallery_card(
    index: usize,
    size: f32,
    title: &str,
    subtitle: String,
    extra: Option<String>,
    art: gpui::Div,
    target: ViewId,
    centered: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    div()
        .id(("gallery-card", index))
        .w(px(size))
        .flex_shrink_0()
        .min_w_0()
        .flex()
        .flex_col()
        .cursor_pointer()
        .on_click(cx.listener(move |shell, _, _, cx| shell.go(target.clone(), cx)))
        .child(art)
        .child(
            div()
                .px(px(4.))
                .mt(px(if centered { 12. } else { 8. }))
                .when(centered, |el| el.text_center())
                .child(
                    div()
                        .truncate()
                        .text_color(theme.zinc_mode(8, 2))
                        .typeset(14., 20., FontWeight::SEMIBOLD)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .truncate()
                        .text_color(theme.zinc(5))
                        .typeset(12., 16., FontWeight::NORMAL)
                        .child(subtitle),
                )
                .children(extra.map(|extra| {
                    div()
                        .mt(px(4.))
                        .truncate()
                        .typeset(11., 16.5, FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(extra)
                })),
        )
        .into_any_element()
}

fn groups(
    shell: &Shell,
    years: bool,
    width: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let cols = ((width + 16.) / 196.).floor().max(1.) as usize;
    let size = (width - (cols - 1) as f32 * 16.) / cols as f32;
    let mut body = div().flex().flex_col().gap(px(32.));
    let mut cards: Vec<(String, ViewId, &Vec<usize>)> = Vec::new();
    if years {
        let mut decade = None;
        for (&year, ids) in shell.library.years.iter().rev() {
            let next = year / 10 * 10;
            if decade != Some(next) {
                if !cards.is_empty() {
                    body = body.child(group_section(
                        std::mem::take(&mut cards),
                        cols,
                        size,
                        decade,
                        shell,
                        theme,
                        cx,
                    ));
                }
                decade = Some(next);
            }
            cards.push((year.to_string(), ViewId::Year(year), ids));
        }
        body = body.child(group_section(cards, cols, size, decade, shell, theme, cx));
    } else {
        for (name, ids) in &shell.library.genres {
            cards.push((name.clone(), ViewId::Genre(name.clone()), ids));
        }
        body = body.child(group_section(cards, cols, size, None, shell, theme, cx));
    }
    body.into_any_element()
}

fn group_section(
    cards: Vec<(String, ViewId, &Vec<usize>)>,
    cols: usize,
    size: f32,
    decade: Option<u32>,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(if decade.is_some() { 12. } else { 16. }))
        .children(decade.map(|decade| {
            div()
                .typeset(14., 20., FontWeight::BOLD)
                .text_color(theme.studio.ink_2)
                .child(format!("{decade}s"))
        }))
        .children(cards.chunks(cols).map(|entries| {
            div()
                .flex()
                .gap(px(16.))
                .children(entries.iter().map(|(label, target, ids)| {
                    let target = target.clone();
                    let is_year = matches!(target, ViewId::Year(_));
                    let cover_path = if is_year {
                        shell.library.tracks[ids[0]].cover.as_deref()
                    } else {
                        None
                    };
                    let tone = theme.studio.tone_strong;
                    div()
                        .id(gpui::SharedString::from(label.clone()))
                        .w(px(size))
                        .h(px(82.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .px(px(16.))
                        .gap(px(12.))
                        .rounded(px(16.))
                        .border_1()
                        .border_color(theme.studio.line)
                        .bg(catalogue_card(theme))
                        .cursor_pointer()
                        .hover(move |s| s.bg(tone))
                        .on_click(cx.listener(move |shell, _, _, cx| shell.go(target.clone(), cx)))
                        .child(
                            artwork(
                                cover_path,
                                48.,
                                12.,
                                if is_year {
                                    icons::CALENDAR_DAYS
                                } else {
                                    icons::TAGS
                                },
                                theme,
                            )
                            .bg(theme.studio.ink.opacity(0.085)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .truncate()
                                        .typeset(14., 20., FontWeight::SEMIBOLD)
                                        .text_color(theme.zinc_mode(8, 2))
                                        .child(label.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .typeset(12., 16., FontWeight::NORMAL)
                                        .text_color(theme.zinc(5))
                                        .child(super::count(ids.len(), "track")),
                                ),
                        )
                }))
        }))
}

fn folders(shell: &Shell, width: f32, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    if shell.settings.folders.is_empty() {
        return empty(
            icons::FOLDER,
            "No folders",
            "Add a music folder to browse it here.",
            theme,
        )
        .mt(px(48.))
        .into_any_element();
    }
    let cols = ((width + 16.) / 300.).floor().max(1.) as usize;
    let size = (width - (cols - 1) as f32 * 16.) / cols as f32;
    div()
        .flex()
        .flex_col()
        .gap(px(16.))
        .children(shell.settings.folders.chunks(cols).map(|paths| {
            div().flex().gap(px(16.)).children(paths.iter().map(|path| {
                let count = shell
                    .library
                    .tracks
                    .iter()
                    .filter(|track| track.path.starts_with(path))
                    .count();
                let folder = path.clone();
                let key = gpui::SharedString::from(path.to_string_lossy().into_owned());
                let label = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                div()
                    .id(key)
                    .w(px(size))
                    .h(px(154.5))
                    .p(px(16.))
                    .bg(catalogue_card(theme))
                    .border_1()
                    .border_color(theme.studio.line)
                    .rounded(px(16.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.go(ViewId::Folder(folder.clone()), cx)
                    }))
                    .child(tile(icons::FOLDER, 44., 12., 22., theme))
                    .child(
                        div()
                            .mt(px(12.))
                            .truncate()
                            .typeset(14., 20., FontWeight::SEMIBOLD)
                            .text_color(theme.studio.ink)
                            .child(label),
                    )
                    .child(
                        div()
                            .truncate()
                            .typeset(11., 16.5, FontWeight::NORMAL)
                            .text_color(theme.zinc(5))
                            .child(path.to_string_lossy().into_owned()),
                    )
                    .child(
                        div()
                            .mt(px(10.))
                            .typeset(12., 16., FontWeight::NORMAL)
                            .text_color(theme.zinc(5))
                            .child(super::count(count, "track")),
                    )
            }))
        }))
        .into_any_element()
}

fn catalogue_card(theme: &Theme) -> gpui::Rgba {
    match theme.preset.id {
        "default-dark" => gpui::rgb(0x1d_1d1f),
        _ => theme
            .studio
            .canvas
            .blend(theme.zinc_mode(1, 8).opacity(0.4)),
    }
}
