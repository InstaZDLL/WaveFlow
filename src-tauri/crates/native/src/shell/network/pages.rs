use super::{button, empty, message, Request, Shell};
use crate::{
    assets::icons,
    online::radar,
    theme::Theme,
    ui::{icon, StudioStyled as _},
};
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight};
use std::collections::HashSet;

pub(super) fn page_heading(
    glyph: &'static str,
    title: &'static str,
    subtitle: &'static str,
    ink: gpui::Rgba,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(24.))
        .min_w_0()
        .flex_1()
        .child(
            div()
                .size(px(96.))
                .rounded(px(18.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(ink.opacity(0.15))
                .text_color(ink)
                .child(icon(glyph, 44.)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(3.))
                .child(
                    div()
                        .typeset(11., 16., FontWeight::SEMIBOLD)
                        .text_color(theme.studio.ink_3)
                        .child(if glyph == icons::RADAR {
                            "NEW RELEASES"
                        } else {
                            "EXTENSIONS"
                        }),
                )
                .child(
                    div()
                        .typeset(36., 40., FontWeight::BOLD)
                        .text_color(theme.studio.ink)
                        .child(title),
                )
                .child(
                    div()
                        .typeset(14., 20., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(subtitle),
                ),
        )
}

fn offline_notice(text: &'static str, theme: &Theme) -> Div {
    let (ink, bg) = if theme.mode() == crate::theme::ThemeMode::Dark {
        (0xffd230, 0x4b2909)
    } else {
        (0x854d0e, 0xfde68a)
    };
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(16.))
        .min_h(px(33.))
        .typeset(13., 18., FontWeight::NORMAL)
        .text_color(gpui::rgb(ink))
        .bg(gpui::rgb(bg).opacity(0.45))
        .child(icon(icons::TRIANGLE_EXCLAMATION_POINT, 16.))
        .child(text)
}

pub(in crate::shell) fn radar_page(
    shell: &Shell,
    theme: &Theme,
    width: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let offline = shell.settings.offline;
    let busy = matches!(shell.network.radar, Request::Pending);
    let artist_count = radar::artists(&shell.library).len();
    let mut seen = HashSet::new();
    let releases: Vec<_> = shell
        .settings
        .radar_releases
        .iter()
        .filter(|r| shell.library.artists.contains_key(&r.artist) && seen.insert(r.id.as_str()))
        .collect();
    let local_count = releases
        .iter()
        .filter(|release| shell.network.radar_local.contains_key(&release.id))
        .count();
    let filter = shell.network.radar_filter;
    let available = !offline && !busy && artist_count > 0;
    let blue = gpui::rgb(0x008eac);
    let current_status = match &shell.network.radar {
        Request::Ready(text) => Some(message(text.clone(), icons::RADAR, theme)),
        Request::Failed(error) => Some(message(
            error.clone(),
            icons::TRIANGLE_EXCLAMATION_POINT,
            theme,
        )),
        _ if !shell.settings.radar_pending.is_empty() && !busy => Some(message(
            "A previous search can be resumed.",
            icons::RADAR,
            theme,
        )),
        _ => None,
    };
    let checked = shell
        .settings
        .radar_checked
        .as_ref()
        .map(|date| format!(" · Last checked {date}"))
        .unwrap_or_default();
    let size = 188_f32.min(width);
    div().flex().flex_col().gap(px(24.))
        .child(div().flex().items_start().gap(px(24.))
            .child(div().size(px(96.)).rounded(px(16.)).bg(gpui::rgb(0x00c2e0).opacity(0.12))
                .text_color(gpui::rgb(0x00c2e0)).flex().items_center().justify_center().child(icon(icons::RADAR, 44.)))
            .child(div().flex().flex_col().gap(px(3.))
                .child(crate::ui::tracked("NEW RELEASES", 1., theme.studio.ink_3, 10., 15., FontWeight::BOLD))
                .child(div().typeset(36., 42., FontWeight::BOLD).text_color(theme.studio.ink).child("Release Radar"))
                .child(div().typeset(14., 20., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                    .child("Recent releases from the artists in your library, from MusicBrainz."))
                .child(div().typeset(12., 18., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                    .child(format!("Artists followed: {artist_count}{checked}")))))
        .child(div().flex().flex_wrap().gap(px(8.))
            .child(button("radar-refresh", if busy { "Finding releases…" } else { "Find new releases" }, icons::RADAR, true, available, theme)
                .h(px(36.)).rounded_full().bg(blue)
                .when(available, |el| el.on_click(cx.listener(|shell, _, _, cx| shell.refresh_radar(false, cx)))))
            .child(button("radar-recheck", "Check everything again", icons::REFRESH_CW, false, available, theme)
                .h(px(36.)).rounded_full()
                .when(available, |el| el.on_click(cx.listener(|shell, _, _, cx| shell.refresh_radar(true, cx))))))
        .children(offline.then(|| offline_notice("Offline mode. Previously found releases remain available.", theme).h(px(44.))))
        .children(current_status)
        .child(div().flex().gap(px(8.)).children([
            ("All", releases.len()), ("In your library", local_count), ("Discovered", releases.len() - local_count),
        ].into_iter().enumerate().map(|(i, (label, count))| {
            div().id(("radar-filter", i)).flex().items_center().gap(px(5.)).px(px(12.)).h(px(30.))
                .rounded_full().cursor_pointer().typeset(12., 18., FontWeight::SEMIBOLD)
                .bg(if i == filter { blue } else { theme.studio.tone_strong })
                .text_color(if i == filter { super::super::WHITE } else { theme.studio.ink_2 })
                .child(label).child(count.to_string())
                .on_click(cx.listener(move |shell, _, _, cx| { shell.network.radar_filter = i; cx.notify(); }))
        })))
        .when(releases.is_empty(), |el| el.child(
            if busy {
                empty(icons::RADAR, "Finding releases…", "Checking MusicBrainz for artists in your library.", theme)
            } else if artist_count == 0 {
                empty(icons::RADAR, "No library artists yet", "Add music to your library to find recent releases.", theme)
            } else if shell.settings.radar_checked.is_some() {
                empty(icons::RADAR, "No recent releases found", "Run another search as new releases are added to MusicBrainz.", theme)
            } else {
                empty(icons::RADAR, "Welcome to Release Radar", "Find recent releases from the artists in your library.", theme)
            }
        ))
        .when((filter == 1 && local_count == 0 || filter == 2 && releases.len() == local_count) && !releases.is_empty(), |el| {
            el.child(empty(icons::DISC, "No releases in this filter", "Choose All to see the full list.", theme))
        })
        .child(div().flex().flex_wrap().gap(px(20.)).children(releases.into_iter().filter(|release| {
            let local = shell.network.radar_local.contains_key(&release.id);
            filter == 0 || filter == 1 && local || filter == 2 && !local
        }).enumerate().map(|(i, release)| release_card(i, release, size, shell, theme, cx))))
        .child(div().mt(px(18.)).typeset(11., 17., FontWeight::NORMAL).text_color(theme.studio.ink_3)
            .child("Information: MusicBrainz · Covers: Cover Art Archive"))
        .into_any_element()
}

fn release_card(
    i: usize,
    release: &radar::Release,
    size: f32,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    use crate::ui::artwork;
    let local = shell.network.radar_local.get(&release.id);
    let local_cover = local
        .and_then(|queue| queue.first())
        .and_then(|&id| shell.library.tracks.get(id))
        .and_then(|track| track.cover.as_deref());
    let archive_cover = radar::cover(&release.id);
    let href = waveflow_core::release_radar::musicbrainz_url(&release.id);
    let link = !shell.settings.offline && radar::valid_release_id(&release.id);
    let clickable = local.is_some() || link;
    let ink = theme.studio.accent_text;
    let queue = local.cloned();
    div()
        .w(px(size))
        .flex()
        .flex_col()
        .gap(px(3.))
        .min_w_0()
        .child(
            div()
                .id(("radar-card", i))
                .group("radar-card")
                .relative()
                .when(clickable, |el| {
                    el.cursor_pointer()
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if let Some(queue) = &queue {
                                if let Some(&id) = queue.first() {
                                    shell.play_queue(queue.clone(), id, cx);
                                }
                            } else if link {
                                cx.open_url(&href);
                            }
                        }))
                })
                .child(artwork(
                    local_cover.or(archive_cover.as_deref()),
                    size,
                    16.,
                    icons::DISC,
                    theme,
                ))
                .children(clickable.then(|| {
                    div()
                        .absolute()
                        .right(px(12.))
                        .bottom(px(12.))
                        .size(px(40.))
                        .rounded_full()
                        .bg(super::super::WHITE)
                        .text_color(gpui::rgb(0x18181b))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.)
                        .group_hover("radar-card", |el| el.opacity(1.))
                        .child(icon(
                            if local.is_some() {
                                icons::PLAY
                            } else {
                                icons::ARROW_UP_RIGHT
                            },
                            18.,
                        ))
                })),
        )
        .child(
            div()
                .mt(px(5.))
                .truncate()
                .text_color(theme.studio.ink)
                .typeset(14., 20., FontWeight::SEMIBOLD)
                .child(release.title.clone()),
        )
        .child(
            div()
                .truncate()
                .text_color(theme.studio.ink_3)
                .typeset(12., 18., FontWeight::NORMAL)
                .child(if release.credit.is_empty() {
                    release.artist.clone()
                } else {
                    release.credit.clone()
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .typeset(11., 16., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(release.date.clone())
                .children(release.kind.as_ref().map(|kind| {
                    div()
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(theme.studio.tone_strong)
                        .child(kind.clone())
                })),
        )
        .child(
            div()
                .text_color(ink)
                .typeset(11., 18., FontWeight::SEMIBOLD)
                .child(if local.is_some() {
                    "In your library · play"
                } else {
                    "Discovered · view on MusicBrainz"
                }),
        )
}
