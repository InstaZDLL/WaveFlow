use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

use crate::{
    library::Settings,
    online::server::{BookmarkWriter, Client, Login, ServerChannel, ServerEpisode, ServerOverview},
};
use anyhow::{Context as _, Result};
use gpui::{Context, FocusHandle};

use super::{EpisodeAudio, Playback, Shell, ViewId};

mod view;
pub(in crate::shell) use view::{channel_page, confirmation, connection, section};

enum Job {
    Overview,
    Channel(String),
    Subscribe(String),
    Refresh,
    Download(String),
    Delete(String),
    Unsubscribe(String),
    Forget(String),
}

impl Job {
    fn management(&self) -> bool {
        matches!(
            self,
            Self::Subscribe(_)
                | Self::Refresh
                | Self::Download(_)
                | Self::Delete(_)
                | Self::Unsubscribe(_)
        )
    }
}

#[derive(Clone)]
enum Confirm {
    Channel(String),
    Episode(String),
}

pub(super) struct State {
    client: Option<Client>,
    focus: FocusHandle,
    server_draft: String,
    feed: Option<String>,
    login: Option<Arc<AtomicBool>>,
    generation: u64,
    busy: bool,
    overview: Option<ServerOverview>,
    channel: Option<ServerChannel>,
    channel_error: Option<String>,
    notice: Option<String>,
    confirm: Option<Confirm>,
    artwork: HashMap<String, PathBuf>,
    covers_pending: bool,
    expanded_descriptions: HashSet<String>,
    poll: Option<(Instant, Instant)>,
    queue: Vec<ServerEpisode>,
    writer: Option<BookmarkWriter>,
    last_position: Option<(String, Option<u64>)>,
}

impl State {
    pub(super) fn new(settings: &Settings, cx: &mut Context<Shell>) -> Self {
        let (client, notice) = match Client::load(settings) {
            Ok(client) => (client, None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            server_draft: client
                .as_ref()
                .map_or_else(String::new, |client| client.base().to_owned()),
            client,
            focus: cx.focus_handle(),
            login: None,
            generation: 0,
            busy: false,
            overview: None,
            channel: None,
            channel_error: None,
            notice,
            feed: None,
            confirm: None,
            artwork: HashMap::new(),
            covers_pending: false,
            expanded_descriptions: HashSet::new(),
            poll: None,
            queue: Vec::new(),
            writer: None,
            last_position: None,
        }
    }

    pub(super) fn channel_count(&self) -> usize {
        self.overview
            .as_ref()
            .map_or(0, |overview| overview.channels.len())
    }

    fn manager(&self) -> bool {
        self.overview
            .as_ref()
            .is_some_and(|view| view.enabled && view.can_manage)
    }

    fn clear(&mut self) {
        if let Some(login) = self.login.take() {
            login.store(true, Relaxed);
        }
        self.generation = self.generation.wrapping_add(1);
        self.busy = false;
        self.overview = None;
        self.channel = None;
        self.channel_error = None;
        self.confirm = None;
        self.feed = None;
        self.artwork.clear();
        self.covers_pending = false;
        self.expanded_descriptions.clear();
        self.poll = None;
        self.queue.clear();
        self.last_position = None;
    }

    fn cover(&self, hash: Option<&str>) -> Option<&std::path::Path> {
        self.artwork.get(hash?).map(PathBuf::as_path)
    }

    fn enqueue(
        &mut self,
        episode: String,
        position: Option<u64>,
        reply: Option<mpsc::Sender<Result<()>>>,
    ) {
        if let Some(client) = self.client.clone() {
            let writer = self
                .writer
                .get_or_insert_with(|| BookmarkWriter::new(client));
            writer.send(episode, position, reply);
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(login) = &self.login {
            login.store(true, Relaxed);
        }
    }
}

impl Shell {
    pub(in crate::shell) fn server_client(&self) -> Option<&Client> {
        self.podcasts.server.client.as_ref()
    }

    fn sign_in_podcast_server(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.podcasts.server;
        if self.settings.transient
            || self.settings.offline
            || state.login.is_some()
            || state.client.is_some()
        {
            return;
        }
        let login = match Login::prepare(&state.server_draft) {
            Ok(login) => login,
            Err(error) => {
                state.notice = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        state.login = Some(cancelled.clone());
        state.notice = None;
        cx.open_url(&login.open_url());
        cx.spawn(async move |this, cx| {
            let token = cancelled.clone();
            let result = cx
                .background_executor()
                .spawn(async move { login.complete(&token) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if cancelled.load(Relaxed) {
                    return;
                }
                shell.podcasts.server.login = None;
                match result.and_then(|grant| grant.save(&shell.settings)) {
                    Ok(client) => {
                        shell.podcasts.server.clear();
                        shell.podcasts.server.client = Some(client);
                        shell.reset_server_music(cx);
                        shell.podcast_server_view_changed(cx);
                    }
                    Err(error) => shell.podcasts.server.notice = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn sign_out_podcast_server(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.podcasts.server;
        if let Some(client) = &state.client {
            if let Err(error) = client.sign_out() {
                state.notice = Some(error.to_string());
                cx.notify();
                return;
            }
        }
        state.clear();
        state.client = None;
        state.writer = None;
        state.notice = None;
        self.stop_server_episode();
        self.reset_server_music(cx);
        cx.notify();
    }

    pub(super) fn podcast_server_network_changed(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.podcasts.server;
        if let Some(client) = &state.client {
            client.set_online(!self.settings.offline);
        }
        state.clear();
        if self.settings.offline {
            self.stop_server_episode();
        }
        self.podcast_server_view_changed(cx);
        self.server_music_network_changed(cx);
    }

    fn stop_server_episode(&mut self) {
        if self.player.podcast.as_ref().is_some_and(|item| item.server) {
            self.player.output = None;
            self.player.podcast = None;
            self.player.playing = false;
            self.player.duration_ms = 0;
            self.player.position_ms = 0;
        }
    }

    pub(super) fn podcast_server_view_changed(&mut self, cx: &mut Context<Self>) {
        self.podcasts.server.confirm = None;
        self.podcasts.server.expanded_descriptions.clear();
        if self.settings.offline || self.podcasts.server.client.is_none() {
            return;
        }
        match self.view().clone() {
            ViewId::Podcasts => self.run_podcast_server_job(Job::Overview, cx),
            ViewId::ServerPodcastChannel(id) => {
                self.podcasts.server.channel_error = None;
                self.run_podcast_server_job(Job::Channel(id), cx);
            }
            _ => (),
        }
    }

    fn run_podcast_server_job(&mut self, job: Job, cx: &mut Context<Self>) {
        let current = match self.view() {
            ViewId::ServerPodcastChannel(id) => Some(id.clone()),
            _ => None,
        };
        let state = &mut self.podcasts.server;
        let Some(client) = state.client.clone() else {
            return;
        };
        if self.settings.offline || state.busy || (job.management() && !state.manager()) {
            return;
        }
        let generation = state.generation;
        state.busy = true;
        let mut bookmark = None;
        if let Job::Forget(id) = &job {
            let (sender, receiver) = mpsc::channel();
            state.enqueue(id.clone(), None, Some(sender));
            bookmark = Some(receiver);
        }
        let read_overview = matches!(
            job,
            Job::Overview | Job::Subscribe(_) | Job::Refresh | Job::Unsubscribe(_)
        ) || state.overview.is_none();
        let mutation = !matches!(job, Job::Channel(_) | Job::Overview);
        let reading = match &job {
            Job::Channel(id) => Some(id.clone()),
            Job::Unsubscribe(_) => None,
            _ => current.clone(),
        };
        let watch = matches!(job, Job::Download(_) | Job::Refresh);
        if mutation {
            state.notice = None;
        }
        cx.spawn(async move |this, cx| {
            let target = reading.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut opened = None;
                    let mut removed = false;
                    match job {
                        Job::Overview | Job::Channel(_) => (),
                        Job::Subscribe(feed) => opened = Some(client.subscribe(&feed)?.id),
                        Job::Refresh => client.refresh()?,
                        Job::Download(id) => client.download(&id)?,
                        Job::Delete(id) => client.delete(&id)?,
                        Job::Unsubscribe(id) => {
                            client.unsubscribe(&id)?;
                            removed = true;
                        }
                        Job::Forget(_) => bookmark
                            .context("Bookmark writer is unavailable.")?
                            .recv_timeout(Duration::from_secs(27))
                            .context("The server did not respond.")??,
                    }
                    let overview = read_overview.then(|| client.overview());
                    let channel = target.as_deref().map(|id| client.channel(id));
                    Ok::<_, anyhow::Error>((overview, channel, opened, removed))
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                let selected = match shell.view() {
                    ViewId::ServerPodcastChannel(id) => Some(id.clone()),
                    _ => None,
                };
                let on_list = matches!(shell.view(), ViewId::Podcasts);
                let state = &mut shell.podcasts.server;
                if state.generation != generation {
                    return;
                }
                state.busy = false;
                match result {
                    Ok((overview, channel, opened, removed)) => {
                        if let Some(overview) = overview {
                            state.overview = overview.ok().filter(|overview| overview.enabled);
                            if state.overview.is_none() {
                                state.poll = None;
                            }
                        }
                        if selected == reading {
                            if let Some(channel) = channel {
                                match channel {
                                    Ok(channel) => {
                                        state.channel = Some(channel);
                                        state.channel_error = None;
                                    }
                                    Err(error) => state.channel_error = Some(error.to_string()),
                                }
                            }
                        }
                        if watch && selected == current {
                            let now = Instant::now();
                            state.poll =
                                Some((now + Duration::from_secs(2), now + Duration::from_secs(45)));
                            if on_list {
                                state.notice =
                                    Some("The server is checking its podcast feeds.".into());
                            }
                        }
                        if let Some(id) = opened {
                            state.feed = None;
                            if on_list {
                                shell.go(ViewId::ServerPodcastChannel(id), cx);
                            }
                        } else if removed && selected == current {
                            shell.go(ViewId::Podcasts, cx);
                        }
                    }
                    Err(error) => state.notice = Some(error.to_string()),
                }
                if selected != current && selected != reading {
                    shell.podcast_server_view_changed(cx);
                }
                shell.fetch_server_podcast_art(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(in crate::shell) fn podcast_server_tick(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.podcasts.server;
        let Some((next, end)) = state.poll else {
            return;
        };
        let now = Instant::now();
        if now < next || state.busy {
            return;
        }
        state.poll = None;
        if now < end {
            let job = match self.view() {
                ViewId::ServerPodcastChannel(id) => Job::Channel(id.clone()),
                ViewId::Podcasts => Job::Overview,
                _ => return,
            };
            self.podcasts.server.poll = Some((now + Duration::from_secs(3), end));
            self.run_podcast_server_job(job, cx);
        }
    }

    fn fetch_server_podcast_art(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.podcasts.server;
        let Some(client) = state.client.clone() else {
            return;
        };
        if self.settings.offline || state.covers_pending {
            return;
        }
        let hashes = state
            .channel
            .iter()
            .flat_map(|channel| {
                channel.artwork_hash.iter().chain(
                    channel
                        .episodes
                        .iter()
                        .flatten()
                        .take(24)
                        .filter_map(|episode| episode.artwork_hash.as_ref()),
                )
            })
            .chain(state.overview.iter().flat_map(|overview| {
                overview
                    .channels
                    .iter()
                    .take(24)
                    .filter_map(|channel| channel.artwork_hash.as_ref())
            }))
            .filter(|hash| !state.artwork.contains_key(*hash))
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        if hashes.is_empty() {
            return;
        }
        let generation = state.generation;
        state.covers_pending = true;
        cx.spawn(async move |this, cx| {
            let artwork = cx
                .background_executor()
                .spawn(async move { client.covers(hashes) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                let state = &mut shell.podcasts.server;
                if state.generation == generation {
                    state.covers_pending = false;
                    state.artwork.extend(artwork);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn play_server_podcast(&mut self, episode: &ServerEpisode, cx: &mut Context<Self>) {
        if self.settings.offline || !episode.is_stored() {
            return;
        }
        if self
            .player
            .podcast
            .as_ref()
            .is_some_and(|item| item.server && item.episode == episode.id)
        {
            self.toggle_play(cx);
            return;
        }
        self.remember_podcast(false);
        let state = &mut self.podcasts.server;
        state.queue = state
            .channel
            .as_ref()
            .and_then(|channel| channel.episodes.as_ref())
            .into_iter()
            .flatten()
            .filter(|episode| episode.is_stored())
            .cloned()
            .collect();
        self.start_server_podcast(episode, cx);
    }

    fn start_server_podcast(&mut self, episode: &ServerEpisode, cx: &mut Context<Self>) {
        let state = &mut self.podcasts.server;
        let Some(client) = state.client.clone() else {
            return;
        };
        let cover = state
            .cover(episode.artwork_hash.as_deref())
            .or_else(|| {
                state
                    .channel
                    .as_ref()
                    .and_then(|channel| state.cover(channel.artwork_hash.as_deref()))
            })
            .map(std::path::Path::to_path_buf);
        let duration = episode.duration_ms.unwrap_or_default().max(0) as u64;
        let position = episode.position_ms.unwrap_or_default().max(0) as u64;
        let item = Playback {
            channel: episode.channel_id.clone(),
            show: episode.channel_title.clone(),
            episode: episode.id.clone(),
            title: view::episode_name(episode),
            cover,
            duration,
            server: true,
            audio: EpisodeAudio::Stream(super::podcasts::StreamRequest::server(
                client,
                episode.id.clone(),
            )),
        };
        state.last_position = Some((episode.id.clone(), (position > 0).then_some(position)));
        self.start_podcast(
            item,
            if duration > 0 {
                position.min(duration)
            } else {
                position
            },
            true,
            cx,
        );
    }

    pub(in crate::shell) fn advance_server_podcast(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.player.podcast.as_ref().filter(|item| item.server) else {
            return;
        };
        let queue = &self.podcasts.server.queue;
        if let Some(next) = queue
            .iter()
            .position(|episode| episode.id == current.episode)
            .and_then(|i| queue.get(i + 1))
            .cloned()
        {
            self.start_server_podcast(&next, cx);
        }
    }

    pub(super) fn remember_server_podcast(&mut self, id: String, position: Option<u64>) {
        let state = &mut self.podcasts.server;
        if self.settings.offline
            || state.client.is_none()
            || state
                .last_position
                .as_ref()
                .is_some_and(|key| key.0 == id && key.1 == position)
        {
            return;
        }
        state.last_position = Some((id.clone(), position));
        if let Some(channel) = &mut state.channel {
            if let Some(episode) = channel
                .episodes
                .iter_mut()
                .flatten()
                .find(|episode| episode.id == id)
            {
                episode.position_ms = position.map(|position| position as i64);
            }
        }
        state.enqueue(id, position, None);
    }
}
