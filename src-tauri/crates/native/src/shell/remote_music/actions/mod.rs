use std::time::{Duration, Instant};

use gpui::{Context, FocusHandle, Pixels, Point, Window};

use super::{Records, Route, Shell, Tab, ViewId};
use crate::online::server::{
    catalogue::Playlist,
    music_actions::{Change, Kind, Personal},
    music_store::Outbox,
};

mod view;
pub(in crate::shell) use view::sync_status;
pub(super) use view::{entity_actions, track_actions};
pub(in crate::shell) use view::{overlay, player_favorite};

pub(super) struct State {
    focus: FocusHandle,
    pub(super) overlay: Option<Overlay>,
    personal: Option<Personal>,
    confirmed: Option<Personal>,
    read: u64,
    queue: Option<Outbox>,
    attempted_load: bool,
    sending: bool,
    retry_at: Option<Instant>,
    failures: u32,
    sync_error: Option<String>,
}

impl State {
    pub(super) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            focus: cx.focus_handle(),
            overlay: None,
            personal: None,
            confirmed: None,
            read: 0,
            queue: None,
            attempted_load: false,
            sending: false,
            retry_at: None,
            failures: 0,
            sync_error: None,
        }
    }

    pub(super) fn clear(&mut self) {
        self.overlay = None;
        self.personal = None;
        self.confirmed = None;
        self.read = self.read.wrapping_add(1);
        self.queue = None;
        self.attempted_load = false;
        self.sending = false;
        self.retry_at = None;
        self.failures = 0;
        self.sync_error = None;
    }

    fn available(&self) -> bool {
        self.queue.is_some()
    }

    pub(super) fn queue(&self) -> Option<&Outbox> {
        self.queue.as_ref()
    }

    fn project_personal(&mut self) {
        self.personal = self.confirmed.clone();
        if let (Some(personal), Some(queue)) = (&mut self.personal, &self.queue) {
            let skip = usize::from(queue.rejected.is_some());
            for entry in queue.entries().iter().skip(skip) {
                personal.update(entry.change.clone());
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Entry {
    pub playlist: String,
    pub index: usize,
    pub total: usize,
}

pub(super) enum Overlay {
    Item {
        at: Point<Pixels>,
        kind: Kind,
        id: String,
        entry: Option<Entry>,
    },
    Pick {
        track: String,
        lists: Option<Vec<Playlist>>,
        error: Option<String>,
    },
    Form(Draft),
    Delete(Playlist),
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Name,
    Comment,
}

pub(super) struct Draft {
    id: Option<String>,
    track: Option<String>,
    name: String,
    comment: String,
    public: bool,
    field: Field,
    selected: bool,
}

impl Draft {
    fn text_mut(&mut self) -> &mut String {
        match self.field {
            Field::Name => &mut self.name,
            Field::Comment => &mut self.comment,
        }
    }

    fn change(&self) -> Option<Change> {
        let name = self.name.trim().to_owned();
        if name.is_empty() {
            return None;
        }
        Some(match &self.id {
            Some(id) => Change::Edit {
                id: id.clone(),
                name,
                comment: self.comment.trim().to_owned(),
                public: self.public,
            },
            None => Change::Create(name, self.track.iter().cloned().collect()),
        })
    }
}

impl Shell {
    pub(super) fn refresh_music_personal(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.server_client().cloned() else {
            return;
        };
        let state = &mut self.server_music.actions;
        if state.sending {
            return;
        }
        state.read = state.read.wrapping_add(1);
        let read = state.read;
        let cached = self.settings.offline;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.read_music_personal(cached) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                let state = &mut shell.server_music.actions;
                if state.read == read {
                    if let Ok(personal) = result {
                        state.confirmed = Some(personal);
                        state.project_personal();
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(in crate::shell) fn toggle_current_server_favorite(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(song) = self.server_song() {
            self.toggle_music_favorite(Kind::Track, song.id.clone(), window, cx);
        }
    }

    fn toggle_music_favorite(
        &mut self,
        kind: Kind,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(personal) = &self.server_music.actions.personal else {
            self.refresh_music_personal(cx);
            return;
        };
        let starred = !personal.favorite(kind, &id);
        self.change_music(Change::Favorite(kind, id, starred), window, cx);
    }

    pub(super) fn open_music_action(
        &mut self,
        overlay: Overlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.server_music.actions.available() {
            self.notice = None;
            self.server_music.actions.overlay = Some(overlay);
            self.server_music.actions.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn close_music_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.server_music.actions.overlay = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn edit_server_playlist(
        &mut self,
        playlist: Option<&Playlist>,
        track: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = Draft {
            id: playlist.map(|list| list.id.clone()),
            track,
            name: playlist.map_or_else(String::new, |list| list.name.clone()),
            comment: playlist
                .and_then(|list| list.comment.clone())
                .unwrap_or_default(),
            public: playlist.is_some_and(|list| list.public),
            field: Field::Name,
            selected: playlist.is_some(),
        };
        self.open_music_action(Overlay::Form(draft), window, cx);
    }

    fn load_music_playlist_picker(
        &mut self,
        track: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.server_client().cloned() else {
            return;
        };
        self.open_music_action(
            Overlay::Pick {
                track: track.clone(),
                lists: None,
                error: None,
            },
            window,
            cx,
        );
        let generation = self.server_music.artwork_generation;
        let cached = self.settings.offline;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.read_owned_playlists(cached) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.server_music.artwork_generation == generation {
                    if let Some(Overlay::Pick {
                        track: selected,
                        lists,
                        error,
                    }) = &mut shell.server_music.actions.overlay
                    {
                        if *selected == track {
                            match result {
                                Ok(items) => *lists = Some(items),
                                Err(message) => *error = Some(message.to_string()),
                            }
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn change_music(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        if !self.server_music.actions.available() {
            return;
        }
        self.notice = None;
        match self.enqueue_music_change(change, cx) {
            Ok(()) => {
                if self.server_music.actions.overlay.is_some() {
                    self.close_music_action(window, cx);
                }
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
        cx.notify();
    }

    pub(super) fn enqueue_music_change(
        &mut self,
        change: Change,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let client = self
            .server_client()
            .ok_or_else(|| anyhow::anyhow!("Sign in to the WaveFlow server."))?;
        let queue = client.queue_music_change(change)?;
        let state = &mut self.server_music.actions;
        state.queue = Some(queue);
        state.attempted_load = true;
        state.project_personal();
        self.server_music_sync_tick(cx);
        cx.notify();
        Ok(())
    }

    pub(in crate::shell) fn server_music_sync_tick(&mut self, cx: &mut Context<Self>) {
        let state = &self.server_music.actions;
        if state.sending || state.retry_at.is_some_and(|time| time > Instant::now()) {
            return;
        }
        if state.attempted_load
            && (self.settings.offline
                || state
                    .queue
                    .as_ref()
                    .is_none_or(|queue| queue.rejected.is_some() || queue.entries().is_empty()))
        {
            return;
        }
        let Some(client) = self.server_client().cloned() else {
            return;
        };
        let state = &mut self.server_music.actions;
        if !state.attempted_load {
            state.attempted_load = true;
            match client.music_outbox() {
                Ok(queue) => {
                    state.queue = Some(queue);
                    state.project_personal();
                }
                Err(error) => state.sync_error = Some(error.to_string()),
            }
            cx.notify();
        }
        if self.settings.offline
            || state
                .queue
                .as_ref()
                .is_none_or(|queue| queue.rejected.is_some() || queue.entries().is_empty())
        {
            return;
        }
        let generation = self.server_music.artwork_generation;
        state.sending = true;
        state.read = state.read.wrapping_add(1);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.deliver_music_change() })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.server_music.artwork_generation != generation {
                    return;
                }
                let state = &mut shell.server_music.actions;
                state.sending = false;
                match result {
                    Ok(delivery) => {
                        // A user action may have arrived after the worker received
                        // its receipt. Read the durable tail again before updating UI.
                        state.queue = Some(delivery.outbox);
                        if let Some(client) = shell.server_client() {
                            let queue = client.music_outbox().ok();
                            if let Some(queue) = queue {
                                shell.server_music.actions.queue = Some(queue);
                            }
                        }
                        let state = &mut shell.server_music.actions;
                        state.retry_at = None;
                        state.failures = 0;
                        state.sync_error = None;
                        if let Some((change, playlist)) = delivery.applied {
                            shell.music_change_saved(change, playlist, cx);
                        }
                        shell.server_music.actions.project_personal();
                    }
                    Err(error) => {
                        state.failures = state.failures.saturating_add(1);
                        state.retry_at = Some(
                            Instant::now()
                                + Duration::from_secs((1u64 << state.failures.min(6)).min(60)),
                        );
                        state.sync_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn retry_music_changes(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.server_music.actions;
        state.retry_at = None;
        state.failures = 0;
        if state.queue.is_none() {
            state.attempted_load = false;
        }
        self.server_music_sync_tick(cx);
    }

    fn discard_rejected_music(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.server_client() else {
            return;
        };
        match client.discard_rejected_music() {
            Ok(queue) => {
                self.server_music.actions.queue = Some(queue);
                self.server_music.actions.project_personal();
                self.retry_music_changes(cx);
                if let ViewId::ServerMusic(route) = self.view().clone() {
                    self.load_server_music(route, false, cx);
                }
            }
            Err(error) => self.server_music.actions.sync_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn music_change_saved(
        &mut self,
        change: Change,
        playlist: Option<Playlist>,
        cx: &mut Context<Self>,
    ) {
        match change {
            Change::Listen { song, played_at } => {
                self.confirm_server_listen(*song, played_at, cx);
                return;
            }
            Change::Favorite(..) | Change::Rating(..) => {
                if let Some(personal) = &mut self.server_music.actions.confirmed {
                    personal.update(change);
                }
            }
            Change::Delete(id) => {
                self.notice = Some("Playlist deleted on the server.".into());
                if *self.view() == ViewId::ServerMusic(Route::Playlist(id)) {
                    self.go(ViewId::ServerMusic(Route::Browse(Tab::Playlists)), cx);
                }
            }
            _ => {
                let Some(playlist) = playlist else {
                    return;
                };
                let route = Route::Playlist(playlist.id.clone());
                if *self.view() == ViewId::ServerMusic(route.clone()) {
                    self.server_music.request = self.server_music.request.wrapping_add(1);
                    self.server_music.loading = false;
                    self.server_music.error = None;
                    self.server_music.loaded = Some((route, Records::Playlist(playlist)));
                    self.fetch_server_music_art(cx);
                } else if *self.view() == ViewId::ServerMusic(Route::Browse(Tab::Playlists)) {
                    if matches!(change, Change::Create(..)) {
                        self.go(ViewId::ServerMusic(route), cx);
                    } else {
                        self.load_server_music(Route::Browse(Tab::Playlists), false, cx);
                    }
                }
                if matches!(change, Change::Add(..) | Change::Create(_, _)) {
                    self.notice = Some("Playlist saved on the server.".into());
                }
            }
        }
        if self
            .server_music
            .actions
            .queue
            .as_ref()
            .is_some_and(|queue| queue.entries().is_empty())
        {
            self.refresh_music_personal(cx);
        }
    }
}
