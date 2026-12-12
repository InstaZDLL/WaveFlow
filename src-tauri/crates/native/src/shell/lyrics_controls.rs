mod lines;
mod sync;

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use gpui::{
    canvas, div, fill, point, prelude::*, px, relative, size, AnyElement, Bounds, ClipboardItem,
    Context, Div, FocusHandle, FontWeight, HighlightStyle, KeyDownEvent, MouseButton, Stateful,
    StyledText, Window,
};
use unicode_segmentation::UnicodeSegmentation as _;
use waveflow_core::lyrics::{Document, Format};

use super::{lyrics_view, Shell};
use crate::{
    assets::icons,
    library::{LoadedLyrics, LyricsFileChoice},
    lyrics_storage as storage,
    theme::Theme,
    ui::{icon, icon_button, pill, StudioStyled as _},
};
use storage::Destination;

pub(super) struct Controls {
    editor: Option<Draft>,
    focus: FocusHandle,
    pending: bool,
    operation: u64,
    cleared: bool,
}

impl Controls {
    pub fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            editor: None,
            focus: cx.focus_handle(),
            pending: false,
            operation: 0,
            cleared: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.editor.is_some()
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn block_provider_lookup(&self) -> bool {
        self.pending || self.cleared
    }

    pub fn track_changed(&mut self) {
        self.operation = self.operation.wrapping_add(1);
        self.pending = false;
        self.cleared = false;
    }

    fn begin(&mut self) -> u64 {
        self.track_changed();
        self.pending = true;
        self.operation
    }
}

struct Draft {
    path: PathBuf,
    profile: u64,
    title: String,
    original: String,
    input: String,
    anchor: usize,
    cursor: usize,
    document: Document,
    document_changed: bool,
    raw_pending: bool,
    format: Format,
    format_menu: bool,
    destination: Destination,
    step: Step,
    text_mode: bool,
    sync: sync::State,
    lines: lines::State,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    preview: Document,
    preview_hidden: usize,
    preview_scroll: lyrics_view::FollowScroll,
    preview_follow: bool,
    saving: bool,
    discard: bool,
    feedback: Option<(String, bool)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Edit,
    Sync,
    Preview,
}

struct Snapshot {
    input: String,
    document: Document,
    document_changed: bool,
    raw_pending: bool,
    format: Format,
}

impl Draft {
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    fn move_to(&mut self, cursor: usize, extend: bool) {
        self.cursor = cursor;
        if !extend {
            self.anchor = cursor;
        }
    }

    fn replace_selection(&mut self, text: &str) {
        let selected = self.selection();
        if self.input[selected.clone()] == *text {
            return;
        }
        self.record(self.snapshot());
        self.input.replace_range(selected.clone(), text);
        self.move_to(selected.start + text.len(), false);
        self.raw_pending = true;
        self.feedback = None;
        self.discard = false;
    }

    fn boundary(&self, backwards: bool) -> usize {
        let mut offsets = self.input.grapheme_indices(true).map(|(byte, _)| byte);
        if backwards {
            offsets.rfind(|&byte| byte < self.cursor).unwrap_or(0)
        } else {
            offsets
                .find(|&byte| byte > self.cursor)
                .unwrap_or(self.input.len())
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            input: self.input.clone(),
            document: self.document.clone(),
            document_changed: self.document_changed,
            raw_pending: self.raw_pending,
            format: self.format,
        }
    }

    fn record(&mut self, before: Snapshot) {
        if self.undo.len() == 64 {
            self.undo.remove(0);
        }
        self.undo.push(before);
        self.redo.clear();
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.input = snapshot.input;
        self.document = snapshot.document;
        self.document_changed = snapshot.document_changed;
        self.raw_pending = snapshot.raw_pending;
        self.format = snapshot.format;
        self.move_to(0, false);
        self.feedback = None;
        if self.step == Step::Preview {
            self.refresh_preview();
        }
    }

    fn undo_document(&mut self) -> bool {
        let Some(snapshot) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(snapshot);
        true
    }

    fn redo_document(&mut self) -> bool {
        let Some(snapshot) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.restore(snapshot);
        true
    }

    fn edit_document(&mut self, edit: impl FnOnce(&mut Document)) {
        let before = self.snapshot();
        edit(&mut self.document);
        if before.document == self.document {
            return;
        }
        self.record(before);
        self.document_changed = true;
        self.feedback = None;
        if self.format == Format::Plain {
            if self
                .document
                .lines
                .iter()
                .any(|line| line.words.iter().any(|w| w.begin_ms.is_some()))
            {
                self.format = Format::Ttml;
            } else if self
                .document
                .lines
                .iter()
                .any(|line| line.effective_begin().is_some())
            {
                self.format = Format::Lrc;
            }
        } else if self.format == Format::Lrc
            && self
                .document
                .lines
                .iter()
                .any(|line| line.words.iter().any(|w| w.begin_ms.is_some()))
        {
            self.format = Format::Ttml;
        }
    }

    fn read_raw(&mut self) -> anyhow::Result<()> {
        if self.raw_pending {
            let (format, document) = waveflow_core::lyrics::parse_any(&self.input)?;
            if !self.document_changed && self.format == Format::detect(&self.original) {
                self.format = format;
            }
            self.document = document;
            self.raw_pending = false;
        }
        Ok(())
    }

    fn switch_view(&mut self, step: Step, text_mode: bool) -> anyhow::Result<()> {
        if step == Step::Edit && text_mode {
            if self.document_changed {
                self.input = storage::serialize(&self.document, self.format)?;
                self.move_to(0, false);
                self.document_changed = false;
            }
        } else {
            self.read_raw()?;
        }
        if step == Step::Sync && self.step == Step::Edit {
            self.sync.select_line(self.lines.selected());
        } else if step == Step::Edit && self.step == Step::Sync {
            self.lines.select(self.sync.selected());
        }
        self.step = step;
        self.text_mode = text_mode;
        self.format_menu = false;
        self.feedback = None;
        if step == Step::Preview {
            self.preview_follow = true;
            self.refresh_preview();
        }
        Ok(())
    }

    fn refresh_preview(&mut self) {
        let Ok(()) = self.read_raw() else { return };
        self.preview = self.document.clone();
        self.preview
            .lines
            .retain(|line| line.effective_begin().is_some());
        self.preview_hidden = self.document.lines.len() - self.preview.lines.len();
        // Use the roundtrip when the format can already represent the draft.
        // While stamping an unfinished document, keep the timed subset visible.
        if let Ok(content) = storage::serialize(&self.document, self.format) {
            if let Ok((_, document)) = waveflow_core::lyrics::parse_any(&content) {
                if document.is_line_synced() {
                    self.preview = document;
                }
            }
        }
    }

    fn saved_lyrics(&mut self) -> anyhow::Result<LoadedLyrics> {
        self.read_raw()?;
        if self.document_changed || self.format != Format::detect(&self.input) {
            let raw = storage::serialize(&self.document, self.format)?;
            validated(&raw, "Profile lyrics")
        } else {
            validated(&self.input, "Profile lyrics")
        }
    }

    fn is_dirty(&self) -> bool {
        self.document_changed
            || self.input != self.original
            || self.format != Format::detect(&self.original)
    }
}

fn validated(raw: &str, source: &'static str) -> anyhow::Result<LoadedLyrics> {
    let lyrics = LoadedLyrics::parse(raw, source)?;
    anyhow::ensure!(
        lyrics
            .document
            .lines
            .iter()
            .any(|line| !line.text().trim().is_empty()),
        "Enter some lyrics first."
    );
    Ok(lyrics)
}

fn extension(format: Format) -> &'static str {
    match format {
        Format::Ttml => "ttml",
        Format::Lrc | Format::EnhancedLrc => "lrc",
        Format::Plain => "txt",
    }
}

fn format_name(format: Format) -> &'static str {
    match format {
        Format::Ttml => "TTML",
        Format::Lrc => "LRC",
        Format::EnhancedLrc => "Enhanced LRC",
        Format::Plain => "Plain text",
    }
}

fn export(path: &Path, lyrics: &LoadedLyrics) -> anyhow::Result<()> {
    let suffix = extension(lyrics.format);
    anyhow::ensure!(
        path.extension()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(suffix)),
        "Choose a .{suffix} file for these lyrics."
    );
    waveflow_core::atomic_write::write_bytes(path, lyrics.raw.as_bytes())?;
    Ok(())
}

impl Shell {
    pub(super) fn open_lyrics_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(track) = self.track() else { return };
        let original = self.player.lyrics_raw.clone().unwrap_or_default();
        let mut document = self.player.lyrics.clone().unwrap_or_default();
        document
            .metadata
            .title
            .get_or_insert_with(|| track.title.clone());
        document
            .metadata
            .artist
            .get_or_insert_with(|| track.artist_display());
        document
            .metadata
            .album
            .get_or_insert_with(|| track.album.clone());
        let format = Format::detect(&original);
        self.lyrics_controls.editor = Some(Draft {
            path: track.path.clone(),
            profile: self.settings.profile_id,
            title: track.title.clone(),
            input: original.clone(),
            original,
            anchor: 0,
            cursor: 0,
            document,
            document_changed: false,
            raw_pending: false,
            format,
            format_menu: false,
            destination: Destination::Profile,
            step: Step::Edit,
            text_mode: false,
            sync: Default::default(),
            lines: Default::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            preview: Document::default(),
            preview_hidden: 0,
            preview_scroll: Default::default(),
            preview_follow: true,
            saving: false,
            discard: false,
            feedback: None,
        });
        self.lyrics_controls.focus.focus(window, cx);
        cx.notify();
    }

    fn close_lyrics_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.lyrics_controls.editor {
            if draft.saving {
                return;
            }
            lines::commit(draft);
            if draft.is_dirty() {
                draft.discard = true;
                draft.format_menu = false;
                cx.notify();
                return;
            }
        }
        self.dismiss_lyrics_editor(window, cx);
    }

    fn dismiss_lyrics_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lyrics_controls.editor = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn save_edited_lyrics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.lyrics_controls.editor else {
            return;
        };
        if draft.saving || draft.discard || draft.profile != self.settings.profile_id {
            return;
        }
        lines::commit(draft);
        let lyrics = match draft.saved_lyrics() {
            Ok(lyrics) => lyrics,
            Err(error) => {
                self.lyrics_editor_feedback(error.to_string(), true);
                cx.notify();
                return;
            }
        };
        let path = draft.path.clone();
        let destination = draft.destination;
        if destination == Destination::Profile {
            match self
                .settings
                .set_lyrics_override(path.clone(), Some(lyrics.raw.clone()))
            {
                Ok(()) => {
                    self.accept_edited_lyrics(&path, lyrics);
                    self.dismiss_lyrics_editor(window, cx);
                }
                Err(error) => {
                    self.lyrics_editor_feedback(error.to_string(), true);
                    cx.notify();
                }
            }
            return;
        }

        let profile = draft.profile;
        let focus = self.focus.clone();
        let handle = window.window_handle();
        draft.saving = true;
        draft.feedback = None;
        cx.spawn(async move |this, cx| {
            let file = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut lyrics = lyrics;
                    match destination {
                        Destination::Sidecar => {
                            storage::save_sidecar(&file, &lyrics.raw, lyrics.format)?;
                            lyrics.source = "Local lyrics file".into();
                        }
                        Destination::Embedded => {
                            storage::save_embedded(&file, &lyrics.raw, lyrics.format)?;
                            lyrics.source = "Embedded lyrics".into();
                        }
                        Destination::Profile => unreachable!(),
                    }
                    Ok::<_, anyhow::Error>(lyrics)
                })
                .await;
            let closed = this.update(cx, |shell, cx| {
                let Some(draft) = shell
                    .lyrics_controls
                    .editor
                    .as_mut()
                    .filter(|draft| draft.profile == profile && draft.path == path)
                else {
                    return false;
                };
                draft.saving = false;
                match result {
                    Ok(lyrics) => {
                        let choice = if destination == Destination::Embedded {
                            LyricsFileChoice::Embedded
                        } else {
                            LyricsFileChoice::Sidecar(lyrics.format)
                        };
                        if let Err(error) = shell.settings.set_lyrics_file(path.clone(), choice) {
                            shell.lyrics_editor_feedback(
                                format!("Saved to file, but could not update the profile: {error}"),
                                true,
                            );
                            cx.notify();
                            return false;
                        }
                        shell.accept_edited_lyrics(&path, lyrics);
                        shell.lyrics_controls.editor = None;
                        cx.notify();
                        true
                    }
                    Err(error) => {
                        shell.lyrics_editor_feedback(error.to_string(), true);
                        cx.notify();
                        false
                    }
                }
            });
            if matches!(closed, Ok(true)) {
                let _ = handle.update(cx, |_, window, cx| focus.focus(window, cx));
            }
        })
        .detach();
        cx.notify();
    }

    fn accept_edited_lyrics(&mut self, path: &Path, lyrics: LoadedLyrics) {
        if self.track().is_some_and(|track| track.path == path) {
            self.lyrics_controls.track_changed();
            self.plugin_track_changed();
            self.player.set_lyrics(Some(lyrics));
        }
    }

    fn lyrics_editor_feedback(&mut self, message: String, error: bool) {
        if let Some(draft) = &mut self.lyrics_controls.editor {
            draft.feedback = Some((message, error));
        }
    }

    fn switch_lyrics_view(&mut self, step: Step, text_mode: bool, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.lyrics_controls.editor {
            if draft.saving || draft.discard {
                return;
            }
            lines::commit(draft);
            if let Err(error) = draft.switch_view(step, text_mode) {
                draft.feedback = Some((error.to_string(), true));
            }
            cx.notify();
        }
    }

    fn lyrics_history(&mut self, redo: bool, cx: &mut Context<Self>) {
        if let Some(draft) = self
            .lyrics_controls
            .editor
            .as_mut()
            .filter(|draft| !draft.saving && !draft.discard)
        {
            lines::commit(draft);
            if redo {
                draft.redo_document();
            } else {
                draft.undo_document();
            }
            cx.notify();
        }
    }

    fn export_edited_lyrics(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.lyrics_controls.editor else {
            return;
        };
        lines::commit(draft);
        let lyrics = match draft.saved_lyrics() {
            Ok(lyrics) => lyrics,
            Err(error) => {
                self.lyrics_editor_feedback(error.to_string(), true);
                cx.notify();
                return;
            }
        };
        let track = draft.path.clone();
        let profile = draft.profile;
        let suggestion = track.with_extension(extension(lyrics.format));
        let Some(folder) = suggestion.parent() else {
            return;
        };
        let picker = cx.prompt_for_new_path(
            folder,
            suggestion.file_name().and_then(|name| name.to_str()),
        );
        cx.spawn(async move |this, cx| {
            let result = match picker.await {
                Ok(Ok(Some(path))) => {
                    cx.background_executor()
                        .spawn(async move { export(&path, &lyrics) })
                        .await
                }
                Ok(Err(error)) => Err(error),
                _ => return,
            };
            let _ = this.update(cx, |shell, cx| {
                if shell
                    .lyrics_controls
                    .editor
                    .as_ref()
                    .is_some_and(|d| d.path == track && d.profile == profile)
                {
                    match result {
                        Ok(()) => shell.lyrics_editor_feedback("Lyrics exported.".into(), false),
                        Err(error) => shell.lyrics_editor_feedback(error.to_string(), true),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn reload_lyrics(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.track().cloned() else {
            return;
        };
        let profile = self.settings.profile_id;
        let operation = self.lyrics_controls.begin();
        let lyrics = self.settings.lyrics_override(&track.path);
        let choice = self.settings.lyrics_files.get(&track.path).copied();
        self.plugin_track_changed();
        cx.spawn(async move |this, cx| {
            let path = track.path.clone();
            let loaded = cx
                .background_executor()
                .spawn(async move { lyrics.or_else(|| track.file_lyrics(choice)) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if !shell.active_lyrics_operation(profile, &path, operation) {
                    return;
                }
                shell.lyrics_controls.pending = false;
                shell.player.set_lyrics(loaded);
                if shell.player.lyrics.is_none() {
                    shell.maybe_plugin_lyrics(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn import_lyrics(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.track().map(|track| track.path.clone()) else {
            return;
        };
        let profile = self.settings.profile_id;
        let operation = self.lyrics_controls.begin();
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open a lyrics file".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = match picker.await {
                Ok(Ok(Some(files))) => match files.into_iter().next() {
                    Some(file) => Some(
                        cx.background_executor()
                            .spawn(async move {
                                let raw = std::fs::read_to_string(file)?;
                                validated(&raw, "Profile lyrics")
                            })
                            .await,
                    ),
                    None => None,
                },
                Ok(Err(error)) => Some(Err(error)),
                _ => None,
            };
            let _ = this.update(cx, |shell, cx| {
                if !shell.active_lyrics_operation(profile, &path, operation) {
                    return;
                }
                shell.lyrics_controls.pending = false;
                if let Some(result) = result {
                    match result.and_then(|lyrics| {
                        shell
                            .settings
                            .set_lyrics_override(path, Some(lyrics.raw.clone()))?;
                        Ok(lyrics)
                    }) {
                        Ok(lyrics) => {
                            shell.plugin_track_changed();
                            shell.player.set_lyrics(Some(lyrics));
                        }
                        Err(error) => {
                            shell.notice = Some(format!("Could not import lyrics: {error}"))
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn clear_lyrics(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.track().map(|track| track.path.clone()) else {
            return;
        };
        if let Err(error) = self.settings.set_lyrics_override(path, None) {
            self.notice = Some(format!("Could not clear lyrics: {error}"));
        } else {
            self.lyrics_controls.track_changed();
            self.lyrics_controls.cleared = true;
            self.plugin_track_changed();
            self.player.set_lyrics(None);
        }
        cx.notify();
    }

    fn active_lyrics_operation(&self, profile: u64, path: &Path, operation: u64) -> bool {
        self.settings.profile_id == profile
            && self.lyrics_controls.operation == operation
            && self.track().is_some_and(|track| track.path == path)
    }
}

pub(super) fn render(
    shell: &Shell,
    theme: &Theme,
    window: &Window,
    cx: &mut Context<Shell>,
) -> Option<AnyElement> {
    let draft = shell.lyrics_controls.editor.as_ref()?;
    let current_track = shell.track().is_some_and(|track| track.path == draft.path);
    let primary = theme.studio.ink;
    let secondary = theme.studio.ink_3;
    let controls = div()
        .mx_auto()
        .p(px(2.))
        .rounded_full()
        .bg(theme.studio.tone_strong)
        .flex()
        .children(
            [
                (Step::Edit, "1  Edit"),
                (Step::Sync, "2  Sync"),
                (Step::Preview, "3  Preview"),
            ]
            .map(|(step, label)| {
                choice(
                    ("lyric-editor-step", step as usize),
                    label,
                    draft.step == step,
                    theme,
                )
                .px(px(17.))
                .h(px(32.))
                .on_click(cx.listener(move |shell, _, _, cx| {
                    let text_mode = shell
                        .lyrics_controls
                        .editor
                        .as_ref()
                        .is_some_and(|draft| draft.text_mode);
                    shell.switch_lyrics_view(step, text_mode, cx);
                }))
            }),
        );
    let body = match draft.step {
        Step::Edit if draft.text_mode => editor_body(shell, draft, theme, cx).into_any_element(),
        Step::Edit => {
            let view_switcher = edit_views(draft, theme, cx);
            lines::render(shell, draft, theme, cx, view_switcher).into_any_element()
        }
        Step::Sync => sync::render(shell, draft, theme, cx).into_any_element(),
        Step::Preview => preview_body(
            shell,
            draft,
            theme,
            f32::from(window.viewport_size().height),
            cx,
        )
        .into_any_element(),
    };
    let modal = div()
        .id("lyrics-editor")
        .occlude()
        .relative()
        .flex()
        .flex_col()
        .w(relative(0.94))
        .max_w(px(1024.))
        .h(px(
            (f32::from(window.viewport_size().height) - 32.).clamp(1., 896.)
        ))
        .rounded(px(24.))
        .border_1()
        .border_color(theme.studio.line)
        .bg(theme.preset.player_surface())
        .text_color(primary)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(px(16.))
                .px(px(24.))
                .py(px(18.5))
                .border_b_1()
                .border_color(theme.studio.line)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .typeset(18., 24., FontWeight::SEMIBOLD)
                                .child("Lyrics editor"),
                        )
                        .child(
                            div()
                                .truncate()
                                .typeset(12., 17., FontWeight::NORMAL)
                                .text_color(secondary)
                                .child(draft.title.clone()),
                        ),
                )
                .child(controls)
                .children(
                    [(false, icons::UNDO), (true, icons::REDO)].map(|(redo, glyph)| {
                        let enabled = if redo {
                            !draft.redo.is_empty()
                        } else {
                            !draft.undo.is_empty()
                        };
                        let label = if redo { "Redo" } else { "Undo" };
                        icon_button(
                            ("lyrics-editor-history", usize::from(redo)),
                            glyph,
                            22.,
                            16.,
                            theme,
                        )
                        .aria_label(label)
                        .when(!enabled, |button| button.opacity(0.4).cursor_default())
                        .when(enabled, |button| {
                            button.on_click(cx.listener(move |shell, _, _, cx| {
                                shell.lyrics_history(redo, cx);
                            }))
                        })
                    }),
                )
                .child(
                    icon_button("lyrics-editor-close", icons::X, 32., 18., theme)
                        .aria_label("Close")
                        .on_click(cx.listener(|shell, _, window, cx| {
                            shell.close_lyrics_editor(window, cx)
                        })),
                ),
        )
        .children((!current_track && draft.step != Step::Edit).then(|| {
            div()
                .flex_shrink_0()
                .px(px(24.))
                .py(px(8.))
                .typeset(12., 16., FontWeight::NORMAL)
                .text_color(gpui::rgb(0xffb900))
                .child("Play this track to continue synchronizing its lyrics.")
        }))
        .child(body)
        .children(current_track.then(|| transport(shell, theme, cx)))
        .children(
            draft
                .feedback
                .as_ref()
                .filter(|_| !draft.discard)
                .map(|(message, error)| {
                    div()
                        .px(px(24.))
                        .py(px(6.))
                        .typeset(12., 16., FontWeight::NORMAL)
                        .text_color(if *error {
                            gpui::rgb(0xef6666)
                        } else {
                            secondary
                        })
                        .child(message.clone())
                }),
        )
        .child(editor_footer(draft, theme, cx))
        .children(draft.saving.then(|| {
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::rgba(0x00000070))
                .child(
                    div()
                        .px(px(18.))
                        .py(px(10.))
                        .rounded_full()
                        .bg(theme.studio.surface)
                        .child("Saving lyrics…"),
                )
        }));

    Some(
        div()
            .id("lyrics-editor-layer")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&shell.lyrics_controls.focus)
            .on_key_down(cx.listener(Shell::lyrics_editor_key))
            .child(
                div()
                    .id("lyrics-editor-scrim")
                    .absolute()
                    .inset_0()
                    .bg(gpui::rgba(0x00000090))
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, window, cx| {
                            shell.close_lyrics_editor(window, cx);
                        }),
                    ),
            )
            .child(modal)
            .into_any_element(),
    )
}

fn choice(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    active: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let color = theme.zinc_mode(1, 7);
    let ink = theme.studio.ink;
    div()
        .id(id)
        .aria_label(label)
        .flex()
        .items_center()
        .flex_shrink_0()
        .px(px(12.))
        .h(px(26.))
        .rounded_full()
        .cursor_pointer()
        .typeset(
            12.,
            16.,
            if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            },
        )
        .text_color(if active { ink } else { theme.studio.ink_3 })
        .when(active, |button| button.bg(color))
        .hover(move |style| style.text_color(ink))
        .child(label)
}

fn edit_views(draft: &Draft, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    div()
        .flex()
        .gap(px(2.))
        .p(px(2.))
        .rounded_full()
        .bg(theme.studio.tone_strong)
        .children([(false, "Lines"), (true, "Text")].map(|(text, label)| {
            choice(
                ("lyrics-edit-view", usize::from(text)),
                label,
                draft.text_mode == text,
                theme,
            )
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.switch_lyrics_view(Step::Edit, text, cx);
            }))
        }))
}

fn editor_footer(draft: &Draft, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let bar = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .flex_shrink_0()
        .h(px(70.))
        .px(px(24.))
        .border_t_1()
        .border_color(theme.studio.line);
    if draft.discard {
        return bar
            .child(
                div()
                    .flex_1()
                    .typeset(14., 20., FontWeight::NORMAL)
                    .text_color(gpui::rgb(0xffb900))
                    .child("Close without saving your changes?"),
            )
            .child(
                choice("lyrics-editor-keep", "Keep editing", false, theme)
                    .h(px(36.))
                    .typeset(14., 20., FontWeight::NORMAL)
                    .text_color(theme.studio.ink)
                    .on_click(cx.listener(|shell, _, _, cx| {
                        if let Some(draft) = &mut shell.lyrics_controls.editor {
                            draft.discard = false;
                        }
                        cx.notify();
                    })),
            )
            .child(
                choice("lyrics-editor-discard", "Discard and close", true, theme)
                    .h(px(36.))
                    .typeset(14., 20., FontWeight::SEMIBOLD)
                    .px(px(16.))
                    .bg(gpui::rgb(0xfb2c36))
                    .text_color(super::WHITE)
                    .on_click(
                        cx.listener(|shell, _, window, cx| shell.dismiss_lyrics_editor(window, cx)),
                    ),
            );
    }
    let format = div()
        .relative()
        .flex()
        .items_center()
        .gap(px(8.))
        .typeset(12., 16., FontWeight::NORMAL)
        .child("Format")
        .child(
            div()
                .id("lyrics-editor-format")
                .aria_label("Lyrics format")
                .flex()
                .items_center()
                .justify_between()
                .w(px(122.))
                .h(px(26.))
                .px(px(12.))
                .rounded_full()
                .border_1()
                .border_color(theme.studio.line_strong)
                .bg(theme.studio.tone_strong)
                .cursor_pointer()
                .child(format_name(draft.format))
                .child(icon(icons::CHEVRON_DOWN, 14.))
                .on_click(cx.listener(|shell, _, _, cx| {
                    if let Some(draft) = &mut shell.lyrics_controls.editor {
                        draft.format_menu = !draft.format_menu;
                    }
                    cx.notify();
                })),
        )
        .children(draft.format_menu.then(|| {
            div()
                .absolute()
                .left(px(46.))
                .bottom(px(34.))
                .w(px(156.))
                .occlude()
                .p(px(4.))
                .rounded(px(10.))
                .border_1()
                .border_color(theme.studio.line_strong)
                .bg(theme.studio.surface)
                .flex()
                .flex_col()
                .children(
                    [
                        Format::Ttml,
                        Format::EnhancedLrc,
                        Format::Lrc,
                        Format::Plain,
                    ]
                    .map(|format| {
                        choice(
                            ("lyrics-format-option", format as usize),
                            format_name(format),
                            format == draft.format,
                            theme,
                        )
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if let Some(draft) = &mut shell.lyrics_controls.editor {
                                lines::commit(draft);
                                match draft.read_raw() {
                                    Ok(()) => {
                                        if format != draft.format {
                                            draft.record(draft.snapshot());
                                            draft.format = format;
                                        }
                                        if draft.destination == Destination::Embedded
                                            && !storage::embedded_supported(&draft.path, format)
                                        {
                                            draft.destination = Destination::Profile;
                                        }
                                        draft.format_menu = false;
                                        draft.feedback = None;
                                        if draft.step == Step::Preview {
                                            draft.refresh_preview();
                                        }
                                    }
                                    Err(error) => draft.feedback = Some((error.to_string(), true)),
                                }
                            }
                            cx.notify();
                        }))
                    }),
                )
        }));
    let destinations = div()
        .ml(px(8.))
        .flex()
        .p(px(2.))
        .rounded_full()
        .bg(theme.studio.tone_strong)
        .children(
            [
                (Destination::Embedded, "Embedded tag"),
                (Destination::Sidecar, "Sidecar file"),
                (Destination::Profile, "WaveFlow database only"),
            ]
            .map(|(destination, label)| {
                let enabled = destination != Destination::Embedded
                    || storage::embedded_supported(&draft.path, draft.format);
                choice(
                    ("lyrics-destination", destination as usize),
                    label,
                    destination == draft.destination,
                    theme,
                )
                .when(!enabled, |button| button.opacity(0.45).cursor_default())
                .when(enabled, |button| {
                    button.on_click(cx.listener(move |shell, _, _, cx| {
                        if let Some(draft) = &mut shell.lyrics_controls.editor {
                            draft.destination = destination;
                        }
                        cx.notify();
                    }))
                })
            }),
        );
    bar.child(format)
        .child(destinations)
        .child(div().flex_1().min_w_0())
        .child(
            pill(
                "lyrics-editor-export",
                "Save to file…",
                icons::UPLOAD,
                false,
                theme,
            )
            .h(px(36.))
            .px(px(16.))
            .rounded_full()
            .on_click(cx.listener(|shell, _, _, cx| shell.export_edited_lyrics(cx))),
        )
        .child(
            pill("lyrics-editor-save", "Save", icons::SAVE, false, theme)
                .h(px(36.))
                .px(px(18.))
                .rounded_full()
                .bg(theme.zinc_mode(9, 0))
                .text_color(theme.zinc_mode(0, 9))
                .on_click(cx.listener(|shell, _, window, cx| shell.save_edited_lyrics(window, cx))),
        )
}

fn editor_body(
    shell: &Shell,
    draft: &Draft,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    // A final layout-only space provides a cursor position on an empty last line.
    let selection = draft.selection();
    let cursor = draft.cursor;
    let ink = theme.studio.ink;
    let text = StyledText::new(format!("{} ", draft.input)).with_highlights(
        [(
            selection.clone(),
            HighlightStyle {
                background_color: Some(theme.studio.accent_soft.into()),
                ..Default::default()
            },
        )]
        .into_iter()
        .filter(|(range, _)| !range.is_empty()),
    );
    let layout = text.layout().clone();
    let cursor_layout = layout.clone();
    let focused = shell.lyrics_controls.focus.clone();
    div()
        .flex_1()
        .min_h_0()
        .p(px(24.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .typeset(13., 18., FontWeight::SEMIBOLD)
                        .child("Lyrics"),
                )
                .child(edit_views(draft, theme, cx)),
        )
        .child(
            div()
                .id("lyrics-input")
                .aria_label("Lyrics source")
                .flex_1()
                .min_h_0()
                .relative()
                .overflow_y_scroll()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(10.))
                .bg(theme.studio.field)
                .border_1()
                .border_color(theme.studio.line_strong)
                .text_color(ink)
                .typeset(14., 22., FontWeight::NORMAL)
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                        if let Some(draft) = &mut shell.lyrics_controls.editor {
                            let offset = layout
                                .index_for_position(event.position)
                                .unwrap_or_else(|ix| ix);
                            let offset = offset.min(draft.input.len());
                            let boundary = draft.input.floor_char_boundary(offset);
                            draft.move_to(boundary, event.modifiers.shift);
                        }
                        shell.lyrics_controls.focus.focus(window, cx);
                        cx.notify();
                    }),
                )
                .child(text)
                .child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            if selection.is_empty() && focused.is_focused(window) {
                                if let Some(origin) = cursor_layout.position_for_index(cursor) {
                                    let bounds = Bounds::new(
                                        point(origin.x, origin.y + px(2.)),
                                        size(px(1.), px(18.)),
                                    );
                                    window.paint_quad(fill(bounds, ink));
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
}

fn editor_time(ms: u64) -> String {
    format!(
        "{}:{:02}.{:02}",
        ms / 60_000,
        ms / 1_000 % 60,
        ms / 10 % 100
    )
}

fn seek_editor(shell: &mut Shell, delta: i64, cx: &mut Context<Shell>) {
    let position = shell.player.position_ms.saturating_add_signed(delta);
    let duration = shell.player.duration_ms.max(1);
    shell.seek((position as f32 / duration as f32).min(1.), cx);
}

fn transport(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> impl IntoElement {
    let player = &shell.player;
    let play_icon = if player.playing {
        icons::PAUSE
    } else {
        icons::PLAY
    };
    let position = format!(
        "{} / {}",
        editor_time(player.position_ms),
        editor_time(player.duration_ms)
    );
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(7.))
        .h(px(56.))
        .px(px(24.))
        .bg(theme.studio.surface)
        .border_t_1()
        .border_color(theme.studio.line)
        .children([-2000i64, 0, 2000].map(|step| {
            let (glyph, label) = if step == 0 {
                (play_icon, if player.playing { "Pause" } else { "Play" })
            } else if step < 0 {
                (icons::REFRESH_CCW, "Back two seconds")
            } else {
                (icons::REFRESH_CW, "Forward two seconds")
            };
            icon_button(
                (
                    "lyrics-editor-transport",
                    step.unsigned_abs() as usize + usize::from(step > 0),
                ),
                glyph,
                32.,
                15.,
                theme,
            )
            .aria_label(label)
            .when(step == 0, |el| {
                el.rounded_full()
                    .bg(theme.studio.ink)
                    .text_color(theme.studio.canvas)
            })
            .on_click(cx.listener(move |shell, _, _, cx| {
                if step == 0 {
                    shell.toggle_play(cx);
                } else {
                    seek_editor(shell, step, cx);
                }
            }))
        }))
        .child(
            div()
                .ml(px(6.))
                .typeset(12., 16., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(position),
        )
        .child(
            div()
                .ml_auto()
                .p(px(2.))
                .flex()
                .rounded_full()
                .bg(theme.studio.tone_strong)
                .children(
                    [(0.5, "0.5×"), (0.75, "0.75×"), (1., "1×")]
                        .into_iter()
                        .enumerate()
                        .map(|(index, (rate, label))| {
                            let active = shell.settings.playback_speed.unwrap_or(1.) == rate;
                            choice(("lyrics-speed", index), label, active, theme)
                                .h(px(24.))
                                .px(px(10.))
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.change_shift(Some(rate), false, 0, cx);
                                }))
                        }),
                ),
        )
}

fn preview_body(
    shell: &Shell,
    draft: &Draft,
    theme: &Theme,
    window_height: f32,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let document = &draft.preview;
    let view = div()
        .flex_1()
        .min_h_0()
        .p(px(24.))
        .flex()
        .flex_col()
        .gap(px(8.));
    let hidden = draft.preview_hidden;
    let stage = div()
        .relative()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .rounded(px(16.))
        .bg(gpui::rgb(0x09090b))
        .flex()
        .flex_col();
    if document.lines.is_empty() {
        return view.child(
            stage
                .items_center()
                .justify_center()
                .text_color(super::WHITE.opacity(0.6))
                .child("Synchronize a line to preview it here."),
        );
    }
    let position = if shell.track().is_some_and(|track| track.path == draft.path) {
        shell.player.position_ms
    } else {
        0
    };
    let first = document.lines[0].effective_begin().unwrap_or_default();
    let cursor = lyrics_view::Cursor::new(document, position.max(first));
    let surface = lyrics_view::Surface::Immersive;
    let follow = draft.preview_follow;
    let lines = draft
        .preview_scroll
        .track(
            surface,
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(surface.gap(true)))
                .px(relative(0.092))
                .py(px(((window_height - 260.) * 0.5 - 25.).max(24.)))
                .children(document.lines.iter().enumerate().map(|(index, line)| {
                    lyrics_view::row(surface, index, line, &cursor, shell, theme)
                        .id(("lyric-editor-preview-line", index))
                        .when_some(line.effective_begin(), |row, begin| {
                            row.cursor_pointer()
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    if shell.lyrics_controls.editor.as_ref().is_some_and(|draft| {
                                        shell.track().is_some_and(|track| track.path == draft.path)
                                    }) {
                                        shell.seek(
                                            begin as f32 / shell.player.duration_ms.max(1) as f32,
                                            cx,
                                        );
                                    }
                                }))
                        })
                })),
            document,
            cursor.active,
            follow,
            shell.settings.lyrics_localization,
        )
        .on_scroll(cx.listener(|shell, _, _, cx| {
            if let Some(draft) = shell
                .lyrics_controls
                .editor
                .as_mut()
                .filter(|draft| draft.preview_follow)
            {
                draft.preview_follow = false;
                cx.notify();
            }
        }));
    view.children((hidden > 0).then(|| {
        div()
            .typeset(12., 16., FontWeight::NORMAL)
            .text_color(theme.studio.ink_3)
            .child(format!("{hidden} unsynchronized lines hidden in preview."))
    }))
    .child(stage.child(lines).children((!follow).then(|| {
        div()
            .absolute()
            .bottom(px(16.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                choice("lyrics-preview-follow", "Back to playback", true, theme)
                    .occlude()
                    .h(px(36.))
                    .bg(super::WHITE)
                    .text_color(gpui::rgb(0x18181b))
                    .on_click(cx.listener(|shell, _, _, cx| {
                        if let Some(draft) = &mut shell.lyrics_controls.editor {
                            draft.preview_follow = true;
                        }
                        cx.notify();
                    })),
            )
    })))
}

impl Shell {
    fn lyrics_editor_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let key = &event.keystroke;
        let command = key.modifiers.control || key.modifiers.platform;
        let Some(draft) = &mut self.lyrics_controls.editor else {
            return;
        };
        if draft.saving {
            return;
        }
        if draft.discard || draft.format_menu && key.key == "escape" {
            if key.key == "escape" {
                draft.discard = false;
                draft.format_menu = false;
                cx.notify();
            }
            return;
        }
        let step = draft.step;
        let is_text = step == Step::Edit && draft.text_mode;
        if command && key.key == "s" {
            self.save_edited_lyrics(window, cx);
            return;
        }
        if command && matches!(key.key.as_str(), "z" | "y") {
            let redo = key.key == "y" || key.modifiers.shift;
            self.lyrics_history(redo, cx);
            return;
        }
        match step {
            Step::Sync if sync::handle_key(self, event, cx) => return,
            Step::Edit if !is_text && lines::handle_key(self, event, cx) => return,
            _ => {}
        }
        if key.key == "escape" {
            self.close_lyrics_editor(window, cx);
            return;
        }
        if !is_text {
            if step == Step::Preview
                && !command
                && self
                    .lyrics_controls
                    .editor
                    .as_ref()
                    .is_some_and(|draft| self.track().is_some_and(|track| track.path == draft.path))
            {
                match key.key.as_str() {
                    "space" | "p" if !event.is_held => self.toggle_play(cx),
                    "left" => seek_editor(self, -2000, cx),
                    "right" => seek_editor(self, 2000, cx),
                    _ => {}
                }
            }
            return;
        }
        let Some(draft) = &mut self.lyrics_controls.editor else {
            return;
        };
        match key.key.as_str() {
            "a" if command => {
                draft.anchor = 0;
                draft.cursor = draft.input.len();
            }
            "c" | "x" if command => {
                let selection = draft.selection();
                if !selection.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        draft.input[selection].to_owned(),
                    ));
                    if key.key == "x" {
                        draft.replace_selection("");
                    }
                }
            }
            "v" if command => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    draft.replace_selection(&text);
                }
            }
            "left" | "right" => {
                let backwards = key.key == "left";
                let selection = draft.selection();
                let next = if selection.is_empty() || key.modifiers.shift {
                    draft.boundary(backwards)
                } else if backwards {
                    selection.start
                } else {
                    selection.end
                };
                draft.move_to(next, key.modifiers.shift);
            }
            "home" | "end" => {
                let next = match (key.key.as_str(), command) {
                    ("home", true) => 0,
                    ("end", true) => draft.input.len(),
                    ("home", false) => draft.input[..draft.cursor]
                        .rfind('\n')
                        .map_or(0, |index| index + 1),
                    _ => draft.input[draft.cursor..]
                        .find('\n')
                        .map_or(draft.input.len(), |index| index + draft.cursor),
                };
                draft.move_to(next, key.modifiers.shift);
            }
            "backspace" | "delete" => {
                if draft.selection().is_empty() {
                    draft.anchor = draft.boundary(key.key == "backspace");
                }
                draft.replace_selection("");
            }
            "enter" if !command => draft.replace_selection("\n"),
            _ if !command => {
                if let Some(text) = key
                    .key_char
                    .as_deref()
                    .filter(|text| !text.chars().any(char::is_control))
                {
                    draft.replace_selection(text);
                }
            }
            _ => {}
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_preserves_rich_ttml_and_rejects_audio_destination() {
        let raw = r#"<tt xmlns="http://www.w3.org/ns/ttml"><body><div><p begin="1s" end="2s"><span begin="1s" end="2s">la</span></p></div></body></tt>"#;
        let lyrics = validated(raw, "Profile lyrics").unwrap();
        assert_eq!(lyrics.format, Format::Ttml);
        assert!(validated("<tt>broken", "Profile lyrics").is_err());

        let root = tempfile::tempdir().unwrap();
        let audio = root.path().join("demo.flac");
        let file = root.path().join("demo.ttml");
        std::fs::write(&audio, b"test audio bytes").unwrap();
        assert!(export(&audio, &lyrics).is_err());
        assert_eq!(std::fs::read(&audio).unwrap(), b"test audio bytes");
        export(&file, &lyrics).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), raw.as_bytes());
    }
}
