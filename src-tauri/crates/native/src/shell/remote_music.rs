use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{Context, FocusHandle};

use super::{shuffle_queue, Repeat, Shell, ViewId};
use crate::{
    audio::Output,
    online::{
        podcasts::StreamRequest,
        server::{
            catalogue::{Library, Records, Route, Song, Tab, PAGE_SIZE},
            BookmarkWriter, Client,
        },
    },
};

mod actions;
mod history;
mod play_queue;
pub(in crate::shell) use history::Row as HistoryRow;
pub(super) use play_queue::controls as queue_controls;
mod view;
pub(super) use actions::{overlay, player_favorite, sync_status as history_sync_status};
pub(super) use view::{now_playing, page, player_artist, queue_panel};

pub(super) struct State {
    pub(super) focus: FocusHandle,
    query: String,
    filters_open: bool,
    library: Option<String>,
    libraries: Option<Vec<Library>>,
    bookmarks: Option<HashMap<String, u64>>,
    writer: Option<BookmarkWriter>,
    artwork: HashMap<String, PathBuf>,
    art_tints: HashMap<String, gpui::Rgba>,
    artwork_generation: u64,
    loaded: Option<(Route, Records)>,
    loading: bool,
    from_cache: bool,
    has_more: bool,
    error: Option<String>,
    request: u64,
    actions: actions::State,
    queue_transfer: play_queue::Transfer,
    pub(super) history: history::State,
}

impl State {
    pub(super) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            focus: cx.focus_handle(),
            query: String::new(),
            filters_open: false,
            library: None,
            libraries: None,
            bookmarks: None,
            writer: None,
            artwork: HashMap::new(),
            art_tints: HashMap::new(),
            artwork_generation: 0,
            loaded: None,
            loading: false,
            from_cache: false,
            has_more: false,
            error: None,
            request: 0,
            actions: actions::State::new(cx),
            queue_transfer: play_queue::Transfer::default(),
            history: history::State::default(),
        }
    }

    fn clear(&mut self) {
        self.request = self.request.wrapping_add(1);
        self.artwork_generation = self.artwork_generation.wrapping_add(1);
        self.loading = false;
        self.from_cache = false;
        self.has_more = false;
        self.loaded = None;
        self.error = None;
        self.library = None;
        self.libraries = None;
        self.bookmarks = None;
        self.writer = None;
        self.artwork.clear();
        self.art_tints.clear();
        self.filters_open = false;
        self.actions.clear();
        self.queue_transfer = play_queue::Transfer::default();
        self.history.clear();
    }

    fn cover(&self, hash: Option<&str>) -> Option<&Path> {
        self.artwork.get(hash?).map(PathBuf::as_path)
    }
}

pub(super) struct Playback {
    client: Client,
    songs: Arc<Vec<Song>>,
    order: Vec<usize>,
    cursor: usize,
    last_bookmark_ms: Option<u64>,
    listen: history::ListenProgress,
}

impl Playback {
    pub(super) fn song(&self) -> &Song {
        &self.songs[self.order[self.cursor]]
    }

    pub(super) fn remaining(&self) -> usize {
        self.order.len().saturating_sub(self.cursor)
    }
}

impl Shell {
    pub(super) fn reset_server_music(&mut self, cx: &mut Context<Self>) {
        self.stop_server_music();
        self.server_music.clear();
        self.server_music_view_changed(cx);
        cx.notify();
    }

    pub(super) fn server_music_network_changed(&mut self, cx: &mut Context<Self>) {
        if self.settings.offline {
            self.stop_server_music();
        }
        self.server_music.bookmarks = None;
        self.server_music.libraries = None;
        self.retry_music_changes(cx);
        self.server_music_view_changed(cx);
    }

    pub(super) fn server_music_view_changed(&mut self, cx: &mut Context<Self>) {
        self.server_music.filters_open = false;
        self.server_music.actions.overlay = None;
        if let ViewId::ServerMusic(route) = self.view().clone() {
            self.load_server_music(route, false, cx);
        } else {
            self.server_music.request = self.server_music.request.wrapping_add(1);
            self.server_music.loading = false;
            if *self.view() == ViewId::Recent {
                self.refresh_server_history(cx);
            }
        }
    }

    fn load_server_music(&mut self, route: Route, more: bool, cx: &mut Context<Self>) {
        let Some(client) = self.server_client().cloned() else {
            return;
        };
        let offline = self.settings.offline;
        let state = &mut self.server_music;
        let offset = if more {
            if state.loading || !state.has_more {
                return;
            }
            state.loaded.as_ref().map_or(0, |(_, data)| data.len())
        } else {
            state.loaded = None;
            state.has_more = false;
            state.from_cache = false;
            0
        };
        state.loading = true;
        state.error = None;
        state.request = state.request.wrapping_add(1);
        let request = state.request;
        let library = state.library.clone();
        let libraries = state.libraries.is_none();
        let bookmarks = !offline && state.bookmarks.is_none();
        let fetched_route = route.clone();
        cx.spawn(async move |this, cx| {
            let task = cx.background_executor().spawn(async move {
                client.read_music_catalogue(&fetched_route, library.as_deref(), offset, offline)
            });
            // Each read is independent. A bookmark or library-selector failure
            // must not make an otherwise available album unplayable.
            let result = task.await;
            let _ = this.update(cx, |shell, cx| {
                let state = &mut shell.server_music;
                if state.request != request {
                    return;
                }
                state.loading = false;
                match result {
                    Ok((records, cached)) => {
                        state.from_cache |= cached;
                        state.has_more = records.pageable() && records.len() == PAGE_SIZE;
                        if more {
                            if let Some((_, existing)) = &mut state.loaded {
                                existing.append(records);
                            }
                        } else {
                            state.loaded = Some((route, records));
                        }
                    }
                    Err(error) => {
                        if more {
                            state.has_more = false;
                        }
                        state.error = Some(error.to_string());
                    }
                }
                shell.fetch_server_music_art(cx);
                cx.notify();
            });
        })
        .detach();
        if libraries || bookmarks {
            self.load_server_music_context(libraries, bookmarks, cx);
        }
        if !more {
            self.refresh_music_personal(cx);
            self.server_music_sync_tick(cx);
        }
        cx.notify();
    }

    pub(super) fn server_music_overlay_open(&self) -> bool {
        self.server_music.actions.overlay.is_some()
    }

    fn load_server_music_context(
        &mut self,
        libraries: bool,
        bookmarks: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.server_client().cloned() else {
            return;
        };
        let generation = self.server_music.artwork_generation;
        if libraries {
            let offline = self.settings.offline;
            let client = client.clone();
            self.server_music.libraries = Some(Vec::new());
            cx.spawn(async move |this, cx| {
                let libraries = cx
                    .background_executor()
                    .spawn(async move { client.read_music_libraries(offline) })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    if shell.server_music.artwork_generation == generation {
                        shell.server_music.libraries = libraries.ok();
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        if bookmarks {
            self.server_music.bookmarks = Some(HashMap::new());
            cx.spawn(async move |this, cx| {
                let bookmarks = cx
                    .background_executor()
                    .spawn(async move { client.bookmarks() })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    if shell.server_music.artwork_generation != generation {
                        return;
                    }
                    if let Ok(bookmarks) = bookmarks {
                        let known = shell.server_music.bookmarks.get_or_insert_default();
                        for bookmark in bookmarks {
                            known
                                .entry(bookmark.song.id)
                                .or_insert(bookmark.position_ms);
                        }
                        cx.notify();
                    } else if shell.player.remote.is_none() {
                        shell.server_music.bookmarks = None;
                    }
                });
            })
            .detach();
        }
    }

    fn fetch_server_music_art(&mut self, cx: &mut Context<Self>) {
        let Some((_, records)) = &self.server_music.loaded else {
            return;
        };
        let mut hashes = BTreeSet::new();
        records.collect_covers(&mut hashes);
        self.fetch_server_covers(hashes, cx);
    }

    fn fetch_server_covers(&mut self, mut hashes: BTreeSet<String>, cx: &mut Context<Self>) {
        let Some(client) = self.server_client().cloned() else {
            return;
        };
        let state = &self.server_music;
        hashes.retain(|hash| !state.artwork.contains_key(hash));
        if hashes.is_empty() {
            return;
        }
        let hashes = hashes.into_iter().take(65).collect::<Vec<_>>();
        let generation = state.artwork_generation;
        cx.spawn(async move |this, cx| {
            let art = cx
                .background_executor()
                .spawn(async move {
                    let paths = client.covers(hashes);
                    let tints = paths
                        .iter()
                        .filter_map(|(hash, path)| {
                            super::playlist_ui::vibrant(std::slice::from_ref(path))
                                .map(|color| (hash.clone(), color))
                        })
                        .collect::<Vec<_>>();
                    (paths, tints)
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.server_music.artwork_generation == generation {
                    shell.server_music.artwork.extend(art.0);
                    shell.server_music.art_tints.extend(art.1);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::shell) fn play_server_songs(
        &mut self,
        songs: Arc<Vec<Song>>,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self
            .server_client()
            .cloned()
            .filter(|_| !self.settings.offline)
        else {
            return;
        };
        if index >= songs.len() {
            return;
        }
        let natural: Vec<_> = (0..songs.len()).collect();
        let order = if self.player.shuffled {
            shuffle_queue(&natural, index)
        } else {
            natural
        };
        let cursor = order.iter().position(|&entry| entry == index).unwrap_or(0);
        self.install_server_playback(client, songs, order, cursor);
        self.play_server_cursor(cursor, true, cx);
    }

    fn install_server_playback(
        &mut self,
        client: Client,
        songs: Arc<Vec<Song>>,
        order: Vec<usize>,
        cursor: usize,
    ) {
        self.remember_podcast(false);
        self.remember_server_song(false);
        self.player.podcast = None;
        self.player.radio = None;
        self.player.reference_start = None;
        self.player.reference = false;
        self.player_controls.reset_loop();
        if matches!(
            self.player_controls.sleep,
            super::player_menus::Sleep::TrackEnd(_)
        ) {
            self.player_controls.sleep = super::player_menus::Sleep::Off;
        }
        self.player.remote = Some(Playback {
            client,
            songs,
            order,
            cursor,
            last_bookmark_ms: None,
            listen: history::ListenProgress::default(),
        });
    }

    fn play_server_cursor(&mut self, cursor: usize, resume: bool, cx: &mut Context<Self>) {
        let Some(playback) = &mut self.player.remote else {
            return;
        };
        let Some(&index) = playback.order.get(cursor) else {
            return;
        };
        let song = &playback.songs[index];
        let saved = resume
            .then(|| self.server_music.bookmarks.as_ref()?.get(&song.id).copied())
            .flatten()
            .unwrap_or(0);
        self.start_server_cursor_at(cursor, saved, cx);
    }

    fn start_server_cursor_at(&mut self, cursor: usize, offset: u64, cx: &mut Context<Self>) {
        let Some(playback) = &mut self.player.remote else {
            return;
        };
        let duration = playback.songs[playback.order[cursor]].duration();
        let offset = if duration > 0 && offset >= duration {
            0
        } else {
            offset
        };
        playback.cursor = cursor;
        playback.listen = history::ListenProgress::default();
        playback.last_bookmark_ms = Some(offset);
        self.lyrics_controls.track_changed();
        self.player.set_lyrics(None);
        self.plugin_track_changed();
        self.pipeline.dismiss();
        self.restart_server_song(offset, true);
        cx.notify();
    }

    pub(super) fn restart_server_song(&mut self, offset: u64, playing: bool) {
        self.queue_action_changed();
        let Some(playback) = &self.player.remote else {
            return;
        };
        let song = playback.song();
        let duration = song.duration();
        let offset = if duration > 0 {
            offset.min(duration)
        } else {
            offset
        };
        let request = StreamRequest::music(playback.client.clone(), song.id.clone());
        let options = self.output_options(false);
        self.player.output = None;
        self.player.duration_ms = duration;
        self.player.position_ms = offset;
        self.player.playing = playing && !self.settings.offline;
        self.notice = None;
        if self.settings.offline {
            self.notice = Some("Server music needs an online connection.".into());
            return;
        }
        match Output::start_seekable_stream(
            request,
            duration,
            offset,
            self.player.volume,
            !playing,
            options,
        ) {
            Ok(output) => self.player.output = Some(output),
            Err(error) => {
                self.player.playing = false;
                self.notice = Some(error.to_string());
            }
        }
    }

    pub(super) fn toggle_server_song(&mut self, cx: &mut Context<Self>) {
        self.queue_action_changed();
        if let Some(output) = &self.player.output {
            self.player.playing = !self.player.playing;
            output.pause(!self.player.playing);
            if !self.player.playing {
                self.remember_server_song(false);
            }
        } else {
            let position = if self.player.duration_ms > 0
                && self.player.position_ms >= self.player.duration_ms
            {
                0
            } else {
                self.player.position_ms
            };
            if position == 0 && self.player.position_ms > 0 {
                if let Some(playback) = &mut self.player.remote {
                    playback.listen = history::ListenProgress::default();
                }
            }
            self.restart_server_song(position, true);
        }
        cx.notify();
    }

    pub(super) fn skip_server_song(
        &mut self,
        backwards: bool,
        automatic: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(playback) = &self.player.remote else {
            return;
        };
        let cursor = playback.cursor;
        let target = if backwards && self.player.position_ms > 3_000 {
            self.restart_server_song(0, true);
            self.remember_server_song(false);
            cx.notify();
            return;
        } else if backwards {
            cursor.checked_sub(1)
        } else if automatic && self.player.repeat == Repeat::One {
            Some(cursor)
        } else if cursor + 1 < playback.order.len() {
            Some(cursor + 1)
        } else if self.player.repeat == Repeat::All {
            Some(0)
        } else {
            None
        };
        if automatic || target.is_some() {
            self.remember_server_song(automatic);
        }
        if let Some(cursor) = target {
            self.play_server_cursor(cursor, false, cx);
        } else if automatic {
            self.player.output = None;
            self.player.playing = false;
            cx.notify();
        }
    }

    pub(super) fn shuffle_server_songs(&mut self) {
        if let Some(playback) = &mut self.player.remote {
            let current = playback.order[playback.cursor];
            let natural: Vec<_> = (0..playback.songs.len()).collect();
            playback.order = if self.player.shuffled {
                shuffle_queue(&natural, current)
            } else {
                natural
            };
            playback.cursor = playback
                .order
                .iter()
                .position(|&entry| entry == current)
                .unwrap_or(0);
        }
    }

    fn jump_server_song(&mut self, cursor: usize, cx: &mut Context<Self>) {
        self.remember_server_song(false);
        self.play_server_cursor(cursor, true, cx);
    }

    pub(super) fn remember_server_song(&mut self, ended: bool) {
        let Some(playback) = &mut self.player.remote else {
            return;
        };
        let position = if ended { 0 } else { self.player.position_ms };
        if self.settings.offline || Some(position) == playback.last_bookmark_ms {
            return;
        }
        let id = playback.song().id.clone();
        playback.last_bookmark_ms = Some(position);
        self.server_music
            .bookmarks
            .get_or_insert_default()
            .insert(id.clone(), position);
        let writer = self
            .server_music
            .writer
            .get_or_insert_with(|| BookmarkWriter::new(playback.client.clone()));
        writer.send(id, (position > 0).then_some(position), None);
    }

    pub(super) fn stop_server_music(&mut self) {
        self.queue_action_changed();
        if self.player.remote.is_some() {
            self.remember_server_song(false);
            self.player.remote = None;
            self.player.output = None;
            self.player.playing = false;
            self.player.position_ms = 0;
            self.player.duration_ms = 0;
        }
    }

    fn queue_action_changed(&mut self) {
        let transfer = &mut self.server_music.queue_transfer;
        transfer.revision = transfer.revision.wrapping_add(1);
    }

    pub(super) fn server_song(&self) -> Option<&Song> {
        self.player.remote.as_ref().map(Playback::song)
    }

    pub(super) fn server_cover(&self, song: &Song) -> Option<&Path> {
        self.server_music
            .cover(song.artwork_hash.as_deref())
            .or_else(|| {
                let (_, Records::Album(album)) = self.server_music.loaded.as_ref()? else {
                    return None;
                };
                (song.album_id.as_deref() == Some(album.id.as_str()))
                    .then(|| self.server_music.cover(album.artwork_hash.as_deref()))
                    .flatten()
            })
    }
}

trait Covers {
    fn collect_covers(&self, hashes: &mut BTreeSet<String>);
}

impl Covers for Records {
    fn collect_covers(&self, hashes: &mut BTreeSet<String>) {
        let mut add =
            |values: Vec<&Option<String>>| hashes.extend(values.into_iter().flatten().cloned());
        match self {
            Self::Albums(items) => add(items.iter().map(|item| &item.artwork_hash).collect()),
            Self::Artists(items) => add(items.iter().map(|item| &item.artwork_hash).collect()),
            Self::Tracks(items) => add(items.iter().map(|item| &item.artwork_hash).collect()),
            Self::Playlists(_) => (),
            Self::Search(result) => add(result
                .albums
                .iter()
                .map(|item| &item.artwork_hash)
                .chain(result.artists.iter().map(|item| &item.artwork_hash))
                .chain(result.songs.iter().map(|item| &item.artwork_hash))
                .collect()),
            Self::Album(album) => add(std::iter::once(&album.artwork_hash)
                .chain(album.songs.iter().map(|item| &item.artwork_hash))
                .collect()),
            Self::Artist(artist) => add(std::iter::once(&artist.artwork_hash)
                .chain(artist.albums.iter().map(|item| &item.artwork_hash))
                .collect()),
            Self::Playlist(list) => add(list.songs.iter().map(|item| &item.artwork_hash).collect()),
        }
    }
}

pub(super) fn initial() -> ViewId {
    ViewId::ServerMusic(Route::Browse(Tab::Albums))
}
