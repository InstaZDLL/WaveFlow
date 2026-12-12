use std::path::PathBuf;

use gpui::{
    div, img, prelude::*, px, rgb, rgba, AnyElement, ClipboardItem, Context, Div, FocusHandle,
    FontWeight, KeyDownEvent, ObjectFit, Rgba, Stateful, StyledImage, Window,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::{
    assets::icons,
    library::Settings,
    profiles::{color, Catalogue, ProfileColor, PROFILE_COLORS},
    theme::{Theme, ZINC},
    ui::{icon, tracked, StudioStyled as _},
};

use super::{Shell, WHITE};

const NAME_LIMIT: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Select,
    Manage,
    Add,
    Delete(u64),
}

struct Entry {
    id: u64,
    name: String,
    avatar: Option<PathBuf>,
    color: ProfileColor,
}

pub(super) struct Switcher {
    focus: FocusHandle,
    name_focus: FocusHandle,
    screen: Option<Screen>,
    catalogue: Catalogue,
    entries: Vec<Entry>,
    draft: String,
    draft_selected: bool,
    draft_color: ProfileColor,
    error: Option<String>,
}

impl Switcher {
    pub(super) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            focus: cx.focus_handle(),
            name_focus: cx.focus_handle(),
            screen: None,
            catalogue: Catalogue::default(),
            entries: Vec::new(),
            draft: String::new(),
            draft_selected: false,
            draft_color: PROFILE_COLORS[0],
            error: None,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.screen.is_some()
    }

    fn reload(&mut self, active: &Settings) {
        self.entries = self
            .catalogue
            .ids
            .iter()
            .map(|&id| {
                let settings = if id == active.profile_id {
                    Some(active.clone())
                } else {
                    Settings::read_profile(id).ok()
                };
                Entry {
                    id,
                    name: settings
                        .as_ref()
                        .map_or_else(|| format!("Profile {id}"), |item| item.name().to_owned()),
                    color: color(
                        settings
                            .as_ref()
                            .and_then(|item| item.profile_color_id.as_deref()),
                    ),
                    avatar: settings.and_then(|item| item.avatar),
                }
            })
            .collect();
    }

    fn append_name(&mut self, value: &str) {
        if self.draft_selected {
            self.draft.clear();
            self.draft_selected = false;
        }
        let clean: String = value.chars().filter(|c| !c.is_control()).collect();
        self.draft.extend(
            clean
                .graphemes(true)
                .take(NAME_LIMIT.saturating_sub(self.draft.graphemes(true).count())),
        );
    }
}

impl Shell {
    pub(super) fn open_profile_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let catalogue = if self.settings.transient {
            Ok(Catalogue::default())
        } else {
            Catalogue::load()
        };
        match catalogue {
            Ok(catalogue) => {
                self.profiles.catalogue = catalogue;
                self.profiles.reload(&self.settings);
                self.profiles.draft.clear();
                self.profiles.draft_selected = false;
                self.profiles.draft_color = PROFILE_COLORS[0];
                self.set_profile_screen(Some(Screen::Select), window, cx);
            }
            Err(error) => {
                self.notice = Some(format!("Could not open profiles: {error}"));
                cx.notify();
            }
        }
    }

    fn set_profile_screen(
        &mut self,
        screen: Option<Screen>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.profiles.screen = screen;
        self.profiles.error = None;
        match screen {
            Some(Screen::Add) => self.profiles.name_focus.focus(window, cx),
            Some(_) => self.profiles.focus.focus(window, cx),
            None => self.focus.focus(window, cx),
        }
        cx.notify();
    }

    fn activate_profile(&mut self, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        if id == Some(self.settings.profile_id) {
            self.set_profile_screen(None, window, cx);
            return;
        }
        if self.settings.transient {
            self.profiles.error = Some("Profiles are unavailable with a temporary library.".into());
            cx.notify();
            return;
        }
        self.remember_podcast(false);
        self.remember_server_song(false);
        let result = match id {
            Some(id) => self.profiles.catalogue.activate(id, &self.settings),
            None => self.profiles.catalogue.create(
                &self.profiles.draft,
                self.profiles.draft_color.id,
                &self.settings,
            ),
        };
        match result {
            Ok(settings) => {
                if let Some(mini) = self.mini_window.take() {
                    let _ = mini.update(cx, |_, window, _| window.remove_window());
                }
                self.player.output = None;
                let font = self.theme.font.clone();
                let chrome = self.client_chrome;
                window.replace_root(cx, |window, cx| {
                    crate::mount_shell(window, settings, font, chrome, None, cx)
                });
            }
            Err(error) => {
                self.profiles.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn delete_profile(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if id == self.settings.profile_id || self.settings.transient {
            return;
        }
        match self.profiles.catalogue.delete(id) {
            Ok(()) => {
                self.profiles.reload(&self.settings);
                let next = if self.profiles.entries.len() > 1 {
                    Screen::Manage
                } else {
                    Screen::Select
                };
                self.set_profile_screen(Some(next), window, cx);
            }
            Err(error) if !self.profiles.catalogue.ids.contains(&id) => {
                self.profiles.reload(&self.settings);
                self.set_profile_screen(Some(Screen::Select), window, cx);
                self.profiles.error = Some(error.to_string());
            }
            Err(error) => {
                self.profiles.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn profile_keys(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let key = &event.keystroke;
        let command = key.modifiers.control || key.modifiers.platform;
        match key.key.as_str() {
            "escape" => {
                let previous = match self.profiles.screen {
                    Some(Screen::Delete(_)) => Some(Screen::Manage),
                    Some(Screen::Add) => Some(Screen::Select),
                    _ => None,
                };
                self.set_profile_screen(previous, window, cx);
                return;
            }
            "tab" => {
                if key.modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                return;
            }
            _ => {}
        }
        if self.profiles.screen != Some(Screen::Add) || !self.profiles.name_focus.is_focused(window)
        {
            return;
        }
        let profiles = &mut self.profiles;
        match key.key.as_str() {
            "enter" if !profiles.draft.trim().is_empty() => {
                return self.activate_profile(None, window, cx);
            }
            "a" if command => profiles.draft_selected = true,
            "c" if command && profiles.draft_selected => {
                cx.write_to_clipboard(ClipboardItem::new_string(profiles.draft.clone()));
            }
            "x" if command && profiles.draft_selected => {
                cx.write_to_clipboard(ClipboardItem::new_string(std::mem::take(
                    &mut profiles.draft,
                )));
                profiles.draft_selected = false;
            }
            "v" if command => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    profiles.append_name(&text);
                }
            }
            "backspace" | "delete" if profiles.draft_selected => {
                profiles.draft.clear();
                profiles.draft_selected = false;
            }
            "backspace" => {
                if let Some((start, _)) = profiles.draft.grapheme_indices(true).next_back() {
                    profiles.draft.truncate(start);
                }
            }
            _ if !command => {
                if let Some(text) = &key.key_char {
                    profiles.append_name(text);
                }
            }
            _ => {}
        }
        cx.notify();
    }
}

pub(super) fn render(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Option<AnyElement> {
    let screen = shell.profiles.screen?;
    let select = matches!(screen, Screen::Select | Screen::Manage);
    let body = match screen {
        Screen::Select | Screen::Manage => selection(shell, screen == Screen::Manage, cx),
        Screen::Add => create(shell, theme, cx),
        Screen::Delete(id) => confirm_delete(shell, id, theme, cx),
    };

    Some(
        gpui::deferred(
            div()
                .id("profile-switcher")
                .track_focus(&shell.profiles.focus)
                .tab_group()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .p(px(16.))
                .when(select, |overlay| overlay.py(px(64.)))
                .text_color(WHITE)
                .on_key_down(cx.listener(Shell::profile_keys))
                .child(
                    div()
                        .id("profile-scrim")
                        .absolute()
                        .inset_0()
                        .bg(rgba(0x000000cc))
                        .on_click(cx.listener(|shell, _, window, cx| {
                            shell.set_profile_screen(None, window, cx)
                        })),
                )
                .child(
                    div()
                        .id("profile-body")
                        .max_h_full()
                        .max_w_full()
                        .occlude()
                        .overflow_y_scroll()
                        .child(body),
                )
                .when(select, |overlay| {
                    overlay
                        .when(
                            !shell.settings.transient && shell.profiles.entries.len() > 1,
                            |el| {
                                let managing = screen == Screen::Manage;
                                el.child(
                                    quiet_button(
                                        "profile-manage",
                                        if managing { "Done" } else { "Manage" },
                                        if managing {
                                            icons::CHECK
                                        } else {
                                            icons::PENCIL
                                        },
                                    )
                                    .absolute()
                                    .occlude()
                                    .top(px(24.))
                                    .left(px(24.))
                                    .px(px(12.))
                                    .py(px(8.))
                                    .rounded_full()
                                    .gap(px(8.))
                                    .hover(|style| style.bg(zinc(8)).text_color(WHITE))
                                    .on_click(cx.listener(
                                        move |shell, _, window, cx| {
                                            cx.stop_propagation();
                                            let next = if managing {
                                                Screen::Select
                                            } else {
                                                Screen::Manage
                                            };
                                            shell.set_profile_screen(Some(next), window, cx);
                                        },
                                    )),
                                )
                            },
                        )
                        .child(
                            button("dismiss-profile-switcher", "Close")
                                .absolute()
                                .occlude()
                                .top(px(24.))
                                .right(px(24.))
                                .size(px(40.))
                                .justify_center()
                                .rounded_full()
                                .text_color(zinc(4))
                                .hover(|style| style.bg(zinc(8)).text_color(WHITE))
                                .child(icon(icons::X, 24.))
                                .on_click(cx.listener(|shell, _, window, cx| {
                                    shell.set_profile_screen(None, window, cx)
                                })),
                        )
                }),
        )
        .with_priority(10)
        .into_any_element(),
    )
}

fn zinc(stop: usize) -> Rgba {
    ZINC[stop].rgb().into()
}

fn button(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .aria_label(label)
        .flex()
        .items_center()
        .cursor_pointer()
}

fn quiet_button(id: &'static str, label: &'static str, glyph: &'static str) -> Stateful<Div> {
    button(id, label)
        .gap(px(4.))
        .typeset(14., 20., FontWeight::NORMAL)
        .text_color(zinc(4))
        .child(icon(glyph, 16.))
        .child(label)
}

fn selection(shell: &Shell, manage: bool, cx: &mut Context<Shell>) -> Div {
    div()
        .max_w(px(768.))
        .when(manage, |el| el.pb(px(12.)))
        .flex()
        .flex_col()
        .items_center()
        .text_center()
        .child(div().typeset(36., 40., FontWeight::BOLD).child(if manage {
            "Manage profiles"
        } else {
            "Who's listening?"
        }))
        .child(
            div()
                .mt(px(12.))
                .typeset(16., 24., FontWeight::NORMAL)
                .text_color(zinc(5))
                .child(if manage {
                    "Select a profile to remove. The active profile cannot be deleted from here."
                } else {
                    "Select your profile to find your libraries and playlists"
                }),
        )
        .child(
            div()
                .mt(px(48.))
                .flex()
                .flex_wrap()
                .justify_center()
                .items_start()
                .gap(px(32.))
                .children(
                    shell
                        .profiles
                        .entries
                        .iter()
                        .map(|entry| profile_tile(entry, shell.settings.profile_id, manage, cx)),
                )
                .children((!manage && !shell.settings.transient).then(|| add_tile(cx))),
        )
        .children(
            shell
                .profiles
                .error
                .as_ref()
                .map(|text| error_message(text).mt(px(16.))),
        )
}

fn tile_frame() -> Div {
    div()
        .size(px(128.))
        .rounded(px(16.))
        .border_2()
        .flex()
        .items_center()
        .justify_center()
}

fn add_tile(cx: &mut Context<Shell>) -> Stateful<Div> {
    button("add-profile", "Add")
        .w(px(128.))
        .flex_col()
        .gap(px(12.))
        .text_color(zinc(5))
        .group("add-profile")
        .child(
            tile_frame()
                .border_dashed()
                .border_color(zinc(6))
                .group_hover("add-profile", |style| {
                    style.border_color(zinc(5)).text_color(zinc(4))
                })
                .child(icon(icons::PLUS, 40.)),
        )
        .child(div().typeset(16., 24., FontWeight::MEDIUM).child("Add"))
        .on_click(cx.listener(|shell, _, window, cx| {
            shell.set_profile_screen(Some(Screen::Add), window, cx)
        }))
}

fn initial(name: &str) -> String {
    name.trim()
        .graphemes(true)
        .next()
        .unwrap_or("?")
        .to_uppercase()
}

fn profile_tile(
    entry: &Entry,
    active: u64,
    manage: bool,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let id = entry.id;
    let current = id == active;
    let locked = current && manage;
    let letter = initial(&entry.name);
    let border = if current {
        entry.color.swatch.into()
    } else {
        zinc(7)
    };
    let face = tile_frame()
        .relative()
        .border_color(border)
        .bg(zinc(8))
        .shadow_lg()
        .text_color(zinc(3))
        .typeset(48., 48., FontWeight::BOLD)
        .when(!current, |tile| {
            tile.group_hover("profile-option", |style| style.border_color(zinc(5)))
        })
        .when(locked, |tile| tile.opacity(0.6))
        .map(|tile| match &entry.avatar {
            Some(path) => tile.child(
                img(path.as_path())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .rounded(px(14.))
                    .object_fit(ObjectFit::Cover)
                    .with_fallback(move || {
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(letter.clone())
                            .into_any_element()
                    }),
            ),
            None => tile.child(letter),
        })
        .when(current && !manage, |tile| {
            tile.child(
                profile_badge(entry.color.swatch.into(), icons::CHECK, 40.)
                    .right(px(-12.))
                    .bottom(px(-12.)),
            )
        })
        .when(!current && manage, |tile| {
            tile.child(
                profile_badge(rgb(0xe72430), icons::TRASH, 44.)
                    .right(px(-14.))
                    .top(px(-14.))
                    .id(("profile-delete-badge", id))
                    .aria_label(format!("Delete profile {}", entry.name))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0xfb2c36)))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        cx.stop_propagation();
                        if id != shell.settings.profile_id {
                            shell.set_profile_screen(Some(Screen::Delete(id)), window, cx);
                        }
                    })),
            )
        });

    div()
        .id(("profile-tile", id))
        .aria_label(entry.name.clone())
        .w(px(128.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(12.))
        .group("profile-option")
        .child(face)
        .child(
            div()
                .max_w_full()
                .truncate()
                .typeset(16., 24., FontWeight::MEDIUM)
                .child(entry.name.clone()),
        )
        .child(
            div()
                .typeset(12., 16., FontWeight::NORMAL)
                .text_color(zinc(5))
                .child(if current {
                    "Active profile"
                } else if manage {
                    "Click to delete"
                } else {
                    "Switch"
                }),
        )
        .when(!locked, |tile| {
            tile.tab_index(0)
                .cursor_pointer()
                .on_click(cx.listener(move |shell, _, window, cx| {
                    if manage {
                        if id != shell.settings.profile_id {
                            shell.set_profile_screen(Some(Screen::Delete(id)), window, cx);
                        }
                    } else {
                        shell.activate_profile(Some(id), window, cx);
                    }
                }))
        })
}

fn profile_badge(color: Rgba, glyph: &'static str, size: f32) -> Div {
    div()
        .absolute()
        .size(px(size))
        .rounded_full()
        .border_4()
        .border_color(zinc(9))
        .bg(color)
        .text_color(WHITE)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(glyph, 16.))
}

fn dialog(theme: &Theme) -> Div {
    div()
        .w(px(448.))
        .max_w_full()
        .p(px(32.))
        .flex()
        .flex_col()
        .rounded(px(24.))
        .border_1()
        .border_color(zinc(8))
        .bg(Rgba::from(theme.preset.surface_dark_elevated))
        .shadow_lg()
}

fn dialog_back(target: Screen, cx: &mut Context<Shell>) -> Stateful<Div> {
    quiet_button("profile-dialog-back", "Back", icons::ARROW_LEFT)
        .self_start()
        .mb(px(24.))
        .hover(|style| style.text_color(zinc(2)))
        .on_click(cx.listener(move |shell, _, window, cx| {
            shell.set_profile_screen(Some(target), window, cx)
        }))
}

fn dialog_heading(face: Div, title: impl Into<gpui::SharedString>, subtitle: &'static str) -> Div {
    div()
        .mb(px(24.))
        .flex()
        .flex_col()
        .items_center()
        .text_center()
        .child(face)
        .child(
            div()
                .mt(px(16.))
                .typeset(24., 32., FontWeight::BOLD)
                .child(title.into()),
        )
        .child(
            div()
                .mt(px(8.))
                .typeset(14., 22.75, FontWeight::NORMAL)
                .text_color(zinc(4))
                .child(subtitle),
        )
}

fn dialog_icon(color: ProfileColor) -> Div {
    div()
        .size(px(80.))
        .rounded(px(16.))
        .border_1()
        .border_color(color.swatch.at(0.4))
        .bg(zinc(8))
        .text_color(Rgba::from(color.bright))
        .flex()
        .items_center()
        .justify_center()
}

fn divider() -> Div {
    div().mb(px(24.)).h(px(1.)).bg(zinc(8))
}

fn error_message(text: &str) -> Div {
    div()
        .mb(px(16.))
        .px(px(16.))
        .py(px(12.))
        .rounded(px(12.))
        .border_1()
        .border_color(rgba(0xfb2c3666))
        .bg(rgba(0xfb2c361a))
        .text_color(rgb(0xff6467))
        .typeset(14., 20., FontWeight::NORMAL)
        .child(text.to_owned())
}

fn footer() -> Div {
    div().flex().items_center().justify_end().gap(px(12.))
}

fn cancel(cx: &mut Context<Shell>, screen: Option<Screen>) -> Stateful<Div> {
    button("cancel-profile-action", "Cancel")
        .px(px(16.))
        .py(px(8.))
        .typeset(14., 20., FontWeight::MEDIUM)
        .text_color(zinc(4))
        .hover(|style| style.text_color(zinc(2)))
        .child("Cancel")
        .on_click(
            cx.listener(move |shell, _, window, cx| shell.set_profile_screen(screen, window, cx)),
        )
}

fn confirm_button(
    id: &'static str,
    label: &'static str,
    glyph: &'static str,
    color: ProfileColor,
) -> Stateful<Div> {
    button(id, label)
        .px(px(20.))
        .py(px(8.))
        .gap(px(8.))
        .rounded(px(12.))
        .bg(Rgba::from(color.swatch))
        .typeset(14., 20., FontWeight::SEMIBOLD)
        .child(icon(glyph, 16.))
        .child(label)
}

fn confirm_delete(shell: &Shell, id: u64, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let name = shell
        .profiles
        .entries
        .iter()
        .find(|entry| entry.id == id)
        .map_or("this profile", |entry| &entry.name);
    let red = color(Some("red"));
    dialog(theme)
        .child(dialog_back(Screen::Manage, cx))
        .child(dialog_heading(
            dialog_icon(red).child(icon(icons::TRASH, 32.)),
            format!("Delete {name}?"),
            "This profile will be permanently removed.",
        ))
        .child(divider())
        .child(
            div()
                .mb(px(24.))
                .px(px(16.))
                .py(px(12.))
                .rounded(px(12.))
                .border_1()
                .border_color(red.swatch.at(0.3))
                .bg(red.swatch.at(0.1))
                .text_color(rgb(0xffa2a2))
                .typeset(14., 22.75, FontWeight::NORMAL)
                .child("All libraries, playlists and listening history for this profile will be lost. This action cannot be undone."),
        )
        .children(shell.profiles.error.as_ref().map(|text| error_message(text)))
        .child(
            footer()
                .child(cancel(cx, Some(Screen::Manage)))
                .child(confirm_button("delete-profile-confirm", "Delete profile", icons::TRASH, red)
                    .hover(|style| style.bg(rgb(0xe7000b)))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.delete_profile(id, window, cx)
                    }))),
        )
}

fn create(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let draft = &shell.profiles.draft;
    let color = shell.profiles.draft_color;
    let can_submit = !draft.trim().is_empty();
    dialog(theme)
        .child(dialog_back(Screen::Select, cx))
        .child(dialog_heading(
            dialog_icon(color)
                .typeset(48., 48., FontWeight::BOLD)
                .child(initial(draft)),
            "New profile",
            "Create a profile to personalise your experience",
        ))
        .child(divider())
        .child(
            div()
                .mb(px(24.))
                .child(tracked(
                    "PROFILE NAME",
                    1.,
                    zinc(4),
                    10.,
                    14.,
                    FontWeight::BOLD,
                ))
                .child(
                    div()
                        .id("profile-name")
                        .track_focus(&shell.profiles.name_focus)
                        .tab_index(0)
                        .aria_label("Profile name")
                        .mt(px(8.))
                        .h(px(50.))
                        .px(px(16.))
                        .flex()
                        .items_center()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(zinc(7))
                        .focus_visible(|style| style.border_color(rgb(0x00bc7d)))
                        .bg(zinc(8).opacity(0.5))
                        .cursor_text()
                        .typeset(16., 24., FontWeight::NORMAL)
                        .on_click(cx.listener(|shell, _, window, cx| {
                            shell.profiles.draft_selected = false;
                            shell.profiles.name_focus.focus(window, cx);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when(shell.profiles.draft_selected, |el| el.bg(rgb(0x006045)))
                                .text_color(if draft.is_empty() { zinc(5) } else { WHITE })
                                .child(if draft.is_empty() {
                                    "Enter a name…".into()
                                } else {
                                    draft.clone()
                                }),
                        ),
                ),
        )
        .child(
            div()
                .mb(px(32.))
                .child(tracked(
                    "PROFILE COLOUR",
                    1.,
                    zinc(4),
                    10.,
                    14.,
                    FontWeight::BOLD,
                ))
                .child(
                    div().mt(px(12.)).flex().flex_wrap().gap(px(8.)).children(
                        PROFILE_COLORS
                            .into_iter()
                            .enumerate()
                            .map(|(index, swatch)| {
                                div()
                                    .id(("profile-colour", index))
                                    .tab_index(0)
                                    .aria_label(format!("Colour {}", swatch.id))
                                    .relative()
                                    .size(px(32.))
                                    .rounded_full()
                                    .cursor_pointer()
                                    .bg(Rgba::from(swatch.swatch))
                                    .hover(move |style| style.bg(Rgba::from(swatch.bright)))
                                    .when(swatch.id == color.id, |el| {
                                        el.child(
                                            div()
                                                .absolute()
                                                .top(px(-4.))
                                                .left(px(-4.))
                                                .size(px(40.))
                                                .rounded_full()
                                                .border_2()
                                                .border_color(Rgba::from(swatch.bright)),
                                        )
                                    })
                                    .on_click(cx.listener(move |shell, _, window, cx| {
                                        shell.profiles.draft_color = swatch;
                                        shell.profiles.name_focus.focus(window, cx);
                                        cx.notify();
                                    }))
                            }),
                    ),
                ),
        )
        .children(
            shell
                .profiles
                .error
                .as_ref()
                .map(|text| error_message(text)),
        )
        .child(
            footer().child(cancel(cx, None)).child(
                confirm_button("create-profile", "Create profile", icons::PLUS, color)
                    .tab_stop(can_submit)
                    .when(!can_submit, |el| el.opacity(0.5).cursor_default())
                    .when(can_submit, |el| {
                        el.hover(move |style| style.bg(Rgba::from(color.bright)))
                            .on_click(cx.listener(|shell, _, window, cx| {
                                shell.activate_profile(None, window, cx)
                            }))
                    }),
            ),
        )
}
