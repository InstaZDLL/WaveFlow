use std::{
    cell::Cell,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc,
    },
    time::Instant,
};

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FocusHandle, FontWeight, ScrollHandle};
use unicode_segmentation::UnicodeSegmentation as _;
use waveflow_core::podcast::{
    directory,
    opml::{self, OpmlEntry},
    transcript::TranscriptLine,
};

use super::{Shell, ViewId};
use crate::{
    assets::icons,
    audio::Output,
    online::podcasts::{self, Channel, Episode, EpisodeChapters, EpisodeOrigin, Show},
    theme::Theme,
    ui::{artwork, icon, icon_button, pill, tracked, StudioStyled as _},
};

mod episode;
mod server;
pub(super) use episode::{playing_chapters, render_episode, render_transcript};
pub(super) use server::{
    channel_page as render_server_channel, confirmation as render_server_confirmation,
    connection as render_server_connection,
};

const COUNTRIES: &[(&str, &str)] = &[
    ("CH", "Switzerland"),
    ("FR", "France"),
    ("DE", "Germany"),
    ("GB", "United Kingdom"),
    ("US", "United States"),
    ("CA", "Canada"),
    ("BE", "Belgium"),
];
const GENRES: &[(u32, &str)] = &[
    (1489, "News"),
    (1324, "Society & Culture"),
    (1488, "True Crime"),
    (1303, "Comedy"),
    (1487, "History"),
    (1533, "Science"),
    (1318, "Technology"),
    (1321, "Business"),
    (1512, "Health & Fitness"),
    (1304, "Education"),
    (1545, "Sports"),
    (1310, "Music"),
    (1309, "TV & Film"),
    (1301, "Arts"),
    (1483, "Fiction"),
    (1502, "Leisure"),
    (1305, "Kids & Family"),
    (1314, "Religion & Spirituality"),
    (1511, "Government"),
];

#[derive(Clone)]
pub(super) struct Playback {
    pub channel: String,
    pub show: String,
    pub episode: String,
    pub title: String,
    audio: EpisodeAudio,
    pub cover: Option<PathBuf>,
    pub duration: u64,
    pub(super) server: bool,
}

#[derive(Clone)]
enum EpisodeAudio {
    Local(PathBuf),
    Stream(podcasts::StreamRequest),
}

#[derive(Clone, Copy)]
enum EpisodeAction {
    Download,
    Play,
    Seek(u64),
}

struct EpisodeDownload {
    key: (String, String),
    cancel: Arc<AtomicBool>,
    progress: Arc<podcasts::DownloadProgress>,
    shown: Option<u64>,
}

struct PlayingChapters {
    key: (String, String),
    cancel: Arc<AtomicBool>,
    result: Option<EpisodeChapters>,
}

impl Drop for PlayingChapters {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}

#[derive(Default)]
struct EpisodeDetails {
    key: Option<(String, String)>,
    chapter_job: Option<Arc<AtomicBool>>,
    chapters: Option<EpisodeChapters>,
    transcript_job: Option<Arc<AtomicBool>>,
    transcript: Option<Result<EpisodeTranscript, String>>,
    transcript_open: bool,
    transcript_page: Option<usize>,
    transcript_scroll: ScrollHandle,
    transcript_last_cue: Cell<Option<usize>>,
    transcript_manual_scroll: Option<Instant>,
}

struct EpisodeTranscript {
    lines: Vec<TranscriptLine>,
    times: Vec<(u64, usize)>,
}

impl EpisodeTranscript {
    fn new(lines: Vec<TranscriptLine>) -> Self {
        let mut times: Vec<_> = lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| line.start_ms.map(|ms| (ms, index)))
            .collect();
        times.sort_unstable();
        Self { lines, times }
    }

    fn at(&self, position: u64) -> Option<usize> {
        let index = self
            .times
            .partition_point(|(start, _)| *start <= position)
            .checked_sub(1)?;
        Some(self.times[index].1)
    }
}

impl EpisodeDetails {
    fn cancel(&mut self) {
        for job in [self.chapter_job.take(), self.transcript_job.take()]
            .into_iter()
            .flatten()
        {
            job.store(true, Relaxed);
        }
    }
}

pub(super) struct State {
    server: server::State,
    pub focus: FocusHandle,
    discover: bool,
    input: String,
    term: String,
    country_open: bool,
    genre: Option<u32>,
    shows: Vec<Show>,
    requested: bool,
    loading: bool,
    request: u64,
    job: Option<Arc<AtomicBool>>,
    download: Option<EpisodeDownload>,
    notice: Option<String>,
    details: EpisodeDetails,
    playing_chapters: Option<PlayingChapters>,
}

impl State {
    pub(super) fn transcript_open(&self) -> bool {
        self.details.transcript_open
    }

    pub(super) fn close_transcript(&mut self) {
        self.details.transcript_open = false;
    }

    pub(super) fn new(settings: &crate::library::Settings, cx: &mut Context<Shell>) -> Self {
        Self {
            server: server::State::new(settings, cx),
            focus: cx.focus_handle(),
            discover: false,
            input: String::new(),
            term: String::new(),
            country_open: false,
            genre: None,
            shows: vec![],
            requested: false,
            loading: false,
            request: 0,
            job: None,
            download: None,
            notice: None,
            details: EpisodeDetails::default(),
            playing_chapters: None,
        }
    }

    pub(super) fn cancel(&mut self) {
        if let Some(job) = self.job.take() {
            job.store(true, Relaxed);
        }
        if let Some(download) = self.download.take() {
            download.cancel.store(true, Relaxed);
        }
        self.details.cancel();
        self.playing_chapters = None;
        self.request = self.request.wrapping_add(1);
        self.loading = false;
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Shell {
    pub(super) fn podcast_network_changed(&mut self, cx: &mut Context<Self>) {
        self.podcast_server_network_changed(cx);
        if self.settings.offline {
            self.podcasts.cancel();
            if self
                .player
                .podcast
                .as_ref()
                .is_some_and(|item| matches!(item.audio, EpisodeAudio::Stream(_)))
            {
                self.remember_podcast(false);
                self.player.output = None;
                self.player.playing = false;
            }
        }
        self.podcasts.playing_chapters = None;
        self.fetch_playing_chapters(false, cx);
        self.fetch_podcast_chapters(false, cx);
        if self.podcasts.details.transcript_open && self.podcasts.details.transcript.is_none() {
            self.fetch_podcast_transcript(cx);
        }
    }

    fn apply_podcast_list(&mut self, incoming: Vec<Channel>, cx: &mut Context<Self>) {
        let mut refresh_details = false;
        for channel in incoming {
            refresh_details |= self
                .podcasts
                .details
                .key
                .as_ref()
                .is_some_and(|key| key.0 == channel.id);
            let list = &mut self.settings.podcast_channels;
            if let Some(existing) = list.iter_mut().find(|item| item.id == channel.id) {
                existing.merge(channel);
            } else if list.len() < podcasts::MAX_SUBSCRIPTIONS {
                list.push(channel);
            }
        }
        self.save();
        if refresh_details {
            let details = &mut self.podcasts.details;
            details.cancel();
            details.chapters = None;
            details.transcript = None;
            details.transcript_page = None;
            details.transcript_last_cue.set(None);
            let transcript_open = details.transcript_open;
            self.fetch_podcast_chapters(false, cx);
            if transcript_open {
                self.fetch_podcast_transcript(cx);
            }
        }
    }

    fn manage_podcasts(
        &mut self,
        work: impl FnOnce(PathBuf, &AtomicBool) -> anyhow::Result<(Vec<Channel>, usize)>
            + Send
            + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.settings.offline || self.podcasts.job.is_some() {
            return;
        }
        let Ok(folder) = podcasts::path(&self.settings) else {
            return;
        };
        let job = Arc::new(AtomicBool::new(false));
        self.podcasts.job = Some(job.clone());
        self.podcasts.notice = None;
        cx.spawn(async move |this, cx| {
            let cancel = job.clone();
            let result = cx
                .background_executor()
                .spawn(async move { work(folder, &cancel) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if job.load(Relaxed) {
                    return;
                }
                shell.podcasts.job = None;
                match result {
                    Ok((list, failed)) => {
                        shell.apply_podcast_list(list, cx);
                        shell.podcasts.notice =
                            (failed > 0).then(|| format!("{failed} feed(s) could not be read."));
                    }
                    Err(error) => shell.podcasts.notice = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn subscribe_podcast(&mut self, url: String, manual: bool, cx: &mut Context<Self>) {
        if url.trim().is_empty() {
            return;
        }
        self.manage_podcasts(
            move |folder, _| Ok((vec![podcasts::subscribe(&url, manual, &folder)?], 0)),
            cx,
        );
    }

    fn refresh_podcasts(&mut self, cx: &mut Context<Self>) {
        let channels = self.settings.podcast_channels.clone();
        if !channels.is_empty() {
            self.manage_podcasts(
                move |folder, cancel| Ok(podcasts::update(channels, &folder, cancel)),
                cx,
            );
        }
    }

    fn discover_podcasts(&mut self, cx: &mut Context<Self>) {
        if self.settings.offline {
            return;
        }
        let Ok(folder) = podcasts::path(&self.settings) else {
            return;
        };
        let search = podcasts::Search {
            term: self.podcasts.term.clone(),
            country: directory::country_code(&self.settings.podcast_country)
                .unwrap_or_else(crate::library::podcast_country),
            genre: self.podcasts.genre,
        };
        self.podcasts.loading = true;
        self.podcasts.requested = true;
        self.podcasts.notice = None;
        self.podcasts.request = self.podcasts.request.wrapping_add(1);
        let request = self.podcasts.request;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { podcasts::discover(search, &folder.join("directory")) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.podcasts.request != request {
                    return;
                }
                shell.podcasts.loading = false;
                match result {
                    Ok(shows) => shell.podcasts.shows = shows,
                    Err(error) => {
                        shell.podcasts.shows.clear();
                        shell.podcasts.notice = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn import_podcasts(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import podcast subscriptions".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picker.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |shell, cx| {
                        shell.manage_podcasts(
                            move |folder, cancel| podcasts::load_opml(&path, &folder, cancel),
                            cx,
                        )
                    });
                }
            }
        })
        .detach();
    }

    fn export_podcasts(&mut self, cx: &mut Context<Self>) {
        let entries = self
            .settings
            .podcast_channels
            .iter()
            .map(|channel| OpmlEntry {
                title: Some(channel.title.clone()),
                feed_url: channel.url.clone(),
            })
            .collect::<Vec<_>>();
        let directory = dirs::document_dir().unwrap_or_else(std::env::temp_dir);
        let picker = cx.prompt_for_new_path(&directory, Some("waveflow-podcasts.opml"));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = picker.await {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        waveflow_core::atomic_write::write_bytes(
                            &path,
                            opml::write_opml(&entries).as_bytes(),
                        )
                    })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.podcasts.notice = Some(match result {
                        Ok(()) => "Podcast subscriptions exported.".into(),
                        Err(error) => error.to_string(),
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn episode_mut(&mut self, channel: &str, id: &str) -> Option<&mut Episode> {
        self.settings
            .podcast_channels
            .iter_mut()
            .find(|item| item.id == channel)?
            .episodes
            .iter_mut()
            .find(|episode| episode.id == id)
    }

    pub(super) fn podcast_view_changed(&mut self, cx: &mut Context<Self>) {
        self.podcast_server_view_changed(cx);
        let key = match self.view() {
            ViewId::PodcastEpisode { channel, episode } => Some((channel.clone(), episode.clone())),
            _ => None,
        };
        if self.podcasts.details.key == key {
            return;
        }
        self.podcasts.details.cancel();
        self.podcasts.details = EpisodeDetails {
            key,
            ..EpisodeDetails::default()
        };
        self.fetch_podcast_chapters(false, cx);
    }

    fn podcast_details_source(&self) -> Option<(EpisodeOrigin, Episode, PathBuf)> {
        self.podcast_source(self.podcasts.details.key.as_ref()?)
    }

    fn podcast_source(
        &self,
        (channel, id): &(String, String),
    ) -> Option<(EpisodeOrigin, Episode, PathBuf)> {
        let channel = self
            .settings
            .podcast_channels
            .iter()
            .find(|item| &item.id == channel)?;
        let episode = channel.episodes.iter().find(|item| &item.id == id)?.clone();
        let folder = podcasts::path(&self.settings).ok()?;
        Some((channel.origin(), episode, folder))
    }

    pub(super) fn fetch_playing_chapters(&mut self, retry: bool, cx: &mut Context<Self>) {
        let Some(item) = &self.player.podcast else {
            return;
        };
        if self.player.panel != Some(super::Panel::NowPlaying) {
            return;
        }
        let key = (item.channel.clone(), item.episode.clone());
        if !retry
            && self
                .podcasts
                .playing_chapters
                .as_ref()
                .is_some_and(|state| state.key == key)
        {
            return;
        }
        let Some((channel, episode, folder)) = self.podcast_source(&key) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let offline = self.settings.offline;
        self.podcasts.playing_chapters = Some(PlayingChapters {
            key,
            result: None,
            cancel: cancel.clone(),
        });
        cx.spawn(async move |this, cx| {
            let token = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    podcasts::load_chapters(&channel, &episode, &folder, offline, retry, &token)
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if !cancel.load(Relaxed) {
                    if let Some(state) = &mut shell.podcasts.playing_chapters {
                        state.result = Some(result);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn fetch_podcast_chapters(&mut self, retry: bool, cx: &mut Context<Self>) {
        if self.podcasts.details.chapter_job.is_some() {
            return;
        }
        let Some((channel, episode, folder)) = self.podcast_details_source() else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.podcasts.details.chapter_job = Some(cancel.clone());
        let offline = self.settings.offline;
        cx.spawn(async move |this, cx| {
            let token = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    podcasts::load_chapters(&channel, &episode, &folder, offline, retry, &token)
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if cancel.load(Relaxed) {
                    return;
                }
                shell.podcasts.details.chapter_job = None;
                shell.podcasts.details.chapters = Some(result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn fetch_podcast_transcript(&mut self, cx: &mut Context<Self>) {
        if self.podcasts.details.transcript_job.is_some() {
            return;
        }
        let Some((channel, episode, folder)) = self.podcast_details_source() else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.podcasts.details.transcript_job = Some(cancel.clone());
        self.podcasts.details.transcript = None;
        let offline = self.settings.offline;
        cx.spawn(async move |this, cx| {
            let token = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    podcasts::load_transcript(&channel, &episode, &folder, offline, &token)
                        .map(EpisodeTranscript::new)
                        .map_err(|error| error.to_string())
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if cancel.load(Relaxed) {
                    return;
                }
                shell.podcasts.details.transcript_job = None;
                shell.podcasts.details.transcript = Some(result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn mark_podcast_episode(&mut self, channel: &str, id: &str, cx: &mut Context<Self>) {
        if let Some(episode) = self.episode_mut(channel, id) {
            episode.played = !episode.played;
            episode.position = 0;
            self.save();
            cx.notify();
        }
    }

    pub(super) fn podcast_download_tick(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &mut self.podcasts.download {
            let progress = job.progress.percent();
            if job.shown != progress {
                job.shown = progress;
                cx.notify();
            }
        }
    }

    fn manage_episode_download(&mut self, key: &(String, String), cx: &mut Context<Self>) {
        if self
            .podcasts
            .download
            .as_ref()
            .is_some_and(|job| &job.key == key)
        {
            if let Some(job) = self.podcasts.download.take() {
                job.cancel.store(true, Relaxed);
            }
            cx.notify();
            return;
        }
        let saved = self
            .settings
            .podcast_channels
            .iter()
            .find(|channel| channel.id == key.0)
            .and_then(|channel| {
                let episode = channel
                    .episodes
                    .iter()
                    .find(|episode| episode.id == key.1)?;
                let path = episode.audio.as_ref()?.clone();
                Some((
                    path,
                    podcasts::StreamRequest::new(&channel.origin(), episode).ok(),
                ))
            });
        let Some((path, stream)) = saved else {
            return self.request_episode(&key.0, &key.1, EpisodeAction::Download, cx);
        };
        let result = podcasts::path(&self.settings)
            .and_then(|root| podcasts::remove_download(&root, &key.0, &key.1, &path));
        match result {
            Ok(()) => {
                if let Some(episode) = self.episode_mut(&key.0, &key.1) {
                    episode.audio = None;
                }
                if let Some((playback, stream)) = self.player.podcast.as_mut().zip(stream) {
                    if playback.channel == key.0 && playback.episode == key.1 {
                        playback.audio = EpisodeAudio::Stream(stream);
                    }
                }
                self.podcasts.notice = None;
                self.save();
            }
            Err(error) => self.podcasts.notice = Some(error.to_string()),
        }
        cx.notify();
    }

    fn request_episode(
        &mut self,
        channel_id: &str,
        id: &str,
        action: EpisodeAction,
        cx: &mut Context<Self>,
    ) {
        if let Some(item) = self
            .player
            .podcast
            .as_ref()
            .filter(|item| item.channel == channel_id && item.episode == id)
        {
            match action {
                EpisodeAction::Download => {}
                EpisodeAction::Play => return self.toggle_play(cx),
                EpisodeAction::Seek(position) => {
                    let position = if item.duration > 0 {
                        position.min(item.duration)
                    } else {
                        position
                    };
                    let playing = self.player.playing || self.player.output.is_none();
                    self.start_podcast(item.clone(), position, playing, cx);
                    self.remember_podcast(false);
                    return;
                }
            }
        }
        let Some(channel) = self
            .settings
            .podcast_channels
            .iter()
            .find(|item| item.id == channel_id)
        else {
            return;
        };
        let Some(episode) = channel.episodes.iter().find(|item| item.id == id).cloned() else {
            return;
        };
        let file = episode.audio.as_ref().filter(|file| file.is_file());
        if !matches!(action, EpisodeAction::Download) {
            let audio = if let Some(file) = file {
                EpisodeAudio::Local(file.clone())
            } else if !self.settings.offline {
                match podcasts::StreamRequest::new(&channel.origin(), &episode) {
                    Ok(stream) => EpisodeAudio::Stream(stream),
                    Err(error) => {
                        self.podcasts.notice = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                }
            } else {
                return;
            };
            let position = match action {
                EpisodeAction::Seek(position) => position,
                _ if episode.played => 0,
                _ => episode.position,
            };
            let position = if episode.duration > 0 {
                position.min(episode.duration)
            } else {
                position
            };
            let playback = Playback {
                channel: channel.id.clone(),
                show: channel.title.clone(),
                episode: episode.id,
                title: episode.title,
                audio,
                cover: episode.cover.or_else(|| channel.cover.clone()),
                duration: episode.duration,
                server: false,
            };
            self.remember_podcast(false);
            self.start_podcast(playback, position, true, cx);
            self.remember_podcast(false);
            return;
        }
        if file.is_some() || self.settings.offline || self.podcasts.download.is_some() {
            return;
        }
        let Ok(folder) = podcasts::path(&self.settings) else {
            return;
        };
        let channel = channel.origin();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(podcasts::DownloadProgress::default());
        self.podcasts.download = Some(EpisodeDownload {
            key: (channel.id.clone(), episode.id.clone()),
            cancel: cancel.clone(),
            progress: progress.clone(),
            shown: None,
        });
        self.podcasts.notice = None;
        let id = episode.id.clone();
        let channel_id = channel.id.clone();
        cx.spawn(async move |this, cx| {
            let token = cancel.clone();
            let result =
                cx.background_executor()
                    .spawn(async move {
                        podcasts::download(&channel, &episode, &folder, &token, &progress)
                    })
                    .await;
            let _ = this.update(cx, |shell, cx| {
                if cancel.load(Relaxed) {
                    return;
                }
                shell.podcasts.download = None;
                match result.and_then(|file| file.finish()) {
                    Ok((path, duration)) => {
                        if let Some(episode) = shell.episode_mut(&channel_id, &id) {
                            episode.audio = Some(path);
                            episode.duration = duration.unwrap_or(episode.duration);
                            shell.save();
                            if shell
                                .podcasts
                                .playing_chapters
                                .as_ref()
                                .is_some_and(|state| state.key.0 == channel_id && state.key.1 == id)
                            {
                                shell.podcasts.playing_chapters = None;
                                shell.fetch_playing_chapters(false, cx);
                            }
                            if shell
                                .podcasts
                                .details
                                .key
                                .as_ref()
                                .is_some_and(|key| key.0 == channel_id && key.1 == id)
                            {
                                let details = &mut shell.podcasts.details;
                                if let Some(job) = details.chapter_job.take() {
                                    job.store(true, Relaxed);
                                }
                                shell.fetch_podcast_chapters(false, cx);
                            }
                        }
                    }
                    Err(error) => shell.podcasts.notice = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn start_podcast(
        &mut self,
        item: Playback,
        position: u64,
        playing: bool,
        cx: &mut Context<Self>,
    ) {
        self.stop_server_music();
        self.player.output = None;
        self.player.radio = None;
        self.player.reference_start = None;
        self.player.set_lyrics(None);
        self.player_controls.reset_loop();
        if matches!(
            self.player_controls.sleep,
            super::player_menus::Sleep::TrackEnd(_)
        ) {
            self.player_controls.sleep = super::player_menus::Sleep::Off;
        }
        self.player.position_ms = position;
        self.player.duration_ms = item.duration;
        self.player.playing = playing;
        self.notice = None;
        let options = self.output_options(false);
        let output = match &item.audio {
            EpisodeAudio::Local(path) => Output::start(
                path.clone(),
                item.duration,
                position,
                self.player.volume,
                !playing,
                options,
            ),
            EpisodeAudio::Stream(_) if self.settings.offline => {
                Err(anyhow::anyhow!("This episode needs a connection."))
            }
            EpisodeAudio::Stream(stream) => Output::start_seekable_stream(
                stream.clone(),
                item.duration,
                position,
                self.player.volume,
                !playing,
                options,
            ),
        };
        match output {
            Ok(output) => self.player.output = Some(output),
            Err(error) => {
                self.player.playing = false;
                self.notice = Some(error.to_string());
            }
        }
        self.player.podcast = Some(item);
        self.fetch_playing_chapters(false, cx);
        self.pipeline.dismiss();
        cx.notify();
    }

    pub(super) fn remember_podcast(&mut self, ended: bool) {
        let Some(item) = &self.player.podcast else {
            return;
        };
        let (channel, id) = (item.channel.clone(), item.episode.clone());
        let server = item.server;
        let position = self.player.position_ms;
        let ended = ended
            || self.player.output.is_none()
                && self.player.duration_ms > 0
                && position >= self.player.duration_ms;
        if server {
            self.remember_server_podcast(id, (!ended && position > 0).then_some(position));
        } else if let Some(episode) = self.episode_mut(&channel, &id) {
            let position = if ended { 0 } else { position };
            let played = ended || episode.played;
            if episode.position != position || episode.played != played {
                episode.position = position;
                episode.played = played;
                self.save();
            }
        }
    }
}

pub(super) fn render(
    shell: &Shell,
    channel: Option<&str>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let enabled = !shell.settings.offline && shell.podcasts.job.is_none();
    let pending = shell.podcasts.job.is_some();
    let mut page = div()
        .mx_auto()
        .w_full()
        .max_w(px(1440.))
        .flex()
        .flex_col()
        .gap(px(24.));
    if let Some(channel) = channel.and_then(|id| {
        shell
            .settings
            .podcast_channels
            .iter()
            .find(|item| item.id == id)
    }) {
        let id = channel.id.clone();
        let origin = channel.clone();
        page = page
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(
                        pill("podcasts-back", "Podcasts", icons::ARROW_LEFT, false, theme)
                            .on_click(
                                cx.listener(|shell, _, _, cx| shell.go(ViewId::Podcasts, cx)),
                            ),
                    )
                    .child(
                        pill(
                            "podcasts-check-channel",
                            "Check feed",
                            icons::REFRESH_CW,
                            false,
                            theme,
                        )
                        .when(!enabled, |el| el.opacity(0.45))
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            let origin = origin.clone();
                            shell.manage_podcasts(
                                move |folder, _| {
                                    Ok((
                                        vec![podcasts::subscribe(
                                            &origin.url,
                                            origin.manual,
                                            &folder,
                                        )?],
                                        0,
                                    ))
                                },
                                cx,
                            );
                        })),
                    )
                    .child(
                        pill(
                            "podcast-unsubscribe",
                            "Unsubscribe",
                            icons::TRASH,
                            false,
                            theme,
                        )
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if shell.podcasts.job.is_some() || shell.podcasts.download.is_some() {
                                return;
                            }
                            shell
                                .settings
                                .podcast_channels
                                .retain(|channel| channel.id != id);
                            shell.save();
                            shell.go(ViewId::Podcasts, cx);
                        })),
                    ),
            )
            .child(heading(
                &channel.title,
                channel.author.clone().unwrap_or_default(),
                channel.cover.as_deref(),
                theme,
            ))
            .children(channel.description.as_ref().map(|description| {
                div()
                    .max_w(px(740.))
                    .text_color(theme.studio.ink_3)
                    .child(description.clone())
            }))
            .child(section("Episodes", theme))
            .children(
                channel
                    .episodes
                    .iter()
                    .take(300)
                    .map(|episode| episode_row(shell, channel, episode, theme, cx)),
            );
        return page.children(notice(shell, theme)).into_any_element();
    }

    let unplayed = shell
        .settings
        .podcast_channels
        .iter()
        .flat_map(|channel| &channel.episodes)
        .filter(|episode| !episode.played)
        .count();
    page.child(
        div()
            .flex()
            .flex_wrap()
            .items_start()
            .justify_between()
            .gap(px(12.))
            .child(heading(
                "Podcasts",
                format!(
                    "{} · {} unplayed",
                    super::views::count(
                        shell.settings.podcast_channels.len()
                            + shell.podcasts.server.channel_count(),
                        "channel",
                    ),
                    unplayed
                ),
                None,
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .children((!shell.settings.podcast_channels.is_empty()).then(|| {
                        pill(
                            "podcasts-check",
                            if pending { "Checking…" } else { "Check all" },
                            icons::REFRESH_CW,
                            true,
                            theme,
                        )
                        .rounded_full()
                        .when(!enabled, |el| el.opacity(0.45))
                        .on_click(cx.listener(|shell, _, _, cx| shell.refresh_podcasts(cx)))
                    }))
                    .child(
                        pill(
                            "podcasts-import",
                            "Import OPML",
                            icons::CLOUD_DOWNLOAD,
                            false,
                            theme,
                        )
                        .rounded_full()
                        .when(!enabled, |el| el.opacity(0.45))
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if enabled {
                                shell.import_podcasts(cx);
                            }
                        })),
                    )
                    .child(
                        pill(
                            "podcasts-export",
                            "Export OPML",
                            icons::UPLOAD,
                            false,
                            theme,
                        )
                        .rounded_full()
                        .on_click(cx.listener(|shell, _, _, cx| shell.export_podcasts(cx))),
                    ),
            ),
    )
    .child(
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .children([false, true].map(|discover| {
                pill(
                    if discover {
                        "podcasts-discover"
                    } else {
                        "my-podcasts"
                    },
                    if discover { "Discover" } else { "My podcasts" },
                    if discover {
                        icons::COMPASS
                    } else {
                        icons::RADIO
                    },
                    shell.podcasts.discover == discover,
                    theme,
                )
                .rounded_full()
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.podcasts.discover = discover;
                    if !discover {
                        shell.podcast_server_view_changed(cx);
                    }
                    if discover && !shell.podcasts.requested {
                        shell.discover_podcasts(cx);
                    }
                    cx.notify();
                }))
            })),
    )
    .children(notice(shell, theme))
    .child(if shell.podcasts.discover {
        discover_view(shell, theme, cx)
    } else {
        div()
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(subscribed(shell, enabled, theme, cx))
            .children(server::section(shell, theme, cx))
            .into_any_element()
    })
    .into_any_element()
}

fn heading(title: &str, subtitle: String, cover: Option<&std::path::Path>, theme: &Theme) -> Div {
    let purple = gpui::rgb(0xa885ff);
    div()
        .flex()
        .items_center()
        .gap(px(24.))
        .min_w_0()
        .child(
            div()
                .size(px(96.))
                .rounded(px(16.))
                .bg(purple.opacity(0.16))
                .text_color(purple)
                .flex()
                .items_center()
                .justify_center()
                .child(if cover.is_some() {
                    artwork(cover, 96., 16., icons::RADIO, theme).into_any_element()
                } else {
                    icon(icons::PODCAST, 48.).into_any_element()
                }),
        )
        .child(
            div()
                .min_w_0()
                .child(tracked(
                    "LISTEN",
                    1.,
                    theme.studio.ink_3,
                    10.,
                    15.,
                    FontWeight::BOLD,
                ))
                .child(
                    div()
                        .truncate()
                        .typeset(36., 44., FontWeight::BOLD)
                        .text_color(theme.studio.ink)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .typeset(14., 20., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(subtitle),
                ),
        )
}

fn section(text: &'static str, theme: &Theme) -> Div {
    div()
        .typeset(20., 28., FontWeight::SEMIBOLD)
        .text_color(theme.studio.ink)
        .child(text)
}

fn notice(shell: &Shell, theme: &Theme) -> Option<Div> {
    shell
        .podcasts
        .notice
        .as_ref()
        .map(|line| line.to_owned())
        .or_else(|| {
            shell
                .settings
                .offline
                .then(|| "Offline mode. Downloaded episodes are available.".into())
        })
        .map(|line| {
            div()
                .p(px(12.))
                .rounded(px(12.))
                .bg(theme.studio.tone)
                .text_color(theme.studio.ink_2)
                .typeset(13., 20., FontWeight::NORMAL)
                .child(line)
        })
}

fn field(
    shell: &Shell,
    discover: bool,
    enabled: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let value = if discover {
        &shell.podcasts.term
    } else {
        &shell.podcasts.input
    };
    let submit = move |shell: &mut Shell, cx: &mut Context<Shell>| {
        if discover {
            shell.podcasts.genre = None;
            shell.discover_podcasts(cx);
        } else {
            shell.subscribe_podcast(shell.podcasts.input.clone(), true, cx);
        }
    };
    div()
        .flex()
        .w_full()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .id("podcast-input")
                .track_focus(&shell.podcasts.focus)
                .flex_1()
                .min_w_0()
                .h(px(40.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_text()
                .rounded(px(10.))
                .border_1()
                .border_color(theme.studio.line_strong)
                .bg(theme.studio.field)
                .typeset(14., 20., FontWeight::NORMAL)
                .children(discover.then(|| icon(icons::SEARCH, 14.)))
                .child(
                    div()
                        .truncate()
                        .text_color(if value.is_empty() {
                            theme.studio.ink_3
                        } else {
                            theme.studio.ink_2
                        })
                        .child(if value.is_empty() {
                            if discover {
                                "A show, a topic…"
                            } else {
                                "https://"
                            }
                            .to_owned()
                        } else {
                            value.clone()
                        }),
                )
                .on_click(
                    cx.listener(|shell, _, window, cx| shell.podcasts.focus.focus(window, cx)),
                )
                .on_key_down(
                    cx.listener(move |shell, event: &gpui::KeyDownEvent, window, cx| {
                        cx.stop_propagation();
                        let key = &event.keystroke;
                        let command = key.modifiers.control || key.modifiers.platform;
                        let input = if discover {
                            &mut shell.podcasts.term
                        } else {
                            &mut shell.podcasts.input
                        };
                        match key.key.as_str() {
                            "enter" if enabled => submit(shell, cx),
                            "escape" => shell.focus.focus(window, cx),
                            "a" if command => input.clear(),
                            "v" if command => {
                                if let Some(text) =
                                    cx.read_from_clipboard().and_then(|item| item.text())
                                {
                                    input.extend(
                                        text.trim()
                                            .chars()
                                            .filter(|ch| !ch.is_control())
                                            .take(4096_usize.saturating_sub(input.len())),
                                    );
                                }
                            }
                            "backspace" => {
                                if let Some((i, _)) = input.grapheme_indices(true).next_back() {
                                    input.truncate(i);
                                }
                            }
                            _ if !command && input.len() < 4096 => {
                                if let Some(text) = &key.key_char {
                                    input.extend(text.chars().filter(|ch| !ch.is_control()));
                                }
                            }
                            _ => {}
                        }
                        cx.notify();
                    }),
                ),
        )
        .child(
            pill(
                "podcasts-form-submit",
                if discover { "Search" } else { "Subscribe" },
                if discover { icons::SEARCH } else { icons::PLUS },
                true,
                theme,
            )
            .h(px(40.))
            .rounded_full()
            .when(!enabled, |el| el.opacity(0.45))
            .on_click(cx.listener(move |shell, _, window, cx| {
                if enabled {
                    shell.focus.focus(window, cx);
                    submit(shell, cx);
                }
            })),
        )
}

fn subscribed(shell: &Shell, enabled: bool, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let channels = &shell.settings.podcast_channels;
    let mut in_progress = channels
        .iter()
        .flat_map(|channel| {
            channel
                .episodes
                .iter()
                .map(move |episode| (channel, episode))
        })
        .filter(|(_, episode)| episode.position > 0 && !episode.played)
        .collect::<Vec<_>>();
    in_progress.sort_by_key(|(_, episode)| std::cmp::Reverse(episode.release));
    div().flex().flex_col().gap(px(24.))
        .child(div().p(px(18.)).flex().flex_col().gap(px(8.)).rounded(px(16.))
            .border_1().border_color(theme.studio.line).bg(theme.studio.tone)
            .child(div().typeset(14., 20., FontWeight::SEMIBOLD).child("Subscribe to a feed"))
            .child(field(shell, false, enabled, theme, cx))
            .child(div().typeset(12., 18., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                .child("Enter the podcast’s RSS address. WaveFlow reads the feed before adding it.")))
        .children((!in_progress.is_empty()).then(|| div().flex().flex_col().gap(px(8.)).child(section("To listen", theme))
            .children(in_progress.into_iter().take(8).map(|(channel, episode)| episode_row(shell, channel, episode, theme, cx)))))
        .child(div().flex().flex_col().gap(px(10.)).child(section("Channels", theme))
            .children(channels.is_empty().then(|| div().py(px(24.)).text_color(theme.studio.ink_3)
                .child("Subscribe to an RSS feed or find a show in Discover.")))
            .children(channels.iter().enumerate().map(|(i, channel)| {
                let id = channel.id.clone();
                let available = channel.episodes.iter().filter(|episode| !episode.played).count();
                div().id(("podcast-channel", i)).w_full().p(px(8.)).flex().items_center().gap(px(16.)).cursor_pointer()
                    .hover(|style| style.bg(theme.studio.tone))
                    .child(artwork(channel.cover.as_deref(), 56., 9., icons::RADIO, theme))
                    .child(div().flex_1().min_w_0()
                        .child(div().truncate().typeset(16., 22., FontWeight::SEMIBOLD).child(channel.title.clone()))
                        .child(div().truncate().typeset(13., 18., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                            .child(channel.author.clone().unwrap_or_default())))
                    .child(div().px(px(10.)).rounded_full().bg(theme.studio.tone).typeset(12., 22., FontWeight::NORMAL)
                        .child(format!("{available} unplayed")))
                    .on_click(cx.listener(move |shell, _, _, cx| shell.go(ViewId::PodcastChannel(id.clone()), cx)))
            })))
        .into_any_element()
}

fn episode_row(
    shell: &Shell,
    channel: &Channel,
    episode: &Episode,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let ids = (channel.id.clone(), episode.id.clone());
    let playing = shell.player.playing
        && shell
            .player
            .podcast
            .as_ref()
            .is_some_and(|item| item.channel == ids.0 && item.episode == ids.1);
    let cached = episode.audio.as_ref().is_some_and(|path| path.is_file());
    let detail = [
        Some(channel.title.clone()),
        episode.season.map(|value| format!("S{value}")),
        episode.number.map(|value| format!("E{value}")),
        episode
            .release
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|date| {
                date.with_timezone(&chrono::Local)
                    .format("%b %d, %Y")
                    .to_string()
            }),
        (episode.duration > 0).then(|| {
            format!(
                "{}{}",
                super::Player::clock(episode.duration.saturating_sub(episode.position)),
                if episode.position > 0 { " left" } else { "" }
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(12.))
        .py(px(12.))
        .px(px(8.))
        .border_b_1()
        .border_color(theme.studio.line)
        .child(artwork(
            episode.cover.as_deref().or(channel.cover.as_deref()),
            48.,
            8.,
            icons::RADIO,
            theme,
        ))
        .child(
            icon_button(
                format!("episode-play-{}", episode.id),
                if playing { icons::PAUSE } else { icons::PLAY },
                40.,
                16.,
                theme,
            )
            .rounded_full()
            .bg(theme.studio.tone_strong)
            .when(shell.settings.offline && !cached, |el| el.opacity(0.45))
            .on_click(cx.listener({
                let ids = ids.clone();
                move |shell, _, _, cx| {
                    shell.request_episode(&ids.0, &ids.1, EpisodeAction::Play, cx)
                }
            })),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .id(format!("episode-details-{}-{}", channel.id, episode.id))
                        .truncate()
                        .cursor_pointer()
                        .typeset(16., 22., FontWeight::SEMIBOLD)
                        .text_color(theme.studio.ink)
                        .hover(|el| el.text_color(theme.studio.accent_text).underline())
                        .child(episode.title.clone())
                        .on_click(cx.listener({
                            let (channel, episode) = ids.clone();
                            move |shell, _, _, cx| {
                                shell.go(
                                    ViewId::PodcastEpisode {
                                        channel: channel.clone(),
                                        episode: episode.clone(),
                                    },
                                    cx,
                                )
                            }
                        })),
                )
                .child(
                    div()
                        .typeset(13., 18., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(detail),
                )
                .children(episode.description.as_ref().map(|line| {
                    div()
                        .line_clamp(2)
                        .typeset(14., 20., FontWeight::NORMAL)
                        .child(line.clone())
                }))
                .children(
                    (episode.position > 0 && episode.duration > 0 && !episode.played).then(|| {
                        div()
                            .mt(px(6.))
                            .max_w(px(384.))
                            .w_full()
                            .h(px(3.))
                            .rounded_full()
                            .bg(theme.studio.tone_strong)
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(
                                        (episode.position as f32 / episode.duration as f32).min(1.),
                                    ))
                                    .bg(theme.studio.accent)
                                    .rounded_full(),
                            )
                    }),
                ),
        )
        .child(episode_download(shell, &ids, episode, theme, cx))
        .child(
            icon_button(
                format!("episode-played-{}", episode.id),
                icons::CIRCLE_PLAY,
                28.,
                16.,
                theme,
            )
            .when(episode.played, |el| el.text_color(theme.studio.accent_text))
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.mark_podcast_episode(&ids.0, &ids.1, cx);
            })),
        )
}

fn episode_download(
    shell: &Shell,
    key: &(String, String),
    episode: &Episode,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let job = shell
        .podcasts
        .download
        .as_ref()
        .filter(|job| &job.key == key);
    let (glyph, label, disabled) = if job.is_some() {
        (icons::X, "Cancel download", false)
    } else if episode.audio.is_some() {
        (icons::TRASH, "Delete downloaded copy", false)
    } else {
        (
            icons::DOWNLOAD,
            "Download episode",
            shell.settings.offline || shell.podcasts.download.is_some(),
        )
    };
    let key = key.clone();
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .children(job.map(|job| {
            div()
                .typeset(12., 16., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(
                    job.shown
                        .map_or_else(|| "Downloading…".into(), |percent| format!("{percent} %")),
                )
        }))
        .child(
            icon_button(
                format!("episode-download-{}-{}", key.0, key.1),
                glyph,
                34.,
                16.,
                theme,
            )
            .aria_label(label)
            .when(disabled, |button| button.opacity(0.45))
            .on_click(cx.listener(move |shell, _, _, cx| {
                if !disabled {
                    shell.manage_episode_download(&key, cx);
                }
            })),
        )
}

fn discover_view(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let enabled = !shell.settings.offline;
    let country = COUNTRIES
        .iter()
        .find(|(code, _)| *code == shell.settings.podcast_country)
        .map_or("Switzerland", |(_, label)| *label);
    let title = if shell.podcasts.term.trim().is_empty() {
        format!("Top shows · {country}")
    } else {
        "Search results".into()
    };
    div().flex().flex_col().gap(px(18.))
        .child(div().flex().items_end().gap(px(12.))
            .child(div().flex_1().min_w_0().child("Search the directory").child(field(shell, true, enabled, theme, cx)))
            .child(div().w(px(190.)).child("Country").child(
                pill("podcast-country", country, icons::GLOBE, false, theme).w_full()
                .on_click(cx.listener(|shell, _, _, cx| { shell.podcasts.country_open = !shell.podcasts.country_open; cx.notify(); })))))
        .children(shell.podcasts.country_open.then(|| div().flex().flex_wrap().gap(px(6.)).children(COUNTRIES.iter().map(|&(code, name)| {
            pill(format!("podcast-country-option-{code}"), name, icons::GLOBE, code == shell.settings.podcast_country, theme)
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.settings.podcast_country = code.into();
                    shell.podcasts.country_open = false;
                    shell.save();
                    shell.discover_podcasts(cx);
                }))
        }))))
        .child(div().typeset(12., 18., FontWeight::NORMAL).text_color(theme.studio.ink_3)
            .child("Searches and charts come from the iTunes podcast directory, which receives your search and country."))
        .child(div().flex().flex_wrap().gap(px(7.)).children(GENRES.iter().filter(|(id, _)| directory::GENRES.contains(id)).map(|&(id, label)| {
            let active = shell.podcasts.genre == Some(id);
            div().id(("podcast-genre", id as usize)).rounded_full().px(px(12.)).cursor_pointer()
                .typeset(13., 32., FontWeight::SEMIBOLD)
                .bg(if active {theme.studio.accent_soft} else {theme.studio.tone})
                .text_color(if active {theme.studio.accent_text} else {theme.studio.ink_2})
                .child(label).on_click(cx.listener(move |shell, _, _, cx| {
                    shell.podcasts.term.clear();
                    shell.podcasts.genre = (!active).then_some(id);
                    shell.discover_podcasts(cx);
                }))
        })))
        .child(div().mt(px(16.)).typeset(20., 26., FontWeight::SEMIBOLD).text_color(theme.studio.ink).child(title))
        .children(shell.podcasts.loading.then(|| div().text_color(theme.studio.ink_3).child("Loading shows…")))
        .children((!shell.podcasts.loading && shell.podcasts.shows.is_empty()).then(||
            div().text_color(theme.studio.ink_3).child("No shows to display.")))
        .children((!shell.podcasts.loading).then(|| div().flex().flex_col().gap(px(10.))
            .children(shell.podcasts.shows.iter().enumerate().map(|(index, (show, cover))| {
                let id = show.id;
                let direct = show.feed_url.clone();
                let country = directory::country_code(&shell.settings.podcast_country)
                    .unwrap_or_else(crate::library::podcast_country);
                let subscribed = direct.as_ref().is_some_and(|feed| shell.settings.podcast_channels.iter().any(|item| item.url == *feed))
                    || shell.settings.podcast_channels.iter().any(|item| item.title == show.title && item.author == show.author);
                div().flex().items_center().gap(px(14.)).py(px(6.)).w_full()
                    .child(div().w(px(24.)).text_right().text_color(theme.studio.ink_3).typeset(12., 18., FontWeight::NORMAL).child((index+1).to_string()))
                    .child(artwork(cover.as_deref(), 56., 9., icons::RADIO, theme))
                    .child(div().min_w_0().flex_1()
                        .child(div().truncate().typeset(16., 21., FontWeight::SEMIBOLD).text_color(theme.studio.ink).child(show.title.clone()))
                        .child(div().truncate().typeset(13., 19., FontWeight::NORMAL).text_color(theme.studio.ink_3)
                            .child([show.author.clone(), show.episode_count.map(|count| super::views::count(count as usize, "episode"))]
                                .into_iter().flatten().collect::<Vec<_>>().join(" · "))))
                    .child(pill(("podcast-directory-subscribe", index), if subscribed {"Subscribed"} else {"Subscribe"}, icons::PLUS, !subscribed, theme)
                        .rounded_full().when(!enabled || subscribed || shell.podcasts.job.is_some(), |el| el.opacity(0.55))
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            if subscribed { return; }
                            let direct = direct.clone();
                            let country = country.clone();
                            shell.manage_podcasts(move |folder, _| {
                                let url = match direct { Some(url) => url, None => podcasts::directory_feed(id, &country)? };
                                Ok((vec![podcasts::subscribe(&url, false, &folder)?], 0))
                            }, cx);
                        })))
            }))))
        .into_any_element()
}
