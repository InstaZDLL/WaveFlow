use super::{detail, tile, Draft, Field, Overlay, PlaylistId, Shell, SmartDraft};
use crate::{
    assets::icons,
    theme::Theme,
    ui::{icon, icon_button, pill, StudioStyled as _},
};
use gpui::{
    div, prelude::*, px, AnyElement, Context, Div, FontWeight, MouseButton, Stateful, Window,
};
use unicode_segmentation::UnicodeSegmentation as _;

pub(in crate::shell) fn render_overlay(
    shell: &Shell,
    theme: &Theme,
    window: &Window,
    cx: &mut Context<Shell>,
) -> Option<AnyElement> {
    let overlay = shell.playlist_ui.overlay.as_ref()?;
    let smart_editor = matches!(overlay, Overlay::Edit(draft) if draft.smart.is_some());
    let viewport = window.viewport_size();
    let (menu, contents) = match overlay {
        Overlay::TrackMenu {
            at,
            track,
            slot,
            submenu,
        } => {
            let width = 240.;
            let height = if submenu.is_some() {
                262.
            } else if slot.is_some() {
                409.
            } else {
                377.
            };
            let x = f32::from(at.x).clamp(8., (f32::from(viewport.width) - width - 8.).max(8.));
            let y = f32::from(at.y).clamp(8., (f32::from(viewport.height) - height - 8.).max(8.));
            (
                true,
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(width))
                    .child(super::track_menu::render(
                        shell, *track, *slot, *submenu, theme, cx,
                    ))
                    .into_any_element(),
            )
        }
        Overlay::Properties(track) => (
            false,
            super::track_menu::properties(shell, *track, theme, cx).into_any_element(),
        ),
        Overlay::Edit(draft) => (false, editor(shell, draft, theme, cx).into_any_element()),
        Overlay::Pick(paths) => (
            false,
            picker(shell, paths.len(), theme, cx).into_any_element(),
        ),
        Overlay::Delete(id) => (
            false,
            confirm_delete(shell, *id, theme, cx).into_any_element(),
        ),
    };
    Some(
        div()
            .id("playlist-layer")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&shell.playlist_ui.focus)
            .on_key_down(
                cx.listener(|shell, event: &gpui::KeyDownEvent, window, cx| {
                    editor_key(shell, event, window, cx);
                }),
            )
            .child(
                div()
                    .id("playlist-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .when(!menu, |el| {
                        el.bg(gpui::rgba(if smart_editor {
                            0x000000cc
                        } else {
                            0x00000090
                        }))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, window, cx| {
                            shell.close_playlist_overlay(window, cx)
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|shell, _, window, cx| {
                            shell.close_playlist_overlay(window, cx)
                        }),
                    ),
            )
            .child(contents)
            .into_any_element(),
    )
}

pub(super) fn menu_action(
    id: &'static str,
    glyph: &'static str,
    label: impl Into<gpui::SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let hover = theme.studio.tone_strong;
    div()
        .id(id)
        .h(px(32.))
        .w_full()
        .px(px(8.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .gap(px(8.))
        .typeset(13., 19., FontWeight::NORMAL)
        .text_color(theme.studio.ink)
        .cursor_pointer()
        .hover(move |el| el.bg(hover))
        .child(icon(glyph, 15.))
        .child(div().min_w_0().truncate().child(label.into()))
}

pub(super) fn card(title: &'static str, theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    div()
        .id("playlist-dialog")
        .occlude()
        .w(px(520.))
        .max_w(gpui::relative(0.9))
        .p(px(24.))
        .rounded(px(16.))
        .border_1()
        .border_color(theme.studio.line_strong)
        .bg(theme.studio.surface)
        .shadow_lg()
        .flex()
        .flex_col()
        .gap(px(16.))
        .text_color(theme.studio.ink)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(div().typeset(22., 29., FontWeight::BOLD).child(title))
                .child(
                    icon_button("playlist-dialog-x", icons::X, 28., 16., theme).on_click(
                        cx.listener(|shell, _, window, cx| {
                            shell.close_playlist_overlay(window, cx)
                        }),
                    ),
                ),
        )
}

fn editor(shell: &Shell, draft: &Draft, theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    match &draft.smart {
        Some(smart) => super::smart_editor::render(shell, draft, smart, theme, cx),
        None => manual_editor(draft, theme, cx),
    }
}

fn manual_editor(draft: &Draft, theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    use super::visuals;
    let editing = draft.id.is_some();
    let title = if editing {
        "Edit playlist"
    } else {
        "New playlist"
    };
    let name = draft.name.trim();
    let valid = !name.is_empty() && !draft.cover_busy;
    div()
        .id("manual-playlist-dialog")
        .occlude()
        .w(px(576.))
        .max_w(gpui::relative(0.94))
        .max_h(gpui::relative(0.96))
        .rounded(px(24.))
        .border_1()
        .border_color(theme.studio.line_strong)
        .bg(theme.studio.surface)
        .shadow_lg()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(24.))
                .pt(px(17.))
                .pb(px(8.))
                .flex_shrink_0()
                .child(
                    div()
                        .typeset(18., 25., FontWeight::BOLD)
                        .text_color(theme.studio.ink)
                        .child(title),
                )
                .child(
                    icon_button("manual-playlist-close", icons::X, 27., 16., theme).on_click(
                        cx.listener(|shell, _, window, cx| {
                            shell.close_playlist_overlay(window, cx)
                        }),
                    ),
                ),
        )
        .child(
            div()
                .id("manual-playlist-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(24.))
                .pb(px(20.))
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(visuals::preview(
                    draft,
                    if name.is_empty() { title } else { name },
                ))
                .child(visuals::cover_controls(draft, theme, cx))
                .child(div().h(px(1.)).bg(theme.studio.line))
                .child(input(
                    Field::Name,
                    "NAME *",
                    "e.g. Chill Vibes, Workout Mix…",
                    draft,
                    theme,
                    cx,
                ))
                .child(input(
                    Field::Description,
                    "DESCRIPTION (optional)",
                    "A short description…",
                    draft,
                    theme,
                    cx,
                ))
                .child(visuals::style_controls(draft, theme, cx)),
        )
        .child(
            div()
                .flex_shrink_0()
                .px(px(24.))
                .py(px(12.))
                .flex()
                .justify_end()
                .gap(px(8.))
                .border_t_1()
                .border_color(theme.studio.line)
                .child(cancel(theme, cx))
                .child(
                    pill(
                        "playlist-submit",
                        if editing { "Save changes" } else { "Create" },
                        icons::PLUS,
                        true,
                        theme,
                    )
                    .rounded_full()
                    .bg(gpui::rgb(
                        draft.look.color.unwrap_or(visuals::DEFAULT_COLOR),
                    ))
                    .when(!valid, |el| el.opacity(0.48).cursor_default())
                    .when(valid, |el| {
                        el.on_click(
                            cx.listener(|shell, _, window, cx| shell.submit_playlist(window, cx)),
                        )
                    }),
                ),
        )
}

pub(super) fn field_label(label: &'static str, theme: &Theme) -> Div {
    div()
        .typeset(12., 17., FontWeight::SEMIBOLD)
        .text_color(theme.studio.ink_3)
        .child(label)
}

pub(super) fn input(
    field: Field,
    label: &'static str,
    placeholder: &'static str,
    draft: &Draft,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let id = match field {
        Field::Name => "playlist-name",
        Field::Description => "playlist-description",
        Field::Limit => "smart-limit",
        Field::RuleValue(_, _) => unreachable!("Rule inputs are built by the tree editor"),
    };
    let height = if draft.smart.is_some() {
        38.
    } else if field == Field::Description {
        66.
    } else {
        46.
    };
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(field_label(label, theme))
        .child(text_input(
            id.into(),
            field,
            placeholder,
            height,
            draft,
            theme,
            cx,
        ))
}

pub(super) fn text_input(
    id: String,
    field: Field,
    placeholder: &'static str,
    height: f32,
    draft: &Draft,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let value = draft.value(&field).unwrap_or_default();
    let rule_value = matches!(field, Field::RuleValue(_, _));
    let focused = draft.field == field;
    let selected = focused && draft.selected && !value.is_empty();
    div()
        .id(id)
        .h(px(height))
        .px(px(if rule_value { 8. } else { 12. }))
        .flex()
        .items_center()
        .gap(px(2.))
        .rounded(px(if rule_value { 6. } else { 8. }))
        .border_1()
        .border_color(if focused && (selected || !value.is_empty()) {
            theme.studio.accent
        } else {
            theme.studio.line_strong
        })
        .bg(if rule_value {
            theme.studio.canvas
        } else if draft.smart.is_some() {
            theme.zinc_mode(0, 8)
        } else {
            theme.studio.field
        })
        .cursor_text()
        .typeset(if rule_value { 12. } else { 14. }, 20., FontWeight::NORMAL)
        .on_click(cx.listener(move |shell, _, window, cx| {
            if let Some(Overlay::Edit(draft)) = &mut shell.playlist_ui.overlay {
                draft.field = field.clone();
                draft.selected = false;
                if let Some(smart) = &mut draft.smart {
                    smart.close_menu();
                }
            }
            shell.playlist_ui.focus.focus(window, cx);
            cx.notify();
        }))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(if value.is_empty() {
                    theme.studio.ink_3
                } else {
                    theme.studio.ink
                })
                .when(selected, |el| el.bg(theme.studio.accent_soft))
                .child(if value.is_empty() {
                    placeholder.to_owned()
                } else {
                    value.to_owned()
                }),
        )
        .children((focused && !selected && !value.is_empty()).then(|| {
            div()
                .w(px(1.))
                .h(px(15.))
                .flex_shrink_0()
                .bg(theme.studio.ink)
        }))
}

fn editor_key(
    shell: &mut Shell,
    event: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    cx.stop_propagation();
    let key = &event.keystroke;
    if key.key == "escape" {
        if let Some(Overlay::Edit(draft)) = &mut shell.playlist_ui.overlay {
            if draft.smart.as_mut().is_some_and(SmartDraft::close_menu) {
                cx.notify();
                return;
            }
        }
        shell.close_playlist_overlay(window, cx);
        return;
    }
    let Some(Overlay::Edit(draft)) = &mut shell.playlist_ui.overlay else {
        return;
    };
    if key.key == "enter" {
        shell.submit_playlist(window, cx);
        return;
    }
    let command = key.modifiers.control || key.modifiers.platform;
    if key.key == "tab" {
        let fields = draft.fields();
        let current = fields
            .iter()
            .position(|field| field == &draft.field)
            .unwrap_or(0);
        let step = if key.modifiers.shift {
            fields.len() - 1
        } else {
            1
        };
        draft.field = fields[(current + step) % fields.len()].clone();
        draft.selected = false;
        cx.notify();
        return;
    }

    if key.key == "a" && command {
        draft.selected = draft
            .value(&draft.field)
            .is_some_and(|value| !value.is_empty());
        cx.notify();
        return;
    }

    let field = draft.field.clone();
    let selected = draft.selected;
    let typed = if key.key == "v" && command {
        cx.read_from_clipboard().and_then(|item| item.text())
    } else if !command {
        key.key_char.clone()
    } else {
        None
    };
    let handled = matches!(key.key.as_str(), "backspace" | "delete") || typed.is_some();
    if !handled {
        return;
    }
    let Some(value) = draft.value_mut(&field) else {
        return;
    };
    match key.key.as_str() {
        "backspace" | "delete" if selected => value.clear(),
        "backspace" => {
            if let Some((index, _)) = value.grapheme_indices(true).next_back() {
                value.truncate(index);
            }
        }
        _ => {
            if let Some(text) = typed {
                if selected {
                    value.clear();
                }
                let limit = match field {
                    Field::Name | Field::RuleValue(_, _) => 200,
                    Field::Description => 300,
                    Field::Limit => 8,
                };
                let remaining = limit - value.graphemes(true).count().min(limit);
                for part in text
                    .graphemes(true)
                    .filter(|part| {
                        !part.chars().any(char::is_control)
                            && (field != Field::Limit
                                || part.bytes().all(|byte| byte.is_ascii_digit()))
                    })
                    .take(remaining)
                {
                    value.push_str(part);
                }
            }
        }
    }
    draft.selected = false;
    draft.error = None;
    cx.notify();
}

fn picker(shell: &Shell, tracks: usize, theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    card("Add to playlist", theme, cx)
        .child(detail(
            format!(
                "Choose where to add {}.",
                super::super::views::count(tracks, "track")
            ),
            theme,
        ))
        .children((!shell.settings.playlists.is_empty()).then(|| {
            div()
                .id("playlist-picker-scroll")
                .max_h(px(260.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(5.))
                .children(
                    shell
                        .settings
                        .playlists
                        .iter()
                        .filter(|playlist| playlist.smart.is_none())
                        .map(|playlist| {
                            let id = playlist.id;
                            let hover = theme.studio.tone_strong;
                            div()
                                .id(("pick-playlist", id))
                                .p(px(7.))
                                .rounded(px(8.))
                                .bg(theme.studio.tone)
                                .hover(move |el| el.bg(hover))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(tile(33., 16., theme))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .typeset(14., 20., FontWeight::MEDIUM)
                                        .child(playlist.name.clone()),
                                )
                                .child(detail(
                                    super::super::views::count(playlist.tracks.len(), "track"),
                                    theme,
                                ))
                                .on_click(cx.listener(move |shell, _, window, cx| {
                                    shell.append_to_playlist(id, window, cx)
                                }))
                        }),
                )
        }))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(cancel(theme, cx))
                .child(
                    pill(
                        "playlist-create-from-selection",
                        "New playlist",
                        icons::PLUS,
                        true,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, window, cx| {
                        if let Some(Overlay::Pick(paths)) = shell.playlist_ui.overlay.take() {
                            shell.playlist_overlay(
                                Overlay::Edit(Draft::new(String::new(), paths)),
                                window,
                                cx,
                            );
                        }
                    })),
                ),
        )
}

fn confirm_delete(
    shell: &Shell,
    id: PlaylistId,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let name = shell
        .settings
        .playlist(id)
        .map_or("this playlist", |p| p.name.as_str());
    card("Delete playlist?", theme, cx)
        .child(detail(format!("“{name}” will be removed from WaveFlow. Your music files will stay where they are."), theme))
        .child(div().flex().justify_end().gap(px(8.)).child(cancel(theme, cx))
            .child(pill("confirm-delete-playlist", "Delete playlist", icons::TRASH, true, theme)
                .bg(gpui::rgb(0xb91c1c))
                .on_click(cx.listener(move |shell, _, window, cx| shell.delete_playlist(id, window, cx)))))
}

fn cancel(theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    pill("cancel-playlist-dialog", "Cancel", icons::X, false, theme)
        .on_click(cx.listener(|shell, _, window, cx| shell.close_playlist_overlay(window, cx)))
}
