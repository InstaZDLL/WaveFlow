//! What the views are written with on top of GPUI's own styles: text in
//! the skin's roles, a line that is letter-spaced, an icon, a rule.

use gpui::{
    canvas, div, px, AnyElement, FontWeight, IntoElement, ParentElement, Rgba, SharedString, Styled,
};

/// Text as one of the skin's roles sets it: a size, the line box it sits
/// in, a weight.
use unicode_segmentation::UnicodeSegmentation as _;

pub trait StudioStyled: Styled + Sized {
    fn typeset(self, size: f32, line: f32, weight: FontWeight) -> Self {
        self.text_size(px(size))
            .line_height(px(line))
            .font_weight(weight)
    }
}

impl<T: Styled> StudioStyled for T {}

/// A line with letter-spacing, as the page sets it: every grapheme a step
/// after the one before, in one of the skin's roles.
///
/// A browser that spaces a line's letters lays them out one by one — no
/// pair kerning, no common ligatures — and adds the spacing after each; a
/// row of graphemes with a margin does the same. Spacing may be negative
/// (a title is tracked tight), which a gap cannot be.
pub fn tracked(
    text: impl Into<SharedString>,
    spacing: f32,
    color: Rgba,
    size: f32,
    line: f32,
    weight: FontWeight,
) -> AnyElement {
    let text = text.into();
    let mut row = div().flex().flex_row().items_center();
    for (index, grapheme) in text.graphemes(true).enumerate() {
        let mut piece = div();
        if index > 0 {
            piece = piece.ml(px(spacing));
        }
        row = row.child(piece.whitespace_nowrap().child(grapheme.to_string()));
    }
    row.typeset(size, line, weight)
        .text_color(color)
        .into_any_element()
}

/// An icon of `assets/icons/`, at a size, painted in the colour of its
/// place (the element's text colour, as on the page).
pub fn icon(path: &'static str, size: f32) -> gpui::Div {
    div().size(px(size)).flex_shrink_0().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let ink = window.text_style().color;
                if let Err(error) =
                    window.paint_svg(bounds, path.into(), None, Default::default(), ink, cx)
                {
                    eprintln!("Could not paint {path}: {error}");
                }
            },
        )
        .size_full(),
    )
}

use gpui::{
    img, prelude::FluentBuilder as _, Div, ElementId, InteractiveElement as _, ObjectFit, Stateful,
    StyledImage,
};
use std::path::Path;

use crate::{assets::icons, theme::Theme};

pub fn artwork(
    path: Option<&Path>,
    size: f32,
    radius: f32,
    fallback: &'static str,
    theme: &Theme,
) -> Div {
    div()
        .size(px(size))
        .rounded(px(radius))
        .overflow_hidden()
        .relative()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.studio.tone)
        .text_color(theme.studio.ink_3)
        .child(icon(fallback, (size * 0.42).clamp(14., 48.)))
        .when_some(path, |tile, path| {
            tile.child(
                img(path)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .rounded(px(radius)),
            )
        })
}

pub fn icon_button(
    id: impl Into<ElementId>,
    path: &'static str,
    size: f32,
    glyph: f32,
    theme: &Theme,
) -> Stateful<Div> {
    let ink = theme.studio.ink;
    let tone = theme.studio.tone_strong;
    div()
        .id(id)
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .rounded(px(8.))
        .cursor_pointer()
        .text_color(theme.studio.ink_3)
        .hover(move |s| s.bg(tone).text_color(ink))
        .child(icon(path, glyph))
}

pub fn pill(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    path: &'static str,
    primary: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let ink = theme.studio.ink;
    let tone = theme.studio.tone_strong;
    div()
        .id(id)
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(8.))
        .px(px(12.))
        .h(px(34.))
        .rounded(px(8.))
        .cursor_pointer()
        .typeset(14., 20., FontWeight::MEDIUM)
        .when(primary, |button| {
            button
                .bg(theme.accent_mode(5, 5))
                .text_color(super::shell::WHITE)
        })
        .when(!primary, |button| {
            button
                .bg(theme.zinc_mode(0, 8))
                .border_1()
                .border_color(theme.studio.line_strong)
                .text_color(theme.studio.ink_2)
                .hover(move |s| s.bg(tone).text_color(ink))
        })
        .child(icon(path, 16.))
        .child(label.into())
}

pub fn cover(path: Option<&Path>, size: f32, radius: f32, theme: &Theme) -> Div {
    artwork(path, size, radius, icons::EIGHTH_NOTE, theme)
}
