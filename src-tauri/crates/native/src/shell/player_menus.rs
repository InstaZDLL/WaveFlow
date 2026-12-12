use super::{Menu, Shell};
use crate::{
    assets::icons,
    audio,
    library::Settings,
    theme::Theme,
    ui::{icon, icon_button, StudioStyled as _},
};
use gpui::{div, prelude::*, px, Context, Div, FontWeight, Stateful};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use waveflow_core::playback::{
    equalizer::{preset_gains, EqShared},
    stretch::TimeShift,
};

const SPEEDS: [f32; 5] = [0.75, 1., 1.25, 1.5, 2.];
const PRESETS: [(&str, &str); 5] = [
    ("flat", "Flat"),
    ("bass_booster", "Bass booster"),
    ("rock", "Rock"),
    ("spoken_word", "Spoken word"),
    ("treble_booster", "Treble booster"),
];

#[derive(Default, Clone, Copy)]
pub(super) enum Sleep {
    #[default]
    Off,
    Deadline(Instant),
    TrackEnd(usize),
}

pub(super) struct Controls {
    pub(super) eq: Arc<EqShared>,
    pub(super) sleep: Sleep,
    pub(super) loop_a: Option<(usize, u64)>,
    pub(super) loop_b: Option<u64>,
    pub(super) devices: Vec<audio::DeviceInfo>,
    loading: bool,
    error: Option<String>,
    presets_open: bool,
}

impl Controls {
    pub(super) fn new(settings: &Settings) -> Self {
        let eq = Arc::new(EqShared::new());
        eq.set_enabled(settings.eq_enabled);
        eq.set_all_bands_db(&preset_gains(&settings.eq_preset).unwrap_or([0.; 6]));
        Self {
            eq,
            sleep: Sleep::Off,
            loop_a: None,
            loop_b: None,
            devices: vec![],
            loading: false,
            error: None,
            presets_open: false,
        }
    }

    pub(super) fn reset_loop(&mut self) {
        self.loop_a = None;
        self.loop_b = None;
    }
}

fn speed(settings: &Settings) -> f32 {
    settings
        .playback_speed
        .filter(|r| (0.5..=2.).contains(r))
        .unwrap_or(1.)
}

impl Shell {
    pub(super) fn output_options(&self, live: bool) -> audio::Options {
        audio::Options {
            device_id: self.settings.output_device.clone(),
            shift: TimeShift {
                speed: if live { 1. } else { speed(&self.settings) },
                keep_pitch: self.settings.keep_pitch.unwrap_or(true),
                semitones: if live {
                    0.
                } else {
                    f32::from(self.settings.transpose.clamp(-12, 12))
                },
            },
            eq: self.player_controls.eq.clone(),
            spectrum: self.immersive.is_some() && self.settings.immersive_spectrum.unwrap_or(true),
        }
    }

    pub(super) fn toggle_device_menu(&mut self, cx: &mut Context<Self>) {
        self.toggle_menu(Menu::Device, cx);
        if self.menu != Some(Menu::Device) || self.player_controls.loading {
            return;
        }
        self.player_controls.loading = true;
        self.player_controls.error = None;
        cx.spawn(async move |shell, cx| {
            let result = cx
                .background_executor()
                .spawn(async { audio::output_devices() })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                shell.player_controls.loading = false;
                match result {
                    Ok(devices) => shell.player_controls.devices = devices,
                    Err(error) => shell.player_controls.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_output(&mut self, selected: Option<String>, cx: &mut Context<Self>) {
        self.menu = None;
        if self.settings.output_device != selected {
            self.settings.output_device = selected;
            self.save();
            self.restart_output(cx);
        }
        cx.notify();
    }

    fn restart_output(&mut self, cx: &mut Context<Self>) {
        if self.player.remote.is_some() {
            self.restart_server_song(self.player.position_ms, self.player.playing);
        } else if let Some(episode) = self.player.podcast.clone() {
            self.start_podcast(episode, self.player.position_ms, self.player.playing, cx);
            return;
        }
        if let Some(station) = self.player.radio.clone() {
            if self.player.playing {
                self.play_station(station, cx);
            }
        } else if self.player.current().is_some() {
            let position = self
                .player
                .output
                .as_ref()
                .map_or(self.player.position_ms, |out| out.position())
                .min(self.player.duration_ms);
            self.start_track(self.player.cursor, position, self.player.playing);
        }
        cx.notify();
    }

    pub(super) fn change_shift(
        &mut self,
        rate: Option<f32>,
        pitch: bool,
        delta: i8,
        cx: &mut Context<Self>,
    ) {
        if self.player.radio.is_some() {
            return;
        }
        if let Some(rate) = rate {
            self.settings.playback_speed = Some(rate);
        }
        if pitch {
            self.settings.keep_pitch = Some(!self.settings.keep_pitch.unwrap_or(true));
        }
        if delta != 0 {
            self.settings.transpose =
                (self.settings.transpose.clamp(-12, 12) + delta).clamp(-12, 12);
        }
        self.save();
        self.restart_output(cx);
    }

    fn cycle_loop(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.player.current() else {
            return;
        };
        let now = self.player.position_ms;
        match (self.player_controls.loop_a, self.player_controls.loop_b) {
            (Some(_), Some(_)) => self.player_controls.reset_loop(),
            (Some((id, a)), None) if id == track && now >= a.saturating_add(300) => {
                self.player_controls.loop_b = Some(now);
            }
            (Some((id, _)), None) if id == track => {
                self.notice = Some("Choose point B at least 0.3 s after A.".into());
            }
            _ => self.player_controls.loop_a = Some((track, now)),
        }
        cx.notify();
    }
}

pub(super) fn devices(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Div {
    let controls = &shell.player_controls;
    let selected = shell.settings.output_device.as_deref();
    let known = controls
        .devices
        .iter()
        .find(|d| Some(d.id.to_string().as_str()) == selected);
    let device = known.or_else(|| controls.devices.iter().find(|d| d.system_default));
    let heading = device.map_or("System default", |d| d.name.as_str());
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(9.))
                .p(px(9.))
                .bg(theme.studio.accent_soft)
                .rounded(px(7.))
                .text_color(theme.studio.accent_text)
                .child(icon(icons::VOLUME_2, 15.))
                .child(div().truncate().child(heading.to_owned())),
        )
        .child(device_row(
            "system-device".into(),
            "System default".into(),
            "Follows the operating system".into(),
            selected.is_none(),
            None,
            theme,
            cx,
        ))
        .children(
            controls
                .loading
                .then(|| caption("Finding output devices…", theme)),
        )
        .children(
            controls
                .error
                .as_ref()
                .map(|error| caption(error.clone(), theme)),
        )
        .children(
            (selected.is_some() && known.is_none() && !controls.loading).then(|| {
                caption(
                    "Preferred output is unavailable. Using the system default.",
                    theme,
                )
            }),
        )
        .child(
            div()
                .id("audio-outputs")
                .max_h(px(340.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(
                    controls
                        .devices
                        .iter()
                        .filter(|d| d.id.id() != "default")
                        .map(|d| {
                            let id = d.id.to_string();
                            let active = selected == Some(id.as_str());
                            device_row(
                                id.clone(),
                                d.name.clone(),
                                d.format
                                    .clone()
                                    .unwrap_or_else(|| "Capabilities unavailable".into()),
                                active,
                                Some(id),
                                theme,
                                cx,
                            )
                        }),
                ),
        )
}

fn device_row(
    id: String,
    name: String,
    info: String,
    active: bool,
    output: Option<String>,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let hover = theme.studio.tone_strong;
    div()
        .id(gpui::SharedString::from(id))
        .px(px(9.))
        .py(px(7.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |el| el.bg(hover))
        .text_color(if active {
            theme.studio.accent_text
        } else {
            theme.studio.ink
        })
        .child(icon(icons::MONITOR_SPEAKER, 15.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().truncate().child(name))
                .child(caption(info, theme)),
        )
        .children(active.then(|| div().text_color(theme.studio.accent_text).child("✓")))
        .on_click(cx.listener(move |shell, _, _, cx| shell.select_output(output.clone(), cx)))
}

pub(super) fn more(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    let settings = &shell.settings;
    let controls = &shell.player_controls;
    let rate = speed(settings);
    let live = shell.player.radio.is_some();
    let local = shell.player.current().is_some();
    let current_preset = PRESETS
        .iter()
        .find(|(key, _)| *key == settings.eq_preset)
        .map_or("Flat", |p| p.1);
    let loop_name = match (controls.loop_a, controls.loop_b) {
        (Some((_, a)), Some(b)) => format!(
            "{} – {} · Clear",
            super::Player::clock(a),
            super::Player::clock(b)
        ),
        (Some((_, a)), None) => format!("A {} · Set B", super::Player::clock(a)),
        _ => String::from("Set A"),
    };
    let sleep_state = match controls.sleep {
        Sleep::Off => None,
        Sleep::Deadline(at) => Some(format!(
            "Pauses in {} min",
            at.saturating_duration_since(Instant::now())
                .as_secs()
                .div_ceil(60)
        )),
        Sleep::TrackEnd(_) => Some("Pauses at the end of this track".into()),
    };
    div()
        .id("playback-menu-scroll")
        .max_h(px(610.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .child(
            section(theme)
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(label("PLAYBACK SPEED", theme))
                        .child(
                            div()
                                .text_color(theme.studio.accent_text)
                                .child(format!("{rate}×")),
                        ),
                )
                .child(speed_rail(rate, !live, theme, cx))
                .child(
                    div()
                        .flex()
                        .gap(px(4.))
                        .children(SPEEDS.into_iter().enumerate().map(|(i, speed)| {
                            mini(
                                ("speed", i),
                                format!("{speed}×"),
                                rate == speed,
                                !live,
                                theme,
                            )
                            .when(!live, |el| {
                                el.on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.change_shift(Some(speed), false, 0, cx)
                                }))
                            })
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child("Keep pitch")
                        .child(
                            toggle("pitch-toggle", settings.keep_pitch.unwrap_or(true), theme)
                                .when(live, |el| el.opacity(0.5).cursor_default())
                                .when(!live, |el| {
                                    el.on_click(cx.listener(|shell, _, _, cx| {
                                        shell.change_shift(None, true, 0, cx)
                                    }))
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child("Transpose")
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    icon_button("transpose-down", icons::MINUS, 26., 14., theme)
                                        .bg(theme.studio.tone)
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.change_shift(None, false, -1, cx)
                                        })),
                                )
                                .child(
                                    div()
                                        .w(px(24.))
                                        .text_center()
                                        .child(settings.transpose.clamp(-12, 12).to_string()),
                                )
                                .child(
                                    icon_button("transpose-up", icons::PLUS, 26., 14., theme)
                                        .bg(theme.studio.tone)
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.change_shift(None, false, 1, cx)
                                        })),
                                ),
                        ),
                ),
        )
        .child(
            section(theme)
                .child(label("EQUALISER", theme))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child("Enable EQ")
                        .child(toggle("eq-toggle", settings.eq_enabled, theme).on_click(
                            cx.listener(|shell, _, _, cx| {
                                shell.settings.eq_enabled = !shell.settings.eq_enabled;
                                shell
                                    .player_controls
                                    .eq
                                    .set_enabled(shell.settings.eq_enabled);
                                shell.save();
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    super::topbar::menu_row("eq-presets", current_preset, theme)
                        .border_1()
                        .border_color(theme.studio.line)
                        .flex()
                        .justify_between()
                        .child(icon(icons::CHEVRON_DOWN, 13.))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.player_controls.presets_open =
                                !shell.player_controls.presets_open;
                            cx.notify();
                        })),
                )
                .children(controls.presets_open.then(|| {
                    div().children(PRESETS.into_iter().map(|(key, name)| {
                        super::topbar::menu_row(key, name, theme).on_click(cx.listener(
                            move |shell, _, _, cx| {
                                if let Some(gain) = preset_gains(key) {
                                    shell.settings.eq_preset = key.to_owned();
                                    shell.player_controls.eq.set_all_bands_db(&gain);
                                    shell.save();
                                }
                                shell.player_controls.presets_open = false;
                                cx.notify();
                            },
                        ))
                    }))
                })),
        )
        .child(
            section(theme).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("A–B loop")
                    .child(
                        mini(
                            "ab-loop",
                            loop_name,
                            controls.loop_a.is_some(),
                            local,
                            theme,
                        )
                        .when(local, |el| {
                            el.on_click(cx.listener(|shell, _, _, cx| shell.cycle_loop(cx)))
                        }),
                    ),
            ),
        )
        .child(
            section(theme)
                .child(label("SLEEP TIMER", theme))
                .children(
                    [&[5u64, 15, 30][..], &[45u64, 60, 90][..]]
                        .into_iter()
                        .map(|row| {
                            div()
                                .flex()
                                .gap(px(5.))
                                .children(row.iter().copied().map(|minutes| {
                                    mini(
                                        ("sleep", minutes),
                                        format!("{minutes} min"),
                                        false,
                                        true,
                                        theme,
                                    )
                                    .on_click(cx.listener(
                                        move |shell, _, _, cx| {
                                            shell.player_controls.sleep = Sleep::Deadline(
                                                Instant::now() + Duration::from_secs(minutes * 60),
                                            );
                                            cx.notify();
                                        },
                                    ))
                                }))
                        }),
                )
                .child(
                    mini(
                        "sleep-track",
                        "At end of current track",
                        matches!(controls.sleep, Sleep::TrackEnd(_)),
                        local,
                        theme,
                    )
                    .when(local, |el| {
                        el.on_click(cx.listener(|shell, _, _, cx| {
                            if let Some(track) = shell.player.current() {
                                shell.player_controls.sleep = Sleep::TrackEnd(track);
                                cx.notify();
                            }
                        }))
                    }),
                )
                .children(sleep_state.map(|state| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(5.))
                        .child(caption(state, theme))
                        .child(mini("sleep-cancel", "Cancel", false, true, theme).on_click(
                            cx.listener(|shell, _, _, cx| {
                                shell.player_controls.sleep = Sleep::Off;
                                cx.notify();
                            }),
                        ))
                })),
        )
        .child(div().p(px(8.)).child(
            super::topbar::menu_row("more-now-playing", "Now playing", theme).on_click(
                cx.listener(|shell, _, _, cx| shell.toggle_panel(super::Panel::NowPlaying, cx)),
            ),
        ))
}

fn speed_rail(rate: f32, enabled: bool, theme: &Theme, cx: &mut Context<Shell>) -> Stateful<Div> {
    let bounds = gpui::ScrollHandle::new();
    let fraction = ((rate - 0.5) / 1.5).clamp(0., 1.);
    div()
        .id("speed-rail")
        .track_scroll(&bounds)
        .w_full()
        .h(px(14.))
        .flex()
        .items_center()
        .when(!enabled, |el| el.opacity(0.5))
        .when(enabled, |el| {
            el.cursor_pointer().on_click(cx.listener(
                move |shell, event: &gpui::ClickEvent, _, cx| {
                    let area = bounds.bounds();
                    if area.size.width > px(0.) {
                        let f =
                            ((event.position().x - area.origin.x) / area.size.width).clamp(0., 1.);
                        shell.change_shift(
                            Some((0.5 + f * 1.5).mul_add(20., 0.).round() / 20.),
                            false,
                            0,
                            cx,
                        );
                    }
                },
            ))
        })
        .child(
            div()
                .relative()
                .h(px(5.))
                .w_full()
                .rounded_full()
                .bg(theme.studio.line_strong)
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(fraction))
                        .rounded_full()
                        .bg(theme.studio.accent),
                )
                .child(
                    div()
                        .absolute()
                        .left(gpui::relative(fraction))
                        .top(px(-3.))
                        .ml(px(-5.))
                        .size(px(11.))
                        .rounded_full()
                        .bg(theme.studio.accent),
                ),
        )
}

fn section(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(10.))
        .py(px(11.))
        .border_b_1()
        .border_color(theme.studio.line)
}

fn label(text: &'static str, theme: &Theme) -> Div {
    div()
        .typeset(12., 17., FontWeight::BOLD)
        .text_color(theme.studio.ink_3)
        .child(text)
}

fn caption(text: impl Into<gpui::SharedString>, theme: &Theme) -> Div {
    div()
        .typeset(11., 15., FontWeight::NORMAL)
        .text_color(theme.studio.ink_3)
        .child(text.into())
}

fn mini(
    id: impl Into<gpui::ElementId>,
    text: impl Into<gpui::SharedString>,
    active: bool,
    enabled: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let hover = theme.studio.tone_strong;
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .h(px(27.))
        .px(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .typeset(11., 16., FontWeight::SEMIBOLD)
        .bg(if active {
            theme.studio.accent
        } else {
            theme.studio.tone
        })
        .text_color(if active {
            super::WHITE
        } else {
            theme.studio.ink
        })
        .when(enabled, |el| {
            el.cursor_pointer().hover(move |el| el.bg(hover))
        })
        .when(!enabled, |el| el.cursor_default().opacity(0.48))
        .child(text.into())
}

fn toggle(id: &'static str, active: bool, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(38.))
        .h(px(21.))
        .px(px(3.))
        .rounded_full()
        .cursor_pointer()
        .flex()
        .items_center()
        .when(active, |el| el.justify_end())
        .bg(if active {
            theme.studio.accent
        } else {
            theme.zinc_mode(3, 7)
        })
        .child(div().size(px(15.)).rounded_full().bg(super::WHITE))
}
