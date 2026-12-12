use crate::{
    assets::icons,
    theme::Theme,
    ui::{icon, StudioStyled as _},
};
use gpui::{
    div, prelude::*, px, AnyElement, Context, FontWeight, MouseButton, MouseDownEvent, Window,
};

use super::{Shell, WHITE};

pub(super) const HEIGHT: f32 = 32.;

pub(super) fn render(window: &Window, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let controls = window.window_controls();
    let maximized = window.is_maximized();
    div()
        .h(px(HEIGHT))
        .flex_shrink_0()
        .flex()
        .items_center()
        .bg(theme.studio.surface)
        .border_b_1()
        .border_color(theme.studio.line)
        .child(
            div()
                .id("window-drag-area")
                .flex_1()
                .h_full()
                .min_w_0()
                .px(px(12.))
                .flex()
                .items_center()
                .typeset(12., 16., FontWeight::MEDIUM)
                .text_color(theme.studio.ink_3)
                .child("WaveFlow")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        if event.click_count == 2 {
                            if window.window_controls().maximize {
                                window.zoom_window();
                            }
                        } else {
                            window.start_window_move();
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|_, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        if window.window_controls().window_menu {
                            window.show_window_menu(event.position);
                        }
                    }),
                ),
        )
        .children(controls.minimize.then(|| {
            control("window-minimize", icons::MINUS, false, theme).on_click(cx.listener(
                |_, _, window, cx| {
                    cx.stop_propagation();
                    window.minimize_window();
                },
            ))
        }))
        .children(controls.maximize.then(|| {
            control(
                if maximized {
                    "window-restore"
                } else {
                    "window-maximize"
                },
                if maximized {
                    icons::COPY
                } else {
                    icons::SQUARE
                },
                false,
                theme,
            )
            .on_click(cx.listener(|_, _, window, cx| {
                cx.stop_propagation();
                window.zoom_window();
                cx.notify();
            }))
        }))
        .child(
            control("window-close", icons::X, true, theme).on_click(cx.listener(
                |_, _, window, cx| {
                    cx.stop_propagation();
                    window.remove_window();
                },
            )),
        )
        .into_any_element()
}

fn control(
    id: &'static str,
    glyph: &'static str,
    danger: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let tone = if danger {
        gpui::rgb(0xef4444).into()
    } else {
        theme.studio.tone_strong
    };
    let ink = if danger { WHITE } else { theme.studio.ink };
    div()
        .id(id)
        .w(px(44.))
        .h_full()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .text_color(theme.studio.ink_3)
        .hover(move |el| el.bg(tone).text_color(ink))
        .child(icon(glyph, 14.))
}
