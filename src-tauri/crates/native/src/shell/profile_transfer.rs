use std::path::PathBuf;

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FocusHandle, FontWeight, Window};

use crate::{
    assets::icons,
    profile_export::{self, Snapshot},
    profile_migration::{self, Import},
    profiles::Catalogue,
    theme::Theme,
    ui::{icon, pill, StudioStyled as _},
};

use super::Shell;

pub(super) struct Transfer {
    focus: FocusHandle,
    request: usize,
    state: State,
}

enum State {
    Closed,
    Reading,
    Ready(Box<Preview>),
    Importing,
    Imported(String),
    Failed(String),
    PickingExport,
    Exporting,
    Exported(PathBuf),
    ExportFailed(String),
}

impl State {
    fn writing(&self) -> bool {
        matches!(self, Self::Importing | Self::Exporting)
    }
}

struct Preview {
    archive: Import,
    folders: Vec<Folder>,
}

struct Folder {
    source: PathBuf,
    available: bool,
    replacement: Option<PathBuf>,
}

impl Preview {
    fn new(archive: Import) -> Self {
        let folders = archive
            .settings
            .folders
            .iter()
            .map(|source| Folder {
                source: source.clone(),
                available: source.is_absolute() && source.is_dir(),
                replacement: None,
            })
            .collect();
        Self { archive, folders }
    }
}

impl Transfer {
    pub fn new(cx: &Context<Shell>) -> Self {
        Self {
            focus: cx.focus_handle(),
            request: 0,
            state: State::Closed,
        }
    }

    pub fn is_open(&self) -> bool {
        !matches!(self.state, State::Closed)
    }

    fn next_request(&mut self) -> usize {
        self.request = self.request.wrapping_add(1);
        self.request
    }
}

impl Shell {
    pub(super) fn choose_profile_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.transient || self.profile_transfer.state.writing() {
            return;
        }
        let request = self.profile_transfer.next_request();
        self.profile_transfer.state = State::Reading;
        self.profile_transfer.focus.focus(window, cx);
        let handle = window.window_handle();
        let focus = self.focus.clone();
        let chooser = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open a WaveFlow profile archive (.waveflow)".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = match chooser.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => Some(
                        cx.background_executor()
                            .spawn(async move { profile_migration::read(&path).map(Preview::new) })
                            .await,
                    ),
                    None => None,
                },
                Ok(Err(error)) => Some(Err(error)),
                _ => None,
            };
            let closed = this.update(cx, |shell, cx| {
                if shell.profile_transfer.request != request {
                    return false;
                }
                shell.profile_transfer.state = match result {
                    Some(Ok(preview)) => State::Ready(Box::new(preview)),
                    Some(Err(error)) => State::Failed(format!("{error:#}")),
                    None => State::Closed,
                };
                cx.notify();
                !shell.profile_transfer.is_open()
            });
            if matches!(closed, Ok(true)) {
                let _ = handle.update(cx, |_, window, cx| focus.focus(window, cx));
            }
        })
        .detach();
        cx.notify();
    }

    fn choose_profile_folder(&mut self, index: usize, cx: &mut Context<Self>) {
        let State::Ready(preview) = &self.profile_transfer.state else {
            return;
        };
        if index >= preview.folders.len() {
            return;
        }
        let request = self.profile_transfer.next_request();
        let chooser = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the new location of this music folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chooser.await else {
                return;
            };
            let Some(path) = paths.into_iter().next().filter(|path| path.is_absolute()) else {
                return;
            };
            let _ = this.update(cx, |shell, cx| {
                if shell.profile_transfer.request == request {
                    if let State::Ready(preview) = &mut shell.profile_transfer.state {
                        if let Some(folder) = preview.folders.get_mut(index) {
                            folder.replacement = Some(path);
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn confirm_profile_import(&mut self, cx: &mut Context<Self>) {
        let state = std::mem::replace(&mut self.profile_transfer.state, State::Importing);
        let State::Ready(preview) = state else {
            self.profile_transfer.state = state;
            return;
        };
        let request = self.profile_transfer.next_request();
        let offline = self.settings.offline;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let Preview { archive, folders } = *preview;
                    let remaps = folders
                        .into_iter()
                        .filter_map(|folder| {
                            folder
                                .replacement
                                .map(|replacement| (folder.source, replacement))
                        })
                        .collect();
                    Catalogue::load()?.import_profile(archive, remaps, offline)
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.profile_transfer.request == request {
                    shell.profile_transfer.state = match result {
                        Ok(name) => State::Imported(name),
                        Err(error) => State::Failed(format!("{error:#}")),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn close_profile_transfer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.profile_transfer.state.writing() {
            return;
        }
        self.profile_transfer.next_request();
        self.profile_transfer.state = State::Closed;
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn export_profile_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.transient || self.profile_transfer.state.writing() {
            return;
        }
        if self.scanning {
            self.notice = Some("Wait for the library scan to finish before exporting.".into());
            cx.notify();
            return;
        }
        let request = self.profile_transfer.next_request();
        self.profile_transfer.state = State::PickingExport;
        self.profile_transfer.focus.focus(window, cx);
        let handle = window.window_handle();
        let focus = self.focus.clone();
        let directory = dirs::document_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir);
        let name: String = self
            .settings
            .name()
            .chars()
            .take(80)
            .map(|ch| {
                if ch.is_control()
                    || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                {
                    '_'
                } else {
                    ch
                }
            })
            .collect();
        let chooser =
            cx.prompt_for_new_path(&directory, Some(&format!("WaveFlow-{name}.waveflow")));
        cx.spawn(async move |this, cx| {
            let path = match chooser.await {
                Ok(Ok(Some(path))) => path,
                choice => {
                    let closed = this.update(cx, |shell, cx| {
                        if shell.profile_transfer.request != request {
                            return false;
                        }
                        shell.profile_transfer.state = match choice {
                            Ok(Err(error)) => State::ExportFailed(error.to_string()),
                            _ => State::Closed,
                        };
                        cx.notify();
                        !shell.profile_transfer.is_open()
                    });
                    if matches!(closed, Ok(true)) {
                        let _ = handle.update(cx, |_, window, cx| focus.focus(window, cx));
                    }
                    return;
                }
            };
            let snapshot = this.update(cx, |shell, cx| {
                if shell.profile_transfer.request != request {
                    return None;
                }
                shell.profile_transfer.state = State::Exporting;
                cx.notify();
                Some(Snapshot {
                    settings: shell.settings.clone(),
                    tracks: shell.library.tracks.clone(),
                    history: shell.listening_history.snapshot(),
                })
            });
            let Ok(Some(snapshot)) = snapshot else { return };
            let target = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { profile_export::write(&target, snapshot) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.profile_transfer.request == request {
                    shell.profile_transfer.state = match result {
                        Ok(()) => State::Exported(path),
                        Err(error) => State::ExportFailed(format!("{error:#}")),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }
}

pub(super) fn render(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Option<AnyElement> {
    let state = &shell.profile_transfer.state;
    let (title, message, glyph) = match state {
        State::Closed => return None,
        State::Reading => (
            "Profile archive".into(),
            "Reading the archive…",
            icons::REFRESH_CCW,
        ),
        State::Ready(preview) => (
            format!("Import {}?", preview.archive.name),
            "Review this Tauri profile before importing it into WaveFlow Native.",
            icons::DATABASE,
        ),
        State::Importing => (
            "Importing profile".into(),
            "Saving the profile…",
            icons::REFRESH_CCW,
        ),
        State::Imported(name) => (
            format!("{name} imported"),
            "Open the profile selector to switch to the new library.",
            icons::CHECK,
        ),
        State::Failed(_) => (
            "Could not import profile".into(),
            "Choose a WaveFlow profile archive to try again.",
            icons::TRIANGLE_EXCLAMATION_POINT,
        ),
        State::PickingExport => (
            "Export profile".into(),
            "Choose where to save the WaveFlow profile archive.",
            icons::UPLOAD,
        ),
        State::Exporting => (
            "Exporting profile".into(),
            "Building the WaveFlow profile archive…",
            icons::REFRESH_CCW,
        ),
        State::Exported(_) => (
            "Profile exported".into(),
            "The archive is ready to import in WaveFlow.",
            icons::CHECK,
        ),
        State::ExportFailed(_) => (
            "Could not export profile".into(),
            "Choose a destination to try again.",
            icons::TRIANGLE_EXCLAMATION_POINT,
        ),
    };
    let dialog = div()
        .id("profile-transfer-dialog")
        .occlude()
        .w_full()
        .max_w(px(448.))
        .max_h_full()
        .overflow_y_scroll()
        .rounded(px(16.))
        .border_1()
        .border_color(theme.studio.line_strong)
        .bg(theme.preset.player_surface())
        .text_color(theme.studio.ink)
        .child(
            div()
                .p(px(24.))
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(
                    div()
                        .flex()
                        .gap(px(12.))
                        .child(
                            div()
                                .size(px(40.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(12.))
                                .bg(theme.studio.accent_soft)
                                .text_color(theme.studio.accent_text)
                                .child(icon(glyph, 20.)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(div().typeset(16., 24., FontWeight::SEMIBOLD).child(title))
                                .child(
                                    div()
                                        .typeset(14., 20., FontWeight::NORMAL)
                                        .text_color(theme.studio.ink_3)
                                        .child(message),
                                ),
                        ),
                )
                .children(match state {
                    State::Ready(preview) => Some(preview_contents(preview, theme, cx)),
                    State::Failed(error) | State::ExportFailed(error) => Some(
                        div()
                            .rounded(px(8.))
                            .p(px(12.))
                            .bg(theme.studio.tone)
                            .typeset(13., 19., FontWeight::NORMAL)
                            .text_color(gpui::rgb(0xfb7185))
                            .child(error.clone()),
                    ),
                    State::Exported(path) => Some(
                        div()
                            .truncate()
                            .typeset(13., 19., FontWeight::NORMAL)
                            .text_color(theme.studio.ink_3)
                            .child(path.to_string_lossy().into_owned()),
                    ),
                    _ => None,
                }),
        )
        .children((!state.writing()).then(|| transfer_footer(state, theme, cx)));
    Some(
        gpui::deferred(
            div()
                .id("profile-transfer")
                .absolute()
                .inset_0()
                .occlude()
                .track_focus(&shell.profile_transfer.focus)
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .on_key_down(
                    cx.listener(|shell, event: &gpui::KeyDownEvent, window, cx| {
                        cx.stop_propagation();
                        if event.keystroke.key == "escape" {
                            shell.close_profile_transfer(window, cx);
                        }
                    }),
                )
                .child(
                    div()
                        .id("profile-transfer-scrim")
                        .absolute()
                        .inset_0()
                        .bg(gpui::rgba(0x000000bc))
                        .on_click(cx.listener(|shell, _, window, cx| {
                            shell.close_profile_transfer(window, cx)
                        })),
                )
                .child(dialog),
        )
        .with_priority(11)
        .into_any_element(),
    )
}

fn preview_contents(preview: &Preview, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let archive = &preview.archive;
    let exported = chrono::DateTime::parse_from_rfc3339(&archive.exported_at)
        .map(|date| {
            date.with_timezone(&chrono::Local)
                .format("%b %-d, %Y %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| archive.exported_at.clone());
    let counts = [
        ("Library folders", preview.folders.len()),
        ("Tracks in archive", archive.track_count),
        (
            "Playlists",
            archive.settings.playlists.len() - archive.smart_playlists,
        ),
        ("Smart playlists", archive.smart_playlists),
        ("Liked tracks", archive.settings.liked.len()),
        ("Listening history", archive.history.events.len()),
        ("Playlist covers", archive.covers.len()),
    ];
    div()
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(
            div()
                .typeset(12., 18., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(format!(
                    "WaveFlow {} · Archive v{} · {exported}",
                    archive.app_version, archive.archive_version
                )),
        )
        .child(
            div()
                .rounded(px(10.))
                .p(px(12.))
                .bg(theme.studio.tone)
                .flex()
                .flex_col()
                .gap(px(6.))
                .children(counts.map(|(label, value)| {
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .typeset(13., 18., FontWeight::NORMAL)
                        .child(div().text_color(theme.studio.ink_3).child(label))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(value.to_string()),
                        )
                })),
        )
        .children((!preview.folders.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .typeset(13., 18., FontWeight::SEMIBOLD)
                        .child("Music folders"),
                )
                .children(
                    preview
                        .folders
                        .iter()
                        .enumerate()
                        .map(|(index, folder)| folder_row(index, folder, theme, cx)),
                )
        }))
        .children(
            (preview.folders.is_empty() && !archive.track_paths.is_empty()).then(|| {
                div()
                    .typeset(12., 18., FontWeight::NORMAL)
                    .text_color(theme.studio.ink_3)
                    .child("Add a music folder after switching to this profile to scan your files.")
            }),
        )
        .children((archive.tracks_without_path > 0).then(|| {
            div()
                .typeset(12., 18., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(format!(
                    "{} tracks have no local file path. The archive preserves their data.",
                    archive.tracks_without_path
                ))
        }))
}

fn folder_row(index: usize, folder: &Folder, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let button = if folder.replacement.is_some() {
        "Change"
    } else {
        "Choose folder"
    };
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .typeset(12., 17., FontWeight::NORMAL)
                        .child(folder.source.to_string_lossy().into_owned()),
                )
                .child(
                    div()
                        .truncate()
                        .typeset(11., 16., FontWeight::NORMAL)
                        .text_color(if folder.available || folder.replacement.is_some() {
                            theme.studio.ink_3
                        } else {
                            gpui::rgb(0xe9a400)
                        })
                        .child(if let Some(path) = &folder.replacement {
                            path.to_string_lossy().into_owned()
                        } else if folder.available {
                            "Available".to_owned()
                        } else {
                            "Folder unavailable".to_owned()
                        }),
                ),
        )
        .child(
            pill(
                ("archive-folder", index),
                button,
                icons::FOLDER,
                false,
                theme,
            )
            .on_click(cx.listener(move |shell, _, _, cx| shell.choose_profile_folder(index, cx))),
        )
}

fn transfer_footer(state: &State, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let close = if matches!(state, State::Imported(_) | State::Exported(_)) {
        "Done"
    } else {
        "Cancel"
    };
    let bar = div()
        .flex()
        .justify_end()
        .items_center()
        .gap(px(8.))
        .p(px(16.))
        .border_t_1()
        .border_color(theme.studio.line)
        .child(
            pill("archive-cancel", close, icons::X, false, theme).on_click(
                cx.listener(|shell, _, window, cx| shell.close_profile_transfer(window, cx)),
            ),
        );
    match state {
        State::Ready(_) => bar.child(
            pill(
                "archive-confirm",
                "Import profile",
                icons::CLOUD_DOWNLOAD,
                true,
                theme,
            )
            .on_click(cx.listener(|shell, _, _, cx| shell.confirm_profile_import(cx))),
        ),
        State::Failed(_) => bar.child(
            pill(
                "archive-retry",
                "Choose archive",
                icons::FOLDER,
                true,
                theme,
            )
            .on_click(cx.listener(|shell, _, window, cx| shell.choose_profile_archive(window, cx))),
        ),
        State::Imported(_) => bar.child(
            pill(
                "archive-switch",
                "Change profile",
                icons::USERS,
                true,
                theme,
            )
            .on_click(cx.listener(|shell, _, window, cx| {
                shell.close_profile_transfer(window, cx);
                shell.open_profile_switcher(window, cx);
            })),
        ),
        State::ExportFailed(_) => bar.child(
            pill(
                "archive-export-retry",
                "Choose destination",
                icons::FOLDER,
                true,
                theme,
            )
            .on_click(cx.listener(|shell, _, window, cx| shell.export_profile_archive(window, cx))),
        ),
        State::Exported(path) => {
            let path = path.clone();
            bar.child(
                pill(
                    "archive-show-export",
                    "Show in folder",
                    icons::FOLDER,
                    true,
                    theme,
                )
                .on_click(move |_, _, cx| cx.reveal_path(&path)),
            )
        }
        _ => bar,
    }
}
