use std::time::Duration;

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, MouseButton, Pixels, Task};

use super::{player_bar, Menu, Shell};
use crate::{
    assets::icons,
    library::Track,
    theme::Theme,
    ui::{icon, tracked, StudioStyled as _},
};

#[derive(Clone, Copy)]
pub(super) enum Region {
    Strip,
    Popover,
}

#[derive(Default)]
pub(super) struct Hover {
    strip: bool,
    popover: bool,
    open: bool,
    timer: Option<Task<()>>,
}

impl Hover {
    pub(super) fn dismiss(&mut self) -> bool {
        let visible = self.open;
        *self = Self::default();
        visible
    }
}

impl Shell {
    pub(super) fn set_pipeline_hover(
        &mut self,
        region: Region,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.pipeline;
        match region {
            Region::Strip => state.strip = hovered,
            Region::Popover => state.popover = hovered,
        }
        state.timer = None;
        let should_open = state.strip || state.popover;
        if state.open == should_open {
            return;
        }
        let delay = Duration::from_millis(if should_open { 120 } else { 200 });
        state.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |shell, cx| {
                shell.pipeline.open = should_open && shell.track().is_some();
                cx.notify();
            });
        }));
    }
}

fn channel_label(channels: u16) -> String {
    match channels {
        1 => "Mono".into(),
        2 => "Stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        count => format!("{count} channels"),
    }
}

fn khz(rate: u32) -> String {
    format!("{} kHz", f64::from(rate) / 1000.)
}

fn pipeline_badge(track: &Track) -> Option<&'static str> {
    match player_bar::quality_name(track) {
        Some("Hi-Res") if track.bit_depth.is_some_and(|bits| bits >= 24) => Some("Hi-Res 24-bit"),
        badge => badge,
    }
}

pub(super) fn render(
    shell: &Shell,
    theme: &Theme,
    viewport_height: Pixels,
    cx: &mut Context<Shell>,
) -> Option<AnyElement> {
    let pinned = shell.menu == Some(Menu::Pipeline);
    if shell.playlist_ui.is_open() || (!pinned && (!shell.pipeline.open || shell.menu.is_some())) {
        return None;
    }
    let track = shell.track()?;
    let volume = shell.player.volume;
    let info = shell
        .player
        .output
        .as_ref()
        .and_then(|output| output.info());
    let rate = if shell.player.reference {
        Some(48_000)
    } else {
        info.map(|output| output.rate)
    };
    let channel_change = track
        .channels
        .zip(info.map(|output| output.channels))
        .filter(|(source, target)| u16::from(*source) != *target);
    let sample_rate_change = track
        .sample_rate
        .zip(rate)
        .filter(|(source, target)| source != target);
    let mut file_figures = vec![player_bar::figures(track)];
    file_figures.extend(track.bitrate_kbps.map(|kbps| {
        if kbps >= 1000 {
            format!("{:.2} Mb/s", f64::from(kbps) / 1000.)
        } else {
            format!("{kbps} kb/s")
        }
    }));
    file_figures.extend(
        track
            .channels
            .map(|channels| channel_label(u16::from(channels))),
    );
    let file_figures = file_figures
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let output_figures = rate
        .map(khz)
        .into_iter()
        .chain(info.map(|output| channel_label(output.channels)))
        .collect::<Vec<_>>()
        .join(" · ");
    let shift = shell.output_options(false).shift;
    let eq = shell.player_controls.eq.is_enabled();

    let mut cards = div().flex().flex_col().gap(px(8.)).child(card(
        icons::FILE_SEARCH,
        "Your file",
        pipeline_badge(track).map(|label| badge(label, true, theme)),
        None,
        if track.lossless() {
            "Everything that was recorded is there: nothing was removed to save space."
        } else if player_bar::quality_name(track) == Some("DSD") {
            "Your source uses Direct Stream Digital."
        } else {
            "These are the audio details reported by the source file."
        }
        .to_owned(),
        file_figures,
        theme,
    ));
    if let Some((source, target)) = sample_rate_change {
        cards = cards.child(card(
            icons::AUDIO_WAVEFORM,
            "Sample rate conversion",
            None,
            None,
            "WaveFlow adapts the sample rate to the output device.".into(),
            format!("{} → {}", khz(source), khz(target)),
            theme,
        ));
    }
    if let Some((source, target)) = channel_change {
        cards = cards.child(card(
            icons::MONITOR_SPEAKER,
            "Channel mapping",
            None,
            None,
            "WaveFlow maps the source channels to the output layout.".into(),
            format!(
                "{} → {}",
                channel_label(u16::from(source)),
                channel_label(target)
            ),
            theme,
        ));
    }
    if eq {
        cards = cards.child(card(
            icons::SLIDERS_HORIZONTAL,
            "Equaliser",
            None,
            None,
            "WaveFlow adjusts the selected frequency bands.".into(),
            shell.settings.eq_preset.clone(),
            theme,
        ));
    }
    if volume != 100 {
        cards = cards.child(card(
            icons::VOLUME_2,
            "Volume",
            Some(badge("Only the volume changes", false, theme)),
            None,
            if volume == 0 {
                "WaveFlow is muted.".into()
            } else {
                format!("WaveFlow turns the sound down to {volume} % before sending it.")
            },
            format!("{volume} %"),
            theme,
        ));
    }
    if shift.speed != 1. || shift.semitones != 0. {
        cards = cards.child(card(
            icons::GAUGE,
            "Playback speed and pitch",
            None,
            None,
            "WaveFlow adjusts the speed or pitch before sending the audio.".into(),
            format!("{}× · {:+} semitones", shift.speed, shift.semitones),
            theme,
        ));
    }
    cards = cards.child(card(
        icons::MONITOR_SPEAKER,
        "Output",
        None,
        info.map(|output| output.name.clone()),
        if info.is_some() || shell.player.reference {
            "Shared mode: your system mixes WaveFlow with the computer’s other sounds."
        } else {
            "No active output information. Start playing to see the device and format."
        }
        .into(),
        output_figures,
        theme,
    ));

    let popup = div()
        .id("audio-pipeline-popover")
        .absolute()
        .right(px(16.))
        .bottom(px(32.))
        .w(px(352.))
        .max_h((viewport_height - px(56.)).max(px(160.)))
        .p(px(16.))
        .overflow_y_scroll()
        .occlude()
        .rounded(px(16.))
        .shadow_lg()
        .border_1()
        .border_color(theme.studio.line)
        .bg(theme.studio.canvas)
        .on_hover(cx.listener(|shell, hovered: &bool, _, cx| {
            shell.set_pipeline_hover(Region::Popover, *hovered, cx)
        }))
        .on_mouse_down_out(
            cx.listener(|shell, event: &gpui::MouseDownEvent, window, cx| {
                if shell.menu == Some(Menu::Pipeline)
                    && event.button == MouseButton::Left
                    && event.position.y < window.viewport_size().height - px(24.)
                {
                    shell.menu = None;
                    shell.pipeline.dismiss();
                    cx.notify();
                }
            }),
        )
        .child(div().mb(px(12.)).child(tracked(
            "FROM YOUR FILE TO YOUR EARS",
            1.,
            theme.studio.ink_3,
            12.,
            16.,
            FontWeight::BOLD,
        )))
        .child(cards);
    Some(gpui::deferred(popup).into_any_element())
}

fn badge(label: &'static str, quality: bool, theme: &Theme) -> Div {
    let (background, ink) = if quality {
        (theme.accent_mode(5, 5), super::WHITE)
    } else if theme.mode() == crate::theme::ThemeMode::Dark {
        (gpui::rgb(0x18313a), gpui::rgb(0x00beff))
    } else {
        (gpui::rgb(0xe0f2fe), gpui::rgb(0x075985))
    };
    div()
        .flex_shrink_0()
        .px(px(8.))
        .rounded_full()
        .bg(background)
        .text_color(ink)
        .typeset(10., 18., FontWeight::SEMIBOLD)
        .child(label)
}

#[allow(clippy::too_many_arguments)]
fn card(
    glyph: &'static str,
    title: &'static str,
    tag: Option<Div>,
    subtitle: Option<String>,
    description: String,
    figures: String,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .gap(px(12.))
        .rounded(px(12.))
        .border_1()
        .border_color(theme.studio.line)
        .bg(theme.zinc_mode(0, 8).opacity(0.33))
        .px(px(12.))
        .py(px(12.))
        .child(
            div()
                .mt(px(2.))
                .text_color(theme.studio.ink_3)
                .child(icon(glyph, 16.)),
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
                        .flex()
                        .items_center()
                        .when(title != "Your file", |row| row.justify_between())
                        .gap(px(8.))
                        .text_color(theme.studio.ink)
                        .typeset(14., 20., FontWeight::BOLD)
                        .child(div().min_w_0().truncate().child(title))
                        .children(tag),
                )
                .children(subtitle.map(|subtitle| {
                    div()
                        .truncate()
                        .typeset(12., 16., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_2)
                        .child(subtitle)
                }))
                .child(
                    div()
                        .typeset(12., 19., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_2)
                        .child(description),
                )
                .children((!figures.is_empty()).then(|| {
                    div()
                        .typeset(11., 16., FontWeight::NORMAL)
                        .text_color(theme.studio.ink_3)
                        .child(figures)
                })),
        )
}
