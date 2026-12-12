//! The column on the left (`Sidebar.tsx`, as `studio.css` draws it): the
//! brand, the profile, the navigation that stays pinned, and under it the
//! sections that scroll — the library, the playlists.

use gpui::{
    div, px, AnyElement, Context, FontWeight, IntoElement, ParentElement,
    StatefulInteractiveElement as _, Styled,
};
use gpui::{prelude::FluentBuilder as _, InteractiveElement as _};

use super::{LibraryTab, Menu, Shell, ViewId};
use crate::assets::icons;
use crate::theme::{type_role, Theme};
use crate::ui::{icon, tracked, StudioStyled as _};

/// `w-64`: the sidebar at full width, its border included.
pub const WIDTH: f32 = 256.0;

pub fn render(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    let rtl = shell.language().is_rtl();
    div()
        .w(px(WIDTH))
        .flex_shrink_0()
        .h_full()
        .flex()
        .flex_col()
        .bg(theme.studio.surface)
        .when(rtl, |el| el.border_l_1())
        .when(!rtl, |el| el.border_r_1())
        .border_color(theme.zinc_mode(2, 8))
        .text_color(theme.studio.ink_2)
        .child(brand(shell, theme, cx))
        .child(pinned(shell, theme, cx))
        .child(sections(shell, theme, cx))
}

/// The brand and the profile: `p-6 pb-2` under the column's own rule.
fn brand(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    div()
        .px(px(24.0))
        .pt(px(24.0))
        .pb(px(8.0))
        .flex()
        .flex_col()
        .child(
            // `mb-6` tightened to 1.25 rem, 1.0625 rem set at −0.01 em.
            div()
                .flex()
                .items_center()
                .mb(px(20.0))
                .child(
                    icon(icons::WAVEFLOW_LOGO, 28.0)
                        .flex_shrink_0()
                        .text_color(theme.accent_mode(5, 4)),
                )
                .child(div().ml(px(8.0)).child(tracked(
                    "WaveFlow",
                    -0.17,
                    theme.studio.ink,
                    17.0,
                    23.8,
                    FontWeight::BOLD,
                ))),
        )
        .child(profile(shell, theme, cx))
}

/// The profile as one compact row: its avatar, its name, its colour as a dot.
fn profile(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    div()
        .id("sidebar-profile")
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.zinc_mode(2, 7))
        .bg(theme.zinc_mode(1, 8).opacity(0.5))
        .text_color(theme.zinc_mode(7, 2))
        .hover(move |style| style.bg(theme.zinc_mode(1, 7)))
        .cursor_pointer()
        .on_click(cx.listener(|shell, _, _, cx| shell.toggle_menu(Menu::Profile, cx)))
        .child(
            div()
                .flex()
                .items_center()
                .min_w_0()
                .child(avatar(shell, false))
                .child(
                    div()
                        .ml(px(12.0))
                        .typeset(
                            type_role::BODY,
                            type_role::BODY_LINE,
                            type_role::BODY_WEIGHT,
                        )
                        .child(shell.profile.name.clone()),
                ),
        )
        .child(
            div()
                .w(px(8.0))
                .h(px(8.0))
                .rounded_full()
                .bg(gpui::Rgba::from(shell.profile.color))
                .flex_shrink_0(),
        )
}

/// The profile's initial in its colour: `ProfileAvatar` at `w-6 h-6`.
pub fn avatar(shell: &Shell, large: bool) -> impl IntoElement {
    avatar_sized(shell, if large { 56. } else { 24. })
}

pub(super) fn avatar_sized(shell: &Shell, size: f32) -> impl IntoElement {
    use gpui::{img, ObjectFit, StyledImage as _};
    let preview = shell.preferences.avatar.clone();
    let path = shell.settings.avatar.as_deref();
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded_full()
        .bg(gpui::Rgba::from(shell.profile.color))
        .overflow_hidden()
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .text_color(super::WHITE)
        .typeset(
            (size * 0.44).max(12.),
            (size * 0.54).max(16.),
            FontWeight::BOLD,
        )
        .child(shell.profile.name.chars().next().unwrap_or('?').to_string())
        .children(preview.clone().map(|image| {
            img(image)
                .absolute()
                .inset_0()
                .size_full()
                .object_fit(ObjectFit::Cover)
        }))
        .children(path.filter(|_| preview.is_none()).map(|path| {
            img(path)
                .absolute()
                .inset_0()
                .size_full()
                .object_fit(ObjectFit::Cover)
        }))
}

/// The navigation that stays pinned: `px-4 pt-4 pb-2`, its rows 1 px apart.
fn pinned(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    let rows = [
        (icons::HOUSE, ViewId::Home),
        (icons::RADIO, ViewId::WebRadio),
        (icons::PODCAST, ViewId::Podcasts),
        (icons::RADAR, ViewId::ReleaseRadar),
        (icons::PUZZLE, ViewId::Extensions),
    ];
    div()
        .flex_shrink_0()
        .px(px(16.0))
        .pt(px(8.0))
        .pb(px(8.0))
        .flex()
        .flex_col()
        .children(
            rows.iter()
                .enumerate()
                .filter(|(_, (_, view))| match view {
                    ViewId::WebRadio => shell.extension_enabled(super::network::WEB_RADIO),
                    ViewId::ReleaseRadar => shell.extension_enabled(super::network::RELEASE_RADAR),
                    _ => true,
                })
                .map(|(index, (path, view))| {
                    let last = index + 1 == rows.len();
                    nav_item(path, view.clone(), last, shell, theme, cx)
                }),
        )
        .children(shell.server_client().map(|_| {
            nav_item(
                icons::DATABASE,
                super::remote_music::initial(),
                true,
                shell,
                theme,
                cx,
            )
        }))
}

/// One row of the navigation (`NavItem` under Studio): 2 rem at least, its
/// icon at 18 px, its label at 0.875 rem.
///
/// The open row is a tone up, in the ink, its icon in the accent and the
/// accent as a 2 px edge on its start side — the edge drawn inside the
/// row's rounded frame, as an inset shadow is.
#[allow(clippy::too_many_arguments)]
fn nav_item(
    path: &'static str,
    view: ViewId,
    last: bool,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let studio = &theme.studio;
    let active = shell.is_open(&view)
        || (view == ViewId::Podcasts
            && matches!(
                shell.view(),
                ViewId::PodcastChannel(_)
                    | ViewId::ServerPodcastChannel(_)
                    | ViewId::PodcastEpisode { .. }
            ));
    let active = active
        || (matches!(view, ViewId::ServerMusic(_))
            && matches!(shell.view(), ViewId::ServerMusic(_)));
    let rtl = shell.language().is_rtl();
    let label = view.localized_label(shell.language());
    let tone = studio.tone;
    let ink = studio.ink;
    div()
        .id(view.label())
        .w_full()
        .h(px(32.0))
        .relative()
        .overflow_hidden()
        .flex()
        .items_center()
        .px(px(12.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .when(!last, |row| row.mb(px(1.0)))
        .text_color(if active { ink } else { studio.ink_2 })
        .when(active, |row| row.bg(studio.tone_strong))
        .when(!active, |row| {
            row.hover(move |style| style.bg(tone).text_color(ink))
        })
        .cursor_pointer()
        .children(active.then(|| {
            div()
                .absolute()
                .when(rtl, |el| el.right_0())
                .when(!rtl, |el| el.left_0())
                .top_0()
                .bottom_0()
                .w(px(2.))
                .bg(studio.accent)
        }))
        .on_click(cx.listener(move |shell, _, _, cx| shell.go(view.clone(), cx)))
        .child(
            div()
                .w_full()
                .flex()
                .when(rtl, |el| el.flex_row_reverse())
                .gap(px(12.0))
                .items_center()
                .child(icon(path, 18.0).text_color(if active {
                    studio.accent_text
                } else {
                    theme.zinc(4)
                }))
                .child(
                    div()
                        .typeset(
                            type_role::BODY,
                            type_role::BODY_LINE,
                            if active {
                                type_role::BODY_WEIGHT
                            } else {
                                FontWeight::NORMAL
                            },
                        )
                        .child(label.to_string()),
                ),
        )
        .into_any_element()
}

/// What scrolls under the pinned navigation: the library, the playlists.
fn sections(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    let language = shell.language();
    let library = [
        LibraryTab::Tracks,
        LibraryTab::Albums,
        LibraryTab::Artists,
        LibraryTab::Genres,
        LibraryTab::Years,
        LibraryTab::Folders,
    ];
    div()
        .id("sidebar-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(16.0))
        .pb(px(16.0))
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(section(
            language.text("sidebar.myMusic.title", "My music"),
            language.is_rtl(),
            [
                action(icons::CIRCLE_PLAY, "Play without importing", theme),
                super::super::ui::icon_button("import-sidebar", icons::FOLDER, 18., 14., theme)
                    .on_click(cx.listener(|shell, _, _, cx| shell.choose_folder(cx)))
                    .into_any_element(),
            ],
            library
                .iter()
                .enumerate()
                .map(|(index, &tab)| {
                    let last = index + 1 == library.len();
                    library_row(tab, last, shell, theme, cx)
                })
                .collect(),
            theme,
        ))
        .child(section(
            language.text("sidebar.playlistSection.title", "Playlists"),
            language.is_rtl(),
            [
                action_button(icons::UPLOAD, theme)
                    .on_click(cx.listener(|shell, _, _, cx| shell.import_playlist(cx)))
                    .into_any_element(),
                action_button(icons::SPARKLES, theme)
                    .on_click(
                        cx.listener(|shell, _, window, cx| shell.new_smart_playlist(window, cx)),
                    )
                    .into_any_element(),
                action_button(icons::PLUS, theme)
                    .on_click(cx.listener(|shell, _, window, cx| shell.new_playlist(window, cx)))
                    .into_any_element(),
            ],
            playlist_rows(shell, theme, cx),
            theme,
        ))
}

fn playlist_rows(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Vec<AnyElement> {
    let lists = &shell.settings.playlists;
    let mut rows = vec![
        sidebar_row(
            (icons::HEART, 0x51042499, 0xfb64b6, 0xfce7f3ff, 0xf6339a),
            ViewId::Liked,
            super::views::count(shell.settings.liked.len(), "track"),
            shell.is_open(&ViewId::Liked),
            false,
            None,
            shell.language(),
            theme,
            cx,
        ),
        sidebar_row(
            (icons::CLOCK, 0x16245699, 0x51a2ff, 0xdbeafeff, 0x2b7fff),
            ViewId::Recent,
            super::views::count(
                shell.settings.recent.len() + shell.server_recent_track_count(),
                "track",
            ),
            shell.is_open(&ViewId::Recent),
            lists.is_empty(),
            None,
            shell.language(),
            theme,
            cx,
        ),
    ];
    rows.extend(lists.iter().enumerate().map(|(index, list)| {
        let view = ViewId::Playlist(list.id);
        sidebar_row(
            super::playlist_ui::TILE,
            view.clone(),
            super::views::count(list.tracks.len(), "track"),
            shell.is_open(&view),
            index + 1 == lists.len(),
            Some((
                &list.name,
                list.id,
                super::playlist_ui::list_artwork(list, &shell.library, 32., theme),
            )),
            shell.language(),
            theme,
            cx,
        )
    }));
    rows
}

/// A titled block of rows (`data-sidebar-section`): the title in capitals
/// with the section's actions at its end.
fn section<const N: usize>(
    title: &str,
    rtl: bool,
    actions: [AnyElement; N],
    rows: Vec<AnyElement>,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .when(rtl, |el| el.flex_row_reverse())
                .items_center()
                .justify_between()
                .px(px(10.0))
                .mb(px(4.0))
                .text_color(theme.studio.ink_3)
                .child(tracked(
                    title.to_uppercase(),
                    type_role::LABEL_TRACKING,
                    theme.studio.ink_3,
                    type_role::LABEL,
                    type_role::LABEL_LINE,
                    type_role::LABEL_WEIGHT,
                ))
                .child(div().flex().items_center().gap(px(4.0)).children(actions)),
        )
        .children(rows)
}

/// One of a title's actions: a 14 px icon in an 18 px button.
fn action(path: &'static str, _label: &str, theme: &Theme) -> AnyElement {
    action_button(path, theme).into_any_element()
}

fn action_button(path: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let rest = theme.zinc(4);
    let hover = theme.accent_mode(5, 5);
    div()
        .id(path)
        .p(px(2.0))
        .rounded(px(4.0))
        .text_color(rest)
        .hover(move |style| style.text_color(hover))
        .cursor_pointer()
        .child(icon(path, 14.0))
}

/// A playlist row (`SidebarRow`): its cover or tile at 32 px, the name over
/// a second line, 1 px above the next.
#[allow(clippy::too_many_arguments)]
fn sidebar_row(
    tile: (&'static str, u32, u32, u32, u32),
    view: ViewId,
    subtext: String,
    active: bool,
    last: bool,
    custom: Option<(&str, u64, gpui::Div)>,
    language: &'static crate::localization::Language,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let (label, key, custom_tile) = match custom {
        Some((label, id, tile)) => (
            label,
            gpui::ElementId::from(("sidebar-playlist", id)),
            Some(tile),
        ),
        None => (
            view.localized_label(language),
            gpui::ElementId::from(view.label()),
            None,
        ),
    };
    let zinc = theme.studio.zinc;
    let hover = theme.zinc_mode(1, 8).opacity(0.5);
    div()
        .id(key)
        .relative()
        .overflow_hidden()
        .when(active, |row| row.bg(theme.studio.tone_strong))
        .children(active.then(|| {
            div()
                .absolute()
                .when(language.is_rtl(), |el| el.right_0())
                .when(!language.is_rtl(), |el| el.left_0())
                .top_0()
                .bottom_0()
                .w(px(2.))
                .bg(theme.studio.accent)
        }))
        .on_click(cx.listener(move |shell, _, _, cx| shell.go(view.clone(), cx)))
        .w_full()
        .flex()
        .gap(px(12.))
        .when(language.is_rtl(), |el| el.flex_row_reverse().text_right())
        .items_center()
        .p(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .when(!last, |row| row.mb(px(1.0)))
        .when(!active, |row| row.hover(move |style| style.bg(hover)))
        .cursor_pointer()
        .child(custom_tile.unwrap_or_else(|| {
            div()
                .w(px(32.0))
                .h(px(32.0))
                .flex_shrink_0()
                .rounded(px(8.0))
                .bg(gpui::rgba(
                    if theme.mode() == crate::theme::ThemeMode::Dark {
                        tile.1
                    } else {
                        tile.3
                    },
                ))
                .flex()
                .items_center()
                .justify_center()
                .text_color(gpui::rgb(
                    if theme.mode() == crate::theme::ThemeMode::Dark {
                        tile.2
                    } else {
                        tile.4
                    },
                ))
                .child(icon(tile.0, 16.0))
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(if active {
                    theme.accent_mode(7, 4)
                } else {
                    theme.zinc_mode(8, 2)
                })
                .typeset(
                    type_role::BODY,
                    type_role::BODY_LINE,
                    type_role::BODY_WEIGHT,
                )
                .child(div().truncate().child(label.to_string()))
                .child(
                    div()
                        .typeset(11.0, 16.5, FontWeight::NORMAL)
                        .text_color(zinc[5])
                        .truncate()
                        .child(subtext.to_string()),
                ),
        )
        .into_any_element()
}

/// A row of the library's tabs: a navigation row, open on its own page.
fn library_row(
    tab: LibraryTab,
    last: bool,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    nav_item(tab.icon(), ViewId::Library(tab), last, shell, theme, cx)
}
