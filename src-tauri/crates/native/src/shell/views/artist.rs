use std::sync::Arc;

use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight};

use super::super::{artist_links, Shell, ViewId};
use crate::{
    assets::icons,
    theme::Theme,
    ui::{cover, pill, tracked, StudioStyled as _},
};

pub(super) fn render(
    shell: &Shell,
    name: &str,
    theme: &Theme,
    height: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let ids = Arc::new(shell.ordered(shell.library.artist_tracks(name)));
    let albums = shell.library.discography(&ids);
    let album_count = albums.len();
    let caption = |text| tracked(text, 1., theme.studio.ink_3, 10., 15., FontWeight::BOLD);
    let subtitle = format!(
        "{} · {}",
        super::count(ids.len(), "track"),
        super::count(album_count, "album")
    );
    div()
        .flex()
        .flex_col()
        .gap(px(32.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(32.))
                .child(artist_links::avatar(shell, name, 192., 68., theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(caption("ARTIST"))
                        .child(super::heading(name, theme))
                        .child(
                            div()
                                .typeset(14., 20., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(subtitle),
                        )
                        .children(ids.first().map(|&first| {
                            div().mt(px(8.)).flex().flex_wrap().gap(px(12.)).children(
                                [
                                    ("artist-play", "Play all", icons::PLAY, false),
                                    ("artist-shuffle", "Shuffle", icons::SHUFFLE, true),
                                ]
                                .map(
                                    |(key, label, glyph, shuffle)| {
                                        let ids = ids.clone();
                                        pill(key, label, glyph, !shuffle, theme)
                                            .h(px(40.))
                                            .px(px(18.))
                                            .rounded(px(12.))
                                            .on_click(cx.listener(move |shell, _, _, cx| {
                                                shell.player.shuffled = shuffle;
                                                shell.play_queue(ids.as_ref().clone(), first, cx);
                                            }))
                                    },
                                ),
                            )
                        })),
                ),
        )
        .children((album_count > 0).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(caption("DISCOGRAPHY"))
                .child(
                    div()
                        .id("artist-discography")
                        .flex()
                        .gap(px(16.))
                        .overflow_x_scroll()
                        .children(albums.into_iter().map(|id| {
                            let album = &shell.library.albums[id];
                            let track = &shell.library.tracks[album.first];
                            let label = super::count(album.tracks.len(), "track");
                            super::catalogue::gallery_card(
                                id,
                                196.,
                                &track.album,
                                track.year.map_or_else(
                                    || label.clone(),
                                    |year| format!("{year} · {label}"),
                                ),
                                None,
                                cover(track.cover.as_deref(), 196., 16., theme),
                                ViewId::Album(id),
                                false,
                                theme,
                                cx,
                            )
                        })),
                )
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(caption("ALL TRACKS"))
                .child(super::tracks::table(
                    shell,
                    ids,
                    super::tracks::Layout::Artist,
                    false,
                    height - if album_count > 0 { 500. } else { 258. },
                    theme,
                    cx,
                )),
        )
        .into_any_element()
}
