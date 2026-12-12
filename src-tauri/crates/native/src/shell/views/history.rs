use chrono::{DateTime, Datelike, Local, NaiveDate};
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, MouseButton};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use super::super::{
    artist_links,
    remote_music::{self, HistoryRow},
    Player, Shell, ViewId,
};
use crate::{
    assets::icons,
    library::Settings,
    online::server::catalogue::Route,
    profile_migration::{history_db, History as SavedHistory, Play, DATABASE_ENTRY},
    theme::Theme,
    ui::{cover, icon, icon_button, pill, tracked, StudioStyled as _},
};

const PAGE_SIZE: usize = 100;

#[derive(Default)]
pub(in crate::shell) struct History {
    data: SavedHistory,
    store: Option<history_db::Store>,
    pending: Vec<Play>,
    storage_error: Option<String>,
    heard_ms: u64,
    credited: bool,
    days: Option<i64>,
    month: Option<(i32, u32)>,
    pages: usize,
}

impl History {
    fn path(settings: &Settings) -> Option<PathBuf> {
        (!settings.transient).then(|| settings.path()).flatten()
    }

    pub(in crate::shell) fn load(settings: &Settings) -> Self {
        let mut history = Self {
            pages: 1,
            ..Self::default()
        };
        if let Some(path) = Self::path(settings).filter(|path| {
            path.with_file_name(DATABASE_ENTRY).exists()
                || path.with_file_name(history_db::LEGACY_FILE).exists()
                || !settings.recent.is_empty()
        }) {
            match history_db::Store::open(&path, &settings.recent) {
                Ok((store, data)) => {
                    history.store = Some(store);
                    history.data = data;
                }
                Err(error) => {
                    history.data =
                        history_db::read_legacy(&path, &settings.recent).unwrap_or_default();
                    history.storage_error =
                        Some(format!("Could not open listening history: {error:#}"));
                }
            }
        }
        history
    }

    pub(in crate::shell) fn begin_play(&mut self) {
        self.heard_ms = 0;
        self.credited = false;
    }

    pub(in crate::shell) fn snapshot(&self) -> SavedHistory {
        self.data.clone()
    }

    fn record(&mut self, settings: &Settings, event: Play) -> anyhow::Result<()> {
        self.data.events.push(event.clone());
        let Some(path) = Self::path(settings) else {
            return Ok(());
        };
        self.pending.push(event);
        let result = self.flush(&path);
        self.storage_error = result
            .as_ref()
            .err()
            .map(|error| format!("Could not save listening history: {error:#}"));
        result
    }

    fn flush(&mut self, path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(store) = &mut self.store {
            if let Err(error) = store.append(&self.pending) {
                self.store = None;
                return Err(error);
            }
        } else {
            let (mut store, mut data) = history_db::Store::open(path, &self.data.undated)?;
            store.append(&self.pending)?;
            data.events.append(&mut self.pending);
            self.data = data;
            self.store = Some(store);
        }
        self.pending.clear();
        Ok(())
    }

    pub(in crate::shell) fn smart_plays(
        &self,
    ) -> BTreeMap<&std::path::Path, crate::imported_smart::Plays> {
        let mut index = BTreeMap::<_, crate::imported_smart::Plays>::new();
        for event in &self.data.events {
            let plays = index.entry(event.path.as_path()).or_default();
            plays.count += 1;
            plays.latest = plays.latest.max(event.ts);
        }
        index
    }
}

impl Shell {
    pub(in crate::shell) fn credit_history(&mut self, elapsed: u64, ended: bool) {
        if self.player.reference || !self.player.playing || self.listening_history.credited {
            return;
        }
        let Some(track) = self
            .player
            .current()
            .and_then(|id| self.library.tracks.get(id))
        else {
            return;
        };
        let length = track.duration;
        self.listening_history.heard_ms = self.listening_history.heard_ms.saturating_add(elapsed);
        if self.listening_history.heard_ms < 15_000
            && !(ended && length > 0 && self.listening_history.heard_ms >= length / 2)
        {
            return;
        }
        let event = Play {
            path: track.path.clone(),
            ts: chrono::Utc::now().timestamp_millis(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration: length,
            listened_ms: Some(self.listening_history.heard_ms),
            completed: ended,
            skipped: false,
        };
        self.listening_history.credited = true;
        if self
            .listening_history
            .record(&self.settings, event)
            .is_err()
        {
            self.notice = self.listening_history.storage_error.clone();
        }
        if self.settings.playlists.iter().any(|list| {
            list.smart
                .as_ref()
                .is_some_and(|rule| rule.imported.is_some() || rule.custom.is_some())
        }) {
            self.refresh_smart_playlists();
        }
    }
}

pub(super) fn liked(
    shell: &Shell,
    theme: &Theme,
    height: f32,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let mut ids = shell.library.matching_paths(&shell.settings.liked);
    ids.reverse();
    let queue = Arc::new(ids);
    let header = heading(
        "COLLECTION",
        "Liked tracks",
        super::count(queue.len(), "track"),
        icons::HEART_FILLED,
        gpui::rgb(0xf6339a),
        theme,
    );
    div()
        .flex()
        .flex_col()
        .gap(px(32.))
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap(px(16.))
                .child(header)
                .children(queue.first().copied().map(|first| {
                    let queue = queue.clone();
                    pill("play-all-liked", "Play all", icons::PLAY, true, theme)
                        .h(px(40.))
                        .px(px(16.))
                        .rounded(px(12.))
                        .bg(gpui::rgb(0xef2690))
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.player.shuffled = false;
                            shell.play_queue(queue.as_ref().clone(), first, cx);
                        }))
                })),
        )
        .child(if queue.is_empty() {
            super::empty(
                icons::HEART,
                "No liked tracks",
                "Tracks you like will appear here.",
                theme,
            )
            .into_any_element()
        } else {
            super::tracks::table(
                shell,
                queue,
                super::tracks::Layout::Liked,
                shell.player.panel.is_some(),
                height - 164.,
                theme,
                cx,
            )
        })
        .into_any_element()
}

pub(super) fn recent(
    shell: &Shell,
    width: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let history = &shell.listening_history;
    let today = Local::now().date_naive();
    let since = history
        .days
        .and_then(|days| today.checked_sub_signed(chrono::Duration::days(days - 1)));
    let mut months = BTreeMap::new();
    let mut recorded = HashSet::new();
    let mut entries = Vec::new();
    let mut dated = history
        .data
        .events
        .iter()
        .rev()
        .map(|event| {
            recorded.insert(event.path.as_path());
            (event.ts, Entry::Local(event))
        })
        .collect::<Vec<_>>();
    dated.extend(
        shell
            .server_history_rows()
            .into_iter()
            .map(|row| (row.played_at, Entry::Server(row))),
    );
    dated.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    for (at, entry) in dated {
        let Some(time) = DateTime::<chrono::Utc>::from_timestamp_millis(at)
            .map(|time| time.with_timezone(&Local))
        else {
            continue;
        };
        let month = (time.year(), time.month());
        *months.entry(month).or_insert(0_usize) += 1;
        if history.month.is_some_and(|selected| selected != month)
            || since.is_some_and(|day| time.date_naive() < day)
        {
            continue;
        }
        entries.push((time, entry));
    }
    let legacy = if history.month.is_none() && since.is_none() {
        history
            .data
            .undated
            .iter()
            .filter(|path| !recorded.contains(path.as_path()))
            .filter_map(|path| shell.library.track_at(path))
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    let total = entries.len();
    entries.truncate(PAGE_SIZE.saturating_mul(history.pages));
    let mut groups: Vec<(NaiveDate, Vec<(DateTime<Local>, Entry<'_>)>)> = Vec::new();
    for (time, play) in entries {
        let day = time.date_naive();
        if groups.last().is_none_or(|(date, _)| *date != day) {
            groups.push((day, vec![]));
        }
        groups
            .last_mut()
            .expect("The play has a date group")
            .1
            .push((time, play));
    }
    let shown = groups.iter().map(|(_, plays)| plays.len()).sum::<usize>();
    let heading = heading(
        "HISTORY",
        "Listening history",
        format!("{} shown", super::count(shown, "play")),
        icons::CLOCK,
        gpui::rgb(0x559dff),
        theme,
    );
    let mut row_id = 0;
    let content = div()
        .flex_1()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(24.))
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .child(heading)
                .children(shell.server_client().map(|_| {
                    icon_button("refresh-server-history", icons::REFRESH_CW, 32., 16., theme)
                        .aria_label("Refresh server history")
                        .on_click(cx.listener(|shell, _, _, cx| shell.refresh_server_history(cx)))
                })),
        )
        .children(shell.server_client().and_then(|_| {
            remote_music::history_sync_status(shell, shell.server_music.history.cached, theme, cx)
        }))
        .children(shell.server_music.history.error.as_ref().map(|error| {
            div()
                .typeset(13., 19., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(format!("Server history · {error}"))
        }))
        .children(history.storage_error.as_ref().map(|error| {
            div()
                .typeset(13., 19., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(error.clone())
        }))
        .child(
            div().flex().flex_wrap().gap(px(8.)).children(
                [
                    ("All", None),
                    ("7 days", Some(7)),
                    ("30 days", Some(30)),
                    ("90 days", Some(90)),
                    ("1 year", Some(365)),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (label, days))| {
                    let active = days == history.days && history.month.is_none();
                    div()
                        .id(("history-period", i))
                        .cursor_pointer()
                        .px(px(12.))
                        .rounded_full()
                        .typeset(12., 28., FontWeight::SEMIBOLD)
                        .bg(if active {
                            theme.studio.accent
                        } else {
                            theme.studio.tone_strong
                        })
                        .text_color(if active {
                            super::super::WHITE
                        } else {
                            theme.studio.ink_2
                        })
                        .child(label)
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.listening_history.days = days;
                            shell.listening_history.month = None;
                            shell.listening_history.pages = 1;
                            shell.view_scroll.set_offset(gpui::point(px(0.), px(0.)));
                            cx.notify();
                        }))
                }),
            ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .children(
                    (shown == 0 && legacy.is_empty() && !shell.server_music.history.loading).then(
                        || {
                            super::empty(
                                icons::CLOCK,
                                "No plays in this period",
                                "Play a track to start your listening history.",
                                theme,
                            )
                        },
                    ),
                )
                .children(shell.server_music.history.loading.then(|| {
                    div()
                        .typeset(13., 19., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child("Loading server history…")
                }))
                .children(groups.into_iter().map(|(day, plays)| {
                    let label = if day == today {
                        "Today".to_owned()
                    } else if today.pred_opt() == Some(day) {
                        "Yesterday".to_owned()
                    } else {
                        day.format("%A, %B %-d").to_string()
                    };
                    div()
                        .child(day_header(
                            label,
                            Some(super::count(plays.len(), "play")),
                            theme,
                        ))
                        .children(plays.into_iter().map(|(time, play)| {
                            row_id += 1;
                            play_row(shell, row_id, play, Some(time), theme, cx)
                        }))
                }))
                .children((!legacy.is_empty()).then(|| {
                    div()
                        .mt(px(16.))
                        .child(day_header(
                            "Earlier plays".into(),
                            Some("Date unavailable".into()),
                            theme,
                        ))
                        .children(legacy.into_iter().map(|id| {
                            let track = &shell.library.tracks[id];
                            row_id += 1;
                            play_row(
                                shell,
                                row_id,
                                Entry::Local(&Play {
                                    path: track.path.clone(),
                                    ts: 0,
                                    title: track.title.clone(),
                                    artist: track.artist.clone(),
                                    album: track.album.clone(),
                                    duration: track.duration,
                                    listened_ms: None,
                                    completed: false,
                                    skipped: false,
                                }),
                                None,
                                theme,
                                cx,
                            )
                        }))
                }))
                .children((shown < total).then(|| {
                    pill("history-more", "Show more", icons::PLUS, false, theme)
                        .mt(px(16.))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.listening_history.pages += 1;
                            cx.notify();
                        }))
                })),
        );
    div()
        .flex()
        .items_start()
        .gap(px(24.))
        .child(content)
        .children((months.len() > 1).then(|| timeline(months, history.month, width, theme, cx)))
        .into_any_element()
}

fn heading(
    kicker: &'static str,
    title: &'static str,
    subtitle: String,
    glyph: &'static str,
    tint: gpui::Rgba,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(24.))
        .min_w_0()
        .child(
            div()
                .size(px(96.))
                .rounded(px(16.))
                .flex_shrink_0()
                .bg(tint.opacity(0.14))
                .text_color(tint)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(glyph, 44.)),
        )
        .child(
            div()
                .min_w_0()
                .child(tracked(
                    kicker,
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
                        .child(title),
                )
                .child(
                    div()
                        .typeset(14., 20., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(subtitle),
                ),
        )
}

fn day_header(label: String, count: Option<String>, theme: &Theme) -> Div {
    div()
        .w_full()
        .px(px(12.))
        .h(px(30.))
        .flex()
        .items_center()
        .gap(px(10.))
        .bg(theme.studio.surface)
        .border_b_1()
        .border_color(theme.studio.line)
        .child(
            div()
                .text_color(theme.studio.ink)
                .typeset(14., 20., FontWeight::SEMIBOLD)
                .child(label),
        )
        .children(count.map(|count| {
            div()
                .typeset(11., 18., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(count)
        }))
}

fn timeline(
    months: BTreeMap<(i32, u32), usize>,
    selected: Option<(i32, u32)>,
    width: f32,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Div {
    let highest = months.values().copied().max().unwrap_or(1) as f32;
    div()
        .w(px(if width < 640. { 106. } else { 144. }))
        .flex_shrink_0()
        .pt(px(20.))
        .child(tracked(
            "TIMELINE",
            1.,
            theme.studio.ink_3,
            10.,
            16.,
            FontWeight::BOLD,
        ))
        .child(
            div()
                .id("history-timeline")
                .max_h(px(620.))
                .overflow_y_scroll()
                .mt(px(8.))
                .children(months.into_iter().rev().enumerate().filter_map(
                    |(index, ((year, month), count))| {
                        let date = NaiveDate::from_ymd_opt(year, month, 1)?;
                        Some(
                            div()
                                .id(("history-month", index))
                                .px(px(6.))
                                .py(px(8.))
                                .cursor_pointer()
                                .rounded(px(6.))
                                .when(selected == Some((year, month)), |el| {
                                    el.bg(theme.studio.tone_strong)
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(3.))
                                        .typeset(11., 16., FontWeight::SEMIBOLD)
                                        .text_color(theme.studio.ink_3)
                                        .child(date.format("%b %y").to_string().to_uppercase())
                                        .child(count.to_string()),
                                )
                                .child(
                                    div()
                                        .mt(px(4.))
                                        .w_full()
                                        .h(px(2.))
                                        .rounded_full()
                                        .bg(theme.studio.tone_strong)
                                        .child(
                                            div()
                                                .w(gpui::relative(count as f32 / highest))
                                                .h_full()
                                                .bg(theme.studio.accent),
                                        ),
                                )
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    let month = (year, month);
                                    shell.listening_history.month = (shell.listening_history.month
                                        != Some(month))
                                    .then_some(month);
                                    shell.listening_history.days = None;
                                    shell.listening_history.pages = 1;
                                    shell.view_scroll.set_offset(gpui::point(px(0.), px(0.)));
                                    cx.notify();
                                })),
                        )
                    },
                )),
        )
}

enum Entry<'a> {
    Local(&'a Play),
    Server(HistoryRow<'a>),
}

fn play_row(
    shell: &Shell,
    row: usize,
    entry: Entry<'_>,
    time: Option<DateTime<Local>>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let timestamp = time
        .map(|time| time.format("%I:%M %p").to_string())
        .unwrap_or("—".into());
    let tone = theme.studio.tone;
    let mut pending = false;
    let (id, server_song, artwork, playing, title, artist, album, duration) = match entry {
        Entry::Local(play) => {
            let id = shell.library.track_at(&play.path);
            let track = id.and_then(|id| shell.library.tracks.get(id));
            let artist = if let Some(track) = track {
                artist_links::credits("history-credit", &track.artist, theme, false, cx)
            } else {
                div()
                    .truncate()
                    .child(crate::library::credit_display(&play.artist))
            };
            let album = if let Some(album) = id.and_then(|id| shell.library.album_for(id)) {
                artist_links::link(
                    "history-album",
                    play.album.clone(),
                    ViewId::Album(album),
                    theme.studio.accent_text,
                    cx,
                )
                .into_any_element()
            } else {
                div().child(play.album.clone()).into_any_element()
            };
            (
                id,
                None,
                track.and_then(|track| track.cover.as_deref()),
                id.is_some() && shell.player.current() == id,
                track.map_or_else(|| play.title.clone(), |track| track.title.clone()),
                artist,
                album,
                Some(play.duration),
            )
        }
        Entry::Server(row) => {
            pending = row.pending;
            let song = row.song;
            let artist = song.map_or_else(div, |song| remote_music::player_artist(song, theme, cx));
            let album = if let Some((id, title)) =
                song.and_then(|song| song.album_id.as_ref().zip(song.album.as_ref()))
            {
                artist_links::link(
                    "history-server-album",
                    title.clone(),
                    ViewId::ServerMusic(Route::Album(id.clone())),
                    theme.studio.accent_text,
                    cx,
                )
                .into_any_element()
            } else {
                div()
                    .children(song.and_then(|song| song.album.clone()))
                    .into_any_element()
            };
            (
                None,
                song,
                song.and_then(|song| shell.server_cover(song)),
                song.is_some_and(|song| {
                    shell
                        .server_song()
                        .is_some_and(|playing| playing.id == song.id)
                }),
                song.map_or_else(
                    || "Unavailable server track".to_owned(),
                    |song| song.title.clone(),
                ),
                artist,
                album,
                song.map(|song| song.duration()),
            )
        }
    };
    div()
        .id(("history-row", row))
        .w_full()
        .h(px(56.))
        .flex()
        .items_center()
        .gap(px(16.))
        .px(px(12.))
        .border_b_1()
        .border_color(theme.studio.line.opacity(0.55))
        .when(playing, |el| el.bg(theme.studio.accent_soft))
        .when_some(id, |el, id| {
            el.cursor_pointer()
                .hover(move |style| style.bg(tone))
                .on_click(cx.listener(move |shell, event: &gpui::ClickEvent, _, cx| {
                    if shell.settings.single_click_play || event.click_count() >= 2 {
                        shell.play_queue(vec![id], id, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |shell, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        shell.track_menu(event.position, id, None, window, cx);
                    }),
                )
        })
        .when_some(
            server_song.filter(|_| !shell.settings.offline),
            |el, song| {
                let songs = Arc::new(vec![song.clone()]);
                el.cursor_pointer()
                    .hover(move |style| style.bg(tone))
                    .on_click(cx.listener(move |shell, event: &gpui::ClickEvent, _, cx| {
                        if shell.settings.single_click_play || event.click_count() >= 2 {
                            shell.play_server_songs(songs.clone(), 0, cx);
                        }
                    }))
            },
        )
        .child(cover(artwork, 40., 7., theme))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .typeset(14., 20., FontWeight::NORMAL)
                        .text_color(if playing {
                            theme.studio.accent_text
                        } else {
                            theme.studio.ink
                        })
                        .child(title),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .typeset(12., 16., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(artist)
                        .children(pending.then(|| div().flex_shrink_0().child("Waiting to sync"))),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .typeset(13., 18., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(album),
        )
        .child(
            div()
                .w(px(88.))
                .flex_shrink_0()
                .text_right()
                .typeset(12., 18., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(timestamp),
        )
        .child(
            div()
                .w(px(58.))
                .flex_shrink_0()
                .text_right()
                .typeset(12., 18., FontWeight::NORMAL)
                .text_color(theme.studio.ink_3)
                .child(duration.map_or_else(|| "—".into(), Player::clock)),
        )
        .into_any_element()
}
