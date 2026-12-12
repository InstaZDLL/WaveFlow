mod artist;
mod catalogue;
pub(super) mod history;
mod home;
mod tracks;

use super::{Shell, ViewId};
use crate::{
    assets::icons,
    theme::Theme,
    ui::{cover, icon, pill, StudioStyled as _},
};
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight};
use std::sync::Arc;

pub fn page(
    shell: &Shell,
    theme: &Theme,
    width: f32,
    height: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let width = (width - 64.).max(200.);
    if shell.scanning && !matches!(shell.view(), ViewId::ServerMusic(_)) {
        return empty(
            icons::REFRESH_CCW,
            "Scanning your library",
            "Reading tags and artwork…",
            theme,
        )
        .into_any_element();
    }
    match shell.view() {
        ViewId::Home => home::render(shell, theme, width, cx),
        ViewId::ServerMusic(route) => super::remote_music::page(shell, route, width, theme, cx),
        ViewId::Settings => super::settings::render(shell, theme, width, cx),
        ViewId::Profile => super::profile_views::profile(shell, theme, cx),
        ViewId::Statistics => super::profile_views::statistics(shell, theme),
        ViewId::Feedback => super::profile_views::feedback(theme, cx),
        ViewId::About => super::profile_views::about(theme, cx),
        ViewId::Library(tab) => catalogue::render(shell, *tab, theme, width, height, cx),
        ViewId::Album(id) => album(shell, *id, theme, height, cx),
        ViewId::Playlist(id) => super::playlist_ui::view(shell, *id, theme, width, height, cx),
        ViewId::Liked => history::liked(shell, theme, height, cx),
        ViewId::Recent => history::recent(shell, width, theme, cx),
        ViewId::Artist(name) => artist::render(shell, name, theme, height, cx),
        ViewId::Genre(name) => collection(
            name,
            icons::TAGS,
            shell.ordered(shell.library.genres.get(name).cloned().unwrap_or_default()),
            "No tracks",
            "",
            shell,
            theme,
            height,
            cx,
        ),
        ViewId::Year(year) => collection(
            &year.to_string(),
            icons::CALENDAR_DAYS,
            shell.ordered(shell.library.years.get(year).cloned().unwrap_or_default()),
            "No tracks",
            "",
            shell,
            theme,
            height,
            cx,
        ),
        ViewId::Folder(path) => collection(
            &path.file_name().unwrap_or_default().to_string_lossy(),
            icons::FOLDER,
            shell.ordered(
                shell
                    .library
                    .tracks
                    .iter()
                    .enumerate()
                    .filter_map(|(id, t)| t.path.starts_with(path).then_some(id))
                    .collect(),
            ),
            "No tracks",
            "",
            shell,
            theme,
            height,
            cx,
        ),
        ViewId::Search => {
            let query = shell.search.trim().to_lowercase();
            let ids = if query.is_empty() && !shell.lossless_only {
                Vec::new()
            } else {
                shell.ordered(
                    shell
                        .library
                        .tracks
                        .iter()
                        .enumerate()
                        .filter_map(|(id, t)| {
                            ([&t.title, &t.artist, &t.album]
                                .iter()
                                .any(|s| s.to_lowercase().contains(&query))
                                || (t.artist.contains("; ")
                                    && t.artist_display().to_lowercase().contains(&query)))
                            .then_some(id)
                        })
                        .collect(),
                )
            };
            collection(
                "Search",
                icons::SEARCH,
                ids,
                if query.is_empty() {
                    "Search your library"
                } else {
                    "No matching tracks"
                },
                "Search by title, artist or album.",
                shell,
                theme,
                height,
                cx,
            )
        }
        ViewId::WebRadio if !shell.extension_enabled(super::network::WEB_RADIO) => empty(
            icons::RADIO,
            "Web Radio is disabled",
            "Enable Web Radio in Extensions to open this page.",
            theme,
        )
        .into_any_element(),
        ViewId::ReleaseRadar if !shell.extension_enabled(super::network::RELEASE_RADAR) => empty(
            icons::RADAR,
            "Release Radar is disabled",
            "Enable Release Radar in Extensions to open this page.",
            theme,
        )
        .into_any_element(),
        ViewId::WebRadio => super::network::radio_page(shell, theme, width, cx),
        ViewId::Podcasts => super::podcasts::render(shell, None, theme, cx),
        ViewId::PodcastChannel(id) => super::podcasts::render(shell, Some(id), theme, cx),
        ViewId::ServerPodcastChannel(id) => {
            super::podcasts::render_server_channel(shell, id, theme, cx)
        }
        ViewId::PodcastEpisode { channel, episode } => {
            super::podcasts::render_episode(shell, channel, episode, theme, cx)
        }
        ViewId::ReleaseRadar => super::network::radar_page(shell, theme, width, cx),
        ViewId::Extensions => super::network::extensions_page(shell, theme, width, cx),
    }
}

fn album(
    shell: &Shell,
    id: usize,
    theme: &Theme,
    height: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let Some(album) = shell.library.albums.get(id) else {
        return empty(icons::DISC, "Album not found", "", theme).into_any_element();
    };
    let track = &shell.library.tracks[album.first];
    let ids = Arc::new(album.tracks.clone());
    let duration = ids
        .iter()
        .map(|&id| shell.library.tracks[id].duration)
        .sum();
    let label = format!(
        "{}{} · {}",
        track.year.map(|y| format!("{y} · ")).unwrap_or_default(),
        count(ids.len(), "track"),
        super::Player::clock(duration)
    );
    div()
        .flex()
        .flex_col()
        .gap(px(24.))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(24.))
                .child(cover(track.cover.as_deref(), 176., 16., theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .typeset(11., 16.5, FontWeight::SEMIBOLD)
                                .text_color(theme.studio.ink_3)
                                .child("ALBUM"),
                        )
                        .child(heading(&track.album, theme))
                        .child(
                            div()
                                .typeset(18., 26., FontWeight::MEDIUM)
                                .text_color(theme.studio.accent_text)
                                .child(super::artist_links::credits(
                                    "album-artist",
                                    &track.album_artist,
                                    theme,
                                    false,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .mt(px(4.))
                                .text_color(theme.studio.ink_3)
                                .typeset(14., 20., FontWeight::NORMAL)
                                .child(label),
                        )
                        .child(div().mt(px(6.)).flex().gap(px(6.)).children(
                            track.genres.iter().map(|genre| {
                                div()
                                    .px(px(10.))
                                    .py(px(4.))
                                    .rounded_full()
                                    .bg(theme.studio.tone)
                                    .typeset(12., 16., FontWeight::NORMAL)
                                    .text_color(theme.studio.ink_3)
                                    .child(genre.clone())
                            }),
                        ))
                        .child(
                            div()
                                .mt(px(8.))
                                .flex()
                                .flex_wrap()
                                .gap(px(8.))
                                .child(
                                    pill("play-album", "Play all", icons::PLAY, true, theme)
                                        .h(px(36.))
                                        .rounded(px(12.))
                                        .on_click(cx.listener({
                                            let ids = ids.clone();
                                            move |shell, _, _, cx| {
                                                shell.player.shuffled = false;
                                                shell.play_queue(ids.to_vec(), ids[0], cx);
                                            }
                                        })),
                                )
                                .child(
                                    pill("shuffle-album", "Shuffle", icons::SHUFFLE, false, theme)
                                        .h(px(38.))
                                        .rounded(px(12.))
                                        .on_click(cx.listener({
                                            let ids = ids.clone();
                                            move |shell, _, _, cx| {
                                                shell.player.shuffled = true;
                                                shell.play_queue(ids.to_vec(), ids[0], cx);
                                            }
                                        })),
                                )
                                .child(
                                    pill(
                                        "album-add-playlist",
                                        "Add to playlist",
                                        icons::PLUS,
                                        false,
                                        theme,
                                    )
                                    .h(px(38.))
                                    .rounded(px(12.))
                                    .on_click(cx.listener({
                                        let ids = ids.clone();
                                        move |shell, _, window, cx| {
                                            shell.add_to_playlist(&ids, window, cx)
                                        }
                                    })),
                                )
                                .child(disabled_action(icons::IMAGE, "Change cover", theme))
                                .child(disabled_action(icons::FILM, "Motion cover", theme))
                                .child(disabled_action(icons::TAGS, "Fetch tags", theme)),
                        ),
                ),
        )
        .child(tracks::table(
            shell,
            ids,
            tracks::Layout::Album,
            false,
            height - 233.,
            theme,
            cx,
        ))
        .into_any_element()
}

fn disabled_action(icon: &'static str, label: &'static str, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .h(px(38.))
        .px(px(16.))
        .rounded(px(12.))
        .border_1()
        .border_color(theme.studio.line_strong)
        .bg(theme.studio.tone)
        .text_color(theme.studio.ink_3)
        .typeset(14., 20., FontWeight::SEMIBOLD)
        .child(crate::ui::icon(icon, 16.))
        .child(label)
}

#[allow(clippy::too_many_arguments)]
fn collection(
    title: &str,
    glyph: &'static str,
    ids: Vec<usize>,
    no_items: &'static str,
    explanation: &'static str,
    shell: &Shell,
    theme: &Theme,
    height: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(24.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(24.))
                .child(tile(glyph, 96., 16., 44., theme))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .typeset(10., 15., FontWeight::BOLD)
                                .text_color(theme.studio.ink_3)
                                .child(if glyph == icons::HEART || glyph == icons::CLOCK {
                                    "COLLECTION"
                                } else {
                                    "LIBRARY"
                                }),
                        )
                        .child(heading(title, theme))
                        .child(
                            div()
                                .typeset(14., 20., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(count(ids.len(), "track")),
                        ),
                ),
        )
        .child(if ids.is_empty() {
            empty(glyph, no_items, explanation, theme)
                .mt(px(88.))
                .into_any_element()
        } else {
            tracks::table(
                shell,
                Arc::new(ids),
                tracks::Layout::Library,
                shell.player.panel.is_some(),
                height - 152.,
                theme,
                cx,
            )
        })
        .into_any_element()
}

pub fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn heading(title: &str, theme: &Theme) -> Div {
    div()
        .typeset(36., 40., FontWeight::BOLD)
        .text_color(theme.studio.ink)
        .truncate()
        .child(title.to_owned())
}

fn tile(glyph: &'static str, size: f32, radius: f32, glyph_size: f32, theme: &Theme) -> Div {
    let (bg, fg) = match glyph {
        icons::HEART => (gpui::rgba(0x51042499), gpui::rgb(0xfb64b6)),
        icons::CLOCK | icons::FOLDER => (gpui::rgba(0x16245699), gpui::rgb(0x51a2ff)),
        _ => (
            theme.accent_mode(1, 10).opacity(0.6),
            theme.studio.accent_text,
        ),
    };
    div()
        .size(px(size))
        .rounded(px(radius))
        .flex_shrink_0()
        .bg(bg)
        .text_color(fg)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(glyph, glyph_size))
}

pub(super) fn empty(
    glyph: &'static str,
    title: &'static str,
    description: &'static str,
    theme: &Theme,
) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .text_center()
        .child(tile(glyph, 96., 48., 36., theme).mb(px(12.)))
        .child(
            div()
                .typeset(20., 28., FontWeight::BOLD)
                .text_color(theme.studio.ink)
                .child(title),
        )
        .child(
            div()
                .max_w(px(380.))
                .typeset(14., 20., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(description),
        )
}
