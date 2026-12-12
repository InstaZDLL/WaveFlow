mod overlay;
mod page;
pub(super) use page::{playlist_backdrop, vibrant};
mod smart_editor;
mod track_menu;
mod visuals;

pub(super) use overlay::render_overlay;
pub(super) use page::{collection, covers, list_artwork, view};

use super::{LibraryTab, Shell, ViewId};
use crate::{
    assets::icons,
    playlists::{self, PlaylistId, PlaylistLook, SmartField, SmartRule},
    theme::Theme,
    ui::{icon, StudioStyled as _},
};
use gpui::{div, prelude::*, px, Context, Div, FocusHandle, FontWeight, Pixels, Point, Window};
use smart_editor::SmartDraft;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc,
    },
};
use unicode_segmentation::UnicodeSegmentation as _;
use waveflow_core::smart_playlists::custom::CustomRules;

pub(super) const TILE: (&str, u32, u32, u32, u32) = (
    icons::LIST_MUSIC,
    0x5016a066,
    0xc4a4ff,
    0xede9feff,
    0x6d28d9,
);

pub(super) struct PlaylistUi {
    focus: FocusHandle,
    overlay: Option<Overlay>,
    accent: Option<(PlaylistId, gpui::Rgba)>,
    accent_request: usize,
    dialog_id: u64,
    analysis: Option<Arc<AtomicBool>>,
    analysis_failures: usize,
}

impl PlaylistUi {
    pub(super) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            focus: cx.focus_handle(),
            overlay: None,
            accent: None,
            accent_request: 0,
            dialog_id: 0,
            analysis: None,
            analysis_failures: 0,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.overlay.is_some()
    }
    fn cancel_analysis(&mut self) {
        if let Some(cancel) = self.analysis.take() {
            cancel.store(true, Relaxed);
        }
    }

    pub(super) fn clear(&mut self) {
        self.overlay = None;
    }
}

impl Drop for PlaylistUi {
    fn drop(&mut self) {
        self.cancel_analysis();
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Field {
    Name,
    Description,
    RuleValue(Vec<usize>, bool),
    Limit,
}

struct Draft {
    id: Option<PlaylistId>,
    tracks: Vec<PathBuf>,
    name: String,
    description: String,
    field: Field,
    selected: bool,
    smart: Option<SmartDraft>,
    error: Option<String>,
    look: PlaylistLook,
    cover_preview: Option<std::sync::Arc<gpui::Image>>,
    cover_bytes: Option<Vec<u8>>,
    cover_error: Option<String>,
    cover_busy: bool,
    dialog_id: u64,
}

impl Draft {
    fn new(name: String, tracks: Vec<PathBuf>) -> Self {
        Self {
            id: None,
            tracks,
            name,
            description: String::new(),
            field: Field::Name,
            selected: false,
            smart: None,
            error: None,
            look: PlaylistLook::default(),
            cover_preview: None,
            cover_bytes: None,
            cover_error: None,
            cover_busy: false,
            dialog_id: 0,
        }
    }

    fn valid(&self) -> bool {
        !self.name.trim().is_empty()
            && !self.cover_busy
            && self
                .smart
                .as_ref()
                .is_none_or(|smart| smart.rules().is_some())
    }

    fn rule(&self) -> Option<SmartRule> {
        let smart = self.smart.as_ref()?;
        if let Some(legacy) = smart.legacy.as_ref().filter(|_| !smart.changed) {
            return Some(legacy.clone());
        }
        Some(SmartRule {
            field: SmartField::All,
            value: String::new(),
            sort: Default::default(),
            limit: None,
            imported: None,
            custom: Some(smart.rules()?),
        })
    }

    fn value(&self, field: &Field) -> Option<&str> {
        Some(match field {
            Field::Name => &self.name,
            Field::Description => &self.description,
            Field::Limit => &self.smart.as_ref()?.limit,
            Field::RuleValue(path, second) => self.smart.as_ref()?.text_at(path, *second)?,
        })
    }

    fn value_mut(&mut self, field: &Field) -> Option<&mut String> {
        Some(match field {
            Field::Name => &mut self.name,
            Field::Description => &mut self.description,
            Field::Limit => {
                let smart = self.smart.as_mut()?;
                smart.changed = true;
                &mut smart.limit
            }
            Field::RuleValue(path, second) => self.smart.as_mut()?.text_at_mut(path, *second)?,
        })
    }

    fn fields(&self) -> Vec<Field> {
        let mut fields = vec![Field::Name, Field::Description];
        if let Some(smart) = &self.smart {
            smart.fields(&mut fields);
            fields.push(Field::Limit);
        }
        fields
    }
}

enum Overlay {
    Edit(Draft),
    Pick(Vec<PathBuf>),
    Delete(PlaylistId),
    Properties(usize),
    TrackMenu {
        at: Point<Pixels>,
        track: usize,
        slot: Option<(PlaylistId, usize)>,
        submenu: Option<track_menu::Submenu>,
    },
}

impl Shell {
    pub(super) fn refresh_playlist_accent(&mut self, cx: &mut Context<Self>) {
        self.playlist_ui.accent_request = self.playlist_ui.accent_request.wrapping_add(1);
        let request = self.playlist_ui.accent_request;
        let ViewId::Playlist(id) = *self.view() else {
            self.playlist_ui.accent = None;
            return;
        };
        if self
            .playlist_ui
            .accent
            .is_some_and(|(prior, _)| prior != id)
        {
            self.playlist_ui.accent = None;
        }
        let Some(list) = self.settings.playlist(id) else {
            return;
        };
        let paths = list.look.cover.clone().map_or_else(
            || {
                covers(&self.library, &list.tracks)
                    .into_iter()
                    .map(Path::to_path_buf)
                    .collect::<Vec<_>>()
            },
            |cover| vec![cover],
        );
        if paths.is_empty() {
            self.playlist_ui.accent = None;
            return;
        }
        cx.spawn(async move |shell, cx| {
            let color = cx
                .background_executor()
                .spawn(async move { page::vibrant(&paths) })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                if shell.playlist_ui.accent_request == request {
                    shell.playlist_ui.accent = color.map(|color| (id, color));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn sync_smart_metadata(&mut self) {
        let now = chrono::Utc::now().timestamp_millis();
        let archive = &mut self.settings.archive_playlist_metadata;
        let mut sequence = archive
            .added
            .values()
            .map(|(_, index)| *index)
            .max()
            .unwrap_or(0);
        for track in &self.library.tracks {
            archive.added.entry(track.path.clone()).or_insert_with(|| {
                sequence = sequence.saturating_add(1);
                (now, sequence)
            });
        }
        let mut names: std::collections::HashSet<_> = archive
            .genres
            .values()
            .map(|name| name.to_lowercase())
            .collect();
        let mut id = archive.genres.keys().next_back().copied().unwrap_or(0);
        for name in self.library.genres.keys() {
            if names.insert(name.to_lowercase()) {
                id = id.saturating_add(1);
                archive.genres.insert(id, name.clone());
            }
        }
    }

    fn with_rules_evaluation<T>(
        &self,
        evaluate: impl FnOnce(crate::imported_smart::Evaluation<'_>) -> T,
    ) -> T {
        let plays = self.listening_history.smart_plays();
        evaluate(crate::imported_smart::Evaluation {
            library: &self.library,
            liked: self.settings.liked.iter().map(PathBuf::as_path).collect(),
            rating: &self.settings.ratings,
            plays: &plays,
            archive: &self.settings.archive_playlist_metadata,
            now: chrono::Utc::now().timestamp_millis(),
        })
    }

    fn preview_smart_rules(&self, rules: &CustomRules) -> (usize, usize) {
        self.with_rules_evaluation(|evaluation| evaluation.count(rules))
    }

    pub(super) fn refresh_smart_playlists(&mut self) {
        let custom: Vec<_> = self
            .settings
            .playlists
            .iter()
            .filter_map(|list| {
                let rule = list.smart.as_ref()?;
                let rules = rule.rules()?;
                if rule.imported.is_some()
                    && crate::imported_smart::needs_analysis(&rules.tree)
                    && self.settings.archive_playlist_metadata.analysis.is_empty()
                {
                    return None;
                }
                Some((list.id, rules))
            })
            .collect();
        if !custom.is_empty() && !self.library.tracks.is_empty() {
            self.sync_smart_metadata();
            let results: Vec<_> = self.with_rules_evaluation(|evaluation| {
                custom
                    .iter()
                    .map(|(id, rules)| (*id, evaluation.materialize(rules)))
                    .collect()
            });
            for (id, tracks) in results {
                if let Some(list) = self.settings.playlist_mut(id) {
                    list.tracks = tracks;
                }
            }
        }
        for list in &mut self.settings.playlists {
            if let Some(rule) = list
                .smart
                .as_ref()
                .filter(|rule| rule.imported.is_none() && rule.custom.is_none())
            {
                list.tracks =
                    rule.materialize(&self.library, &self.settings.liked, &self.settings.ratings);
            }
        }
    }

    fn analyze_smart_library(&mut self, cx: &mut Context<Self>) {
        if self.playlist_ui.analysis.is_some() {
            return;
        }
        let paths: Vec<_> = self
            .library
            .tracks
            .iter()
            .filter(|track| {
                !self
                    .settings
                    .archive_playlist_metadata
                    .analysis
                    .contains_key(&track.path)
            })
            .map(|track| track.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.playlist_ui.analysis = Some(cancel.clone());
        self.playlist_ui.analysis_failures = 0;
        cx.spawn(async move |this, cx| {
            let token = cancel.clone();
            let analysis = cx
                .background_executor()
                .spawn(async move {
                    let mut result = Vec::with_capacity(paths.len());
                    let mut failures = 0;
                    for path in paths {
                        if token.load(Relaxed) {
                            break;
                        }
                        let Ok(measured) = waveflow_core::analysis::analyze_file(&path) else {
                            failures += 1;
                            continue;
                        };
                        result.push((
                            path,
                            crate::imported_smart::Analysis {
                                bpm: measured.bpm.filter(|bpm| bpm.is_finite()),
                                cutoff_hz: measured
                                    .bandwidth
                                    .and_then(|bandwidth| bandwidth.cutoff_hz)
                                    .filter(|cutoff| cutoff.is_finite()),
                            },
                        ));
                    }
                    (result, failures)
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if !shell
                    .playlist_ui
                    .analysis
                    .as_ref()
                    .is_some_and(|job| Arc::ptr_eq(job, &cancel))
                {
                    return;
                }
                shell.playlist_ui.analysis = None;
                shell.playlist_ui.analysis_failures = analysis.1;
                shell
                    .settings
                    .archive_playlist_metadata
                    .analysis
                    .extend(analysis.0);
                shell.refresh_smart_playlists();
                shell.save();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn new_smart_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_smart_metadata();
        let mut draft = Draft::new(String::new(), vec![]);
        draft.smart = Some(SmartDraft::new());
        self.playlist_overlay(Overlay::Edit(draft), window, cx);
    }

    fn edit_playlist(&mut self, id: PlaylistId, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .settings
            .playlist(id)
            .is_some_and(|list| list.smart.is_some())
        {
            self.sync_smart_metadata();
        }
        let Some(list) = self.settings.playlist(id) else {
            return;
        };
        let mut draft = Draft::new(list.name.clone(), list.tracks.clone());
        draft.id = Some(id);
        draft.description = list.description.clone();
        draft.look = list.look.clone();
        draft.smart = list.smart.as_ref().and_then(|rule| {
            if let Some(rules) = rule.rules() {
                Some(SmartDraft::from_rules(rules))
            } else if rule.imported.is_none() {
                Some(SmartDraft::from_legacy(
                    rule,
                    &self.settings.archive_playlist_metadata,
                ))
            } else {
                None
            }
        });
        draft.selected = true;
        self.playlist_overlay(Overlay::Edit(draft), window, cx);
    }

    pub(super) fn new_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.playlist_overlay(Overlay::Edit(Draft::new(String::new(), vec![])), window, cx);
    }

    pub(super) fn save_queue_as_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.player.radio.is_some() {
            return;
        }
        let tracks = self.playlist_paths(self.player.order.iter().copied());
        if tracks.is_empty() {
            return;
        }
        let name = format!("Play queue {}", self.settings.playlists.len() + 1);
        let mut draft = Draft::new(name, tracks);
        draft.selected = true;
        self.playlist_overlay(Overlay::Edit(draft), window, cx);
    }

    pub(super) fn add_to_playlist(
        &mut self,
        ids: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tracks = self.playlist_paths(ids.iter().copied());
        if !tracks.is_empty() {
            self.playlist_overlay(Overlay::Pick(tracks), window, cx);
        }
    }

    pub(super) fn track_menu(
        &mut self,
        at: Point<Pixels>,
        track: usize,
        slot: Option<(PlaylistId, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.playlist_overlay(
            Overlay::TrackMenu {
                at,
                track,
                slot,
                submenu: None,
            },
            window,
            cx,
        );
    }

    fn playlist_paths(&self, ids: impl IntoIterator<Item = usize>) -> Vec<PathBuf> {
        let mut seen = std::collections::HashSet::new();
        ids.into_iter()
            .filter_map(|id| self.library.tracks.get(id))
            .filter(|t| seen.insert(t.path.as_path()))
            .map(|track| track.path.clone())
            .collect()
    }

    fn playlist_overlay(
        &mut self,
        mut overlay: Overlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        self.playlist_ui.dialog_id = self.playlist_ui.dialog_id.wrapping_add(1);
        if let Overlay::Edit(draft) = &mut overlay {
            draft.dialog_id = self.playlist_ui.dialog_id;
        }
        self.playlist_ui.overlay = Some(overlay);
        self.playlist_ui.focus.focus(window, cx);
        cx.notify();
    }

    fn close_playlist_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.playlist_ui.clear();
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn submit_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::Edit(draft)) = &self.playlist_ui.overlay else {
            return;
        };
        if !draft.valid() {
            if let Some(Overlay::Edit(draft)) = &mut self.playlist_ui.overlay {
                draft.error = Some(if draft.name.trim().is_empty() {
                    "Enter a playlist name".into()
                } else {
                    "Enter valid conditions and a track limit".into()
                });
            }
            cx.notify();
            return;
        }
        let name = draft.name.trim().to_owned();
        let description = draft.description.trim().to_owned();
        let rule = draft.rule();
        let mut look = draft.look.clone();
        if let Some(bytes) = &draft.cover_bytes {
            match visuals::persist_cover(bytes, &self.settings) {
                Ok(path) => look.cover = Some(path),
                Err(error) => {
                    if let Some(Overlay::Edit(draft)) = &mut self.playlist_ui.overlay {
                        draft.cover_error = Some(format!("Could not save this cover: {error}"));
                    }
                    cx.notify();
                    return;
                }
            }
        }
        if let Some(id) = draft.id {
            if let Some(playlist) = self.settings.playlist_mut(id) {
                playlist.name = name;
                playlist.description = description;
                if let Some(mut rule) = rule {
                    rule.imported = playlist.smart.as_ref().and_then(|old| old.imported.clone());
                    playlist.smart = Some(rule);
                }
                playlist.look = look;
                self.refresh_smart_playlists();
                self.save();
                self.refresh_playlist_accent(cx);
            }
            self.close_playlist_overlay(window, cx);
        } else {
            let tracks = draft.tracks.clone();
            self.close_playlist_overlay(window, cx);
            self.insert_playlist(name, description, tracks, rule, look, cx);
        }
    }

    fn insert_playlist(
        &mut self,
        name: String,
        description: String,
        tracks: Vec<PathBuf>,
        smart: Option<SmartRule>,
        look: PlaylistLook,
        cx: &mut Context<Self>,
    ) {
        match self.settings.create_playlist(name, description, tracks) {
            Ok(id) => {
                if let Some(list) = self.settings.playlist_mut(id) {
                    list.smart = smart;
                    list.look = look;
                }
                self.refresh_smart_playlists();
                self.notice = None;
                self.save();
                self.go(ViewId::Playlist(id), cx);
            }
            Err(error) => {
                self.notice = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn append_to_playlist(&mut self, id: PlaylistId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::Pick(tracks)) = self.playlist_ui.overlay.take() else {
            return;
        };
        let Some(playlist) = self.settings.playlist_mut(id) else {
            self.close_playlist_overlay(window, cx);
            return;
        };
        if playlist.smart.is_some() {
            self.close_playlist_overlay(window, cx);
            return;
        }
        let count = playlist.append(tracks);
        let name = playlist.name.clone();
        self.playlist_feedback(
            if count == 0 {
                format!("Already in {name}")
            } else {
                format!("Added {} to {name}", super::views::count(count, "track"))
            },
            cx,
        );
        self.save();
        self.refresh_playlist_accent(cx);
        self.close_playlist_overlay(window, cx);
    }

    fn delete_playlist(&mut self, id: PlaylistId, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.playlists.retain(|list| list.id != id);
        for entry in &mut self.history {
            if *entry == ViewId::Playlist(id) {
                *entry = ViewId::Library(LibraryTab::Playlists);
            }
        }
        self.close_playlist_overlay(window, cx);
        self.save();
        self.view_changed(cx);
    }

    fn move_playlist_track(
        &mut self,
        id: PlaylistId,
        index: usize,
        offset: isize,
        cx: &mut Context<Self>,
    ) {
        if self
            .settings
            .playlist_mut(id)
            .is_some_and(|playlist| playlist.smart.is_none() && playlist.move_track(index, offset))
        {
            self.save();
            self.refresh_playlist_accent(cx);
            cx.notify();
        }
    }

    fn remove_playlist_track(&mut self, id: PlaylistId, index: usize, cx: &mut Context<Self>) {
        if let Some(playlist) = self.settings.playlist_mut(id) {
            if playlist.smart.is_none() && index < playlist.tracks.len() {
                playlist.tracks.remove(index);
                self.save();
                self.refresh_playlist_accent(cx);
                cx.notify();
            }
        }
    }

    fn export_playlist(&mut self, id: PlaylistId, cx: &mut Context<Self>) {
        let Some(list) = self.settings.playlist(id).cloned() else {
            return;
        };
        let name: String = list
            .name
            .chars()
            .filter(|c| !matches!(c, '/' | '\\') && !c.is_control())
            .take(80)
            .collect();
        let name = format!(
            "{}.m3u8",
            if name.trim().is_empty() {
                "Playlist"
            } else {
                name.trim()
            }
        );
        let directory = dirs::audio_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let picker = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn(async move |shell, cx| {
            let result = match picker.await {
                Ok(Ok(Some(path))) => {
                    cx.background_executor()
                        .spawn(async move { playlists::export(&list, &path) })
                        .await
                }
                Ok(Err(error)) => Err(error),
                _ => return,
            };
            let _ = shell.update(cx, |shell, cx| match result {
                Ok(()) => shell.playlist_feedback("Playlist exported.".into(), cx),
                Err(error) => {
                    shell.notice = Some(format!("Could not export the playlist: {error}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn playlist_feedback(&mut self, text: String, cx: &mut Context<Self>) {
        self.notice = Some(text.clone());
        cx.notify();
        cx.spawn(async move |shell, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(4))
                .await;
            let _ = shell.update(cx, |shell, cx| {
                if shell.notice.as_ref() == Some(&text) {
                    shell.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn import_playlist(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import an M3U or M3U8 playlist".into()),
        });
        cx.spawn(async move |shell, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    anyhow::ensure!(
                        path.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|ext| {
                                ext.eq_ignore_ascii_case("m3u") || ext.eq_ignore_ascii_case("m3u8")
                            }),
                        "Choose an M3U or M3U8 playlist."
                    );
                    playlists::import(&path)
                })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                match result {
                    Ok(imported) => {
                        shell.insert_playlist(
                            imported.name.graphemes(true).take(100).collect(),
                            String::new(),
                            imported.paths,
                            None,
                            PlaylistLook::default(),
                            cx,
                        );
                        if imported.skipped > 0 && shell.notice.is_none() {
                            shell.notice =
                                Some(format!("Skipped {} remote entries.", imported.skipped));
                        }
                    }
                    Err(error) => {
                        shell.notice = Some(format!("Could not import the playlist: {error}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn tile(size: f32, glyph: f32, theme: &Theme) -> Div {
    let dark = theme.mode() == crate::theme::ThemeMode::Dark;
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded(px(12.))
        .flex()
        .items_center()
        .justify_center()
        .bg(if dark {
            gpui::rgb(0x5521a3)
        } else {
            gpui::rgb(0xe9d8fd)
        })
        .text_color(if dark {
            gpui::rgb(0xede8ff)
        } else {
            gpui::rgb(0x6424b0)
        })
        .child(icon(TILE.0, glyph))
}

fn detail(text: impl Into<gpui::SharedString>, theme: &Theme) -> Div {
    div()
        .typeset(13., 20., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .child(text.into())
}
