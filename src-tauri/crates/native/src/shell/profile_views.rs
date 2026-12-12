use super::{Shell, ViewId};
use crate::{
    assets::icons,
    theme::Theme,
    ui::{icon, icon_button, pill, tracked, StudioStyled as _},
};
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FocusHandle, FontWeight, Stateful};
use unicode_segmentation::UnicodeSegmentation as _;

pub(super) struct Editor {
    pub(super) focus: FocusHandle,
    draft: Option<String>,
}

impl Editor {
    pub(super) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            focus: cx.focus_handle(),
            draft: None,
        }
    }
}

const FEEDBACK_EMAIL: &str = "contact@waveflow.app";
const FEEDBACK_MAILTO: &str = "mailto:contact@waveflow.app";

pub(super) fn menu(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let language = shell.language();
    let rtl = language.is_rtl();
    div()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(10.))
        .bg(theme.zinc_mode(0, 8))
        .child(
            div()
                .flex()
                .when(rtl, |el| el.flex_row_reverse().text_right())
                .items_center()
                .gap(px(12.))
                .px(px(14.))
                .py(px(15.))
                .border_b_1()
                .border_color(theme.studio.line)
                .child(super::sidebar::avatar_sized(shell, 40.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .truncate()
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .child(shell.profile.name.clone()),
                        )
                        .child(
                            div()
                                .typeset(12., 16., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(language.text("topbar.profile.user", "Local profile")),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .px(px(7.))
                .py(px(7.))
                .child(
                    item(
                        "profile-switch",
                        language.text("topbar.profile.changeProfile", "Change profile"),
                        icons::USERS,
                        rtl,
                        theme,
                    )
                    .on_click(
                        cx.listener(|shell, _, window, cx| shell.open_profile_switcher(window, cx)),
                    ),
                )
                .children(
                    [
                        ("profile-local", icons::USERS, ViewId::Profile),
                        (
                            "profile-stats",
                            icons::CHART_NO_AXES_COLUMN,
                            ViewId::Statistics,
                        ),
                        ("profile-settings", icons::SETTINGS_2, ViewId::Settings),
                        ("profile-feedback", icons::MESSAGE_SQUARE, ViewId::Feedback),
                        ("profile-about", icons::INFO, ViewId::About),
                    ]
                    .into_iter()
                    .map(|(id, glyph, route)| {
                        item(id, route.localized_label(language), glyph, rtl, theme).on_click(
                            cx.listener(move |shell, _, _, cx| {
                                shell.menu = None;
                                shell.go(route.clone(), cx);
                                cx.notify();
                            }),
                        )
                    }),
                ),
        )
        .child(
            div()
                .p(px(7.))
                .border_t_1()
                .border_color(theme.studio.line)
                .child(
                    item(
                        "profile-quit",
                        language.text("topbar.profile.quit", "Quit app"),
                        icons::LOG_OUT,
                        rtl,
                        theme,
                    )
                    .text_color(gpui::rgb(0xff555d))
                    .on_click(cx.listener(|_, _, _, cx| cx.quit())),
                ),
        )
}

fn item(
    id: &'static str,
    label: &'static str,
    glyph: &'static str,
    rtl: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let hover = theme.studio.tone_strong;
    div()
        .id(id)
        .h(px(36.))
        .px(px(8.))
        .rounded(px(5.))
        .flex()
        .when(rtl, |el| el.flex_row_reverse())
        .items_center()
        .gap(px(11.))
        .cursor_pointer()
        .hover(move |el| el.bg(hover))
        .typeset(14., 20., FontWeight::NORMAL)
        .child(div().text_color(theme.studio.ink_3).child(icon(glyph, 16.)))
        .child(label)
}

fn heading(title: &'static str, theme: &Theme) -> Div {
    div()
        .typeset(28., 35., FontWeight::BOLD)
        .text_color(theme.studio.ink)
        .child(title)
}

pub(super) fn profile(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let editing = shell.profile_editor.draft.is_some();
    let name = shell
        .profile_editor
        .draft
        .as_deref()
        .unwrap_or(shell.profile.name.as_ref());
    div()
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(heading("Local profile", theme))
        .child(
            div()
                .text_color(theme.studio.ink_3)
                .child("Edit the name and picture of your active profile."),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(14.))
                .p(px(14.))
                .rounded(px(12.))
                .bg(theme.studio.tone)
                .child(super::sidebar::avatar(shell, true))
                .child(
                    div()
                        .id("profile-name-input")
                        .track_focus(&shell.profile_editor.focus)
                        .flex_1()
                        .min_w_0()
                        .h(px(36.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .cursor_text()
                        .border_1()
                        .rounded(px(7.))
                        .border_color(if editing {
                            theme.studio.accent
                        } else {
                            theme.studio.line
                        })
                        .child(div().truncate().child(name.to_owned()))
                        .on_click(cx.listener(|shell, _, window, cx| {
                            if shell.profile_editor.draft.is_none() {
                                shell.profile_editor.draft = Some(shell.profile.name.to_string());
                            }
                            shell.profile_editor.focus.focus(window, cx);
                            cx.notify();
                        }))
                        .on_key_down(cx.listener(
                            |shell, event: &gpui::KeyDownEvent, window, cx| {
                                cx.stop_propagation();
                                let cmd = event.keystroke.modifiers.control
                                    || event.keystroke.modifiers.platform;
                                let Some(draft) = &mut shell.profile_editor.draft else {
                                    return;
                                };
                                match event.keystroke.key.as_str() {
                                    "enter" => {
                                        let name = draft.trim();
                                        if name.is_empty() {
                                            return;
                                        }
                                        shell.settings.profile_name = Some(name.to_owned());
                                        shell.profile.name = name.to_owned().into();
                                        shell.profile_editor.draft = None;
                                        shell.save();
                                        shell.focus.focus(window, cx);
                                    }
                                    "escape" => {
                                        shell.profile_editor.draft = None;
                                        shell.focus.focus(window, cx);
                                    }
                                    "a" if cmd => draft.clear(),
                                    "backspace" => {
                                        if let Some((index, _)) =
                                            draft.grapheme_indices(true).next_back()
                                        {
                                            draft.truncate(index);
                                        }
                                    }
                                    _ if !cmd => {
                                        if let Some(text) = &event.keystroke.key_char {
                                            if draft.graphemes(true).count() < 50 {
                                                draft.push_str(text);
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                                cx.notify();
                            },
                        )),
                )
                .child(
                    pill("profile-save-name", "Save name", icons::SAVE, true, theme)
                        .when(!editing, |el| el.opacity(0.55).cursor_default())
                        .when(editing, |el| {
                            el.on_click(cx.listener(|shell, _, window, cx| {
                                if let Some(name) = shell
                                    .profile_editor
                                    .draft
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|name| !name.is_empty())
                                {
                                    shell.settings.profile_name = Some(name.to_owned());
                                    shell.profile.name = name.to_owned().into();
                                    shell.profile_editor.draft = None;
                                    shell.save();
                                    shell.focus.focus(window, cx);
                                    cx.notify();
                                }
                            }))
                        }),
                ),
        )
        .into_any_element()
}

pub(super) fn statistics(shell: &Shell, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(20.))
        .child(heading("Statistics", theme))
        .child(
            div()
                .text_color(theme.studio.ink_3)
                .child("Library and activity in this native profile."),
        )
        .child(
            div().flex().flex_wrap().gap(px(12.)).children(
                [
                    ("Tracks", shell.library.tracks.len()),
                    ("Albums", shell.library.albums.len()),
                    ("Artists", shell.library.artists.len()),
                    ("Playlists", shell.settings.playlists.len()),
                    ("Liked tracks", shell.settings.liked.len()),
                    ("Recently played", shell.settings.recent.len()),
                ]
                .into_iter()
                .map(|(label, count)| {
                    div()
                        .min_w(px(144.))
                        .p(px(16.))
                        .rounded(px(12.))
                        .bg(theme.studio.tone)
                        .child(
                            div()
                                .typeset(24., 30., FontWeight::BOLD)
                                .child(count.to_string()),
                        )
                        .child(
                            div()
                                .typeset(13., 18., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(label),
                        )
                }),
            ),
        )
        .into_any_element()
}

const NATIVE_VERSION: &str = env!("CARGO_PKG_VERSION");
const LOCKFILE: &str = include_str!("../../../../Cargo.lock");
const CHANGELOG: &str = include_str!("../../../../../CHANGELOG.md");
const RELEASES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");

pub(super) fn about(theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let large_version = theme.studio.ink.opacity(0.065);
    let hero_bg = theme.studio.surface;
    let (release, date, changes) = latest_changes();
    div()
        .w_full()
        .max_w(px(896.))
        .mx_auto()
        .flex()
        .flex_col()
        .gap(px(28.))
        .pb(px(72.))
        .child(page_header("About", theme, cx))
        .child(
            div()
                .relative()
                .overflow_hidden()
                .p(px(40.))
                .rounded(px(24.))
                .bg(gpui::linear_gradient(
                    120.,
                    gpui::linear_color_stop(hero_bg, 0.),
                    gpui::linear_color_stop(hero_bg.blend(theme.studio.ink.opacity(0.06)), 1.),
                ))
                .child(
                    div()
                        .absolute()
                        .right(px(26.))
                        .top(px(14.))
                        .typeset(108., 122., FontWeight::BOLD)
                        .text_color(large_version)
                        .child(NATIVE_VERSION),
                )
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .typeset(30., 36., FontWeight::BOLD)
                                .child(
                                    div()
                                        .text_color(theme.studio.accent)
                                        .child(icon(icons::WAVEFLOW_LOGO, 28.)),
                                )
                                .child(div().flex().child("Wave").child(
                                    div().text_color(theme.studio.accent_text).child("Flow"),
                                )),
                        )
                        .child(
                            div()
                                .typeset(16., 24., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child("High-definition music player · Studio native preview"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .px(px(8.))
                                        .rounded_full()
                                        .bg(theme.studio.accent)
                                        .text_color(super::WHITE)
                                        .typeset(12., 23., FontWeight::BOLD)
                                        .child(format!("v{NATIVE_VERSION}")),
                                )
                                .child(
                                    div()
                                        .text_color(theme.studio.ink_3)
                                        .typeset(13., 18., FontWeight::NORMAL)
                                        .child("GPL-3.0 License"),
                                ),
                        )
                        .child(
                            div().flex().child(
                                pill(
                                    "about-project-releases",
                                    "WaveFlow releases",
                                    icons::ARROW_UP_RIGHT,
                                    false,
                                    theme,
                                )
                                .on_click(cx.listener(|_, _, _, cx| cx.open_url(RELEASES))),
                            ),
                        )
                        .child(
                            div()
                                .typeset(12., 18., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child("Developed by WaveFlow Team"),
                        ),
                ),
        )
        .child(tech_section(
            "DESKTOP FRAMEWORK",
            &[("GPUI", locked_version("gpui")), ("Rust", "2021 edition")],
            theme,
        ))
        .child(tech_section(
            "RUST BACKEND",
            &[
                ("WaveFlow Core", locked_version("waveflow-core")),
                ("Tokio", locked_version("tokio")),
            ],
            theme,
        ))
        .child(tech_section(
            "AUDIO",
            &[
                ("Symphonia", locked_version("symphonia")),
                ("CPAL", locked_version("cpal")),
                ("Rubato", locked_version("rubato")),
            ],
            theme,
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .px(px(16.))
                .gap(px(4.))
                .child(kicker("KEYBOARD SHORTCUTS", theme))
                .children(super::SHORTCUTS.iter().map(|(label, key)| {
                    info_row(label, key, theme)
                        .when(!key.is_empty(), |el| el.text_color(theme.studio.ink))
                })),
        )
        .child(
            div()
                .px(px(16.))
                .flex()
                .flex_col()
                .gap(px(13.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(kicker("WAVEFLOW CHANGELOG", theme))
                        .child(
                            div()
                                .typeset(12., 18., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(format!("v{release}")),
                        ),
                )
                .children(changes.into_iter().map(|line| {
                    div()
                        .flex()
                        .gap(px(10.))
                        .items_start()
                        .child(
                            div()
                                .text_color(theme.studio.accent_text)
                                .child(icon(icons::SPARKLES, 15.)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .typeset(14., 22., FontWeight::NORMAL)
                                .child(line),
                        )
                        .child(
                            div()
                                .text_color(theme.studio.ink_3)
                                .typeset(11., 18., FontWeight::NORMAL)
                                .child(date),
                        )
                })),
        )
        .into_any_element()
}

fn kicker(title: &'static str, theme: &Theme) -> AnyElement {
    tracked(title, 1., theme.studio.ink_3, 10., 15., FontWeight::BOLD)
}

fn info_row(label: &str, value: &str, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .py(px(9.))
        .child(
            div()
                .typeset(14., 20., FontWeight::NORMAL)
                .child(label.to_owned()),
        )
        .child(
            div()
                .typeset(12., 18., FontWeight::MEDIUM)
                .text_color(theme.studio.ink_3)
                .child(value.to_owned()),
        )
}

fn tech_section(title: &'static str, items: &[(&str, &str)], theme: &Theme) -> Div {
    div()
        .px(px(16.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(kicker(title, theme))
        .child(
            div().flex().flex_wrap().gap(px(12.)).children(
                items
                    .iter()
                    .map(|(name, version)| info_row(name, version, theme).flex_1().min_w(px(235.))),
            ),
        )
}

fn locked_version(name: &str) -> &'static str {
    LOCKFILE
        .split("[[package]]")
        .find_map(|item| {
            let mut lines = item.lines().filter(|s| !s.is_empty());
            let package = lines.next()?.strip_prefix("name = \"")?.strip_suffix('"')?;
            (package == name).then_some(())?;
            lines
                .next()?
                .strip_prefix("version = \"")?
                .strip_suffix('"')
        })
        .unwrap_or("—")
}

fn latest_changes() -> (&'static str, &'static str, Vec<String>) {
    let mut releases = CHANGELOG.split("\n## ").skip(1);
    let first = releases.next().unwrap_or_default();
    let heading = first.lines().next().unwrap_or_default();
    let version = heading
        .strip_prefix('[')
        .and_then(|line| line.split_once(']'))
        .map_or("", |row| row.0);
    let date = heading
        .rsplit_once(" (")
        .and_then(|(_, when)| when.strip_suffix(')'))
        .unwrap_or("");
    let entries = first
        .lines()
        .filter_map(|line| {
            let item = line.strip_prefix("* ")?.split(" ([").next()?;
            Some(item.replace("**", ""))
        })
        .take(8)
        .collect();
    (version, date, entries)
}

fn page_header(title: &'static str, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .child(
            icon_button("profile-page-back", icons::ARROW_LEFT, 28., 18., theme).on_click(
                cx.listener(|shell, _, _, cx| {
                    if shell.can_go_back() {
                        shell.back(cx);
                    } else {
                        shell.go(ViewId::Home, cx);
                    }
                }),
            ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(heading(title, theme))
                .child(
                    div()
                        .w(px(32.))
                        .h(px(4.))
                        .rounded_full()
                        .bg(theme.studio.accent),
                ),
        )
}

pub(super) fn feedback(theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let accent = theme.studio.accent_text;
    let hero_start = theme
        .zinc_mode(0, 9)
        .blend(theme.studio.accent.opacity(0.22));
    let hero_end = theme.zinc_mode(1, 9);
    let hover = theme.studio.tone_strong;
    div().w_full().max_w(px(896.)).mx_auto().pb(px(80.)).flex().flex_col().gap(px(32.))
        .child(page_header("Feedback", theme, cx))
        .child(div().flex().items_start().gap(px(20.)).p(px(40.)).rounded(px(24.))
            .bg(gpui::linear_gradient(140., gpui::linear_color_stop(hero_start, 0.), gpui::linear_color_stop(hero_end, 1.)))
            .child(div().size(px(56.)).flex_shrink_0().flex().items_center().justify_center()
                .rounded(px(16.)).bg(theme.studio.accent_soft).text_color(accent)
                .child(icon(icons::MESSAGE_SQUARE, 28.)))
            .child(div().flex_1().min_w_0().flex().flex_col().gap(px(12.))
                .child(div().typeset(24., 32., FontWeight::BOLD).text_color(theme.studio.ink)
                    .child("Help us improve WaveFlow"))
                .child(div().typeset(16., 25., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                    .child("Spotted a bug, have an idea for improvement, or want to share your thoughts? We read every message and take your suggestions into account."))))
        .child(div().flex().flex_col().gap(px(16.))
            .child(div().px(px(16.)).child(tracked("CONTACT US", 1., theme.studio.ink_3, 10., 15., FontWeight::BOLD)))
            .child(div().id("feedback-compose").w_full().p(px(20.)).rounded(px(16.)).border_1()
                .border_color(theme.studio.line_strong).bg(theme.studio.tone)
                .flex().items_center().gap(px(16.)).cursor_pointer().hover(move |el| el.bg(hover))
                .child(div().size(px(48.)).flex_shrink_0().rounded(px(12.)).flex().items_center().justify_center()
                    .bg(theme.studio.accent_soft).text_color(accent).child(icon(icons::MAIL, 22.)))
                .child(div().flex_1().min_w_0()
                    .child(div().typeset(14., 20., FontWeight::SEMIBOLD).text_color(accent).child(FEEDBACK_EMAIL))
                    .child(div().typeset(12., 18., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                        .child("Bug, suggestion or question — we read every message")))
                .child(div().size(px(40.)).rounded_full().flex().items_center().justify_center()
                    .bg(theme.studio.accent_soft).text_color(accent).child(icon(icons::ARROW_RIGHT, 18.)))
                .on_click(cx.listener(|_, _, _, cx| cx.open_url(FEEDBACK_MAILTO)))))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_lists_the_native_stack_and_reads_the_repository_history() {
        for name in [
            "gpui",
            "waveflow-core",
            "cpal",
            "symphonia",
            "rubato",
            "tokio",
        ] {
            assert_ne!(
                locked_version(name),
                "—",
                "missing locked version for {name}"
            );
        }
        let (release, date, entries) = latest_changes();
        assert!(!release.is_empty() && !date.is_empty() && !entries.is_empty());
    }
}
