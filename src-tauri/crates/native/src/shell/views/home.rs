use chrono::{Datelike as _, Timelike as _};
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight};

use super::super::{LibraryTab, Shell, ViewId};
use super::count;
use crate::{
    assets::icons,
    theme::{type_role, Theme},
    ui::{cover, icon, icon_button, pill, tracked, StudioStyled as _},
};

pub fn render(shell: &Shell, theme: &Theme, width: f32, cx: &mut Context<Shell>) -> AnyElement {
    let greeting = if shell.player.reference {
        "Good morning"
    } else {
        match chrono::Local::now().hour() {
            5..=11 => "Good morning",
            12..=17 => "Good afternoon",
            _ => "Good evening",
        }
    };
    let hero = div()
        .flex()
        .flex_wrap()
        .justify_between()
        .items_end()
        .gap(px(16.))
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .typeset(12., 16., FontWeight::MEDIUM)
                        .text_color(theme.studio.ink_3)
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().size(px(6.)).rounded_full().bg(theme.studio.accent))
                        .child("Ready to listen"),
                )
                .child(div().mt(px(6.)).child(tracked(
                    format!("{greeting}, {}", shell.profile.name),
                    type_role::PAGE_TITLE_TRACKING,
                    theme.studio.ink,
                    type_role::PAGE_TITLE,
                    type_role::PAGE_TITLE_LINE,
                    type_role::PAGE_TITLE_WEIGHT,
                )))
                .child(
                    div()
                        .typeset(14., 20., FontWeight::NORMAL)
                        .text_color(theme.zinc(5))
                        .child("Discover your favourite music and explore new sounds."),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    pill(
                        "home-library",
                        "Browse my library",
                        icons::LIBRARY,
                        false,
                        theme,
                    )
                    .h(px(32.))
                    .on_click(cx.listener(|shell, _, _, cx| {
                        shell.go(ViewId::Library(LibraryTab::Albums), cx)
                    })),
                )
                .child(
                    pill("home-import", "Import folder", icons::FOLDER, true, theme)
                        .h(px(32.))
                        .text_color(theme.zinc_mode(0, 10))
                        .on_click(cx.listener(|shell, _, _, cx| shell.choose_folder(cx))),
                ),
        );
    let stats = [
        (
            icons::LIBRARY,
            "Library",
            shell.library.tracks.len(),
            ViewId::Library(LibraryTab::Tracks),
        ),
        (
            icons::HEART,
            "Liked tracks",
            shell.settings.liked.len(),
            ViewId::Liked,
        ),
        (
            icons::CLOCK,
            "Recently played",
            shell.settings.recent.len(),
            ViewId::Recent,
        ),
        (
            icons::LIST_MUSIC,
            "Playlists",
            shell.settings.playlists.len(),
            ViewId::Library(LibraryTab::Playlists),
        ),
    ];
    let stats = div()
        .flex()
        .mt(px(20.))
        .w_full()
        .gap(px(1.))
        .rounded(px(12.))
        .overflow_hidden()
        .border_1()
        .border_color(theme.studio.line)
        .bg(theme.studio.line)
        .children(stats.into_iter().map(|(path, label, count, view)| {
            let tone = theme.studio.tone_strong;
            div()
                .id(label)
                .h(px(60.))
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(12.))
                .px(px(16.))
                .bg(if theme.mode() == crate::theme::ThemeMode::Light {
                    theme.studio.surface
                } else {
                    theme.zinc(9)
                })
                .cursor_pointer()
                .hover(move |s| s.bg(tone))
                .on_click(cx.listener(move |shell, _, _, cx| shell.go(view.clone(), cx)))
                .child(
                    div()
                        .size(px(32.))
                        .flex_shrink_0()
                        .rounded(px(8.))
                        .flex()
                        .justify_center()
                        .items_center()
                        .bg(theme.studio.tone)
                        .text_color(theme.studio.ink_3)
                        .child(icon(path, 16.)),
                )
                .child(
                    div()
                        .min_w_0()
                        .child(
                            div()
                                .typeset(16., 20., FontWeight::SEMIBOLD)
                                .text_color(theme.studio.ink)
                                .child(count.to_string()),
                        )
                        .child(
                            div()
                                .typeset(12., 16., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .truncate()
                                .child(label),
                        ),
                )
        }));
    let id = shell.suggestion;
    let suggestion = shell.library.tracks.get(id).map(|track| {
        card(theme)
            .min_h(px(116.5))
            .p(px(16.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(16.))
            .child(cover(track.cover.as_deref(), 64., 8., theme))
            .child(
                div()
                    .min_w(px(160.))
                    .flex_1()
                    .child(tracked(
                        "NEVER PLAYED",
                        0.88,
                        theme.studio.accent_text,
                        11.,
                        16.5,
                        FontWeight::SEMIBOLD,
                    ))
                    .child(
                        div()
                            .mt(px(2.))
                            .truncate()
                            .typeset(16., 24., FontWeight::SEMIBOLD)
                            .text_color(theme.studio.ink)
                            .child(track.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .typeset(14., 20., FontWeight::NORMAL)
                            .text_color(theme.studio.ink_2)
                            .child(format!("{} · {}", track.artist_display(), track.album)),
                    )
                    .child(
                        div()
                            .mt(px(4.))
                            .typeset(12., 16., FontWeight::NORMAL)
                            .text_color(theme.studio.ink_3)
                            .child(if shell.player.reference {
                                "In your library since December 11, 2026, still unplayed"
                            } else {
                                "An unheard track from your library"
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        pill(
                            "next-suggestion",
                            "Another suggestion",
                            icons::SHUFFLE,
                            false,
                            theme,
                        )
                        .h(px(32.))
                        .border_color(gpui::Rgba::default())
                        .bg(gpui::Rgba::default())
                        .on_click(cx.listener(|shell, _, _, cx| {
                            let total = shell.library.tracks.len().max(1);
                            if let Some(next) = (1..=total)
                                .map(|off| (shell.suggestion + off) % total)
                                .find(|&id| {
                                    !shell
                                        .settings
                                        .recent
                                        .contains(&shell.library.tracks[id].path)
                                })
                            {
                                shell.suggestion = next;
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        pill("play-suggestion", "Play", icons::PLAY, true, theme)
                            .h(px(32.))
                            .text_color(theme.zinc_mode(0, 10))
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                let genre = shell.library.tracks[id].genres.first().cloned();
                                let mut ids = genre
                                    .and_then(|genre| shell.library.genres.get(&genre).cloned())
                                    .unwrap_or_default();
                                ids.retain(|&track| track != id);
                                ids.insert(0, id);
                                shell.play_queue(ids, id, cx);
                            })),
                    ),
            )
    });
    div()
        .flex()
        .flex_col()
        .gap(px(40.))
        .pb(px(64.))
        .child(div().child(hero).child(stats))
        .children(suggestion)
        .child(for_you(shell, theme, cx))
        .children(
            shell
                .show_first_steps
                .then(|| first_steps(width, theme, cx)),
        )
        .children(
            (shell.show_wrapped && (shell.player.reference || !shell.settings.recent.is_empty()))
                .then(|| wrapped(shell, theme, cx)),
        )
        .child(mood(shell, width, theme, cx))
        .children(
            [
                (
                    "Recently played",
                    shell.library.matching_paths(&shell.settings.recent),
                ),
                (
                    "Recently added",
                    (0..shell.library.tracks.len().min(5)).collect(),
                ),
            ]
            .into_iter()
            .filter(|(_, ids)| !ids.is_empty())
            .map(|(title, ids)| section_tracks(title, &ids, shell, width, theme, cx)),
        )
        .into_any_element()
}

fn card(theme: &Theme) -> Div {
    div()
        .w_full()
        .rounded(px(12.))
        .border_1()
        .border_color(theme.studio.line)
        .bg(if theme.mode() == crate::theme::ThemeMode::Light {
            theme.studio.surface
        } else {
            theme.zinc(9)
        })
}

fn section(title: &str, theme: &Theme) -> AnyElement {
    tracked(
        title,
        type_role::SECTION_TITLE_TRACKING,
        theme.studio.ink,
        type_role::SECTION_TITLE,
        type_role::SECTION_TITLE_LINE,
        type_role::SECTION_TITLE_WEIGHT,
    )
}

fn for_you(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    let mix_available = shell.mix_requested && shell.settings.recent.len() >= 3;
    let content = card(theme).h(px(222.)).flex().flex_col().items_center().justify_center().p(px(24.))
        .child(div().size(px(80.)).rounded(px(24.)).bg(theme.zinc_mode(1, 8)).flex()
            .items_center().justify_center().text_color(theme.studio.accent_text).child(icon(icons::SPARKLES, 28.)))
        .child(div().mt(px(16.)).mb(px(8.)).typeset(18., 28., FontWeight::SEMIBOLD)
            .text_color(theme.zinc_mode(8, 2)).child(if mix_available { "Your local mix" } else { "No Daily Mix yet" }))
        .child(if mix_available {
            pill("play-mix", "Play mix", icons::PLAY, true, theme).on_click(cx.listener(|shell, _, _, cx| {
                let recent = shell.library.matching_paths(&shell.settings.recent);
                let Some(&first) = recent.first() else { return; };
                let genre = shell.library.tracks[first].genres.first();
                let mut ids = genre.and_then(|genre| shell.library.genres.get(genre).cloned()).unwrap_or(recent);
                ids.retain(|&id| id != first);
                ids.truncate(39);
                ids.insert(0, first);
                shell.play_queue(ids, first, cx);
            })).into_any_element()
        } else {
            div().max_w(px(448.)).text_center().typeset(14., 20., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                .child("Listen to a few tracks then click Regenerate to create your personalised mixes.").into_any_element()
        });
    div()
        .child(
            div()
                .mb(px(16.))
                .flex()
                .justify_between()
                .items_center()
                .child(section("For you", theme))
                .child(
                    pill("regenerate", "Regenerate", icons::REFRESH_CW, false, theme)
                        .h(px(28.))
                        .px(px(6.))
                        .border_color(gpui::Rgba::default())
                        .bg(gpui::Rgba::default())
                        .text_color(theme.studio.ink_3)
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.mix_requested = true;
                            cx.notify();
                        })),
                ),
        )
        .child(content)
}

fn first_steps(width: f32, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    let entries = [
        (
            icons::TILE_B5608A55,
            "Immersive view",
            "The cover up large, the lyrics beside it.",
        ),
        (
            icons::TILE_F2E6EB9C,
            "Mini-player",
            "A small window that stays on top.",
        ),
        (
            icons::TILE_47D2D69E,
            "Desktop lyrics",
            "Lyrics floating above your windows.",
        ),
        (
            icons::TILE_06A03C17,
            "Smart playlist",
            "Set a few rules and it fills itself.",
        ),
        (
            icons::TILE_CD92594D,
            "MusicBrainz enrichment",
            "Fills in missing genres, dates and covers.",
        ),
        (
            icons::TILE_627607F4,
            "Tag workshop",
            "Fix a whole album’s tags in one go.",
        ),
        (
            icons::TILE_0AAF8EF7,
            "Wrapped",
            "Your year of listening in a few cards.",
        ),
        (
            icons::TILE_7B767DA9,
            "Install an extension",
            "Lyrics, Canvas, animated covers…",
        ),
    ];
    let cols = if width < 780. { 2 } else { 4 };
    card(theme)
        .p(px(20.))
        .child(
            div()
                .flex()
                .justify_between()
                .items_start()
                .child(
                    div()
                        .child(tracked(
                            "FIRST STEPS",
                            1.1,
                            theme.studio.accent_text,
                            11.,
                            16.5,
                            FontWeight::SEMIBOLD,
                        ))
                        .child(
                            div()
                                .mt(px(2.))
                                .typeset(16., 24., FontWeight::SEMIBOLD)
                                .text_color(theme.studio.ink)
                                .child("What WaveFlow can do"),
                        )
                        .child(
                            div()
                                .mt(px(2.))
                                .typeset(12., 16., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child("Discovered: 0 / 8"),
                        ),
                )
                .child(
                    icon_button("hide-first-steps", icons::X, 28., 16., theme).on_click(
                        cx.listener(|shell, _, _, cx| {
                            shell.show_first_steps = false;
                            cx.notify();
                        }),
                    ),
                ),
        )
        .child(
            div()
                .w_full()
                .mt(px(16.))
                .h(px(4.))
                .rounded_full()
                .bg(theme.studio.ink.opacity(0.1)),
        )
        .child(
            div()
                .mt(px(20.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .children(entries.chunks(cols).map(|entries| {
                    div().flex().gap(px(8.)).children(entries.iter().map(
                        |&(glyph, title, desc)| {
                            let tone = theme.studio.tone;
                            div()
                                .id(title)
                                .h(px(73.))
                                .min_w_0()
                                .flex_1()
                                .p(px(10.))
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .rounded(px(16.))
                                .cursor_pointer()
                                .hover(move |el| el.bg(tone))
                                .on_click(cx.listener(move |shell, _, window, cx| match title {
                                    "Immersive view" => shell.open_immersive(
                                        super::super::listening::ListeningTab::Lyrics,
                                        window,
                                        cx,
                                    ),
                                    "Mini-player" => shell.open_mini(cx),
                                    "Desktop lyrics" => {
                                        shell.toggle_panel(super::super::Panel::Lyrics, cx)
                                    }
                                    "Smart playlist" => {
                                        shell.go(ViewId::Library(LibraryTab::Playlists), cx)
                                    }
                                    "Install an extension" => shell.go(ViewId::Extensions, cx),
                                    _ => {
                                        shell.notice = Some(format!(
                                            "{title} is not ported to WaveFlow Native yet."
                                        ));
                                        cx.notify();
                                    }
                                }))
                                .child(feature_picture(glyph, theme))
                                .child(
                                    div()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .truncate()
                                                .typeset(14., 20., FontWeight::SEMIBOLD)
                                                .text_color(theme.studio.ink)
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .typeset(12., 16.5, FontWeight::NORMAL)
                                                .text_color(theme.studio.ink_3)
                                                .line_clamp(2)
                                                .child(desc),
                                        ),
                                )
                        },
                    ))
                })),
        )
}

fn feature_picture(path: &'static str, theme: &Theme) -> Div {
    fn hex(color: gpui::Rgba) -> String {
        format!("#{:06x}", u32::from(color) >> 8)
    }
    let art = crate::assets::FILES
        .iter()
        .find(|(name, _)| *name == path)
        .and_then(|(_, markup)| std::str::from_utf8(markup).ok())
        .map(|markup| {
            markup
                .replace("var(--disc-accent)", &hex(theme.accent_mode(5, 5)))
                .replace("currentColor", &hex(theme.studio.ink_3))
        });
    div()
        .w(px(64.))
        .h(px(48.))
        .rounded(px(12.))
        .overflow_hidden()
        .flex_shrink_0()
        .bg(theme.studio.tone)
        .children(art.map(|markup| {
            gpui::img(std::sync::Arc::new(gpui::Image::from_bytes(
                gpui::ImageFormat::Svg,
                markup.into_bytes(),
            )))
            .size_full()
        }))
}

fn wrapped(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    let year = if shell.player.reference {
        2026
    } else {
        chrono::Local::now().year()
    };
    card(theme)
        .h(px(94.5))
        .relative()
        .p(px(16.))
        .pr(px(56.))
        .flex()
        .items_center()
        .gap(px(16.))
        .child(
            div()
                .size(px(44.))
                .rounded(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.accent_mode(5, 5).opacity(0.10))
                .text_color(theme.studio.accent_text)
                .child(icon(icons::SPARKLES, 20.)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(tracked(
                    "WAVEFLOW WRAPPED",
                    0.88,
                    theme.studio.accent_text,
                    11.,
                    16.5,
                    FontWeight::SEMIBOLD,
                ))
                .child(
                    div()
                        .truncate()
                        .typeset(16., 24., FontWeight::SEMIBOLD)
                        .text_color(theme.studio.ink)
                        .child(format!("Your {year} recap")),
                )
                .child(
                    div()
                        .truncate()
                        .typeset(14., 20., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child("Your artists, your minutes, your year — told in a few slides."),
                ),
        )
        .child(
            div()
                .id("open-recap")
                .h(px(32.))
                .px(px(12.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.studio.line_strong)
                .flex()
                .items_center()
                .cursor_pointer()
                .typeset(14., 20., FontWeight::MEDIUM)
                .on_click(cx.listener(|shell, _, _, cx| {
                    shell.notice = Some("The annual recap is not ported yet.".into());
                    cx.notify();
                }))
                .child("Open"),
        )
        .child(
            icon_button("hide-recap", icons::X, 28., 16., theme)
                .absolute()
                .top(px(12.))
                .right(px(12.))
                .on_click(cx.listener(|shell, _, _, cx| {
                    shell.show_wrapped = false;
                    cx.notify();
                })),
        )
}

/// The Studio wave accelerates with the mood under a common soft envelope.
fn mood_wave(cycles: f32) -> [f32; 14] {
    std::array::from_fn(|index| {
        let x = index as f32 / 13.;
        let phase = x * std::f32::consts::PI;
        let swing = (phase * cycles + 0.4).sin().abs();
        16. * (0.25 + 0.75 * swing * (0.55 + 0.45 * phase.sin()))
    })
}

#[cfg(test)]
#[test]
fn mood_wave_has_distinct_profiles() {
    let waves = [2., 1.5, 4., 5., 1.].map(mood_wave);
    for (index, wave) in waves.iter().enumerate() {
        assert!(wave.iter().all(|height| (4. ..=16.).contains(height)));
        assert!(!waves[..index].contains(wave));
    }
}

fn mood(shell: &Shell, width: f32, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    let entries = [
        (
            "Focus",
            "Calm tempos for deep work",
            icons::BRAIN,
            0x201c2b,
            0xb085ff,
            2.,
            Some(214),
        ),
        (
            "Chill",
            "Easy listening for winding down",
            icons::COFFEE,
            0x2b2316,
            0xe8a43d,
            1.5,
            Some(154),
        ),
        (
            "Workout",
            "Steady pace to keep moving",
            icons::DUMBBELL,
            0x251b1e,
            0xf65b7a,
            4.,
            None,
        ),
        (
            "Party",
            "Danceable tempos, high energy",
            icons::SPARKLES,
            0x241a26,
            0xe25add,
            5.,
            None,
        ),
        (
            "Sleep",
            "Very slow and quiet for falling asleep",
            icons::MOON,
            0x17232b,
            0x51ace5,
            1.,
            None,
        ),
    ];
    let cols = if width < 800. { 3 } else { 5 };
    div()
        .child(
            div()
                .h(px(32.))
                .mb(px(16.))
                .flex()
                .justify_between()
                .items_center()
                .child(section("Mood radio", theme))
                .child(
                    div()
                        .typeset(12., 16., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .flex()
                        .items_center()
                        .gap(px(20.))
                        .child("Ranked by tempo, loudness and genre")
                        .child(
                            icon_button(
                                "mood-settings",
                                icons::SLIDERS_HORIZONTAL,
                                32.,
                                16.,
                                theme,
                            )
                            .on_click(cx.listener(
                                |shell, _, _, cx| {
                                    shell.notice = Some("Mood analysis is not ported yet.".into());
                                    cx.notify();
                                },
                            )),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .children(entries.chunks(cols).map(|items| {
                    div().flex().gap(px(12.)).children(items.iter().map(
                        |&(label, desc, glyph, bg, tint, cycles, count)| {
                            let tint = gpui::rgb(tint);
                            let disabled = count.is_none() || !shell.player.reference;
                            div()
                                .id(label)
                                .w(px((width - (cols - 1) as f32 * 12.) / cols as f32))
                                .h(px(160.5))
                                .p(px(16.))
                                .rounded(px(12.))
                                .border_1()
                                .border_color(theme.studio.line)
                                .bg(if theme.mode() == crate::theme::ThemeMode::Dark {
                                    gpui::rgb(bg)
                                } else {
                                    theme.studio.surface
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    shell.notice = Some("Mood analysis is not ported yet.".into());
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .justify_between()
                                        .items_center()
                                        .mb(px(12.))
                                        .text_color(tint.opacity(if disabled { 0.5 } else { 1. }))
                                        .child(
                                            div()
                                                .size(px(32.))
                                                .rounded(px(8.))
                                                .bg(tint.opacity(0.14))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(icon(glyph, 16.)),
                                        )
                                        .child(
                                            div()
                                                .w(px(56.))
                                                .h(px(16.))
                                                .flex()
                                                .items_center()
                                                .justify_end()
                                                .gap(px(2.))
                                                .children(mood_wave(cycles).map(|height| {
                                                    div()
                                                        .w(px(2.))
                                                        .flex_shrink_0()
                                                        .rounded_full()
                                                        .h(px(height))
                                                        .bg(tint.opacity(0.70))
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .typeset(14., 20., FontWeight::SEMIBOLD)
                                        .text_color(theme.studio.ink)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .mt(px(2.))
                                        .min_h(px(32.))
                                        .typeset(12., 16., FontWeight::NORMAL)
                                        .text_color(theme.studio.ink_2)
                                        .line_clamp(2)
                                        .child(desc),
                                )
                                .child(
                                    div()
                                        .mt(px(12.))
                                        .truncate()
                                        .typeset(11., 16.5, FontWeight::MEDIUM)
                                        .text_color(theme.studio.ink_3)
                                        .child(if !disabled {
                                            format!("{} tracks", count.unwrap_or_default())
                                        } else if shell.player.reference {
                                            "Not enough analysed tracks".into()
                                        } else {
                                            "Analysis unavailable".into()
                                        }),
                                )
                        },
                    ))
                })),
        )
}

fn section_tracks(
    title: &str,
    ids: &[usize],
    shell: &Shell,
    width: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let size = ((width - 80.) / 5.).clamp(100., 208.);
    div()
        .child(section(title, theme))
        .child(
            div()
                .mt(px(16.))
                .flex()
                .gap(px(20.))
                .children(ids.iter().take(5).map(|&id| {
                    let track = &shell.library.tracks[id];
                    div()
                        .id(("home-track", id))
                        .w(px(size))
                        .cursor_pointer()
                        .on_click(
                            cx.listener(move |shell, _, _, cx| shell.play_queue(vec![id], id, cx)),
                        )
                        .child(cover(track.cover.as_deref(), size, 16., theme))
                        .child(
                            div()
                                .mt(px(8.))
                                .truncate()
                                .typeset(14., 20., FontWeight::SEMIBOLD)
                                .text_color(theme.studio.ink)
                                .child(track.title.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .typeset(12., 16., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(format!(
                                    "{} · {}",
                                    track.artist_display(),
                                    count(1, "track")
                                )),
                        )
                })),
        )
}
