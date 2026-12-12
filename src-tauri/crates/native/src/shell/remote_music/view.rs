use std::{path::Path, sync::Arc};

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, MouseButton, SharedString};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    assets::icons,
    online::server::catalogue::{Album, Artist, Records, Route, Song, Tab},
    online::server::{catalogue::Playlist, music_actions::Kind},
    theme::Theme,
    ui::{artwork, icon, icon_button, pill, tracked, StudioStyled as _},
};

use super::{
    actions::{self, Entry, Overlay},
    Shell, ViewId,
};
use crate::shell::{artist_links, views, Player};

pub(in crate::shell) fn page(
    shell: &Shell,
    route: &Route,
    width: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let state = &shell.server_music;
    let client = shell.server_client();
    let Some(client) = client else {
        return views::empty(
            icons::DATABASE,
            "Server library",
            "Sign in from Settings → Connections.",
            theme,
        )
        .into_any_element();
    };
    let mut body = div()
        .relative()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(24.));
    if matches!(route, Route::Browse(_) | Route::Search(_)) {
        body = body
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(24.))
                    .child(artwork(None, 96., 16., icons::DATABASE, theme))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(kicker("WAVEFLOW SERVER", theme))
                            .child(
                                div()
                                    .typeset(36., 44., FontWeight::BOLD)
                                    .text_color(theme.studio.ink)
                                    .child("Server library"),
                            )
                            .child(label(client.base().to_owned(), theme)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(tab_bar(route, theme, cx))
                    .child(div().flex_1())
                    .child(library_filter(shell, theme, cx))
                    .child(search(shell, theme, cx)),
            );
    }
    if *route == Route::Browse(Tab::Playlists) {
        body = body.child(
            div().flex().justify_end().child(
                pill(
                    "server-new-playlist",
                    "New playlist",
                    icons::PLUS,
                    true,
                    theme,
                )
                .on_click(cx.listener(|shell, _, window, cx| {
                    shell.edit_server_playlist(None, None, window, cx)
                })),
            ),
        );
    }
    body = body.child(
        icon_button("server-library-refresh", icons::REFRESH_CW, 30., 16., theme)
            .aria_label("Refresh from server")
            .absolute()
            .right_0()
            .top_0()
            .on_click(cx.listener({
                let route = route.clone();
                move |shell, _, _, cx| {
                    shell.retry_music_changes(cx);
                    shell.load_server_music(route.clone(), false, cx);
                }
            })),
    );
    body = body.children(actions::sync_status(shell, state.from_cache, theme, cx));
    if let Some(error) = &state.error {
        let route = route.clone();
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(label(error.clone(), theme))
                .child(
                    pill("remote-retry", "Try again", icons::REFRESH_CW, false, theme).on_click(
                        cx.listener(move |shell, _, _, cx| {
                            shell.load_server_music(route.clone(), false, cx)
                        }),
                    ),
                ),
        );
    }
    if let Some((_, records)) = &state.loaded {
        body = body.child(show_records(records, shell, width, theme, cx));
    }
    if state.loading {
        body = body.child(label("Loading server library…", theme));
    } else if state.has_more {
        let route = route.clone();
        body = body.child(
            div().flex().justify_center().child(
                pill(
                    "remote-more",
                    "Load more",
                    icons::CHEVRON_DOWN,
                    false,
                    theme,
                )
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.load_server_music(route.clone(), true, cx)
                })),
            ),
        );
    }
    body.into_any_element()
}

fn tab_bar(route: &Route, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .children(Tab::ALL.map(|tab| {
            let selected = *route == Route::Browse(tab);
            pill(
                ("remote-tab", tab as usize),
                tab.label(),
                tab_icon(tab),
                selected,
                theme,
            )
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.go(ViewId::ServerMusic(Route::Browse(tab)), cx)
            }))
        }))
}

fn tab_icon(tab: Tab) -> &'static str {
    match tab {
        Tab::Albums => icons::DISC,
        Tab::Artists => icons::MIC_VOCAL,
        Tab::Tracks => icons::EIGHTH_NOTE,
        Tab::Playlists => icons::LIST_MUSIC,
    }
}

fn library_filter(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let state = &shell.server_music;
    let Some(libraries) = &state.libraries else {
        return div();
    };
    if libraries.is_empty() {
        return div();
    }
    let title = libraries
        .iter()
        .find(|library| Some(&library.id) == state.library.as_ref())
        .map_or_else(
            || "All libraries".to_owned(),
            |library| library.name.clone(),
        );
    let options = std::iter::once((None, "All libraries".to_owned())).chain(
        libraries
            .iter()
            .map(|library| (Some(library.id.clone()), library.name.clone())),
    );
    div()
        .relative()
        .child(
            pill(
                "remote-libraries",
                title,
                icons::CHEVRON_DOWN,
                state.filters_open,
                theme,
            )
            .on_click(cx.listener(|shell, _, _, cx| {
                shell.server_music.filters_open = !shell.server_music.filters_open;
                cx.notify();
            })),
        )
        .children(state.filters_open.then(|| {
            gpui::deferred(
                div()
                    .id("remote-library-options")
                    .absolute()
                    .right_0()
                    .top(px(38.))
                    .w(px(200.))
                    .p(px(5.))
                    .occlude()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme.studio.line_strong)
                    .bg(theme.studio.surface)
                    .children(options.enumerate().map(|(i, (id, name))| {
                        div()
                            .id(("remote-library", i))
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|el| el.bg(theme.studio.tone))
                            .when(id == state.library, |el| {
                                el.text_color(theme.studio.accent_text)
                            })
                            .child(label(name, theme))
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                shell.server_music.library = id.clone();
                                shell.view_changed(cx);
                            }))
                    })),
            )
            .with_priority(3)
        }))
}

fn search(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let state = &shell.server_music;
    div()
        .flex()
        .min_w(px(170.))
        .max_w(px(288.))
        .items_center()
        .gap(px(4.))
        .child(
            div()
                .id("remote-search")
                .track_focus(&state.focus)
                .flex_1()
                .min_w_0()
                .h(px(34.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(7.))
                .cursor_text()
                .rounded(px(8.))
                .border_1()
                .border_color(theme.studio.line_strong)
                .bg(theme.studio.field)
                .child(icon(icons::SEARCH, 14.))
                .child(
                    label(
                        if state.query.is_empty() {
                            "Search the server".to_owned()
                        } else {
                            state.query.clone()
                        },
                        theme,
                    )
                    .truncate(),
                )
                .on_click(
                    cx.listener(|shell, _, window, cx| shell.server_music.focus.focus(window, cx)),
                )
                .on_key_down(
                    cx.listener(|shell, event: &gpui::KeyDownEvent, window, cx| {
                        cx.stop_propagation();
                        let key = &event.keystroke;
                        let command = key.modifiers.control || key.modifiers.platform;
                        let input = &mut shell.server_music.query;
                        match key.key.as_str() {
                            "enter" => {
                                shell.focus.focus(window, cx);
                                let query = shell.server_music.query.trim().to_owned();
                                if query.is_empty() {
                                    shell.go(super::initial(), cx);
                                } else {
                                    shell.go(ViewId::ServerMusic(Route::Search(query)), cx);
                                }
                                return;
                            }
                            "escape" => shell.focus.focus(window, cx),
                            "a" if command => input.clear(),
                            "v" if command => {
                                if let Some(text) =
                                    cx.read_from_clipboard().and_then(|item| item.text())
                                {
                                    input.extend(
                                        text.chars()
                                            .filter(|ch| !ch.is_control())
                                            .take(512usize.saturating_sub(input.len())),
                                    );
                                }
                            }
                            "backspace" => {
                                if let Some((index, _)) = input.grapheme_indices(true).next_back() {
                                    input.truncate(index);
                                }
                            }
                            _ if !command && input.len() < 512 => {
                                if let Some(text) = &key.key_char {
                                    input.extend(text.chars().filter(|ch| !ch.is_control()));
                                }
                            }
                            _ => (),
                        }
                        cx.notify();
                    }),
                ),
        )
}

fn show_records(
    records: &Records,
    shell: &Shell,
    width: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    match records {
        Records::Albums(items) => albums(items, shell, width, theme, cx).into_any_element(),
        Records::Artists(items) => artists(items, shell, width, theme, cx).into_any_element(),
        Records::Tracks(items) => song_table(items, TableLayout::Catalogue, None, shell, theme, cx),
        Records::Playlists(items) => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(
                items
                    .is_empty()
                    .then(|| label("No playlists on this server.", theme)),
            )
            .children(items.iter().enumerate().map(|(i, item)| {
                tile(
                    ("remote-playlist", i),
                    &item.name,
                    views::count(item.song_count, "track"),
                    None,
                    TileStyle::Playlist,
                    Route::Playlist(item.id.clone()),
                    60.,
                    theme,
                    cx,
                )
            }))
            .into_any_element(),
        Records::Search(results) => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(24.))
            .children(
                (results.albums.is_empty()
                    && results.artists.is_empty()
                    && results.songs.is_empty())
                .then(|| label("No matching results on this server.", theme)),
            )
            .children((!results.albums.is_empty()).then(|| {
                div().child(section("Albums", theme)).child(albums(
                    &results.albums,
                    shell,
                    width,
                    theme,
                    cx,
                ))
            }))
            .children((!results.artists.is_empty()).then(|| {
                div().child(section("Artists", theme)).child(artists(
                    &results.artists,
                    shell,
                    width,
                    theme,
                    cx,
                ))
            }))
            .children((!results.songs.is_empty()).then(|| {
                div().child(section("Tracks", theme)).child(song_table(
                    &results.songs,
                    TableLayout::Catalogue,
                    None,
                    shell,
                    theme,
                    cx,
                ))
            }))
            .into_any_element(),
        Records::Album(album) => {
            let route = album.artist_id.clone().map(Route::Artist);
            detail(
                "ALBUM",
                &album.title,
                album.artist.as_deref(),
                route,
                album.year.map_or_else(
                    || views::count(album.songs.len(), "track"),
                    |year| format!("{year} · {}", views::count(album.songs.len(), "track")),
                ),
                shell.server_music.cover(album.artwork_hash.as_deref()),
                icons::DISC,
                &album.songs,
                Some(
                    actions::entity_actions(shell, Kind::Album, &album.id, theme, cx)
                        .into_any_element(),
                ),
                shell,
                theme,
                cx,
            )
        }
        Records::Artist(artist) => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(hero(
                "ARTIST",
                &artist.name,
                None,
                None,
                views::count(artist.album_count.unwrap_or(artist.albums.len()), "album"),
                shell.server_music.cover(artist.artwork_hash.as_deref()),
                icons::MIC_VOCAL,
                Some(
                    actions::entity_actions(shell, Kind::Artist, &artist.id, theme, cx)
                        .into_any_element(),
                ),
                theme,
                cx,
            ))
            .child(section("Discography", theme))
            .child(albums(&artist.albums, shell, width, theme, cx))
            .into_any_element(),
        Records::Playlist(list) => playlist_view(shell, list, theme, cx),
    }
}

fn albums(
    items: &[Album],
    shell: &Shell,
    width: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    grid(
        items.len(),
        width,
        |i, size| {
            let item = &items[i];
            tile(
                ("remote-album", i),
                &item.title,
                item.artist
                    .clone()
                    .unwrap_or_else(|| views::count(item.song_count, "track")),
                shell.server_music.cover(item.artwork_hash.as_deref()),
                TileStyle::Album,
                Route::Album(item.id.clone()),
                size,
                theme,
                cx,
            )
        },
        theme,
    )
}

fn artists(
    items: &[Artist],
    shell: &Shell,
    width: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    grid(
        items.len(),
        width,
        |i, size| {
            let item = &items[i];
            tile(
                ("remote-artist", i),
                &item.name,
                item.album_count
                    .map_or_else(String::new, |count| views::count(count, "album")),
                shell.server_music.cover(item.artwork_hash.as_deref()),
                TileStyle::Artist,
                Route::Artist(item.id.clone()),
                size,
                theme,
                cx,
            )
        },
        theme,
    )
}

fn grid<E: IntoElement>(
    length: usize,
    width: f32,
    mut item: impl FnMut(usize, f32) -> E,
    theme: &Theme,
) -> Div {
    let columns = ((width + 16.) / 176.).floor().max(1.) as usize;
    let size = ((width - 16. * columns.saturating_sub(1) as f32) / columns as f32).floor();
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap(px(16.))
        .children((length == 0).then(|| label("There’s nothing here yet.", theme)))
        .children((0..length).map(|index| item(index, size)))
}

#[derive(Clone, Copy)]
enum TileStyle {
    Album,
    Artist,
    Playlist,
}

#[allow(clippy::too_many_arguments)]
fn tile(
    id: (&'static str, usize),
    title: &str,
    subtitle: String,
    cover: Option<&Path>,
    style: TileStyle,
    route: Route,
    size: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> gpui::Stateful<Div> {
    let (glyph, radius) = match style {
        TileStyle::Album => (icons::DISC, 12.),
        TileStyle::Artist => (icons::MIC_VOCAL, size / 2.),
        TileStyle::Playlist => (icons::LIST_MUSIC, 9.),
    };
    div()
        .id(id)
        .min_w_0()
        .cursor_pointer()
        .rounded(px(12.))
        .gap(px(8.))
        .flex()
        .when(matches!(style, TileStyle::Playlist), |el| {
            el.w_full().items_center().p(px(8.))
        })
        .when(!matches!(style, TileStyle::Playlist), |el| {
            el.w(px(size)).flex_col()
        })
        .hover(|el| el.bg(theme.studio.tone))
        .child(artwork(cover, size, radius, glyph, theme))
        .child(
            div()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .typeset(14., 20., FontWeight::SEMIBOLD)
                        .text_color(theme.studio.ink)
                        .child(title.to_owned()),
                )
                .children((!subtitle.is_empty()).then(|| label(subtitle, theme).truncate())),
        )
        .on_click(
            cx.listener(move |shell, _, _, cx| shell.go(ViewId::ServerMusic(route.clone()), cx)),
        )
}

#[allow(clippy::too_many_arguments)]
fn hero(
    kind: &'static str,
    title: &str,
    subtitle: Option<&str>,
    subtitle_route: Option<Route>,
    meta: String,
    cover: Option<&Path>,
    glyph: &'static str,
    action: Option<AnyElement>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let size = if kind == "REMOTE PLAYLIST" {
        192.
    } else {
        176.
    };
    let art = artwork(
        cover,
        size,
        if kind == "ARTIST" { 88. } else { 16. },
        glyph,
        theme,
    )
    .when(cover.is_none() && kind == "ALBUM", |el| {
        el.bg(theme.studio.line_strong)
    });
    div().flex().items_center().gap(px(24.)).child(art).child(
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(kicker(kind, theme))
            .child(
                div()
                    .typeset(36., 44., FontWeight::BOLD)
                    .text_color(theme.studio.ink)
                    .child(title.to_owned()),
            )
            .children(subtitle.map(|text| {
                div()
                    .text_color(theme.studio.accent_text)
                    .typeset(16., 22., FontWeight::NORMAL)
                    .child(linked(
                        "remote-hero-subtitle",
                        text,
                        subtitle_route,
                        theme,
                        cx,
                    ))
            }))
            .child(label(meta, theme))
            .children(action.map(|button| div().flex().pt(px(4.)).child(button))),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TableLayout {
    Album,
    Catalogue,
    Playlist,
}

#[allow(clippy::too_many_arguments)]
fn detail(
    kind: &'static str,
    name: &str,
    subtitle: Option<&str>,
    route: Option<Route>,
    meta: String,
    cover: Option<&Path>,
    glyph: &'static str,
    songs: &[Song],
    tools: Option<AnyElement>,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let play = Arc::new(songs.to_vec());
    let play_button = (!songs.is_empty()).then(|| {
        pill("remote-play-all", "Play all", icons::PLAY, true, theme)
            .h(px(36.))
            .px(px(16.))
            .rounded(px(12.))
            .on_click(
                cx.listener(move |shell, _, _, cx| shell.play_server_songs(play.clone(), 0, cx)),
            )
            .into_any_element()
    });
    let action = Some(
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .children(play_button)
            .children(tools)
            .into_any_element(),
    );
    let duration = songs
        .iter()
        .fold(0u64, |total, song| total.saturating_add(song.duration()));
    let meta = if duration > 0 {
        format!("{meta} · {}", Player::clock(duration))
    } else {
        meta
    };
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(24.))
        .child(hero(
            kind, name, subtitle, route, meta, cover, glyph, action, theme, cx,
        ))
        .child(song_table(
            songs,
            TableLayout::Album,
            None,
            shell,
            theme,
            cx,
        ))
        .into_any_element()
}

fn playlist_view(
    shell: &Shell,
    playlist: &Playlist,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let owned = shell
        .server_client()
        .is_some_and(|client| client.owns_playlist(playlist));
    let edit = playlist.clone();
    let delete = playlist.clone();
    let songs = Arc::new(playlist.songs.clone());
    let count = songs.len();
    let minutes = songs.iter().map(Song::duration).sum::<u64>() / 60_000;
    let art = songs.first().and_then(|song| shell.server_cover(song));
    let tint = songs
        .first()
        .and_then(|song| song.artwork_hash.as_ref())
        .and_then(|hash| shell.server_music.art_tints.get(hash).copied());
    let dark = theme.mode() == crate::theme::ThemeMode::Dark;
    let title_ink = if dark {
        crate::shell::WHITE
    } else {
        theme.studio.ink
    };
    div()
        .relative()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(42.))
        .child(crate::shell::playlist_ui::playlist_backdrop(tint, dark))
        .child(
            div()
                .px(px(32.))
                .pt(px(44.))
                .pb(px(52.))
                .flex()
                .items_end()
                .gap(px(24.))
                .child(artwork(art, 192., 12., icons::LIST_MUSIC, theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(kicker("REMOTE PLAYLIST", theme).text_color(title_ink.opacity(0.82)))
                        .child(
                            div()
                                .truncate()
                                .typeset(46., 56., FontWeight::BOLD)
                                .text_color(title_ink)
                                .child(playlist.name.clone()),
                        )
                        .child(
                            label(
                                format!("{} · {minutes} min", views::count(count, "track")),
                                theme,
                            )
                            .text_color(title_ink.opacity(0.84)),
                        )
                        .children(
                            playlist
                                .comment
                                .as_ref()
                                .filter(|comment| !comment.is_empty())
                                .map(|comment| {
                                    label(comment.clone(), theme)
                                        .text_color(title_ink.opacity(0.84))
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            pill("remote-play-all", "Play", icons::PLAY, true, theme)
                                .h(px(40.))
                                .px(px(17.))
                                .rounded_full()
                                .bg(gpui::rgb(0xd925f1))
                                .when(count == 0, |el| el.opacity(0.45).cursor_default())
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    if count > 0 {
                                        shell.play_server_songs(songs.clone(), 0, cx);
                                    }
                                })),
                        )
                        .children(owned.then(|| {
                            div()
                                .p(px(4.))
                                .flex()
                                .gap(px(3.))
                                .rounded(px(12.))
                                .border_1()
                                .border_color(title_ink.opacity(0.2))
                                .bg(theme.studio.surface.opacity(0.5))
                                .child(
                                    icon_button(
                                        "server-edit-playlist",
                                        icons::PENCIL,
                                        34.,
                                        17.,
                                        theme,
                                    )
                                    .text_color(title_ink)
                                    .aria_label("Edit playlist")
                                    .on_click(cx.listener(
                                        move |shell, _, window, cx| {
                                            shell.edit_server_playlist(
                                                Some(&edit),
                                                None,
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                )
                                .child(
                                    icon_button(
                                        "server-delete-playlist",
                                        icons::TRASH,
                                        34.,
                                        17.,
                                        theme,
                                    )
                                    .text_color(title_ink)
                                    .aria_label("Delete playlist")
                                    .on_click(cx.listener(
                                        move |shell, _, window, cx| {
                                            shell.open_music_action(
                                                Overlay::Delete(delete.clone()),
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                )
                        })),
                ),
        )
        .child(song_table(
            &playlist.songs,
            TableLayout::Playlist,
            owned.then_some(playlist.id.as_str()),
            shell,
            theme,
            cx,
        ))
        .into_any_element()
}

fn song_table(
    songs: &[Song],
    layout: TableLayout,
    editable_playlist: Option<&str>,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    if songs.is_empty() {
        return label("No playable tracks on the server.", theme).into_any_element();
    }
    let queue = Arc::new(songs.to_vec());
    let current = shell.server_song().map(|song| song.id.as_str());
    let playing = shell.player.playing;
    let album = layout == TableLayout::Album;
    let current_index = shell
        .player
        .remote
        .as_ref()
        .filter(|playback| {
            playback
                .songs
                .iter()
                .map(|song| &song.id)
                .eq(songs.iter().map(|song| &song.id))
        })
        .map(|playback| playback.order[playback.cursor]);
    div()
        .w_full()
        .rounded(px(14.))
        .border_1()
        .border_color(theme.studio.line)
        .overflow_hidden()
        .when(layout != TableLayout::Playlist, |el| {
            el.bg(theme.studio.surface)
        })
        .child(
            div()
                .h(px(40.))
                .flex()
                .items_center()
                .gap(px(12.))
                .px(px(if album { 28. } else { 12. }))
                .border_b_1()
                .border_color(theme.studio.line)
                .child(
                    div()
                        .w(px(44.))
                        .flex()
                        .justify_end()
                        .child(kicker("#", theme)),
                )
                .children((!album).then(|| div().w(px(40.))))
                .child(div().flex_1().child(kicker("TITLE", theme)))
                .child(div().flex_1().child(kicker("ARTIST", theme)))
                .children((!album).then(|| div().flex_1().child(kicker("ALBUM", theme))))
                .child(
                    div()
                        .w(px(52.))
                        .flex()
                        .justify_end()
                        .child(icon(icons::CLOCK, 13.)),
                )
                .child(div().w(px(64.)).flex_shrink_0()),
        )
        .children(songs.iter().enumerate().map(|(i, song)| {
            let active =
                current_index.map_or(current == Some(song.id.as_str()), |index| index == i);
            let number = if layout == TableLayout::Album {
                song.track.unwrap_or((i + 1) as i64)
            } else {
                (i + 1) as i64
            };
            let play = queue.clone();
            let row = queue.clone();
            let entry = editable_playlist.map(|playlist| Entry {
                playlist: playlist.to_owned(),
                index: i,
                total: songs.len(),
            });
            let track = song.id.clone();
            let context_entry = entry.clone();
            div()
                .id(("remote-track", i))
                .group("remote-track")
                .h(px(if album { 53. } else { 56. }))
                .px(px(if album { 28. } else { 12. }))
                .flex()
                .items_center()
                .gap(px(12.))
                .when(i + 1 < songs.len(), |el| {
                    el.border_b_1().border_color(theme.studio.line)
                })
                .when(active, |el| el.bg(theme.studio.accent_soft))
                .hover(|el| el.bg(theme.studio.tone))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, e: &gpui::MouseDownEvent, _, cx| {
                        if e.click_count == 2 {
                            shell.play_server_songs(row.clone(), i, cx);
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                        shell.open_music_action(
                            Overlay::Item {
                                at: event.position,
                                kind: Kind::Track,
                                id: track.clone(),
                                entry: context_entry.clone(),
                            },
                            window,
                            cx,
                        );
                    }),
                )
                .child(
                    div()
                        .w(px(44.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_end()
                        .relative()
                        .child(
                            label(number.to_string(), theme)
                                .when(active, |el| el.opacity(0.))
                                .group_hover("remote-track", |el| el.opacity(0.)),
                        )
                        .child(
                            icon_button(
                                ("remote-play-track", i),
                                if active && playing {
                                    icons::PAUSE
                                } else {
                                    icons::PLAY
                                },
                                28.,
                                14.,
                                theme,
                            )
                            .absolute()
                            .right(px(-6.))
                            .when(!active, |el| el.opacity(0.))
                            .group_hover("remote-track", |el| el.opacity(1.))
                            .aria_label(if active && playing {
                                format!("Pause {}", song.title)
                            } else {
                                format!("Play {}", song.title)
                            })
                            .on_click(cx.listener(
                                move |shell, _, _, cx| {
                                    if active {
                                        shell.toggle_play(cx);
                                    } else {
                                        shell.play_server_songs(play.clone(), i, cx);
                                    }
                                },
                            )),
                        ),
                )
                .children(
                    (!album)
                        .then(|| artwork(shell.server_cover(song), 40., 6., icons::DISC, theme)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .typeset(14., 20., FontWeight::NORMAL)
                                .text_color(if active {
                                    theme.studio.accent_text
                                } else {
                                    theme.studio.ink
                                })
                                .child(song.title.clone()),
                        )
                        .children(album.then(|| {
                            div()
                                .truncate()
                                .typeset(12., 17., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(song.artist.clone().unwrap_or_default())
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(theme.studio.ink_3)
                        .typeset(14., 20., FontWeight::NORMAL)
                        .child(linked(
                            SharedString::from(format!("remote-artist-link-{i}")),
                            song.artist.as_deref().unwrap_or("—"),
                            song.artist_id.clone().map(Route::Artist),
                            theme,
                            cx,
                        )),
                )
                .children((!album).then(|| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(theme.studio.ink_3)
                        .typeset(14., 20., FontWeight::NORMAL)
                        .child(linked(
                            SharedString::from(format!("remote-album-link-{i}")),
                            song.album.as_deref().unwrap_or("—"),
                            song.album_id.clone().map(Route::Album),
                            theme,
                            cx,
                        ))
                }))
                .child(
                    div()
                        .w(px(52.))
                        .text_right()
                        .child(label(Player::clock(song.duration()), theme)),
                )
                .child(actions::track_actions(shell, song, entry, theme, cx))
        }))
        .into_any_element()
}

pub(in crate::shell) fn player_artist(song: &Song, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    linked(
        "remote-player-artist",
        song.artist.as_deref().unwrap_or(""),
        song.artist_id.clone().map(Route::Artist),
        theme,
        cx,
    )
}

pub(in crate::shell) fn queue_panel(
    shell: &Shell,
    theme: &Theme,
    source: &gpui::WeakEntity<Shell>,
) -> Option<AnyElement> {
    let playback = shell.player.remote.as_ref()?;
    Some(
        div()
            .id("remote-queue-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(24.))
            .pt(px(16.))
            .child(kicker("PLAY QUEUE", theme))
            .children(playback.order.iter().enumerate().skip(playback.cursor).map(
                |(position, &index)| {
                    let song = &playback.songs[index];
                    let source = source.clone();
                    div()
                        .id(("remote-queue-track", position))
                        .h(px(56.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .hover(|el| el.bg(theme.studio.tone))
                        .when(position == playback.cursor, |el| {
                            el.text_color(theme.studio.accent_text)
                        })
                        .child(artwork(
                            shell.server_cover(song),
                            40.,
                            7.,
                            icons::DISC,
                            theme,
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .truncate()
                                        .typeset(14., 20., FontWeight::SEMIBOLD)
                                        .child(song.title.clone()),
                                )
                                .child(
                                    label(song.artist.clone().unwrap_or_default(), theme)
                                        .truncate(),
                                ),
                        )
                        .child(label(Player::clock(song.duration()), theme))
                        .on_click(move |_, _, cx| {
                            let _ =
                                source.update(cx, |shell, cx| shell.jump_server_song(position, cx));
                        })
                },
            ))
            .into_any_element(),
    )
}

pub(in crate::shell) fn now_playing(
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Option<AnyElement> {
    let song = shell.server_song()?;
    Some(
        div()
            .id("remote-now-playing")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(24.))
            .pt(px(24.))
            .child(artwork(
                shell.server_cover(song),
                271.,
                16.,
                icons::DISC,
                theme,
            ))
            .child(
                div()
                    .mt(px(24.))
                    .typeset(20., 25., FontWeight::BOLD)
                    .text_color(theme.studio.ink)
                    .line_clamp(2)
                    .child(song.title.clone()),
            )
            .child(div().mt(px(6.)).child(player_artist(song, theme, cx)))
            .child(linked(
                "remote-now-album",
                song.album.as_deref().unwrap_or(""),
                song.album_id.clone().map(Route::Album),
                theme,
                cx,
            ))
            .into_any_element(),
    )
}

fn linked(
    id: impl Into<gpui::ElementId>,
    text: &str,
    route: Option<Route>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let Some(route) = route else {
        return label(text.to_owned(), theme).truncate();
    };
    div().min_w_0().child(artist_links::link(
        id,
        text.to_owned(),
        ViewId::ServerMusic(route),
        theme.studio.accent_text,
        cx,
    ))
}

fn section(title: &'static str, theme: &Theme) -> Div {
    div()
        .mb(px(12.))
        .typeset(18., 24., FontWeight::BOLD)
        .text_color(theme.studio.ink)
        .child(title)
}

fn label(title: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .typeset(13., 18., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .child(title.into())
}

fn kicker(title: &'static str, theme: &Theme) -> Div {
    div().child(tracked(
        title,
        1.0,
        theme.studio.ink_3,
        10.,
        15.,
        FontWeight::BOLD,
    ))
}
