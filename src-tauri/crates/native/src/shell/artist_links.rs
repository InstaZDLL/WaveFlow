use gpui::{div, prelude::*, px, Context, Div, FontWeight, Rgba, Stateful};

use super::{Shell, ViewId};
use crate::{
    library::credit_names,
    theme::Theme,
    ui::{artwork, StudioStyled as _},
};

/// The tag scanner only splits explicit artist credits. A comma inside a single
/// tag is deliberately preserved, so "Tyler, The Creator" stays one link.
pub(super) fn credits(
    id: &'static str,
    credit: &str,
    theme: &Theme,
    immersive: bool,
    cx: &mut Context<Shell>,
) -> Div {
    let accent = theme.studio.accent_text;
    div()
        .flex()
        .min_w_0()
        .children(credit_names(credit).enumerate().map(|(index, name)| {
            let name = name.to_owned();
            div()
                .flex()
                .min_w_0()
                .items_center()
                .children((index > 0).then(|| div().mr(px(3.)).flex_shrink_0().child(",")))
                .child(
                    div()
                        .id((id, index))
                        .min_w_0()
                        .truncate()
                        .cursor_pointer()
                        .hover(move |style| style.text_color(accent).underline())
                        .child(name.clone())
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            if immersive {
                                shell.close_immersive(window, cx);
                            }
                            shell.go(ViewId::Artist(name.clone()), cx);
                        })),
                )
        }))
}

pub(super) fn link(
    id: impl Into<gpui::ElementId>,
    label: String,
    target: ViewId,
    accent: Rgba,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    div()
        .id(id)
        .min_w_0()
        .truncate()
        .cursor_pointer()
        .hover(move |style| style.text_color(accent).underline())
        .child(label)
        .on_click(cx.listener(move |shell, _, _, cx| {
            cx.stop_propagation();
            shell.go(target.clone(), cx);
        }))
}

pub(super) fn avatar(shell: &Shell, name: &str, size: f32, font_size: f32, theme: &Theme) -> Div {
    if let Some(path) = shell.library.artist_image(name) {
        return artwork(
            Some(path),
            size,
            size,
            crate::assets::icons::MIC_VOCAL,
            theme,
        );
    }
    let (background, ink) = if theme.mode() == crate::theme::ThemeMode::Dark {
        (gpui::rgb(0x281447), gpui::rgb(0x8264bc))
    } else {
        (gpui::rgb(0xede4ff), gpui::rgb(0x6744af))
    };
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded_full()
        .bg(background)
        .flex()
        .items_center()
        .justify_center()
        .text_color(ink)
        .typeset(font_size, font_size * 1.15, FontWeight::BOLD)
        .child(
            name.chars()
                .next()
                .unwrap_or('?')
                .to_uppercase()
                .to_string(),
        )
}
