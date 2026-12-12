use gpui::{
    div, prelude::*, px, AnyElement, Context, Div, FontWeight, MouseButton, SharedString, Stateful,
    Window,
};
use unicode_segmentation::UnicodeSegmentation as _;

use super::{Draft, Entry, Field, Overlay, Shell};
use crate::{
    assets::icons,
    online::server::{
        catalogue::{Playlist, Song},
        music_actions::{Change, Kind},
    },
    theme::Theme,
    ui::{icon, icon_button, pill, StudioStyled as _},
};

pub(in crate::shell) fn player_favorite(
    shell: &Shell,
    song: &Song,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    favorite(
        shell,
        Kind::Track,
        &song.id,
        "server-player-favorite",
        theme,
        cx,
    )
}

pub(in crate::shell::remote_music) fn track_actions(
    shell: &Shell,
    song: &Song,
    entry: Option<Entry>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .child(favorite(
            shell,
            Kind::Track,
            &song.id,
            "server-row-favorite",
            theme,
            cx,
        ))
        .child(item_menu(shell, Kind::Track, &song.id, entry, theme, cx))
}

pub(in crate::shell::remote_music) fn entity_actions(
    shell: &Shell,
    kind: Kind,
    id: &str,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    div()
        .flex()
        .items_center()
        .child(favorite(
            shell,
            kind,
            id,
            "server-entity-favorite",
            theme,
            cx,
        ))
        .child(item_menu(shell, kind, id, None, theme, cx))
}

fn favorite(
    shell: &Shell,
    kind: Kind,
    id: &str,
    element: &'static str,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let state = &shell.server_music.actions;
    let starred = state
        .personal
        .as_ref()
        .is_some_and(|data| data.favorite(kind, id));
    let enabled = state.available() && state.personal.is_some();
    let id = id.to_owned();
    icon_button(
        element,
        if starred {
            icons::HEART_FILLED
        } else {
            icons::HEART
        },
        32.,
        16.,
        theme,
    )
    .aria_label(if starred {
        "Remove from Liked"
    } else {
        "Add to Liked"
    })
    .when(starred, |el| el.text_color(gpui::rgb(0xf6339a)))
    .when(!enabled, |el| el.opacity(0.45).cursor_default())
    .on_click(cx.listener(move |shell, _, window, cx| {
        cx.stop_propagation();
        if enabled {
            shell.toggle_music_favorite(kind, id.clone(), window, cx);
        }
    }))
}

fn item_menu(
    shell: &Shell,
    kind: Kind,
    id: &str,
    entry: Option<Entry>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let available = shell.server_music.actions.available();
    let id = id.to_owned();
    icon_button("server-item-menu", icons::ELLIPSIS, 32., 16., theme)
        .aria_label("More options")
        .when(!available, |el| el.opacity(0.45).cursor_default())
        .on_click(
            cx.listener(move |shell, event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                shell.open_music_action(
                    Overlay::Item {
                        at: event.position(),
                        kind,
                        id: id.clone(),
                        entry: entry.clone(),
                    },
                    window,
                    cx,
                );
            }),
        )
}

pub(in crate::shell) fn overlay(
    shell: &Shell,
    theme: &Theme,
    window: &Window,
    cx: &mut Context<Shell>,
) -> Option<AnyElement> {
    let state = &shell.server_music.actions;
    let overlay = state.overlay.as_ref()?;
    let menu = matches!(overlay, Overlay::Item { .. });
    let content = match overlay {
        Overlay::Item {
            at,
            kind,
            id,
            entry,
        } => {
            let size = window.viewport_size();
            menu_content(shell, *kind, id, entry.as_ref(), theme, cx)
                .absolute()
                .left(px(
                    f32::from(at.x).clamp(8., (f32::from(size.width) - 248.).max(8.))
                ))
                .top(px(
                    f32::from(at.y).clamp(8., (f32::from(size.height) - 278.).max(8.))
                ))
                .into_any_element()
        }
        Overlay::Pick {
            track,
            lists,
            error,
        } => picker(track, lists.as_deref(), error.as_deref(), theme, cx),
        Overlay::Form(draft) => form(shell, draft, theme, cx),
        Overlay::Delete(list) => confirmation(shell, list, theme, cx),
    };
    Some(
        div()
            .id("server-music-layer")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&state.focus)
            .on_key_down(cx.listener(key))
            .child(
                div()
                    .id("server-music-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .when(!menu, |el| el.bg(gpui::rgba(0x00000090)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, window, cx| {
                            shell.close_music_action(window, cx);
                        }),
                    ),
            )
            .child(content)
            .into_any_element(),
    )
}

fn menu_content(
    shell: &Shell,
    kind: Kind,
    id: &str,
    entry: Option<&Entry>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let personal = shell.server_music.actions.personal.as_ref();
    let mut body = div()
        .occlude()
        .w(px(240.))
        .p(px(5.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme.studio.line_strong)
        .bg(theme.studio.surface)
        .shadow_lg()
        .flex()
        .flex_col();
    if let Some(personal) = personal {
        let liked = personal.favorite(kind, id);
        let rating = personal.rating(kind, id);
        body = body
            .child(menu_command(
                "server-menu-like",
                if liked {
                    icons::HEART_FILLED
                } else {
                    icons::HEART
                },
                if liked {
                    "Remove from Liked"
                } else {
                    "Add to Liked"
                },
                Change::Favorite(kind, id.to_owned(), !liked),
                theme,
                cx,
            ))
            .child(
                div()
                    .px(px(8.))
                    .pt(px(4.))
                    .typeset(12., 16., FontWeight::MEDIUM)
                    .child("Rating"),
            )
            .child(
                div()
                    .px(px(4.))
                    .flex()
                    .items_center()
                    .children((1..=5).map(|stars| {
                        let change = Change::Rating(kind, id.to_owned(), stars);
                        icon_button(
                            ("server-rating", stars as usize),
                            icons::STAR,
                            30.,
                            16.,
                            theme,
                        )
                        .aria_label(format!("Rate {stars} out of 5"))
                        .when(stars <= rating, |el| el.text_color(gpui::rgb(0xffbf00)))
                        .on_click(cx.listener(
                            move |shell, _, window, cx| {
                                shell.close_music_action(window, cx);
                                shell.change_music(change.clone(), window, cx);
                            },
                        ))
                    }))
                    .children((rating > 0).then(|| {
                        icon_button("server-rating-clear", icons::X, 30., 14., theme)
                            .aria_label("Clear rating")
                            .on_click(cx.listener({
                                let change = Change::Rating(kind, id.to_owned(), 0);
                                move |shell, _, window, cx| {
                                    shell.close_music_action(window, cx);
                                    shell.change_music(change.clone(), window, cx);
                                }
                            }))
                    })),
            );
    }
    if kind == Kind::Track {
        let track = id.to_owned();
        body = body.child(
            menu_row(
                "server-menu-add",
                icons::LIST_PLUS,
                "Add to a playlist",
                theme,
            )
            .on_click(cx.listener(move |shell, _, window, cx| {
                shell.load_music_playlist_picker(track.clone(), window, cx);
            })),
        );
    }
    if let Some(entry) = entry {
        for (id_key, glyph, title, to) in [
            (
                "server-entry-up",
                icons::CHEVRON_UP,
                "Move up",
                entry.index.checked_sub(1),
            ),
            (
                "server-entry-down",
                icons::CHEVRON_DOWN,
                "Move down",
                (entry.index + 1 < entry.total).then_some(entry.index + 1),
            ),
        ] {
            if let Some(to) = to {
                body = body.child(menu_command(
                    id_key,
                    glyph,
                    title,
                    Change::Move {
                        id: entry.playlist.clone(),
                        track: id.to_owned(),
                        from: entry.index,
                        to,
                    },
                    theme,
                    cx,
                ));
            }
        }
        body = body.child(menu_command(
            "server-entry-remove",
            icons::TRASH,
            "Remove from playlist",
            Change::Remove {
                id: entry.playlist.clone(),
                track: id.to_owned(),
                position: entry.index,
            },
            theme,
            cx,
        ));
    }
    body
}

fn menu_row(
    id: impl Into<gpui::ElementId>,
    glyph: &'static str,
    title: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(34.))
        .px(px(8.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .hover(|el| el.bg(theme.studio.tone_strong))
        .text_color(theme.studio.ink)
        .typeset(13., 19., FontWeight::NORMAL)
        .child(icon(glyph, 15.))
        .child(div().min_w_0().truncate().child(title.into()))
}

fn menu_command(
    id: &'static str,
    glyph: &'static str,
    title: &'static str,
    change: Change,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    menu_row(id, glyph, title, theme).on_click(cx.listener(move |shell, _, window, cx| {
        shell.close_music_action(window, cx);
        shell.change_music(change.clone(), window, cx);
    }))
}

fn card(title: &'static str, theme: &Theme) -> Div {
    div()
        .occlude()
        .w(px(480.))
        .max_w(gpui::relative(0.9))
        .p(px(24.))
        .rounded(px(16.))
        .border_1()
        .border_color(theme.studio.line_strong)
        .bg(theme.studio.surface)
        .shadow_lg()
        .flex()
        .flex_col()
        .gap(px(14.))
        .typeset(14., 20., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .child(
            div()
                .typeset(20., 26., FontWeight::BOLD)
                .text_color(theme.studio.ink)
                .child(title),
        )
}

fn cancel(theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    pill("server-action-cancel", "Cancel", "", false, theme).on_click(cx.listener(
        |shell, _, window, cx| {
            shell.close_music_action(window, cx);
        },
    ))
}

fn picker(
    track: &str,
    lists: Option<&[Playlist]>,
    error: Option<&str>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let track = track.to_owned();
    card("Add to a playlist", theme)
        .child(
            menu_row(
                "server-pick-create",
                icons::PLUS,
                "New server playlist",
                theme,
            )
            .on_click(cx.listener({
                let track = track.clone();
                move |shell, _, window, cx| {
                    shell.edit_server_playlist(None, Some(track.clone()), window, cx)
                }
            })),
        )
        .children(lists.map(|items| {
            div()
                .id("server-playlist-choices")
                .max_h(px(300.))
                .overflow_y_scroll()
                .children(items.iter().map(|list| {
                    let change = Change::Add(list.id.clone(), track.clone());
                    menu_row(
                        SharedString::from(list.id.clone()),
                        icons::LIST_MUSIC,
                        list.name.clone(),
                        theme,
                    )
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.close_music_action(window, cx);
                        shell.change_music(change.clone(), window, cx);
                    }))
                }))
        }))
        .children(error.map(|error| div().child(error.to_owned())))
        .children(
            (lists.is_none() && error.is_none()).then(|| div().child("Loading your playlists…")),
        )
        .child(div().flex().justify_end().child(cancel(theme, cx)))
        .into_any_element()
}

fn form(shell: &Shell, draft: &Draft, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let editing = draft.id.is_some();

    card(
        if editing {
            "Edit server playlist"
        } else {
            "New server playlist"
        },
        theme,
    )
    .child(input(
        draft,
        Field::Name,
        "NAME",
        "Playlist name",
        theme,
        cx,
    ))
    .children(editing.then(|| input(draft, Field::Comment, "DESCRIPTION", "Optional", theme, cx)))
    .children(editing.then(|| {
        pill(
            "server-playlist-public",
            "Public playlist",
            if draft.public {
                icons::CHECK
            } else {
                icons::GLOBE
            },
            draft.public,
            theme,
        )
        .on_click(cx.listener(|shell, _, _, cx| {
            if let Some(Overlay::Form(draft)) = &mut shell.server_music.actions.overlay {
                draft.public = !draft.public;
                cx.notify();
            }
        }))
    }))
    .children(
        shell
            .notice
            .as_ref()
            .map(|error| div().child(error.clone())),
    )
    .child(
        div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(cancel(theme, cx))
            .child(
                pill(
                    "server-playlist-save",
                    if editing { "Save" } else { "Create" },
                    icons::SAVE,
                    true,
                    theme,
                )
                .when(draft.change().is_none(), |el| {
                    el.opacity(0.45).cursor_default()
                })
                .on_click(cx.listener(|shell, _, window, cx| submit(shell, window, cx))),
            ),
    )
    .into_any_element()
}

fn input(
    draft: &Draft,
    field: Field,
    label: &'static str,
    placeholder: &'static str,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let text = match field {
        Field::Name => &draft.name,
        Field::Comment => &draft.comment,
    };
    let active = draft.field == field;
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(div().typeset(12., 17., FontWeight::SEMIBOLD).child(label))
        .child(
            div()
                .id(label)
                .h(px(38.))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(8.))
                .bg(theme.studio.field)
                .border_1()
                .border_color(if active {
                    theme.studio.accent
                } else {
                    theme.studio.line_strong
                })
                .cursor_text()
                .on_click(cx.listener(move |shell, _, window, cx| {
                    let state = &mut shell.server_music.actions;
                    if let Some(Overlay::Form(draft)) = &mut state.overlay {
                        draft.field = field;
                        draft.selected = false;
                        state.focus.focus(window, cx);
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .truncate()
                        .text_color(if text.is_empty() {
                            theme.studio.ink_3
                        } else {
                            theme.studio.ink
                        })
                        .when(active && draft.selected, |el| {
                            el.bg(theme.studio.accent_soft)
                        })
                        .child(if text.is_empty() {
                            placeholder.to_owned()
                        } else {
                            text.clone()
                        }),
                ),
        )
}

fn confirmation(
    shell: &Shell,
    list: &Playlist,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let id = list.id.clone();

    card("Delete server playlist?", theme)
        .child(format!(
            "Delete “{}” from your WaveFlow server account?",
            list.name
        ))
        .children(
            shell
                .notice
                .as_ref()
                .map(|error| div().child(error.clone())),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(cancel(theme, cx))
                .child(
                    pill(
                        "server-playlist-confirm-delete",
                        "Delete playlist",
                        icons::TRASH,
                        true,
                        theme,
                    )
                    .bg(gpui::rgb(0xd82539))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.change_music(Change::Delete(id.clone()), window, cx)
                    })),
                ),
        )
        .into_any_element()
}

fn submit(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) {
    if let Some(Overlay::Form(draft)) = &shell.server_music.actions.overlay {
        if let Some(change) = draft.change() {
            shell.change_music(change, window, cx);
        }
    }
}

fn key(
    shell: &mut Shell,
    event: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    cx.stop_propagation();
    let key = &event.keystroke;
    if key.key == "escape" {
        shell.close_music_action(window, cx);
        return;
    }
    let Some(Overlay::Form(draft)) = &mut shell.server_music.actions.overlay else {
        return;
    };
    let command = key.modifiers.control || key.modifiers.platform;
    match key.key.as_str() {
        "enter" => submit(shell, window, cx),
        "tab" if draft.id.is_some() => {
            draft.field = if draft.field == Field::Name {
                Field::Comment
            } else {
                Field::Name
            };
            draft.selected = true;
        }
        "a" if command => draft.selected = true,
        "backspace" => {
            let selected = std::mem::take(&mut draft.selected);
            let text = draft.text_mut();
            if selected {
                text.clear();
            } else if let Some((index, _)) = text.grapheme_indices(true).next_back() {
                text.truncate(index);
            }
        }
        _ => {
            let pasted = if command && key.key == "v" {
                cx.read_from_clipboard().and_then(|item| item.text())
            } else {
                None
            };
            if let Some(input) = pasted
                .as_deref()
                .or_else(|| (!command).then_some(key.key_char.as_deref()).flatten())
            {
                let limit: usize = if draft.field == Field::Name {
                    200
                } else {
                    2048
                };
                let selected = std::mem::take(&mut draft.selected);
                let text = draft.text_mut();
                if selected {
                    text.clear();
                }
                let remaining = limit.saturating_sub(text.chars().count());
                text.extend(input.chars().filter(|ch| !ch.is_control()).take(remaining));
            }
        }
    }
    cx.notify();
}

pub(in crate::shell) fn sync_status(
    shell: &Shell,
    cached: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Option<Div> {
    let state = &shell.server_music.actions;
    let queue = state.queue.as_ref();
    let entries = queue.map_or(&[][..], |queue| queue.entries());
    let rejected = queue.and_then(|queue| queue.rejected.as_ref());
    let offline = shell.settings.offline;
    if !cached && !offline && entries.is_empty() && state.sync_error.is_none() {
        return None;
    }
    let text = if entries.is_empty() {
        if offline {
            "Offline mode".to_owned()
        } else {
            "Showing saved server data".to_owned()
        }
    } else if state.sending {
        format!(
            "Syncing {}…",
            super::super::super::views::count(entries.len(), "server change")
        )
    } else {
        format!(
            "{} waiting to sync",
            super::super::super::views::count(entries.len(), "server change")
        )
    };
    let error = rejected
        .map(|message| {
            let action = entries
                .first()
                .map_or("Server change", |entry| entry.change.label());
            format!("{action} · {message}")
        })
        .or_else(|| state.sync_error.clone());
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(12.))
            .p(px(10.))
            .px(px(12.))
            .rounded(px(8.))
            .bg(theme.studio.tone)
            .typeset(13., 19., FontWeight::MEDIUM)
            .child(icon(icons::DATABASE, 16.))
            .child(
                div().flex_1().min_w_0().child(text).children(
                    error.map(|message| div().text_color(theme.studio.ink_3).child(message)),
                ),
            )
            .children(rejected.is_some().then(|| {
                pill(
                    "discard-rejected-server-change",
                    "Discard rejected change",
                    icons::X,
                    false,
                    theme,
                )
                .on_click(cx.listener(|shell, _, _, cx| shell.discard_rejected_music(cx)))
            }))
            .children(
                (!offline && rejected.is_none() && state.sync_error.is_some()).then(|| {
                    pill(
                        "retry-server-changes",
                        "Retry",
                        icons::REFRESH_CW,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, _, cx| shell.retry_music_changes(cx)))
                }),
            ),
    )
}
