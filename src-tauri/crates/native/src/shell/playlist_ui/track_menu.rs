use super::{
    detail,
    overlay::{card, menu_action},
    Overlay, PlaylistId, Shell, ViewId,
};
use crate::{assets::icons, theme::Theme, ui::StudioStyled as _};
use gpui::{div, prelude::*, px, Context, Div, FontWeight, Stateful};

#[derive(Clone, Copy)]
pub(super) enum Submenu {
    Rating,
    Moods,
}

const MOODS: [&str; 6] = [
    "Happy",
    "Calm",
    "Energetic",
    "Melancholic",
    "Focused",
    "Dreamy",
];

fn group(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(theme.studio.line)
        .pt(px(4.))
        .mt(px(4.))
}

pub(super) fn render(
    shell: &Shell,
    track: usize,
    slot: Option<(PlaylistId, usize)>,
    submenu: Option<Submenu>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let root = div()
        .id("track-context-menu")
        .occlude()
        .p(px(5.))
        .rounded(px(9.))
        .border_1()
        .border_color(theme.studio.line_strong)
        .bg(theme.studio.surface)
        .shadow_lg()
        .flex()
        .flex_col();
    let Some(metadata) = shell.library.tracks.get(track) else {
        return root;
    };
    let rating = shell
        .settings
        .ratings
        .get(&metadata.path)
        .copied()
        .unwrap_or(0);
    if let Some(submenu) = submenu {
        let back = menu_action(
            "track-menu-back",
            icons::ARROW_LEFT,
            match submenu {
                Submenu::Rating => "Rating",
                Submenu::Moods => "Moods",
            },
            theme,
        )
        .on_click(cx.listener(|shell, _, _, cx| shell.track_submenu(None, cx)));
        return root.child(back).child(match submenu {
            Submenu::Rating => group(theme).children((0..=5).rev().map(|stars| {
                let title = if stars == 0 {
                    "Clear rating".into()
                } else {
                    "★".repeat(stars)
                };
                menu_action(
                    [
                        "rating-0", "rating-1", "rating-2", "rating-3", "rating-4", "rating-5",
                    ][stars],
                    icons::STAR,
                    title,
                    theme,
                )
                .when(stars == rating as usize, |el| {
                    el.text_color(gpui::rgb(0xffc933))
                })
                .on_click(cx.listener(move |shell, _, window, cx| {
                    if let Some(path) = shell
                        .library
                        .tracks
                        .get(track)
                        .map(|track| track.path.clone())
                    {
                        if stars == 0 {
                            shell.settings.ratings.remove(&path);
                        } else {
                            shell.settings.ratings.insert(path, stars as u8);
                        }
                        shell.refresh_smart_playlists();
                        shell.save();
                    }
                    shell.close_playlist_overlay(window, cx);
                }))
            })),
            Submenu::Moods => group(theme).children(MOODS.into_iter().map(|mood| {
                let active = shell
                    .settings
                    .moods
                    .get(&metadata.path)
                    .is_some_and(|m| m.iter().any(|value| value == mood));
                menu_action(
                    mood,
                    icons::SMILE,
                    if active {
                        format!("✓  {mood}")
                    } else {
                        mood.into()
                    },
                    theme,
                )
                .when(active, |el| el.text_color(theme.studio.accent_text))
                .on_click(cx.listener(move |shell, _, _, cx| {
                    if let Some(path) = shell
                        .library
                        .tracks
                        .get(track)
                        .map(|track| track.path.clone())
                    {
                        let moods = shell.settings.moods.entry(path).or_default();
                        if let Some(index) = moods.iter().position(|value| value == mood) {
                            moods.remove(index);
                        } else {
                            moods.push(mood.to_owned());
                        }
                        shell.save();
                        cx.notify();
                    }
                }))
            })),
        });
    }
    let path = metadata.path.clone();
    let artist = metadata.artist.clone();
    let album = shell.library.album_for(track);
    let liked = shell.liked(track);
    root.child(
        menu_action("track-play-next", icons::LIST_MUSIC, "Play next", theme).on_click(
            cx.listener(move |shell, _, window, cx| {
                shell.close_playlist_overlay(window, cx);
                shell.enqueue_track(track, true, cx);
            }),
        ),
    )
    .child(
        menu_action("track-add-queue", icons::LIST_PLUS, "Add to queue", theme).on_click(
            cx.listener(move |shell, _, window, cx| {
                shell.close_playlist_overlay(window, cx);
                shell.enqueue_track(track, false, cx);
            }),
        ),
    )
    .child(
        menu_action(
            "track-local-radio",
            icons::RADIO,
            "Start library radio",
            theme,
        )
        .on_click(cx.listener(move |shell, _, window, cx| {
            shell.close_playlist_overlay(window, cx);
            shell.local_track_radio(track, cx);
        })),
    )
    .child(
        group(theme)
            .child(
                menu_action("menu-add", icons::PLUS, "Add to playlist  ›", theme).on_click(
                    cx.listener(move |shell, _, window, cx| {
                        shell.add_to_playlist(&[track], window, cx)
                    }),
                ),
            )
            .child(
                menu_action(
                    "track-menu-like",
                    icons::HEART,
                    if liked {
                        "Remove from Liked"
                    } else {
                        "Add to Liked"
                    },
                    theme,
                )
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.toggle_like(track, cx);
                    shell.close_playlist_overlay(window, cx);
                })),
            )
            .child(
                menu_action(
                    "track-menu-rating",
                    icons::STAR,
                    if rating == 0 {
                        "Rating  ›".into()
                    } else {
                        format!("Rating ({})  ›", "★".repeat(rating.min(5) as usize))
                    },
                    theme,
                )
                .when(rating > 0, |el| el.text_color(gpui::rgb(0xffc933)))
                .on_click(
                    cx.listener(|shell, _, _, cx| shell.track_submenu(Some(Submenu::Rating), cx)),
                ),
            )
            .child(
                menu_action("track-menu-moods", icons::SMILE, "Moods  ›", theme).on_click(
                    cx.listener(|shell, _, _, cx| shell.track_submenu(Some(Submenu::Moods), cx)),
                ),
            ),
    )
    .child(
        group(theme)
            .children(album.map(|album| {
                menu_action("track-goto-album", icons::DISC, "Go to album", theme).on_click(
                    cx.listener(move |shell, _, window, cx| {
                        shell.close_playlist_overlay(window, cx);
                        shell.go(ViewId::Album(album), cx);
                    }),
                )
            }))
            .child(
                menu_action(
                    "track-goto-artist",
                    icons::USER_ROUND,
                    "Go to artist",
                    theme,
                )
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.close_playlist_overlay(window, cx);
                    shell.go(ViewId::Artist(artist.clone()), cx);
                })),
            ),
    )
    .child(
        group(theme)
            .child(
                menu_action(
                    "track-reveal",
                    icons::ARROW_UP_RIGHT,
                    "Show in file manager",
                    theme,
                )
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.close_playlist_overlay(window, cx);
                    cx.reveal_path(&path);
                })),
            )
            .child(
                menu_action("track-properties", icons::INFO, "Properties", theme).on_click(
                    cx.listener(move |shell, _, window, cx| {
                        shell.playlist_overlay(Overlay::Properties(track), window, cx)
                    }),
                ),
            )
            .children(slot.map(|(list, index)| {
                menu_action("menu-remove", icons::TRASH, "Remove from playlist", theme).on_click(
                    cx.listener(move |shell, _, window, cx| {
                        shell.remove_playlist_track(list, index, cx);
                        shell.close_playlist_overlay(window, cx);
                    }),
                )
            })),
    )
}

pub(super) fn properties(
    shell: &Shell,
    track: usize,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let result = card("Track properties", theme, cx);
    let Some(track) = shell.library.tracks.get(track) else {
        return result;
    };
    let fields = [
        ("Title", track.title.clone()),
        ("Artist", track.artist_display()),
        ("Album", track.album.clone()),
        ("Length", super::super::Player::clock(track.duration)),
        ("Codec", track.codec.clone().unwrap_or_else(|| "—".into())),
        (
            "Sample rate",
            track
                .sample_rate
                .map_or_else(|| "—".into(), |v| format!("{v} Hz")),
        ),
        (
            "Bit depth",
            track
                .bit_depth
                .map_or_else(|| "—".into(), |v| format!("{v} bit")),
        ),
        ("File", track.path.to_string_lossy().into_owned()),
    ];
    result.child(
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(fields.into_iter().map(|(key, value)| {
                div()
                    .flex()
                    .gap(px(8.))
                    .items_start()
                    .child(
                        div()
                            .w(px(90.))
                            .flex_shrink_0()
                            .typeset(13., 20., FontWeight::SEMIBOLD)
                            .child(key),
                    )
                    .child(detail(value, theme).flex_1().min_w_0())
            })),
    )
}

impl Shell {
    fn track_submenu(&mut self, selection: Option<Submenu>, cx: &mut Context<Self>) {
        if let Some(Overlay::TrackMenu { submenu, .. }) = &mut self.playlist_ui.overlay {
            *submenu = selection;
            cx.notify();
        }
    }

    fn enqueue_track(&mut self, track: usize, next: bool, cx: &mut Context<Self>) {
        let Some(current) = self.player.current() else {
            self.play_queue(vec![track], track, cx);
            return;
        };
        if current != track {
            queue_insert(&mut self.player.queue, current, track, next);
            self.player.cursor = queue_insert(&mut self.player.order, current, track, next);
            self.player.panel = Some(super::super::Panel::Queue);
            cx.notify();
        }
    }

    pub(in crate::shell) fn local_track_radio(&mut self, seed: usize, cx: &mut Context<Self>) {
        let Some(track) = self.library.tracks.get(seed) else {
            return;
        };
        let mut seen = std::collections::HashSet::from([seed]);
        let queue = std::iter::once(seed)
            .chain(
                self.library
                    .artist_tracks(track.primary_artist())
                    .into_iter()
                    .chain(
                        track
                            .genres
                            .iter()
                            .flat_map(|genre| self.library.genres.get(genre).into_iter().flatten())
                            .copied(),
                    )
                    .filter(|id| seen.insert(*id))
                    .take(79),
            )
            .collect::<Vec<_>>();
        self.player.shuffled = true;
        self.play_queue(queue, seed, cx);
    }
}

fn queue_insert(queue: &mut Vec<usize>, current: usize, track: usize, next: bool) -> usize {
    queue.retain(|id| *id != track);
    let cursor = queue.iter().position(|&id| id == current).unwrap_or(0);
    if next {
        queue.insert((cursor + 1).min(queue.len()), track);
    } else {
        queue.push(track);
    }
    cursor
}

#[cfg(test)]
mod tests {
    #[test]
    fn moving_a_previously_played_track_keeps_the_current_track_selected() {
        let mut queue = vec![0, 1, 2, 3];
        let cursor = super::queue_insert(&mut queue, 2, 0, true);
        assert_eq!(queue, [1, 2, 0, 3]);
        assert_eq!(queue[cursor], 2);
    }
}
