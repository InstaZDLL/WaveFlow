//! Studio's navigation, playback state, and desktop layout.

mod appearance_cards;
mod artist_links;
mod chrome;
mod listening;
mod lyrics_controls;
mod lyrics_view;
mod mini;
mod network;
mod panels;
mod pipeline;
mod player_bar;
mod player_menus;
mod playlist_ui;
mod podcasts;
mod profile_switcher;
mod profile_transfer;
mod profile_views;
mod remote_music;
mod settings;
mod sidebar;
mod spectrum;
mod topbar;
mod views;
mod volume;

use gpui::{
    div, prelude::FluentBuilder as _, px, AppContext as _, Context, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, Window,
};
use std::path::PathBuf;
use unicode_segmentation::UnicodeSegmentation as _;
use waveflow_core::lyrics::{Document, Format};

use crate::{
    assets::icons,
    audio::Output,
    library::{Library, LoadedLyrics, Settings, Track},
    theme::{self, Rgb, Theme},
    ui::StudioStyled as _,
};

const SHORTCUTS: &[(&str, &str)] = &[
    ("Play / Pause", "Space"),
    ("Next track", "→"),
    ("Previous track", "←"),
    ("Volume up", "↑"),
    ("Volume down", "↓"),
    ("Mute / Unmute", "M"),
    ("Shuffle", "S"),
    ("Cycle repeat mode", "R"),
    ("Toggle queue panel", "Q"),
    ("Toggle now-playing panel", "N"),
    ("Toggle lyrics panel", "L"),
    ("Like / Unlike current track", "Shift + L"),
    ("Focus search", "Ctrl + K"),
    ("Open settings", "Ctrl + ,"),
    ("Full screen", "F11"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewId {
    Home,
    Settings,
    Profile,
    Statistics,
    Feedback,
    About,
    WebRadio,
    Podcasts,
    PodcastChannel(String),
    ServerPodcastChannel(String),
    ServerMusic(crate::online::server::catalogue::Route),
    PodcastEpisode { channel: String, episode: String },
    ReleaseRadar,
    Extensions,
    Library(LibraryTab),
    Liked,
    Recent,
    Playlist(crate::playlists::PlaylistId),
    Album(usize),
    Artist(String),
    Genre(String),
    Year(u32),
    Folder(PathBuf),
    Search,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryTab {
    Tracks,
    Albums,
    Artists,
    Genres,
    Years,
    Playlists,
    Folders,
    Inventory,
    Quality,
}

impl LibraryTab {
    fn label(self) -> &'static str {
        match self {
            Self::Tracks => "Tracks",
            Self::Albums => "Albums",
            Self::Artists => "Artists",
            Self::Genres => "Genres",
            Self::Years => "Years",
            Self::Playlists => "Playlists",
            Self::Folders => "Folders",
            Self::Inventory => "Needs attention",
            Self::Quality => "Quality",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Tracks => icons::EIGHTH_NOTE,
            Self::Albums => icons::DISC,
            Self::Artists => icons::MIC_VOCAL,
            Self::Genres => icons::TAGS,
            Self::Years => icons::CALENDAR_DAYS,
            Self::Playlists => icons::LIST_MUSIC,
            Self::Folders => icons::FOLDER,
            Self::Inventory => icons::TRIANGLE_EXCLAMATION_POINT,
            Self::Quality => icons::GAUGE,
        }
    }
}

impl ViewId {
    fn localized_label(&self, language: &'static crate::localization::Language) -> &'static str {
        let key = match self {
            Self::Home => "sidebar.nav.home",
            Self::WebRadio => "sidebar.nav.webRadio",
            Self::ReleaseRadar => "sidebar.nav.releaseRadar",
            Self::Extensions => "settings.organization.categories.plugins",
            Self::Podcasts
            | Self::PodcastChannel(_)
            | Self::ServerPodcastChannel(_)
            | Self::PodcastEpisode { .. } => "settings.podcasts.title",
            Self::Library(tab) => match tab {
                LibraryTab::Tracks => "sidebar.myMusic.tracks",
                LibraryTab::Albums => "sidebar.myMusic.albums",
                LibraryTab::Artists => "sidebar.myMusic.artists",
                LibraryTab::Genres => "sidebar.myMusic.genres",
                LibraryTab::Years => "sidebar.myMusic.years",
                LibraryTab::Playlists => "sidebar.sections.playlists",
                LibraryTab::Folders => "sidebar.myMusic.folders",
                LibraryTab::Inventory => "library.tabs.needs-attention",
                LibraryTab::Quality => "library.tabs.quality",
            },
            Self::Liked => "sidebar.playlists.liked",
            Self::Recent => "sidebar.playlists.recent",
            Self::Settings => "topbar.profile.settings",
            Self::Statistics => "topbar.profile.statistics",
            Self::Feedback => "topbar.profile.feedback",
            Self::About => "topbar.profile.about",
            _ => return self.label(),
        };
        language.text(key, self.label())
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Settings => "Settings",
            Self::Profile => "Local profile",
            Self::Statistics => "Statistics",
            Self::Feedback => "Feedback",
            Self::About => "About",
            Self::WebRadio => "Web Radio",
            Self::ServerMusic(_) => "Server library",
            Self::Podcasts
            | Self::PodcastChannel(_)
            | Self::ServerPodcastChannel(_)
            | Self::PodcastEpisode { .. } => "Podcasts",
            Self::ReleaseRadar => "Release Radar",
            Self::Extensions => "Extensions",
            Self::Library(tab) => tab.label(),
            Self::Liked => "Liked tracks",
            Self::Recent => "Recently played",
            Self::Playlist(_) => "Playlist",
            Self::Album(_) => "Album",
            Self::Artist(_) => "Artist",
            Self::Genre(_) => "Genre",
            Self::Year(_) => "Year",
            Self::Folder(_) => "Folder",
            Self::Search => "Search",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Queue,
    NowPlaying,
    Lyrics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Menu {
    Profile,
    Filters,
    WhatsNew,
    Sort,
    Device,
    More,
    Pipeline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sort {
    #[default]
    Title,
    Artist,
    Album,
    Length,
}

#[derive(Default)]
struct Player {
    radio: Option<crate::online::radio::Station>,
    podcast: Option<podcasts::Playback>,
    remote: Option<remote_music::Playback>,
    queue: Vec<usize>,
    order: Vec<usize>,
    cursor: usize,
    output: Option<Output>,
    position_ms: u64,
    duration_ms: u64,
    volume: u8,
    previous_volume: u8,
    volume_drag: Option<volume::Drag>,
    playing: bool,
    shuffled: bool,
    repeat: Repeat,
    panel: Option<Panel>,
    lyrics: Option<Document>,
    lyrics_format: Option<Format>,
    lyrics_source: Option<String>,
    lyrics_raw: Option<String>,
    lyrics_panel_scroll: lyrics_view::FollowScroll,
    lyrics_stage_scroll: lyrics_view::FollowScroll,
    lyrics_mini_scroll: lyrics_view::FollowScroll,
    reference: bool,
    reference_start: Option<std::time::Instant>,
    reference_offset: u64,
}

impl Player {
    fn set_lyrics(&mut self, lyrics: Option<LoadedLyrics>) {
        if let Some(lyrics) = lyrics {
            self.lyrics = Some(lyrics.document);
            self.lyrics_format = Some(lyrics.format);
            self.lyrics_source = Some(lyrics.source);
            self.lyrics_raw = Some(lyrics.raw);
        } else {
            self.lyrics = None;
            self.lyrics_format = None;
            self.lyrics_source = None;
            self.lyrics_raw = None;
        }
    }

    fn current(&self) -> Option<usize> {
        self.uses_local_library()
            .then(|| self.order.get(self.cursor).copied())
            .flatten()
    }

    fn uses_local_library(&self) -> bool {
        self.radio.is_none() && self.podcast.is_none() && self.remote.is_none()
    }

    /// Remap local track IDs after a scan, even when the local queue is dormant.
    fn remap_local_queue(&mut self, lookup: impl Fn(usize) -> Option<usize>) -> bool {
        if self
            .order
            .get(self.cursor)
            .copied()
            .and_then(&lookup)
            .is_none()
        {
            self.queue.clear();
            self.order.clear();
            self.cursor = 0;
            return false;
        }
        // Count surviving entries before the cursor so a repeated track stays
        // on the same occurrence.
        self.cursor = self.order[..self.cursor]
            .iter()
            .copied()
            .filter_map(&lookup)
            .count();
        self.order = self.order.iter().copied().filter_map(&lookup).collect();
        self.queue = self.queue.iter().copied().filter_map(&lookup).collect();
        true
    }

    fn next_cursor(&self, automatic: bool) -> Option<usize> {
        if self.radio.is_some() || self.podcast.is_some() || self.order.is_empty() {
            None
        } else if automatic && self.repeat == Repeat::One {
            Some(self.cursor)
        } else if self.cursor + 1 < self.order.len() {
            Some(self.cursor + 1)
        } else if self.repeat == Repeat::All {
            Some(0)
        } else {
            None
        }
    }

    fn clock(ms: u64) -> String {
        let seconds = ms / 1000;
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }

    fn progress(&self) -> f32 {
        if self.duration_ms == 0 {
            0.0
        } else {
            (self.position_ms as f32 / self.duration_ms as f32).clamp(0.0, 1.0)
        }
    }
}

struct Profile {
    name: SharedString,
    color: Rgb,
}

pub struct Shell {
    pub client_chrome: bool,
    pub main_window: Option<gpui::WindowHandle<Self>>,
    mini_window: Option<gpui::WindowHandle<mini::MiniPlayer>>,
    mini_opening: bool,
    immersive: Option<listening::Immersive>,
    artwork_style: listening::ArtworkStyle,
    listening_size: (u32, u32),
    preferences: settings::Preferences,
    playlist_ui: playlist_ui::PlaylistUi,
    network: network::Network,
    podcasts: podcasts::State,
    server_music: remote_music::State,
    history: Vec<ViewId>,
    index: usize,
    profile: Profile,
    profile_editor: profile_views::Editor,
    profiles: profile_switcher::Switcher,
    profile_transfer: profile_transfer::Transfer,
    theme: Theme,
    lyrics_hangul_font: Option<SharedString>,
    lyrics_controls: lyrics_controls::Controls,
    player: Player,
    player_controls: player_menus::Controls,
    pipeline: pipeline::Hover,
    library: Library,
    listening_history: views::history::History,
    settings: Settings,
    sidebar_open: bool,
    scanning: bool,
    notice: Option<String>,
    view_scroll: ScrollHandle,
    view_revision: usize,
    pub focus: FocusHandle,
    search_focus: FocusHandle,
    search: String,
    lossless_only: bool,
    compact: bool,
    sort: Sort,
    descending: bool,
    menu: Option<Menu>,
    suggestion: usize,
    mix_requested: bool,
    show_first_steps: bool,
    show_wrapped: bool,
}

impl Shell {
    fn language(&self) -> &'static crate::localization::Language {
        crate::localization::Language::from_code(self.settings.interface_language.as_deref())
    }

    pub fn new(settings: Settings, font: SharedString, cx: &mut Context<Self>) -> Self {
        let theme = Theme::new(theme::find_theme(&settings.theme), font)
            .with_accent(settings.accent_palette.as_deref());
        let volume = settings.volume.unwrap_or(70).min(100);
        Self {
            client_chrome: false,
            main_window: None,
            mini_window: None,
            mini_opening: false,
            immersive: None,
            artwork_style: Default::default(),
            listening_size: (1440, 900),
            preferences: settings::Preferences::new(cx),
            playlist_ui: playlist_ui::PlaylistUi::new(cx),
            network: network::Network::new(cx),
            podcasts: podcasts::State::new(&settings, cx),
            server_music: remote_music::State::new(cx),
            history: vec![ViewId::Home],
            index: 0,
            profile_editor: profile_views::Editor::new(cx),
            profiles: profile_switcher::Switcher::new(cx),
            profile_transfer: profile_transfer::Transfer::new(cx),
            profile: Profile {
                name: settings
                    .profile_name
                    .clone()
                    .unwrap_or_else(|| "Default".into())
                    .into(),
                color: crate::profiles::color(settings.profile_color_id.as_deref()).swatch,
            },
            player: Player {
                volume,
                previous_volume: 70,
                ..Default::default()
            },
            theme,
            lyrics_hangul_font: lyrics_view::hangul_font(cx),
            lyrics_controls: lyrics_controls::Controls::new(cx),
            player_controls: player_menus::Controls::new(&settings),
            pipeline: pipeline::Hover::default(),
            library: Library::default(),
            listening_history: views::history::History::load(&settings),
            settings,
            sidebar_open: true,
            scanning: false,
            notice: None,
            view_scroll: ScrollHandle::new(),
            view_revision: 0,
            focus: cx.focus_handle(),
            search_focus: cx.focus_handle(),
            search: String::new(),
            lossless_only: false,
            compact: false,
            sort: Sort::Title,
            descending: false,
            menu: None,
            suggestion: 0,
            mix_requested: false,
            show_first_steps: true,
            show_wrapped: true,
        }
    }

    fn view(&self) -> &ViewId {
        &self.history[self.index]
    }
    fn is_open(&self, view: &ViewId) -> bool {
        self.view() == view
    }
    fn can_go_back(&self) -> bool {
        self.index > 0
    }
    fn can_go_forward(&self) -> bool {
        self.index + 1 < self.history.len()
    }

    fn view_changed(&mut self, cx: &mut Context<Self>) {
        self.podcast_view_changed(cx);
        self.server_music_view_changed(cx);
        self.view_scroll = ScrollHandle::new();
        self.view_revision += 1;
        self.menu = None;
        self.playlist_ui.clear();
        self.refresh_playlist_accent(cx);
        cx.notify();
    }

    fn go(&mut self, view: ViewId, cx: &mut Context<Self>) {
        if self.is_open(&view) {
            return;
        }
        self.history.truncate(self.index + 1);
        self.history.push(view);
        self.index = self.history.len() - 1;
        self.view_changed(cx);
        if self.is_open(&ViewId::ReleaseRadar) {
            self.fetch_radar_covers(cx);
        } else if self.is_open(&ViewId::Extensions) {
            self.load_installed_extensions();
            self.fetch_extensions(cx);
        }
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if self.can_go_back() {
            self.index -= 1;
            self.view_changed(cx);
        }
    }

    fn forward(&mut self, cx: &mut Context<Self>) {
        if self.can_go_forward() {
            self.index += 1;
            self.view_changed(cx);
        }
    }

    fn save(&mut self) {
        if let Err(error) = self.settings.save() {
            self.notice = Some(format!("Could not save settings: {error}"));
        }
    }

    fn set_theme(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.theme = Theme::new(theme::find_theme(id), self.theme.font.clone())
            .with_accent(self.settings.accent_palette.as_deref());
        self.settings.theme = id.to_owned();
        self.menu = None;
        self.save();
        cx.notify();
    }

    fn set_accent_palette(&mut self, palette: Option<&str>, cx: &mut Context<Self>) {
        self.settings.accent_palette = palette.map(str::to_owned);
        self.theme = Theme::new(self.theme.preset, self.theme.font.clone()).with_accent(palette);
        self.save();
        cx.notify();
    }

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        if menu != Menu::Pipeline {
            self.pipeline.dismiss();
        }
        self.menu = (self.menu != Some(menu)).then_some(menu);
        cx.notify();
    }

    fn toggle_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.podcasts.close_transcript();
        let previous = self.player.panel;
        self.player.panel = if previous == Some(panel) {
            None
        } else {
            Some(panel)
        };
        self.menu = None;
        self.fetch_playing_chapters(false, cx);
        cx.notify();
    }

    fn close_panel(&mut self, cx: &mut Context<Self>) {
        self.player.panel = None;
        self.podcasts.close_transcript();
        cx.notify();
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        let selection = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add a folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = selection.await;
            let _ = this.update(cx, |shell, cx| match result {
                Ok(Ok(Some(paths))) => {
                    for path in paths {
                        if !shell.settings.folders.contains(&path) {
                            shell.settings.folders.push(path);
                        }
                    }
                    shell.save();
                    shell.load_library(None, cx);
                }
                Ok(Err(err)) => {
                    shell.notice = Some(err.to_string());
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    pub fn load_library(&mut self, reference: Option<String>, cx: &mut Context<Self>) {
        if self.scanning || self.settings.folders.is_empty() {
            return;
        }
        let folders = self.settings.folders.clone();
        self.scanning = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let library = cx
                .background_executor()
                .spawn(async move { Library::scan(&folders) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                let current_survives = shell
                    .player
                    .remap_local_queue(|id| library.track_at(&shell.library.tracks.get(id)?.path));
                if !current_survives && shell.player.uses_local_library() {
                    shell.pipeline.dismiss();
                    shell.menu = shell.menu.filter(|menu| *menu != Menu::Pipeline);
                    shell.player = Player {
                        repeat: shell.player.repeat,
                        volume: shell.player.volume,
                        previous_volume: shell.player.previous_volume,
                        panel: shell.player.panel,
                        ..Default::default()
                    };
                }
                shell.library = library;
                let dates = shell.settings.archive_playlist_metadata.added.len();
                shell.refresh_smart_playlists();
                if shell.settings.archive_playlist_metadata.added.len() != dates {
                    shell.save();
                }
                shell.scanning = false;
                shell.suggestion = shell
                    .suggestion
                    .min(shell.library.tracks.len().saturating_sub(1));
                shell
                    .history
                    .retain(|entry| !matches!(entry, ViewId::Album(_)));
                shell.index = shell.index.min(shell.history.len() - 1);
                shell
                    .network
                    .rebuild_matches(&shell.settings.radar_releases, &shell.library);
                shell.view_changed(cx);
                if let Some(state) = reference {
                    shell.reference_state(&state, cx);
                    if state == "home-scroll" {
                        shell.view_scroll.set_offset(gpui::point(px(0.), px(-700.)));
                    }
                    println!("reference-ready {state}");
                }
                if shell.settings.transient && shell.library.rejected > 0 {
                    eprintln!(
                        "Skipped {} unreadable or unsupported tracks",
                        shell.library.rejected
                    );
                }
            });
        })
        .detach();
    }

    fn reference_state(&mut self, state: &str, cx: &mut Context<Self>) {
        let (view, panel) = crate::reference_view(state);
        self.settings.offline = matches!(
            view,
            ViewId::WebRadio | ViewId::ReleaseRadar | ViewId::Extensions
        );
        self.history = if view == ViewId::Home {
            vec![view]
        } else {
            vec![ViewId::Home, view]
        };
        self.index = self.history.len() - 1;
        self.player.reference = true;
        self.player.volume = 0;
        self.player.panel = panel;
        let queue: Vec<_> = self
            .library
            .albums
            .iter()
            .flat_map(|album| album.tracks.iter().copied())
            .take(40)
            .collect();
        if state == "playlist" {
            let paths = queue
                .iter()
                .take(8)
                .map(|&id| self.library.tracks[id].path.clone())
                .collect();
            if let Ok(id) = self.settings.create_playlist(
                crate::playlists::REFERENCE_TITLE.into(),
                crate::playlists::REFERENCE_DESCRIPTION.into(),
                paths,
            ) {
                self.history[self.index] = ViewId::Playlist(id);
                self.refresh_playlist_accent(cx);
            }
        }
        if let Some(&first) = queue.first() {
            self.play_queue(queue.clone(), first, cx);
            let position = match state {
                "idle-home" | "idle-albums" => 4,
                "albums-queue" | "playlist" => 5,
                "home-scroll" => 11,
                "home-lyrics" | "light-albums" => 13,
                "albums" => 15,
                "light-tracks" => 21,
                "tracks" => 23,
                "artists" => 27,
                "genres" => 31,
                "years" => 34,
                "folders" => 38,
                "liked" => 40,
                "album" => 44,
                "immersive" => 25,
                "immersive-queue" => 27,
                "settings" => 17,
                "mini-player" => 33,
                _ => 9,
            } * 1000;
            self.start_track(self.player.cursor, position, false);
            // Use the same transport state as the reference, but freeze its clock for comparison.
            self.player.playing = !state.starts_with("idle-");
        }
        if state.starts_with("immersive") {
            self.immersive = Some(listening::Immersive {
                tab: if state == "immersive-queue" {
                    listening::ListeningTab::Queue
                } else {
                    listening::ListeningTab::Lyrics
                },
                panel: true,
                fullscreen_at_open: false,
                spectrum: {
                    let source = cx.weak_entity();
                    cx.new(|_| spectrum::Spectrum::new(source))
                },
            });
            self.update_listening_art(cx);
        }
        if state == "mini-player" {
            self.open_mini(cx);
        }
        if let Some(id) = self
            .library
            .tracks
            .iter()
            .position(|track| track.title == "First 37")
        {
            self.suggestion = id;
        }
    }

    fn track(&self) -> Option<&Track> {
        self.player
            .current()
            .and_then(|id| self.library.tracks.get(id))
    }

    fn playing_cover(&self) -> Option<&std::path::Path> {
        self.track()
            .and_then(|track| track.cover.as_deref())
            .or_else(|| self.server_song().and_then(|song| self.server_cover(song)))
            .or_else(|| {
                self.player
                    .podcast
                    .as_ref()
                    .and_then(|episode| episode.cover.as_deref())
            })
    }

    fn playing_title(&self) -> String {
        self.player
            .radio
            .as_ref()
            .map(|s| s.title.clone())
            .or_else(|| self.player.podcast.as_ref().map(|item| item.title.clone()))
            .or_else(|| self.track().map(|t| t.title.clone()))
            .or_else(|| self.server_song().map(|song| song.title.clone()))
            .unwrap_or_else(|| "Nothing playing".into())
    }

    fn playing_artist(&self) -> String {
        if self.player.radio.is_some() {
            "Web Radio".into()
        } else if let Some(item) = &self.player.podcast {
            item.show.clone()
        } else if let Some(song) = self.server_song() {
            song.artist.clone().unwrap_or_default()
        } else {
            self.track().map(Track::artist_display).unwrap_or_default()
        }
    }

    fn play_queue(&mut self, queue: Vec<usize>, id: usize, cx: &mut Context<Self>) {
        if !queue.contains(&id) {
            return;
        }
        let order = if self.player.shuffled {
            shuffle_queue(&queue, id)
        } else {
            queue.clone()
        };
        let cursor = order.iter().position(|&track| track == id).unwrap_or(0);
        self.listening_history.begin_play();
        self.player.queue = queue;
        self.player.order = order;
        self.start_track(cursor, 0, true);
        cx.notify();
    }

    fn start_track(&mut self, cursor: usize, position: u64, playing: bool) {
        if self.player.order.get(cursor).is_none() {
            return;
        }
        self.stop_server_music();
        self.remember_podcast(false);
        if position == 0 || self.player.current() != self.player.order.get(cursor).copied() {
            self.plugin_track_changed();
        }
        let Some(track) = self
            .player
            .order
            .get(cursor)
            .and_then(|&id| self.library.tracks.get(id))
        else {
            return;
        };
        let different = self.player.current() != self.player.order.get(cursor).copied();
        let changed = different || position == 0;
        if different {
            self.listening_history.begin_play();
            self.player_controls.reset_loop();
        }
        if matches!(self.player_controls.sleep, player_menus::Sleep::TrackEnd(id) if Some(id) != self.player.order.get(cursor).copied())
        {
            self.player_controls.sleep = player_menus::Sleep::Off;
        }
        self.player.output = None;
        self.player.radio = None;
        self.player.podcast = None;
        self.player.cursor = cursor;
        self.player.position_ms = position;
        self.player.duration_ms = track.duration;
        self.player.playing = playing;
        self.notice = None;
        if changed {
            self.lyrics_controls.track_changed();
            self.player.set_lyrics(self.settings.lyrics(track));
        }
        if self.player.reference {
            self.player.reference_offset = position;
            self.player.reference_start = playing.then(std::time::Instant::now);
        } else {
            match Output::start(
                track.path.clone(),
                track.duration,
                position,
                self.player.volume,
                !playing,
                self.output_options(false),
            ) {
                Ok(output) => self.player.output = Some(output),
                Err(error) => {
                    self.notice = Some(error.to_string());
                    self.player.playing = false;
                }
            }
        }
        if playing && changed {
            let path = track.path.clone();
            self.settings.recent.retain(|file| file != &path);
            self.settings.recent.insert(0, path);
            self.settings.recent.truncate(100);
            self.save();
        }
    }

    fn play_station(&mut self, station: crate::online::radio::Station, cx: &mut Context<Self>) {
        if self.settings.offline {
            return;
        }
        self.stop_server_music();
        self.player.output = None;
        self.player.reference_start = None;
        self.player.position_ms = 0;
        self.player.duration_ms = 0;
        self.player.set_lyrics(None);
        self.pipeline.dismiss();
        self.menu = self.menu.filter(|menu| *menu != Menu::Pipeline);
        self.remember_podcast(false);
        self.player.podcast = None;
        self.player.radio = Some(station.clone());
        self.player.playing = false;
        self.notice = None;
        self.player_controls.reset_loop();
        if matches!(self.player_controls.sleep, player_menus::Sleep::TrackEnd(_)) {
            self.player_controls.sleep = player_menus::Sleep::Off;
        }
        match Output::start_radio(station, self.player.volume, self.output_options(true)) {
            Ok(output) => {
                self.player.output = Some(output);
                self.player.playing = true;
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
        cx.notify();
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.player.remote.is_some() {
            self.toggle_server_song(cx);
            return;
        }
        if let Some(episode) = self.player.podcast.clone() {
            if let Some(output) = &self.player.output {
                self.player.playing = !self.player.playing;
                output.pause(!self.player.playing);
                self.remember_podcast(false);
                cx.notify();
            } else {
                let position =
                    if episode.duration > 0 && self.player.position_ms >= episode.duration {
                        0
                    } else {
                        self.player.position_ms
                    };
                self.start_podcast(episode, position, true, cx);
            }
            return;
        }
        if let Some(station) = self.player.radio.clone() {
            if self.player.playing {
                self.player.playing = false;
                self.player.output = None;
                cx.notify();
            } else {
                self.play_station(station, cx);
            }
            return;
        }

        if self.track().is_none() {
            let queue: Vec<_> = self
                .library
                .albums
                .iter()
                .flat_map(|a| a.tracks.iter().copied())
                .collect();
            if let Some(&id) = queue.first() {
                self.play_queue(queue.clone(), id, cx);
            }
            return;
        }
        if self.player.position_ms >= self.player.duration_ms && self.player.duration_ms > 0 {
            self.listening_history.begin_play();
            self.start_track(self.player.cursor, 0, true);
        } else if self.player.reference {
            self.player.playing = !self.player.playing;
            self.player.reference_offset = self.player.position_ms;
            self.player.reference_start = self.player.playing.then(std::time::Instant::now);
        } else if let Some(output) = &self.player.output {
            self.player.playing = !self.player.playing;
            output.pause(!self.player.playing);
        } else {
            self.start_track(self.player.cursor, self.player.position_ms, true);
        }
        cx.notify();
    }

    fn seek(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let position =
            (self.player.duration_ms as f64 * f64::from(fraction.clamp(0.0, 1.0))) as u64;
        if self.player.remote.is_some() {
            self.restart_server_song(position, self.player.playing);
            self.remember_server_song(false);
            cx.notify();
        } else if let Some(episode) = self.player.podcast.clone() {
            self.start_podcast(episode, position, self.player.playing, cx);
            self.remember_podcast(false);
        } else if self.track().is_some() {
            self.start_track(self.player.cursor, position, self.player.playing);
            cx.notify();
        }
    }

    fn skip(&mut self, backwards: bool, automatic: bool, cx: &mut Context<Self>) {
        if self.player.remote.is_some() {
            self.skip_server_song(backwards, automatic, cx);
            return;
        }
        let player = &self.player;
        if let Some(episode) = player.podcast.clone() {
            if !automatic {
                let mut position = if backwards {
                    player.position_ms.saturating_sub(15_000)
                } else {
                    player.position_ms.saturating_add(30_000)
                };
                if player.duration_ms > 0 {
                    position = position.min(player.duration_ms);
                }
                self.start_podcast(episode, position, self.player.playing, cx);
                self.remember_podcast(false);
            }
            return;
        }
        if player.radio.is_some() || player.order.is_empty() {
            return;
        }
        let cursor = if backwards {
            if player.position_ms > 3000 {
                Some(player.cursor)
            } else {
                player.cursor.checked_sub(1)
            }
        } else {
            player.next_cursor(automatic)
        };
        if let Some(cursor) = cursor {
            if automatic || cursor != self.player.cursor {
                self.listening_history.begin_play();
            }
            self.start_track(cursor, 0, true);
        } else if automatic {
            self.player.output = None;
            self.player.playing = false;
            self.player.reference_start = None;
        }
        cx.notify();
    }

    pub fn tick_interval(&self) -> std::time::Duration {
        let lyric_view_visible = self.player.panel == Some(Panel::Lyrics)
            || self
                .immersive
                .as_ref()
                .is_some_and(|view| view.tab == listening::ListeningTab::Lyrics)
            || self.mini_window.is_some();
        let word_timing = matches!(
            self.player.lyrics_format,
            Some(waveflow_core::lyrics::Format::Ttml | waveflow_core::lyrics::Format::EnhancedLrc)
        );
        std::time::Duration::from_millis(
            if self.player.playing && lyric_view_visible && word_timing {
                33
            } else {
                100
            },
        )
    }

    pub fn tick(&mut self, cx: &mut Context<Self>) {
        self.podcast_download_tick(cx);
        self.podcast_server_tick(cx);
        self.server_music_sync_tick(cx);
        if !self.lyrics_controls.block_provider_lookup() {
            self.maybe_plugin_lyrics(cx);
        }
        if self.immersive.is_some() || self.mini_window.is_some() {
            self.update_listening_art(cx);
        }
        if matches!(self.player_controls.sleep, player_menus::Sleep::Deadline(at) if std::time::Instant::now() >= at)
        {
            self.player_controls.sleep = player_menus::Sleep::Off;
            if self.player.playing {
                self.toggle_play(cx);
            }
            cx.notify();
        }
        let (position, ended) = if let Some(output) = &self.player.output {
            if let Some(error) = output.error() {
                self.player.playing = false;
                self.player.output = None;
                self.notice = Some(error);
                cx.notify();
                return;
            }
            (output.position(), output.ended())
        } else if let Some(start) = self.player.reference_start {
            let elapsed = self.player.reference_offset + start.elapsed().as_millis() as u64;
            (elapsed, elapsed >= self.player.duration_ms)
        } else {
            return;
        };
        let position = if (self.player.podcast.is_some() || self.player.remote.is_some())
            && self.player.duration_ms == 0
        {
            position
        } else {
            position.min(self.player.duration_ms)
        };
        let elapsed = position.saturating_sub(self.player.position_ms);
        if self.player.remote.is_some() {
            self.credit_server_history(elapsed, cx);
        } else {
            self.credit_history(elapsed, ended);
        }
        if self.player.position_ms != position {
            let checkpoint = self.player.position_ms / 10_000 != position / 10_000;
            self.player.position_ms = position;
            if checkpoint && !ended {
                self.remember_podcast(false);
                self.remember_server_song(false);
            }
            cx.notify();
        }
        if self.player.playing {
            if let (Some((track, a)), Some(b)) =
                (self.player_controls.loop_a, self.player_controls.loop_b)
            {
                if self.player.current() == Some(track) && position >= b {
                    self.start_track(self.player.cursor, a, true);
                    cx.notify();
                    return;
                }
            }
        }
        if ended {
            if self.player.podcast.is_some() {
                self.player.output = None;
                self.player.playing = false;
                self.remember_podcast(true);
                self.advance_server_podcast(cx);
                if self.player.duration_ms == 0 {
                    self.player.position_ms = 0;
                }
                cx.notify();
            } else if self.player.radio.is_some() {
                self.player.playing = false;
                self.player.output = None;
                self.notice = Some("The station stopped broadcasting.".into());
                cx.notify();
            } else if matches!(self.player_controls.sleep, player_menus::Sleep::TrackEnd(track) if self.player.current() == Some(track))
            {
                self.player_controls.sleep = player_menus::Sleep::Off;
                self.player.output = None;
                self.player.reference_start = None;
                self.player.playing = false;
                self.player.position_ms = self.player.duration_ms;
                cx.notify();
            } else {
                self.skip(false, true, cx);
            }
        }
    }

    fn apply_volume(&mut self, volume: u8, cx: &mut Context<Self>) {
        let volume = volume.min(100);
        if self.player.volume == volume {
            return;
        }
        self.player.volume = volume;
        if let Some(output) = &self.player.output {
            output.volume(volume);
        }
        cx.notify();
    }

    fn persist_volume(&mut self) {
        if self.settings.volume != Some(self.player.volume) {
            self.settings.volume = Some(self.player.volume);
            self.save();
        }
    }

    fn set_volume(&mut self, volume: u8, cx: &mut Context<Self>) {
        self.apply_volume(volume, cx);
        self.persist_volume();
    }

    fn mute(&mut self, cx: &mut Context<Self>) {
        let volume = self.player.volume;
        let target = if volume == 0 {
            self.player.previous_volume.max(1)
        } else {
            self.player.previous_volume = volume;
            0
        };
        self.set_volume(target, cx);
    }

    fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        if self.player.radio.is_some() {
            return;
        }
        self.player.shuffled = !self.player.shuffled;
        self.shuffle_server_songs();
        if let Some(id) = self.player.current() {
            self.player.order = if self.player.shuffled {
                shuffle_queue(&self.player.queue, id)
            } else {
                self.player.queue.clone()
            };
            self.player.cursor = self.player.order.iter().position(|&i| id == i).unwrap_or(0);
        }
        cx.notify();
    }

    fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        if self.player.radio.is_some() {
            return;
        }
        self.player.repeat = match self.player.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
        cx.notify();
    }

    fn liked(&self, id: usize) -> bool {
        self.library
            .tracks
            .get(id)
            .is_some_and(|track| self.settings.liked.contains(&track.path))
    }

    fn toggle_like(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(track) = self.library.tracks.get(id) {
            if self.settings.liked.contains(&track.path) {
                self.settings.liked.retain(|p| p != &track.path);
            } else {
                self.settings.liked.push(track.path.clone());
            }
            self.refresh_smart_playlists();
            self.save();
            cx.notify();
        }
    }

    fn ordered(&self, mut ids: Vec<usize>) -> Vec<usize> {
        ids.sort_by(|a, b| {
            let (a, b) = (&self.library.tracks[*a], &self.library.tracks[*b]);
            match self.sort {
                Sort::Title => a.title.cmp(&b.title),
                Sort::Artist => a.artist.cmp(&b.artist),
                Sort::Album => a.album.cmp(&b.album),
                Sort::Length => a.duration.cmp(&b.duration),
            }
        });
        if self.descending {
            ids.reverse();
        }
        if self.lossless_only {
            ids.retain(|&id| self.library.tracks[id].lossless());
        }
        ids
    }

    fn select_sort(&mut self, sort: Sort, cx: &mut Context<Self>) {
        if self.sort == sort {
            self.descending = !self.descending;
        } else {
            self.sort = sort;
            self.descending = false;
        }
        self.menu = None;
        cx.notify();
    }

    fn search_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" | "enter" => {
                self.focus.focus(window, cx);
                if key.key == "escape" {
                    self.menu = None;
                }
                cx.notify();
                return;
            }
            "a" if key.modifiers.platform || key.modifiers.control => self.search.clear(),
            "v" if key.modifiers.platform || key.modifiers.control => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.search.push_str(&text);
                }
            }
            "backspace" => {
                if let Some((index, _)) = self.search.grapheme_indices(true).next_back() {
                    self.search.truncate(index);
                }
            }
            _ if !key.modifiers.platform && !key.modifiers.control => {
                let Some(text) = &key.key_char else {
                    return;
                };
                if text.chars().any(char::is_control) {
                    return;
                }
                self.search.push_str(text);
            }
            _ => return,
        }
        self.go(ViewId::Search, cx);
        cx.stop_propagation();
        cx.notify();
    }
}

fn shuffle_queue(queue: &[usize], current: usize) -> Vec<usize> {
    use std::hash::{BuildHasher, RandomState};
    let random = RandomState::new();
    let mut rest: Vec<_> = queue.iter().copied().filter(|&id| id != current).collect();
    rest.sort_by_cached_key(|id| random.hash_one(id));
    rest.insert(0, current);
    rest
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.immersive.is_some() {
            let viewport = window.viewport_size();
            self.listening_size = (
                (f32::from(viewport.width).round() as u32).max(1),
                (f32::from(viewport.height).round() as u32).max(1),
            );
            return div()
                .size_full()
                .track_focus(&self.focus)
                .font_family(self.theme.font.clone())
                .on_key_down(
                    cx.listener(|shell, event: &gpui::KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "escape" => shell.close_immersive(window, cx),
                            "v" if !event.keystroke.modifiers.modified() => {
                                shell.toggle_immersive_spectrum(cx)
                            }
                            "f11" => window.toggle_fullscreen(),
                            "space" => shell.toggle_play(cx),
                            "left" => shell.skip(true, false, cx),
                            "right" => shell.skip(false, false, cx),
                            _ => {}
                        }
                    }),
                )
                .child(listening::render(self, window, cx))
                .into_any_element();
        }
        let theme = self.theme.clone();
        let studio = theme.studio;
        let viewport = window.viewport_size();
        let transcript_open = self.podcasts.transcript_open();
        let panel_width = if self.player.panel.is_some() || transcript_open {
            320.
        } else {
            0.
        };
        let main_width = f32::from(viewport.width)
            - if self.sidebar_open {
                sidebar::WIDTH
            } else {
                0.
            }
            - panel_width;
        let draw_chrome = self.client_chrome
            && !window.is_fullscreen()
            && matches!(
                window.window_decorations(),
                gpui::Decorations::Client { .. }
            );
        let chrome_height = if draw_chrome { chrome::HEIGHT } else { 0. };
        let main_height = f32::from(viewport.height)
            - chrome_height
            - if self.track().is_some() { 177. } else { 153. };
        div()
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .track_focus(&self.focus)
            .font_family(theme.font.clone())
            .typeset(16., 24., gpui::FontWeight::NORMAL)
            .bg(theme.ambient)
            .text_color(theme.zinc_mode(6, 3))
            .on_key_down(cx.listener(|shell, event: &gpui::KeyDownEvent, win, cx| {
                if shell.profiles.is_open()
                    || shell.profile_transfer.is_open()
                    || shell.search_focus.is_focused(win)
                    || shell.preferences.focus.is_focused(win)
                    || shell.network.focus.is_focused(win)
                    || shell.podcasts.focus.is_focused(win)
                    || shell.server_music.focus.is_focused(win)
                    || shell.server_music_overlay_open()
                    || shell.profile_editor.focus.is_focused(win)
                    || shell.playlist_ui.is_open()
                    || shell.lyrics_controls.is_open()
                {
                    return;
                }
                let key = &event.keystroke;
                match key.key.as_str() {
                    "escape" => {
                        let closed_menu = shell.menu.take().is_some();
                        let closed_preview = shell.pipeline.dismiss();
                        if closed_menu || closed_preview {
                            cx.notify();
                        } else {
                            shell.close_panel(cx);
                        }
                    }
                    "space" => shell.toggle_play(cx),
                    "," if key.modifiers.control || key.modifiers.platform => {
                        shell.go(ViewId::Settings, cx)
                    }
                    "f" | "k" if key.modifiers.control || key.modifiers.platform => {
                        if matches!(shell.view(), ViewId::ServerMusic(_))
                            && shell.server_client().is_some()
                        {
                            use crate::online::server::catalogue::Route;
                            if !matches!(
                                shell.view(),
                                ViewId::ServerMusic(Route::Browse(_) | Route::Search(_))
                            ) {
                                shell.go(remote_music::initial(), cx);
                            }
                            shell.server_music.focus.focus(win, cx);
                        } else {
                            shell.search_focus.focus(win, cx);
                        }
                        cx.notify();
                    }
                    "right" if !key.modifiers.modified() => shell.skip(false, false, cx),
                    "left" if !key.modifiers.modified() => shell.skip(true, false, cx),
                    "up" if !key.modifiers.modified() => {
                        shell.set_volume(shell.player.volume.saturating_add(5), cx)
                    }
                    "down" if !key.modifiers.modified() => {
                        shell.set_volume(shell.player.volume.saturating_sub(5), cx)
                    }
                    "m" if !key.modifiers.modified() => shell.mute(cx),
                    "s" if !key.modifiers.modified() => shell.toggle_shuffle(cx),
                    "r" if !key.modifiers.modified() => shell.cycle_repeat(cx),
                    "q" if !key.modifiers.modified() => shell.toggle_panel(Panel::Queue, cx),
                    "n" if !key.modifiers.modified() => shell.toggle_panel(Panel::NowPlaying, cx),
                    "l" if key.modifiers.shift
                        && !key.modifiers.control
                        && !key.modifiers.alt
                        && !key.modifiers.platform =>
                    {
                        if shell.server_song().is_some() {
                            shell.toggle_current_server_favorite(win, cx);
                        } else if let Some(id) = shell.player.current() {
                            shell.toggle_like(id, cx);
                        }
                    }
                    "l" if !key.modifiers.modified() => shell.toggle_panel(Panel::Lyrics, cx),
                    "f11" => win.toggle_fullscreen(),
                    _ => {}
                }
            }))
            .children(draw_chrome.then(|| chrome::render(window, &theme, cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .when(self.language().is_rtl(), |el| el.flex_row_reverse())
                    .children(self.sidebar_open.then(|| sidebar::render(self, &theme, cx)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .relative()
                            .bg(if theme.mode() == theme::ThemeMode::Dark {
                                theme.zinc(9).opacity(0.5)
                            } else {
                                studio.canvas
                            })
                            .child(topbar::render(self, &theme, cx, window))
                            .child(
                                div()
                                    .id(("page", self.view_revision))
                                    .track_scroll(&self.view_scroll)
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .p(px(32.))
                                    .relative()
                                    .child(views::page(self, &theme, main_width, main_height, cx)),
                            )
                            .children((self.player.panel.is_none() && !transcript_open).then(
                                || {
                                    super::ui::icon_button(
                                        "right-handle",
                                        if self.language().is_rtl() {
                                            icons::CHEVRON_RIGHT
                                        } else {
                                            icons::CHEVRON_LEFT
                                        },
                                        24.,
                                        13.,
                                        &theme,
                                    )
                                    .absolute()
                                    .when(self.language().is_rtl(), |el| el.left_0())
                                    .when(!self.language().is_rtl(), |el| el.right_0())
                                    .top(gpui::relative(0.5))
                                    .mt(px(-24.))
                                    .h(px(48.))
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(studio.line)
                                    .bg(theme.zinc_mode(0, 9).opacity(0.95))
                                    .on_click(cx.listener(
                                        |shell, _, _, cx| shell.toggle_panel(Panel::NowPlaying, cx),
                                    ))
                                },
                            ))
                            .children(topbar::menu(self, &theme, cx))
                            .children(self.notice.as_ref().map(|notice| {
                                div()
                                    .absolute()
                                    .bottom(px(12.))
                                    .left(px(24.))
                                    .right(px(24.))
                                    .py(px(6.))
                                    .px(px(12.))
                                    .rounded_md()
                                    .bg(studio.surface)
                                    .border_1()
                                    .border_color(studio.line_strong)
                                    .typeset(12., 16., gpui::FontWeight::MEDIUM)
                                    .child(notice.clone())
                            })),
                    )
                    .children(if transcript_open {
                        podcasts::render_transcript(self, &theme, cx)
                    } else {
                        self.player
                            .panel
                            .map(|panel| panels::render(self, panel, &theme, cx).into_any_element())
                    }),
            )
            .child(player_bar::render(
                self,
                &theme,
                window.viewport_size().height,
                cx,
            ))
            .children(playlist_ui::render_overlay(self, &theme, window, cx))
            .children(remote_music::overlay(self, &theme, window, cx))
            .children(lyrics_controls::render(self, &theme, window, cx))
            .children(profile_switcher::render(self, &theme, cx))
            .children(profile_transfer::render(self, &theme, cx))
            .children(podcasts::render_server_confirmation(self, &theme, cx))
            .into_any_element()
    }
}

pub(crate) const WHITE: gpui::Rgba = gpui::Rgba {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffle_keeps_the_current_track_without_losing_queue_entries() {
        let queue = [0, 1, 2, 3, 4, 5];
        let mut result = shuffle_queue(&queue, 3);
        assert_eq!(result.first(), Some(&3));
        result.sort_unstable();
        assert_eq!(result, queue);
    }

    #[test]
    fn upcoming_track_follows_play_order_and_repeat_mode() {
        let mut player = Player {
            order: vec![7, 5, 9],
            cursor: 1,
            ..Player::default()
        };
        assert_eq!(player.next_cursor(true), Some(2));
        player.repeat = Repeat::One;
        assert_eq!(player.next_cursor(true), Some(1));
        assert_eq!(player.next_cursor(false), Some(2));
        player.cursor = 2;
        player.repeat = Repeat::Off;
        assert_eq!(player.next_cursor(true), None);
        player.repeat = Repeat::All;
        assert_eq!(player.next_cursor(true), Some(0));
    }

    #[test]
    fn a_rescan_keeps_the_queue_on_the_same_occurrence() {
        let mut player = Player {
            queue: vec![10, 20, 30, 10],
            order: vec![30, 10, 20, 10],
            cursor: 3,
            ..Player::default()
        };
        assert!(player.remap_local_queue(|id| match id {
            10 => Some(2),
            30 => Some(1),
            _ => None,
        }));
        assert_eq!(player.queue, [2, 1, 2]);
        assert_eq!(player.order, [1, 2, 2]);
        assert_eq!(player.cursor, 2);
        assert!(!player.remap_local_queue(|id| (id == 1).then_some(0)));
        assert!(player.queue.is_empty());
        assert!(player.order.is_empty());
        assert_eq!(player.cursor, 0);
    }

    #[test]
    fn transport_formats_time_and_bounds_progress() {
        let mut player = Player::default();
        assert_eq!(player.progress(), 0.0);
        player.duration_ms = 120_000;
        player.position_ms = 66_800;
        assert_eq!(Player::clock(player.position_ms), "1:06");
        assert!((player.progress() - 0.5567).abs() < 0.001);
        player.position_ms = 120_500;
        assert_eq!(player.progress(), 1.0);
    }
}
