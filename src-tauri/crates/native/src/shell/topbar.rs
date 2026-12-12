use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, IntoElement, Window};

use super::{Menu, Shell, ViewId};
use crate::{
    assets::icons,
    theme::{Accents, Theme, ThemeMode},
    ui::{icon, icon_button, StudioStyled as _},
};

pub fn render(
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
    window: &Window,
) -> impl IntoElement {
    let language = shell.language();
    let rtl = language.is_rtl();
    let bar = |id, path| {
        icon_button(id, path, 32., 18., theme)
            .bg(theme.zinc_mode(0, 8))
            .border_1()
            .border_color(theme.studio.line_strong)
    };
    let dark = theme.mode() == ThemeMode::Dark;
    let has_search = !shell.search.is_empty();
    let search_focused = shell.search_focus.is_focused(window);
    let profile = div()
        .id("profile-menu")
        .h(px(32.))
        .w(px(112.))
        .px(px(5.))
        .pr(px(8.))
        .gap(px(8.))
        .flex()
        .when(rtl, |el| el.flex_row_reverse())
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .bg(theme.zinc_mode(0, 8))
        .border_1()
        .border_color(theme.studio.line_strong)
        .typeset(14., 20., FontWeight::MEDIUM)
        .text_color(theme.zinc_mode(8, 2))
        .on_click(cx.listener(|shell, _, _, cx| shell.toggle_menu(Menu::Profile, cx)))
        .child(super::sidebar::avatar(shell, false))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .child(shell.profile.name.clone()),
        )
        .child(icon(
            if shell.menu == Some(Menu::Profile) {
                icons::CHEVRON_UP
            } else {
                icons::CHEVRON_DOWN
            },
            14.,
        ));
    div()
        .relative()
        .h(px(56.))
        .flex_shrink_0()
        .w_full()
        .px(px(20.))
        .flex()
        .when(rtl, |el| el.flex_row_reverse())
        .items_center()
        .justify_between()
        .bg(theme.studio.canvas)
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(1.))
                .bg(theme.studio.line),
        )
        .child(
            div()
                .flex()
                .gap(px(8.))
                .when(rtl, |el| el.flex_row_reverse())
                .child(
                    bar("toggle-sidebar", icons::PANEL_LEFT_CLOSE).on_click(cx.listener(
                        |shell, _, _, cx| {
                            shell.sidebar_open = !shell.sidebar_open;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    bar(
                        "back",
                        if rtl {
                            icons::CHEVRON_RIGHT
                        } else {
                            icons::CHEVRON_LEFT
                        },
                    )
                    .when(!shell.can_go_back(), |el| el.text_color(theme.zinc(6)))
                    .on_click(cx.listener(|shell, _, _, cx| shell.back(cx))),
                )
                .child(
                    bar(
                        "forward",
                        if rtl {
                            icons::CHEVRON_LEFT
                        } else {
                            icons::CHEVRON_RIGHT
                        },
                    )
                    .when(!shell.can_go_forward(), |el| el.text_color(theme.zinc(6)))
                    .on_click(cx.listener(|shell, _, _, cx| shell.forward(cx))),
                ),
        )
        .child(
            div()
                .id("search")
                .relative()
                .track_focus(&shell.search_focus)
                .flex_1()
                .max_w(px(576.))
                .min_w_0()
                .mx(px(24.))
                .h(px(36.))
                .flex()
                .when(rtl, |el| el.flex_row_reverse())
                .items_center()
                .pl(px(12.))
                .pr(px(6.))
                .gap(px(8.))
                .border_1()
                .border_color(if search_focused {
                    theme.studio.accent
                } else {
                    theme.studio.line
                })
                .rounded(px(8.))
                .bg(if search_focused {
                    theme.studio.accent_soft
                } else {
                    theme.studio.field
                })
                .text_color(theme.studio.ink_3)
                .on_key_down(cx.listener(Shell::search_key))
                .child(
                    div()
                        .id("search-input")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .when(rtl, |el| el.flex_row_reverse())
                        .items_center()
                        .gap(px(8.))
                        .cursor_text()
                        .on_click(cx.listener(|shell, _, window, cx| {
                            shell.search_focus.focus(window, cx);
                            cx.notify();
                        }))
                        .child(icon(icons::SEARCH, 16.).flex_shrink_0())
                        .child(
                            div()
                                .typeset(14., 20., FontWeight::NORMAL)
                                .truncate()
                                .min_w_0()
                                .text_color(if has_search {
                                    theme.studio.ink
                                } else {
                                    theme.zinc(5)
                                })
                                .child(if has_search {
                                    shell.search.clone()
                                } else {
                                    language
                                        .text(
                                            "topbar.search.placeholder",
                                            "Search for a track, an artist, an album…",
                                        )
                                        .into()
                                }),
                        )
                        .children(search_focused.then(|| {
                            div()
                                .w(px(1.))
                                .h(px(15.))
                                .bg(theme.studio.ink)
                                .flex_shrink_0()
                        })),
                )
                .child(
                    icon_button("advanced", icons::SLIDERS_HORIZONTAL, 28., 16., theme).on_click(
                        cx.listener(|shell, _, _, cx| shell.toggle_menu(Menu::Filters, cx)),
                    ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(16.))
                .child(
                    bar("whats-new", icons::MEGAPHONE).on_click(
                        cx.listener(|shell, _, _, cx| shell.toggle_menu(Menu::WhatsNew, cx)),
                    ),
                )
                .child(
                    div()
                        .id("theme-toggle")
                        .h(px(32.))
                        .w(px(56.))
                        .px(px(4.))
                        .relative()
                        .flex()
                        .items_center()
                        .when(dark, |p| p.justify_end())
                        .rounded_full()
                        .cursor_pointer()
                        .border_1()
                        .border_color(theme.studio.line_strong)
                        .bg(theme.zinc_mode(0, 8))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            let pair = shell.theme.preset.pair.unwrap_or("default-dark");
                            shell.set_theme(pair, cx);
                        }))
                        .child(
                            div()
                                .size(px(24.))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(if dark {
                                    theme.zinc(7)
                                } else {
                                    gpui::Rgba::from(theme.preset.surface_light_elevated)
                                })
                                .text_color(gpui::Rgba::from(Accents::YELLOW_400.rgb()))
                                .child(icon(if dark { icons::MOON } else { icons::SUN }, 14.)),
                        ),
                )
                .child(profile),
        )
}

pub fn menu(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Option<AnyElement> {
    let rtl = shell.language().is_rtl();
    let menu = match shell.menu? {
        Menu::Profile => super::profile_views::menu(shell, theme, cx),
        Menu::Filters => div().child("Search filters").child(
            menu_row(
                "lossless-only",
                if shell.lossless_only {
                    "✓  Lossless only"
                } else {
                    "Lossless only"
                },
                theme,
            )
            .on_click(cx.listener(|shell, _, _, cx| {
                shell.lossless_only = !shell.lossless_only;
                shell.go(ViewId::Search, cx);
                shell.menu = None;
                cx.notify();
            })),
        ),
        Menu::WhatsNew => div()
            .child("WaveFlow Native")
            .child("Studio experiment · local library"),
        _ => return None,
    };
    Some(
        div()
            .id("topbar-popup")
            .occlude()
            .on_mouse_down_out(
                cx.listener(|shell, event: &gpui::MouseDownEvent, window, cx| {
                    let top = if shell.client_chrome { 88. } else { 56. };
                    let in_sidebar = if shell.language().is_rtl() {
                        event.position.x > window.viewport_size().width - px(super::sidebar::WIDTH)
                    } else {
                        event.position.x < px(super::sidebar::WIDTH)
                    };
                    if matches!(
                        shell.menu,
                        Some(Menu::Profile | Menu::Filters | Menu::WhatsNew)
                    ) && event.button == gpui::MouseButton::Left
                        && event.position.y > px(top)
                        && !(shell.sidebar_open && in_sidebar && event.position.y < px(top + 54.))
                    {
                        shell.menu = None;
                        cx.notify();
                    }
                }),
            )
            .absolute()
            .when(rtl, |el| el.left(px(20.)))
            .when(!rtl, |el| el.right(px(20.)))
            .top(px(53.))
            .w(px(224.))
            .p(px(if shell.menu == Some(Menu::Profile) {
                0.
            } else {
                8.
            }))
            .shadow_lg()
            .bg(theme.studio.surface)
            .border_1()
            .border_color(theme.studio.line_strong)
            .rounded(px(10.))
            .typeset(14., 20., FontWeight::MEDIUM)
            .text_color(theme.studio.ink)
            .child(menu)
            .into_any_element(),
    )
}

pub fn menu_row(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let tone = theme.studio.tone;
    div()
        .id(id)
        .rounded(px(5.))
        .px(px(8.))
        .py(px(4.))
        .cursor_pointer()
        .hover(move |s| s.bg(tone))
        .child(label.into())
}
