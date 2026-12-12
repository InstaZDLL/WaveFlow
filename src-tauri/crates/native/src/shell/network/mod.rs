mod pages;
mod radio_view;
mod store_view;

pub(super) use pages::radar_page;
pub(super) use radio_view::radio_page;
pub(super) use store_view::{extensions_page, RELEASE_RADAR, WEB_RADIO};

use super::Shell;
use crate::{
    online::{extensions, radar, radio},
    theme::Theme,
    ui::{icon, StudioStyled as _},
};
use gpui::{div, prelude::*, px, Context, Div, FocusHandle, FontWeight, MouseButton};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc,
    },
};

#[derive(Default)]
enum Request<T> {
    #[default]
    Idle,
    Pending,
    Ready(T),
    Failed(String),
}

#[derive(Clone, Default)]
enum RadioTab {
    #[default]
    Discover,
    Local,
    Favorites,
    Results(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Search,
    Title,
    Url,
}

pub(super) struct Network {
    pub(super) focus: FocusHandle,
    active_field: Option<Field>,
    search: String,
    title: String,
    url: String,
    adding: bool,
    browse: bool,
    radio_tab: RadioTab,
    radio: Request<Vec<radio::Station>>,
    radio_request: usize,
    radio_message: Option<String>,
    radar: Request<String>,
    radar_lookup: Option<Arc<AtomicBool>>,
    radar_covers: Option<Arc<AtomicBool>>,
    radar_filter: usize,
    radar_local: HashMap<String, Vec<usize>>,
    extensions: Request<Vec<extensions::Extension>>,
    extension_details: Option<String>,
    extension_search: String,
    extension_remove: Option<String>,
    extension_note: Option<String>,
    extension_job: Option<(String, Arc<AtomicBool>)>,
    installed: Vec<waveflow_core::plugin::manifest::Manifest>,
    lyrics_request: Option<(std::path::PathBuf, Arc<AtomicBool>)>,
    lyrics_attempt: Option<std::path::PathBuf>,
    lyrics_from_plugin: bool,
}

impl Network {
    pub(super) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            focus: cx.focus_handle(),
            active_field: None,
            search: String::new(),
            title: String::new(),
            url: String::new(),
            adding: false,
            browse: false,
            radio_tab: RadioTab::Discover,
            radio: Request::Idle,
            radio_request: 0,
            radio_message: None,
            radar: Request::Idle,
            radar_lookup: None,
            radar_covers: None,
            radar_filter: 0,
            radar_local: HashMap::new(),
            extensions: Request::Idle,
            extension_details: None,
            extension_search: String::new(),
            extension_remove: None,
            extension_note: None,
            extension_job: None,
            installed: Vec::new(),
            lyrics_request: None,
            lyrics_attempt: None,
            lyrics_from_plugin: false,
        }
    }

    pub(super) fn rebuild_matches(
        &mut self,
        releases: &[radar::Release],
        library: &crate::library::Library,
    ) {
        self.radar_local = radar::local_matches(releases, library);
    }
}

impl Shell {
    pub(super) fn network_toggle_offline(&mut self, cx: &mut Context<Self>) {
        self.settings.offline = !self.settings.offline;
        if self.settings.offline {
            self.reset_plugin_lyrics();
            if let Some((_, cancel)) = &self.network.extension_job {
                cancel.store(true, Relaxed);
            }
            if self.player.radio.is_some() {
                self.player.playing = false;
                self.player.output = None;
            }
            // An in-flight lookup may finish, but no stale radio answer should
            // replace a newer query after reconnecting.
            self.network.radio_request = self.network.radio_request.wrapping_add(1);
            if let Some(cancelled) = self.network.radar_covers.take() {
                cancelled.store(true, Relaxed);
            }
            if let Some(cancelled) = self.network.radar_lookup.take() {
                cancelled.store(true, Relaxed);
                self.network.radar = Request::Idle;
            }
            if matches!(self.network.radio, Request::Pending) {
                self.network.radio = Request::Idle;
            }
        }
        self.podcast_network_changed(cx);
        self.save();
        cx.notify();
    }

    fn radio_lookup(&mut self, label: String, query: radio::Query, cx: &mut Context<Self>) {
        self.network.browse = false;
        self.network.adding = false;
        self.network.radio_tab = RadioTab::Results(label);
        self.network.radio_message = None;
        if self.settings.offline {
            self.network.radio = Request::Idle;
            cx.notify();
            return;
        }
        self.network.radio_request = self.network.radio_request.wrapping_add(1);
        let id = self.network.radio_request;
        self.network.radio = Request::Pending;
        cx.spawn(async move |shell, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { radio::find(query) })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                if shell.network.radio_request == id {
                    shell.network.radio = state(result);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn radio_search(&mut self, cx: &mut Context<Self>) {
        let value = self.network.search.trim().to_owned();
        if value.is_empty() {
            self.network.radio_tab = RadioTab::Discover;
            cx.notify();
        } else {
            self.radio_lookup(
                format!("Results for “{value}”"),
                radio::Query::Name(value),
                cx,
            );
        }
    }

    fn radio_add(&mut self, cx: &mut Context<Self>) {
        let station = radio::Station::new(&self.network.title, &self.network.url, true);
        match station {
            Ok(station) => {
                self.settings
                    .radio_stations
                    .retain(|s| s.url != station.url);
                self.settings.radio_stations.insert(0, station);
                self.network.radio_tab = RadioTab::Local;
                self.network.radio_message = None;
                self.network.adding = false;
                self.network.active_field = None;
                self.network.title.clear();
                self.network.url.clear();
                self.save();
            }
            Err(err) => self.network.radio_message = Some(err.to_string()),
        }
        cx.notify();
    }

    fn radio_import(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import stations".into()),
        });
        cx.spawn(async move |shell, cx| {
            let Some(path) = picker
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move { radio::import(&path) })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                let network = &mut shell.network;
                match result {
                    Ok(stations) => {
                        let mut added = 0;
                        for station in stations {
                            if !shell
                                .settings
                                .radio_stations
                                .iter()
                                .any(|s| s.url == station.url)
                            {
                                shell.settings.radio_stations.push(station);
                                added += 1;
                            }
                        }
                        network.radio_message = Some(format!("{added} stations imported."));
                        network.adding = false;
                        network.active_field = None;
                        network.radio_tab = RadioTab::Local;
                        shell.save();
                    }
                    Err(error) => network.radio_message = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn radio_favorite(&mut self, station: &radio::Station, cx: &mut Context<Self>) {
        let list = &mut self.settings.radio_favorites;
        if let Some(index) = list.iter().position(|s| s.url == station.url) {
            list.remove(index);
        } else {
            list.insert(0, station.clone());
        }
        self.save();
        cx.notify();
    }

    fn refresh_radar(&mut self, restart: bool, cx: &mut Context<Self>) {
        if !self.extension_enabled(RELEASE_RADAR)
            || self.settings.offline
            || matches!(self.network.radar, Request::Pending)
        {
            return;
        }
        let full = radar::artists(&self.library);
        let resume = !restart && !self.settings.radar_pending.is_empty();
        let artists = if resume {
            self.settings
                .radar_pending
                .iter()
                .filter(|name| full.contains(name))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            full
        };
        if artists.is_empty() {
            return;
        }
        self.settings.radar_pending = artists.clone();
        self.save();
        self.network.radar = Request::Pending;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.network.radar_lookup = Some(cancelled.clone());
        cx.spawn(async move |this, cx| {
            let work = cancelled.clone();
            let result = cx.background_executor().spawn(async move { radar::refresh(artists, &work) }).await;
            let _ = this.update(cx, |shell, cx| {
                if cancelled.load(Relaxed) { return; }
                shell.network.radar_lookup = None;
                let result = result.map(|fresh| {
                    shell.settings.radar_pending.drain(..fresh.checked);
                    if fresh.complete && !resume {
                        shell.settings.radar_releases = fresh.releases;
                    } else {
                        let newer: std::collections::HashSet<_> = fresh.releases.iter()
                            .map(|release| (release.id.as_str(), release.artist.as_str())).collect();
                        shell.settings.radar_releases.retain(|old| !newer.contains(&(old.id.as_str(), old.artist.as_str())));
                        shell.settings.radar_releases.extend(fresh.releases);
                        radar::sort(&mut shell.settings.radar_releases);
                    }
                    shell.settings.radar_checked = Some(chrono::Local::now().format("%Y-%m-%d %H:%M").to_string());
                    shell.network.rebuild_matches(&shell.settings.radar_releases, &shell.library);
                    shell.save();
                    if fresh.complete {
                        format!("Checked {} artists.", fresh.checked)
                    } else {
                        "MusicBrainz asked to slow down. The next search picks up where this one stopped.".to_owned()
                    }
                });
                shell.network.radar = state(result);
                shell.fetch_radar_covers(cx);
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(in crate::shell) fn fetch_radar_covers(&mut self, cx: &mut Context<Self>) {
        if !self.extension_enabled(RELEASE_RADAR)
            || self.settings.offline
            || self.network.radar_covers.is_some()
        {
            return;
        }
        let mut seen = std::collections::HashSet::new();
        let ids = self
            .settings
            .radar_releases
            .iter()
            .filter(|release| self.library.artists.contains_key(&release.artist))
            .filter(|release| seen.insert(release.id.as_str()))
            .filter(|release| radar::cover(&release.id).is_none())
            .take(12)
            .map(|release| release.id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.network.radar_covers = Some(cancel.clone());
        cx.spawn(async move |this, cx| {
            let flag = cancel.clone();
            let _ = cx
                .background_executor()
                .spawn(async move { radar::fetch_covers(ids, &flag) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if !cancel.load(Relaxed) {
                    shell.network.radar_covers = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::shell) fn fetch_extensions(&mut self, cx: &mut Context<Self>) {
        if self.settings.offline || matches!(self.network.extensions, Request::Pending) {
            return;
        }
        self.network.extensions = Request::Pending;
        cx.spawn(async move |shell, cx| {
            let result = cx
                .background_executor()
                .spawn(async { extensions::fetch() })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                shell.network.extensions = state(result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn state<T>(result: anyhow::Result<T>) -> Request<T> {
    match result {
        Ok(value) => Request::Ready(value),
        Err(error) => Request::Failed(error.to_string()),
    }
}

fn status(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> gpui::Stateful<Div> {
    let offline = shell.settings.offline;
    let hover = theme.studio.tone_strong;
    div()
        .id("network-status")
        .flex()
        .items_center()
        .gap(px(6.))
        .px(px(10.))
        .h(px(28.))
        .flex_shrink_0()
        .rounded_full()
        .border_1()
        .border_color(theme.studio.line)
        .bg(theme.studio.tone)
        .text_color(theme.studio.ink_3)
        .typeset(12., 16., FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(div().size(px(6.)).rounded_full().bg(if offline {
            gpui::rgb(0xf2a63b)
        } else {
            theme.accent_mode(5, 5)
        }))
        .child(if offline {
            "Offline Mode"
        } else {
            "Online Mode"
        })
        .on_click(cx.listener(|shell, _, _, cx| shell.network_toggle_offline(cx)))
}

fn empty(
    glyph: &'static str,
    title: impl Into<gpui::SharedString>,
    description: impl Into<gpui::SharedString>,
    theme: &Theme,
) -> Div {
    div()
        .w_full()
        .py(px(50.))
        .px(px(12.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.))
        .text_center()
        .text_color(theme.studio.ink)
        .child(
            div()
                .size(px(64.))
                .mb(px(8.))
                .rounded(px(16.))
                .bg(theme.studio.tone)
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.studio.ink_3)
                .child(icon(glyph, 29.)),
        )
        .child(
            div()
                .typeset(18., 26., FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .child(
            div()
                .max_w(px(460.))
                .typeset(14., 21., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(description.into()),
        )
}

fn message(text: impl Into<gpui::SharedString>, glyph: &'static str, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme.studio.line)
        .bg(theme.studio.tone)
        .typeset(13., 20., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .child(icon(glyph, 16.))
        .child(text.into())
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    glyph: &'static str,
    primary: bool,
    enabled: bool,
    theme: &Theme,
) -> gpui::Stateful<Div> {
    let control = crate::ui::pill(id, label, glyph, primary, theme);
    if enabled {
        control
    } else {
        control.opacity(0.48).cursor_default()
    }
}

fn text_field(
    field: Field,
    value: &str,
    placeholder: &'static str,
    glyph: Option<&'static str>,
    shell: &Shell,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> gpui::Stateful<Div> {
    let id = match field {
        Field::Search => "station-search",
        Field::Title => "station-name",
        Field::Url => "station-url",
    };
    let edit_focus = shell.network.active_field == Some(field);
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .h(px(36.))
        .px(px(10.))
        .gap(px(8.))
        .flex()
        .items_center()
        .rounded(px(8.))
        .border_1()
        .border_color(if edit_focus {
            theme.accent_mode(5, 5)
        } else {
            theme.studio.line
        })
        .bg(theme.studio.field)
        .cursor_text()
        .text_color(theme.studio.ink_3)
        .typeset(14., 20., FontWeight::NORMAL)
        .when(edit_focus, |el| el.track_focus(&shell.network.focus))
        .children(glyph.map(|g| icon(g, 16.)))
        .child(
            div()
                .truncate()
                .text_color(if value.is_empty() {
                    theme.studio.ink_3
                } else {
                    theme.studio.ink
                })
                .child(if value.is_empty() {
                    placeholder.to_owned()
                } else {
                    value.to_owned()
                }),
        )
        .children(edit_focus.then(|| {
            div()
                .h(px(16.))
                .w(px(1.))
                .flex_shrink_0()
                .bg(theme.studio.ink)
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, window, cx| {
                shell.network.active_field = Some(field);
                shell.network.focus.focus(window, cx);
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_key_down(
            cx.listener(move |shell, event: &gpui::KeyDownEvent, window, cx| {
                if !shell.network.focus.is_focused(window)
                    || shell.network.active_field != Some(field)
                {
                    return;
                }
                let key = &event.keystroke;
                cx.stop_propagation();
                match key.key.as_str() {
                    "escape" => {
                        shell.network.adding = false;
                        shell.network.active_field = None;
                        shell.focus.focus(window, cx);
                    }
                    "tab" if field != Field::Search => {
                        shell.network.active_field = Some(if field == Field::Title {
                            Field::Url
                        } else {
                            Field::Title
                        });
                    }
                    "enter" => {
                        if field == Field::Search {
                            shell.radio_search(cx);
                        } else {
                            shell.radio_add(cx);
                        }
                        if !shell.network.adding {
                            shell.network.active_field = None;
                            shell.focus.focus(window, cx);
                        }
                    }
                    _ => {
                        let value = match field {
                            Field::Search => &mut shell.network.search,
                            Field::Title => &mut shell.network.title,
                            Field::Url => &mut shell.network.url,
                        };
                        use unicode_segmentation::UnicodeSegmentation as _;
                        match key.key.as_str() {
                            "backspace" => {
                                if let Some((i, _)) = value.grapheme_indices(true).next_back() {
                                    value.truncate(i);
                                }
                            }
                            "a" if key.modifiers.control || key.modifiers.platform => value.clear(),
                            "v" if key.modifiers.control || key.modifiers.platform => {
                                if let Some(text) =
                                    cx.read_from_clipboard().and_then(|item| item.text())
                                {
                                    let capacity = 2048usize.saturating_sub(value.chars().count());
                                    value.extend(
                                        text.chars().filter(|c| !c.is_control()).take(capacity),
                                    );
                                }
                            }
                            _ if !key.modifiers.control && !key.modifiers.platform => {
                                if let Some(text) = &key.key_char {
                                    let capacity = 2048usize.saturating_sub(value.chars().count());
                                    value.extend(
                                        text.chars().filter(|c| !c.is_control()).take(capacity),
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
                cx.notify();
            }),
        )
}

impl Drop for Network {
    fn drop(&mut self) {
        if let Some((_, cancel)) = self.lyrics_request.take() {
            cancel.store(true, Relaxed);
        }
        if let Some((_, cancel)) = self.extension_job.take() {
            cancel.store(true, Relaxed);
        }
        if let Some(cancelled) = self.radar_covers.take() {
            cancelled.store(true, Relaxed);
        }
        if let Some(cancelled) = self.radar_lookup.take() {
            cancelled.store(true, Relaxed);
        }
    }
}
