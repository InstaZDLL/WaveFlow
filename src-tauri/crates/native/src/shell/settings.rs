//! Studio preferences for the native app. Only settings that control a
//! native feature can be changed here; these never touch a Tauri profile.

use std::{io::Read, sync::Arc};

use gpui::{
    div, prelude::*, px, AnyElement, Context, Div, FocusHandle, FontWeight, Image, ImageFormat,
    Window,
};
use unicode_segmentation::UnicodeSegmentation as _;

use super::{listening::ListeningTab, sidebar, LibraryTab, Shell, ViewId};
use crate::{
    assets::icons,
    localization::{Language, LANGUAGES},
    theme::Theme,
    ui::{icon, icon_button, pill, tracked, StudioStyled as _},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Category {
    #[default]
    General,
    Appearance,
    Audio,
    Lyrics,
    Library,
    Connections,
    Shortcuts,
    Storage,
    Maintenance,
}

impl Category {
    fn localized_label(self, language: &'static Language) -> &'static str {
        let key = match self {
            Self::General => "settings.organization.categories.general",
            Self::Appearance => "settings.organization.categories.appearance",
            Self::Audio => "settings.organization.categories.playback",
            Self::Lyrics => "settings.organization.categories.media",
            Self::Library => "settings.organization.categories.library",
            Self::Connections => "settings.organization.categories.integrations",
            Self::Shortcuts => "settings.organization.categories.shortcuts",
            Self::Storage => "settings.organization.categories.data",
            Self::Maintenance => "settings.organization.categories.diagnostics",
        };
        language.text(key, self.metadata().0)
    }

    const ALL: [Self; 9] = [
        Self::General,
        Self::Appearance,
        Self::Audio,
        Self::Lyrics,
        Self::Library,
        Self::Connections,
        Self::Shortcuts,
        Self::Storage,
        Self::Maintenance,
    ];
    fn metadata(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::General => (
                "General",
                "Language, startup, playback",
                icons::SETTINGS_2,
                "profile avatar picture discover click",
            ),
            Self::Appearance => (
                "Appearance",
                "Skin, theme, windows",
                icons::PALETTE,
                "light dark colours immersive fullscreen mini player",
            ),
            Self::Audio => (
                "Audio",
                "Output, volume",
                icons::AUDIO_WAVEFORM,
                "playback sound mute device",
            ),
            Self::Lyrics => (
                "Lyrics",
                "Sources, display, desktop",
                icons::MIC_VOCAL,
                "follow synced lrc ttml import",
            ),
            Self::Library => (
                "Library",
                "Scanning, artwork",
                icons::LIBRARY,
                "folder music import rescan",
            ),
            Self::Connections => (
                "Connections",
                "Services, server, network",
                icons::ZAP,
                "offline remote radio extensions",
            ),
            Self::Shortcuts => (
                "Keyboard shortcuts",
                "Keyboard and media keys",
                icons::KEYBOARD,
                "space search arrow controls",
            ),
            Self::Storage => (
                "Storage and backups",
                "Settings, folders, cache",
                icons::DATABASE,
                "profile data json import export archive waveflow",
            ),
            Self::Maintenance => (
                "Maintenance",
                "About WaveFlow Native",
                icons::STETHOSCOPE,
                "version experimental help",
            ),
        }
    }

    fn matches(self, query: &str, language: &'static Language) -> bool {
        let (label, hint, _, keywords) = self.metadata();
        let translated = self.localized_label(language);
        let terms = format!("{translated} {label} {hint} {keywords}").to_lowercase();
        query
            .split_whitespace()
            .all(|term| terms.contains(&term.to_lowercase()))
    }
}

pub(super) struct Preferences {
    pub focus: FocusHandle,
    category: Category,
    query: String,
    language_open: bool,
    pub avatar: Option<Arc<Image>>,
}

impl Preferences {
    pub fn new(cx: &Context<Shell>) -> Self {
        Self {
            focus: cx.focus_handle(),
            category: Category::General,
            query: String::new(),
            language_open: false,
            avatar: None,
        }
    }
    pub fn clear_search(&mut self) {
        self.query.clear();
    }
}

impl Shell {
    fn settings_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" => {
                self.preferences.clear_search();
                self.focus.focus(window, cx);
            }
            "enter" => {
                if let Some(first) = Category::ALL
                    .into_iter()
                    .find(|cat| cat.matches(&self.preferences.query, self.language()))
                {
                    self.preferences.category = first;
                    self.view_changed(cx);
                }
                self.focus.focus(window, cx);
            }
            "backspace" => {
                if let Some((index, _)) = self.preferences.query.grapheme_indices(true).next_back()
                {
                    self.preferences.query.truncate(index);
                }
            }
            "a" if key.modifiers.control || key.modifiers.platform => {
                self.preferences.clear_search()
            }
            _ if !key.modifiers.control && !key.modifiers.platform => {
                if let Some(text) = &key.key_char {
                    if !text.chars().any(char::is_control) {
                        self.preferences.query.push_str(text);
                    }
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn choose_avatar(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose a profile picture".into()),
        });
        let destination = (!self.settings.transient)
            .then(|| self.settings.avatar_destination())
            .flatten();
        cx.spawn(async move |owner, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    use waveflow_core::artwork::avatar::{
                        normalize_avatar, MAX_AVATAR_SOURCE_BYTES,
                    };
                    let mut bytes = Vec::new();
                    std::fs::File::open(path)?
                        .take(MAX_AVATAR_SOURCE_BYTES + 1)
                        .read_to_end(&mut bytes)?;
                    let normalized = normalize_avatar(&bytes).map_err(|error| {
                        anyhow::anyhow!("Invalid profile picture ({})", error.code())
                    })?;
                    if let Some(path) = &destination {
                        if let Some(dir) = path.parent() {
                            std::fs::create_dir_all(dir)?;
                        }
                        waveflow_core::atomic_write::write_bytes(path, &normalized)?;
                    }
                    Ok::<_, anyhow::Error>((normalized, destination))
                })
                .await;
            let _ = owner.update(cx, |shell, cx| {
                match result {
                    Ok((bytes, destination)) => {
                        shell.preferences.avatar =
                            Some(Arc::new(Image::from_bytes(ImageFormat::Png, bytes)));
                        shell.settings.avatar = destination;
                        shell.save();
                    }
                    Err(error) => {
                        shell.notice =
                            Some(format!("Could not change the profile picture: {error}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

pub(super) fn render(
    shell: &Shell,
    theme: &Theme,
    width: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let language = shell.language();
    let rtl = language.is_rtl();
    let category = shell.preferences.category;
    let title = category.localized_label(language);
    let description = match category {
        Category::General => "Language, startup and how playback behaves.",
        Category::Appearance => "Choose how Studio and the player windows look.",
        Category::Audio => "Control the local output and playback volume.",
        Category::Lyrics => "Read and follow the lyrics for the current track.",
        Category::Library => "Manage the folders that make up your music library.",
        Category::Connections => "Services and network features.",
        Category::Shortcuts => "Control the native player from the keyboard.",
        Category::Storage => "Where WaveFlow Native keeps its settings and artwork.",
        Category::Maintenance => "Version and status of the native Studio experiment.",
    };
    let layout = div().gap(px(if width < 720. { 24. } else { 40. })).flex().items_start()
        .when(rtl, |el| el.flex_row_reverse())
        .when(width < 720., |el| el.flex_col().items_stretch())
        .child(navigation(shell, theme, width, cx))
        .child(div().flex_1().min_w_0()
            .child(div().typeset(25., 34., FontWeight::BOLD).text_color(theme.studio.ink).child(title))
            .child(div().mt(px(3.)).mb(px(32.)).typeset(14., 20., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                .child(description))
            .child(match category {
                Category::General => general(shell, theme, cx),
                Category::Appearance => appearance(shell, theme, cx),
                Category::Audio => audio(shell, theme, cx),
                Category::Lyrics => lyrics(shell, theme, cx),
                Category::Library => library(shell, theme, cx),
                Category::Connections => connections(shell, theme, cx),
                Category::Shortcuts => shortcuts(theme),
                Category::Storage => storage(shell, theme, cx),
                Category::Maintenance => info("ABOUT", icons::STETHOSCOPE, "WaveFlow Native",
                    "Studio · GPUI desktop experiment. This build does not modify your Tauri profile.", theme),
            }));
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(32.))
        .pb(px(80.))
        .child(
            div()
                .flex()
                .when(rtl, |el| el.flex_row_reverse().text_right())
                .items_center()
                .gap(px(16.))
                .child(
                    icon_button(
                        "settings-back",
                        if rtl {
                            icons::CHEVRON_RIGHT
                        } else {
                            icons::ARROW_LEFT
                        },
                        28.,
                        20.,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, _, cx| {
                        if shell.can_go_back() {
                            shell.back(cx);
                        } else {
                            shell.go(ViewId::Home, cx);
                        }
                    })),
                )
                .child(
                    div()
                        .child(
                            div()
                                .typeset(30., 36., FontWeight::BOLD)
                                .text_color(theme.studio.ink)
                                .child(language.text("settings.title", "Settings")),
                        )
                        .child(
                            div()
                                .mt(px(4.))
                                .w(px(32.))
                                .h(px(4.))
                                .rounded_full()
                                .bg(theme.studio.accent),
                        ),
                ),
        )
        .child(layout)
        .into_any_element()
}

fn navigation(shell: &Shell, theme: &Theme, width: f32, cx: &mut Context<Shell>) -> Div {
    let language = shell.language();
    let rtl = language.is_rtl();
    let entries = Category::ALL
        .into_iter()
        .filter(|category| category.matches(&shell.preferences.query, language))
        .collect::<Vec<_>>();
    div()
        .w(px(240.))
        .when(width < 720., |el| el.w_full())
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .id("settings-search")
                .track_focus(&shell.preferences.focus)
                .mb(px(18.))
                .h(px(40.))
                .w_full()
                .px(px(12.))
                .flex()
                .when(rtl, |el| el.flex_row_reverse().text_right())
                .items_center()
                .gap(px(8.))
                .bg(theme.studio.field)
                .rounded(px(8.))
                .border_1()
                .border_color(theme.studio.line_strong)
                .cursor_text()
                .text_color(theme.studio.ink_3)
                .typeset(12., 16., FontWeight::NORMAL)
                .on_key_down(cx.listener(Shell::settings_key))
                .on_click(
                    cx.listener(|shell, _, window, cx| shell.preferences.focus.focus(window, cx)),
                )
                .child(icon(icons::SEARCH, 16.))
                .child(div().flex_1().min_w_0().truncate().child(
                    if shell.preferences.query.is_empty() {
                        language
                            .text("settings.organization.search", "Search settings…")
                            .to_owned()
                    } else {
                        shell.preferences.query.clone()
                    },
                )),
        )
        .children(entries.is_empty().then(|| {
            div()
                .py(px(12.))
                .typeset(13., 18., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child("No matching settings")
        }))
        .children(entries.into_iter().map(|item| {
            let (label, hint, glyph, _) = item.metadata();
            let active = shell.preferences.category == item;
            let tone = theme.studio.tone;
            div()
                .id(label)
                .h(px(54.))
                .relative()
                .overflow_hidden()
                .flex()
                .when(rtl, |el| el.flex_row_reverse().text_right())
                .items_start()
                .p(px(12.))
                .gap(px(12.))
                .rounded(px(12.))
                .cursor_pointer()
                .hover(move |s| s.bg(tone))
                .when(active, |el| {
                    el.bg(theme.accent_mode(6, 5).opacity(0.13)).child(
                        div()
                            .absolute()
                            .when(rtl, |el| el.right_0())
                            .when(!rtl, |el| el.left_0())
                            .top(px(8.))
                            .bottom(px(8.))
                            .w(px(2.))
                            .bg(theme.studio.accent),
                    )
                })
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.preferences.category = item;
                    shell.focus.focus(window, cx);
                    shell.view_changed(cx);
                }))
                .child(icon(glyph, 17.).text_color(if active {
                    theme.studio.accent
                } else {
                    theme.studio.ink_3
                }))
                .child(
                    div()
                        .min_w_0()
                        .child(
                            div()
                                .typeset(14., 18., FontWeight::SEMIBOLD)
                                .text_color(theme.studio.ink)
                                .child(item.localized_label(language)),
                        )
                        .child(
                            div()
                                .mt(px(1.))
                                .typeset(11., 15., FontWeight::NORMAL)
                                .text_color(theme.studio.ink_3)
                                .child(hint),
                        ),
                )
        }))
}

fn general(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let avatar_set = shell.preferences.avatar.is_some() || shell.settings.avatar.is_some();
    groups()
        .child(group("PROFILE", "How it shows up in the app", theme).child(group_box(theme).child(row(
            icons::USER_ROUND, "Profile picture", "A picture from your computer. It replaces the initial wherever the profile appears.", theme,
            div().flex().items_center().gap(px(8.))
                .child(sidebar::avatar(shell, true))
                .child(pill("pick-avatar", "Choose a picture", icons::IMAGE, false, theme).rounded_full()
                    .on_click(cx.listener(|shell, _, _, cx| shell.choose_avatar(cx))))
                .children(avatar_set.then(|| icon_button("clear-avatar", icons::X, 26., 14., theme)
                    .on_click(cx.listener(|shell, _, _, cx| {
                        shell.preferences.avatar = None;
                        shell.settings.avatar = None;
                        shell.save();
                        cx.notify();
                    }))))
        ))))
        .child(group(shell.language().text("settings.language.title", "Language"), shell.language().text("settings.language.subtitle", "Interface language"), theme).child(group_box(theme)
            .child(language_picker(shell, theme, cx))
            .child(rule(theme))
            .child(row(icons::COMPASS, "Discovery tour", "Show the first steps again on Home.", theme,
                pill("discovery", "Show first steps", icons::COMPASS, false, theme)
                    .on_click(cx.listener(|shell, _, _, cx| { shell.show_first_steps = true; shell.go(ViewId::Home, cx); }))))
            .child(rule(theme))
            .child(row(icons::BARS, "Player controls", "See keyboard shortcuts for the native player.", theme,
                pill("player-shortcuts", "Open", icons::CHEVRON_RIGHT, false, theme)
                    .on_click(cx.listener(|shell, _, _, cx| { shell.preferences.category = Category::Shortcuts; shell.view_changed(cx); }))))
            .child(rule(theme))
            .child(row(icons::MEGAPHONE, "What’s new", "See the status of the native Studio experiment.", theme,
                pill("settings-whats-new", "Open", icons::CHEVRON_RIGHT, false, theme)
                    .on_click(cx.listener(|shell, _, _, cx| { shell.preferences.category = Category::Maintenance; shell.view_changed(cx); })))) ))
        .child(group("PLAYBACK", "", theme).child(group_box(theme)
            .child(row(icons::MOUSE_POINTER_CLICK, "Single-click play", "Play tracks from the list on a single click.", theme,
                toggle("play-click", shell.settings.single_click_play, theme).on_click(cx.listener(|shell, _, _, cx| {
                    shell.settings.single_click_play = !shell.settings.single_click_play;
                    shell.save(); cx.notify();
                }))))))
        .into_any_element()
}

fn language_picker(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let current = shell.language();
    let open = shell.preferences.language_open;
    div()
        .child(
            row(
                icons::GLOBE,
                current.text("settings.language.title", "Language"),
                current.text("settings.language.subtitle", "Interface language"),
                theme,
                pill(
                    "interface-language",
                    current.name,
                    if open {
                        icons::CHEVRON_UP
                    } else {
                        icons::CHEVRON_DOWN
                    },
                    open,
                    theme,
                )
                .on_click(cx.listener(|shell, _, _, cx| {
                    shell.preferences.language_open = !shell.preferences.language_open;
                    cx.notify();
                })),
            )
            .when(current.is_rtl(), |el| el.flex_row_reverse().text_right()),
        )
        .children(open.then(|| {
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .px(px(20.))
                .pb(px(12.))
                .when(current.is_rtl(), |el| el.flex_row_reverse())
                .children(LANGUAGES.iter().map(|language| {
                    pill(
                        language.code,
                        language.name,
                        icons::GLOBE,
                        current.code == language.code,
                        theme,
                    )
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.settings.interface_language = Some(language.code.to_owned());
                        shell.preferences.language_open = false;
                        shell.save();
                        cx.notify();
                    }))
                }))
        }))
}

fn appearance(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    groups()
        .child(
            group("SKIN", "The layout and material of the interface", theme)
                .child(group_box(theme).child(super::appearance_cards::skin(theme))),
        )
        .child(
            group(
                "THEME AND COLOURS",
                "Interface colours and the accent",
                theme,
            )
            .child(group_box(theme).child(super::appearance_cards::themes(shell, theme, cx))),
        )
        .child(
            group(
                "PLAYER WINDOWS",
                "Applies the next time a window opens",
                theme,
            )
            .child(
                group_box(theme)
                    .child(row(
                        icons::MAXIMIZE_2,
                        "Open immersive in full screen",
                        "Take over the display and restore the previous window state on close.",
                        theme,
                        toggle(
                            "immersive-fullscreen-pref",
                            shell.settings.immersive_fullscreen,
                            theme,
                        )
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.settings.immersive_fullscreen =
                                !shell.settings.immersive_fullscreen;
                            shell.save();
                            cx.notify();
                        })),
                    ))
                    .child(rule(theme))
                    .child(row(
                        icons::COLUMNS_3,
                        "Show the immersive side panel",
                        "Show lyrics, queue and tracklist next to the artwork.",
                        theme,
                        toggle(
                            "immersive-panel-pref",
                            shell.settings.immersive_panel(),
                            theme,
                        )
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.settings.immersive_side_panel =
                                Some(!shell.settings.immersive_panel());
                            shell.save();
                            cx.notify();
                        })),
                    ))
                    .child(rule(theme))
                    .child(row(
                        icons::PIN,
                        "Float the mini-player",
                        "Ask the window manager to keep it above WaveFlow.",
                        theme,
                        toggle("mini-floating-pref", shell.settings.float_mini(), theme).on_click(
                            cx.listener(|shell, _, _, cx| {
                                shell.settings.mini_floating = Some(!shell.settings.float_mini());
                                shell.save();
                                cx.notify();
                            }),
                        ),
                    )),
            ),
        )
        .into_any_element()
}

fn audio(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let rate = shell
        .player
        .output
        .as_ref()
        .and_then(|output| output.sample_rate())
        .map(|rate| format!(" · {} kHz", f64::from(rate) / 1000.));
    groups()
        .child(
            group("OUTPUT", "", theme).child(
                group_box(theme)
                    .child(row(
                        icons::MONITOR_SPEAKER,
                        "Output device",
                        "WaveFlow Native follows the system output selected by your desktop.",
                        theme,
                        tag(format!("System default{}", rate.unwrap_or_default()), theme),
                    ))
                    .child(rule(theme))
                    .child(row(
                        icons::VOLUME_2,
                        "Playback volume",
                        "Shared with the main player, immersive view and mini-player.",
                        theme,
                        super::volume::wheel_group(
                            div()
                                .w(px(170.))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    super::volume::rail(
                                        "settings-volume",
                                        shell.player.volume,
                                        16.,
                                        theme.accent_mode(5, 5),
                                        theme.zinc_mode(3, 7),
                                        &cx.weak_entity(),
                                    )
                                    .flex_1(),
                                )
                                .child(tag(format!("{} %", shell.player.volume), theme)),
                            &cx.weak_entity(),
                        ),
                    )),
            ),
        )
        .into_any_element()
}

fn lyrics(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    groups()
        .child(
            group("DISPLAY", "Local LRC and TTML files", theme).child(
                group_box(theme)
                    .child(row(
                        icons::MIC_VOCAL,
                        "Follow the current line",
                        "Keep the active lyric in view as the track plays.",
                        theme,
                        toggle("follow-lyrics", shell.settings.follow_lyrics(), theme).on_click(
                            cx.listener(|shell, _, _, cx| {
                                shell.settings.lyrics_follow =
                                    Some(!shell.settings.follow_lyrics());
                                shell.save();
                                cx.notify();
                            }),
                        ),
                    ))
                    .child(rule(theme))
                    .child(row(
                        icons::FILE_SEARCH,
                        "Lyrics for the current track",
                        "Open a lyrics file or view the available lines in immersive mode.",
                        theme,
                        if shell.track().is_some() {
                            div()
                                .flex()
                                .gap(px(6.))
                                .child(
                                    pill(
                                        "choose-lyrics-settings",
                                        "Open lyrics file",
                                        icons::FILE_SEARCH,
                                        false,
                                        theme,
                                    )
                                    .on_click(
                                        cx.listener(|shell, _, _, cx| shell.import_lyrics(cx)),
                                    ),
                                )
                                .child(
                                    icon_button(
                                        "view-lyrics-settings",
                                        icons::MAXIMIZE_2,
                                        32.,
                                        16.,
                                        theme,
                                    )
                                    .on_click(cx.listener(
                                        |shell, _, window, cx| {
                                            shell.open_immersive(ListeningTab::Lyrics, window, cx)
                                        },
                                    )),
                                )
                        } else {
                            div().child(tag("No track selected", theme))
                        },
                    )),
            ),
        )
        .into_any_element()
}

fn library(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    groups()
        .child(
            group("MUSIC FOLDERS", "Files stay where they are", theme).child(
                group_box(theme)
                    .child(row(
                        icons::FOLDER,
                        "Folders",
                        "Add a folder to the native catalogue.",
                        theme,
                        pill(
                            "preferences-add-folder",
                            "Add a folder",
                            icons::FOLDER,
                            true,
                            theme,
                        )
                        .on_click(cx.listener(|shell, _, _, cx| shell.choose_folder(cx))),
                    ))
                    .child(rule(theme))
                    .child(row(
                        icons::REFRESH_CCW,
                        "Rescan library",
                        "Refresh metadata and artwork for the imported folders.",
                        theme,
                        pill(
                            "preferences-rescan",
                            "Rescan",
                            icons::REFRESH_CCW,
                            false,
                            theme,
                        )
                        .on_click(cx.listener(|shell, _, _, cx| shell.load_library(None, cx))),
                    ))
                    .child(rule(theme))
                    .child(row(
                        icons::LIBRARY,
                        "Browse folders",
                        &super::views::count(shell.settings.folders.len(), "folder"),
                        theme,
                        pill(
                            "preferences-folders",
                            "Open",
                            icons::CHEVRON_RIGHT,
                            false,
                            theme,
                        )
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.go(ViewId::Library(LibraryTab::Folders), cx)
                        })),
                    )),
            ),
        )
        .into_any_element()
}

fn shortcuts(theme: &Theme) -> AnyElement {
    groups()
        .child(
            group("KEYBOARD SHORTCUTS", "", theme).child(
                group_box(theme).children(
                    [
                        ("Play / pause", "Player windows", "Space"),
                        (
                            "Next or previous track",
                            "Immersive and mini-player",
                            "← / →",
                        ),
                        (
                            "Find music",
                            "Main window",
                            if cfg!(target_os = "macos") {
                                "⌘ F"
                            } else {
                                "Ctrl+F"
                            },
                        ),
                        (
                            "Open settings",
                            "Main window",
                            if cfg!(target_os = "macos") {
                                "⌘ ,"
                            } else {
                                "Ctrl+,"
                            },
                        ),
                        ("Toggle native fullscreen", "Immersive view", "F11"),
                        ("Close player overlay", "Player windows", "Esc"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (action, scope, key))| {
                        div().children((index > 0).then(|| rule(theme))).child(row(
                            icons::KEYBOARD,
                            action,
                            scope,
                            theme,
                            tag(key, theme),
                        ))
                    }),
                ),
            ),
        )
        .into_any_element()
}

fn storage(shell: &Shell, theme: &Theme, cx: &Context<Shell>) -> AnyElement {
    let text = if shell.settings.transient {
        "This temporary session does not change your native profile."
    } else {
        "Your folders, likes and saved queues are stored separately from Tauri."
    };
    let import = (!shell.settings.transient).then(|| {
        group(
            "PROFILE ARCHIVE",
            "Move a profile between WaveFlow Native and Tauri",
            theme,
        )
        .child(
            group_box(theme)
                .child(row(
                    icons::DATABASE,
                    "Import a WaveFlow profile",
                    "Open a .waveflow backup to create a separate native profile.",
                    theme,
                    pill(
                        "profile-archive-import",
                        "Import profile",
                        icons::UPLOAD,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, window, cx| {
                        shell.choose_profile_archive(window, cx);
                    })),
                ))
                .child(rule(theme))
                .child(row(
                    icons::DATABASE,
                    "Export this profile",
                    "Save a .waveflow backup with your library, playlists and activity.",
                    theme,
                    pill(
                        "profile-archive-export",
                        "Export profile",
                        icons::UPLOAD,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, window, cx| {
                        shell.export_profile_archive(window, cx);
                    })),
                )),
        )
    });
    groups()
        .children(import)
        .child(
            group("LOCAL DATA", "", theme).child(
                group_box(theme).child(row(
                    icons::DATABASE,
                    "Native settings",
                    text,
                    theme,
                    pill(
                        "open-settings-folder",
                        "Show in folder",
                        icons::FOLDER,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|shell, _, _, cx| {
                        match shell.settings.path().filter(|path| path.is_file()) {
                            Some(path) => cx.reveal_path(&path),
                            None => {
                                shell.notice =
                                    Some("No native settings file has been saved yet.".into());
                                cx.notify();
                            }
                        }
                    })),
                )),
            ),
        )
        .into_any_element()
}

fn connections(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    groups()
        .child(group("NETWORK", "", theme).child(group_box(theme).child(row(
            icons::GLOBE,
            "Offline Mode",
            "Turn off Web Radio playback and online lookups. Local music remains available.",
            theme,
            toggle("offline-mode", shell.settings.offline, theme)
                .on_click(cx.listener(|shell, _, _, cx| shell.network_toggle_offline(cx))),
        ))))
        .child(super::podcasts::render_server_connection(shell, theme, cx))
        .into_any_element()
}

fn info(title: &str, glyph: &'static str, label: &str, detail: &str, theme: &Theme) -> AnyElement {
    groups()
        .child(group(title, "", theme).child(group_box(theme).child(row(
            glyph,
            label,
            detail,
            theme,
            div(),
        ))))
        .into_any_element()
}

fn groups() -> Div {
    div().w_full().flex().flex_col().gap(px(36.))
}

fn group(title: &str, hint: &str, theme: &Theme) -> Div {
    div().w_full().flex().flex_col().gap(px(12.)).child(
        div()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(4.))
            .child(tracked(
                title.to_owned(),
                0.5,
                theme.studio.ink_2,
                12.,
                16.,
                FontWeight::BOLD,
            ))
            .child(
                div()
                    .typeset(11., 16., FontWeight::NORMAL)
                    .text_color(theme.studio.ink_3)
                    .child(hint.to_owned()),
            ),
    )
}

fn group_box(theme: &Theme) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .rounded(px(16.))
        .overflow_hidden()
        .border_1()
        .border_color(theme.studio.line)
        .bg(if theme.mode() == crate::theme::ThemeMode::Dark {
            gpui::rgb(0x1e1e20)
        } else {
            theme.studio.surface
        })
}

fn row(
    glyph: &'static str,
    label: &str,
    detail: &str,
    theme: &Theme,
    trailing: impl IntoElement,
) -> Div {
    div()
        .min_h(px(70.))
        .flex()
        .items_center()
        .gap(px(16.))
        .px(px(20.))
        .py(px(12.))
        .child(
            div()
                .size(px(32.))
                .flex_shrink_0()
                .rounded(px(10.))
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.studio.tone)
                .text_color(theme.studio.ink_3)
                .child(icon(glyph, 16.)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .typeset(14., 20., FontWeight::MEDIUM)
                        .text_color(theme.studio.ink_2)
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .typeset(12., 17., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(detail.to_owned()),
                ),
        )
        .child(trailing)
}

fn tag(label: impl Into<String>, theme: &Theme) -> Div {
    div()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(8.))
        .bg(theme.studio.tone)
        .typeset(12., 16., FontWeight::MEDIUM)
        .text_color(theme.studio.ink_2)
        .child(label.into())
}

fn rule(theme: &Theme) -> Div {
    div().w_full().h(px(1.)).bg(theme.studio.line)
}

fn toggle(id: &'static str, enabled: bool, theme: &Theme) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .w(px(46.))
        .h(px(24.))
        .px(px(3.))
        .rounded_full()
        .flex()
        .items_center()
        .cursor_pointer()
        .bg(if enabled {
            theme.studio.accent
        } else {
            theme.studio.line_strong
        })
        .when(enabled, |el| el.justify_end())
        .child(div().size(px(18.)).rounded_full().bg(super::WHITE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_uses_labels_and_keywords_without_case_sensitivity() {
        let english = Language::from_code(Some("en"));
        let french = Language::from_code(Some("fr"));
        assert!(Category::Appearance.matches("Dark THEME", english));
        assert!(Category::Lyrics.matches("TTML", english));
        assert!(!Category::Audio.matches("TTML", english));
        assert!(Category::Lyrics.matches("PAROLES", french));
    }
}
