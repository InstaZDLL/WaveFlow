use super::Shell;
use crate::{
    assets::icons,
    theme::{Studio, Theme, ThemeMode, ThemePreset, THEME_PRESETS},
    ui::{icon, StudioStyled as _},
};
use gpui::{div, prelude::*, px, Context, Div, FontWeight};

pub(super) const ACCENTS: [(&str, &str); 7] = [
    ("default", "Emerald"),
    ("midnight", "Midnight"),
    ("sunset", "Sunset"),
    ("lavender", "Lavender"),
    ("crimson", "Crimson"),
    ("ocean", "Ocean"),
    ("neon", "Neon"),
];

pub(super) fn skin(theme: &Theme) -> Div {
    div().p(px(16.)).flex().flex_col().gap(px(12.))
        .child(div().flex().items_center().gap(px(10.)).child(icon(icons::COLUMNS_3, 18.))
            .child(div().child(div().font_weight(FontWeight::SEMIBOLD).child("Skin"))
                .child(detail("The layout and materials of the interface.", theme))))
        .child(div().w(px(190.)).p(px(7.)).rounded(px(12.)).border_1().border_color(theme.studio.accent)
            .bg(theme.studio.accent_soft).child(preview(theme.preset, true))
            .child(div().pt(px(7.)).font_weight(FontWeight::SEMIBOLD).child("Studio"))
            .child(detail("Dense interface, soft shadows and clean type. The other skins are not ported yet.", theme)))
}

pub(super) fn themes(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    div().p(px(16.)).flex().flex_col().gap(px(14.))
        .child(div().flex().items_center().gap(px(10.)).child(icon(icons::PALETTE, 18.))
            .child(div().child(div().font_weight(FontWeight::SEMIBOLD).child("Theme"))
                .child(detail("Pick the colours and light or dark mode for Studio.", theme))))
        .child(div().flex().flex_wrap().gap(px(10.)).children(THEME_PRESETS.iter().map(|preset| {
            let active = preset.id == shell.theme.preset.id;
            let id = preset.id;
            let hover = theme.studio.tone_strong;
            div().id(id).w(px(143.)).p(px(6.)).rounded(px(11.)).border_1().cursor_pointer()
                .border_color(if active { theme.studio.accent } else { theme.studio.line })
                .bg(if active { theme.studio.accent_soft } else { theme.studio.tone })
                .hover(move |el| el.bg(hover)).child(preview(preset, active))
                .child(div().px(px(4.)).pt(px(7.)).typeset(13., 18., FontWeight::SEMIBOLD).child(theme_name(id)))
                .child(detail(if preset.mode == ThemeMode::Dark { "Dark" } else { "Light" }, theme).px(px(4.)).pb(px(4.)))
                .on_click(cx.listener(move |shell, _, _, cx| shell.set_theme(id, cx)))
        })))
        .child(div().pt(px(13.)).border_t_1().border_color(theme.studio.line).flex().flex_col().gap(px(8.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Accent colour"))
            .child(detail("Changes buttons, sliders and selections without changing the theme backgrounds.", theme))
            .child(div().flex().items_center().flex_wrap().gap(px(8.))
                .child(super::topbar::menu_row("accent-from-theme", "From theme", theme)
                    .bg(if shell.settings.accent_palette.is_none() { theme.studio.accent_soft } else { theme.studio.tone })
                    .on_click(cx.listener(|shell, _, _, cx| shell.set_accent_palette(None, cx))))
                .children(ACCENTS.into_iter().map(|(id,label)| {
                    let accent = crate::theme::find_theme(id).accent[5].rgb().at(1.);
                    div().id(gpui::SharedString::from(format!("accent-palette-{id}"))).cursor_pointer().flex().items_center().gap(px(4.))
                        .px(px(4.)).py(px(3.)).rounded(px(4.))
                        .bg(if shell.settings.accent_palette.as_deref() == Some(id) { theme.studio.accent_soft } else { theme.studio.surface })
                        .child(div().size(px(12.)).rounded_full().bg(accent)).child(detail(label, theme))
                        .on_click(cx.listener(move |shell, _, _, cx| shell.set_accent_palette(Some(id), cx)))
                })))
            .child(div().flex().max_w(px(350.)).h(px(10.)).overflow_hidden().rounded_full()
                .children(theme.studio.accent_scale.into_iter().map(|color| div().flex_1().h_full().bg(color)))))
}

fn theme_name(id: &str) -> String {
    match id {
        "default" => "Emerald Light".into(),
        "default-dark" => "Emerald".into(),
        "oled" => "OLED".into(),
        _ => id
            .split('-')
            .map(|word| {
                let mut chars = word.chars();
                chars.next().map_or(String::new(), |first| {
                    first.to_uppercase().to_string() + chars.as_str()
                })
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn preview(preset: &ThemePreset, active: bool) -> Div {
    let tone = Studio::new(preset);
    div()
        .relative()
        .h(px(83.))
        .w_full()
        .flex()
        .flex_col()
        .rounded(px(8.))
        .overflow_hidden()
        .bg(tone.canvas)
        .child(
            div()
                .flex_1()
                .flex()
                .child(
                    div()
                        .w(px(24.))
                        .px(px(5.))
                        .pt(px(6.))
                        .bg(tone.surface)
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(div().size(px(6.)).rounded_full().bg(tone.accent))
                        .children([0.45, 0.28, 0.2].map(|alpha| {
                            div().h(px(3.)).rounded_full().bg(tone.ink.opacity(alpha))
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .p(px(7.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .h(px(13.))
                                .w_full()
                                .rounded(px(4.))
                                .bg(tone.accent.opacity(0.7)),
                        )
                        .child(
                            div()
                                .h(px(3.))
                                .w(px(42.))
                                .rounded_full()
                                .bg(tone.ink.opacity(0.4)),
                        )
                        .child(div().flex_1().flex().gap(px(4.)).children(
                            (0..3).map(|_| div().flex_1().rounded(px(4.)).bg(tone.tone_strong)),
                        )),
                ),
        )
        .child(
            div()
                .h(px(13.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(5.))
                .px(px(7.))
                .bg(tone.surface)
                .child(div().size(px(6.)).rounded_full().bg(tone.accent))
                .child(
                    div()
                        .flex_1()
                        .h(px(3.))
                        .rounded_full()
                        .bg(tone.tone_strong)
                        .child(div().w(gpui::relative(0.38)).h_full().bg(tone.accent)),
                ),
        )
        .children(active.then(|| {
            div()
                .absolute()
                .right(px(4.))
                .top(px(4.))
                .size(px(15.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .typeset(10., 14., FontWeight::BOLD)
                .bg(tone.accent)
                .text_color(super::WHITE)
                .child("✓")
        }))
}

fn detail(text: &'static str, theme: &Theme) -> Div {
    div()
        .typeset(12., 17., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .child(text)
}
