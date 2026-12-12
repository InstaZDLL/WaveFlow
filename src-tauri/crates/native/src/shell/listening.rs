//! The full-window listening view and the shared controls for it and the
//! floating mini-player. Both act on the existing Shell playback session.

use std::{io::Cursor, path::PathBuf, sync::Arc};

use gpui::{
    div, img, linear_color_stop, linear_gradient, prelude::*, px, AnyElement, App, ClickEvent,
    Context, Div, FontWeight, Image, ImageFormat, ObjectFit, Rgba, ScrollHandle, Stateful,
    StyledImage, WeakEntity, Window,
};

use super::{lyrics_view, Player, Repeat, Shell, ViewId, WHITE};
use crate::{
    assets::icons,
    theme::{self, Theme},
    ui::{cover, icon, icon_button, StudioStyled as _},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ListeningTab {
    #[default]
    Lyrics,
    Queue,
    Tracklist,
}

impl ListeningTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lyrics => "Lyrics",
            Self::Queue => "Play queue",
            Self::Tracklist => "Tracklist",
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            Self::Lyrics => icons::MIC_VOCAL,
            Self::Queue => icons::LIST_MUSIC,
            Self::Tracklist => icons::LAYOUT_LIST,
        }
    }
}

pub(super) struct Immersive {
    pub tab: ListeningTab,
    pub panel: bool,
    pub fullscreen_at_open: bool,
    pub spectrum: gpui::Entity<super::spectrum::Spectrum>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ArtworkRequest {
    path: PathBuf,
    width: u32,
    height: u32,
}

#[derive(Default)]
pub(super) struct ArtworkStyle {
    requested: Option<ArtworkRequest>,
    pub image: Option<Arc<Image>>,
    pub mini_background: Option<Arc<Image>>,
}

impl Shell {
    pub(super) fn update_listening_art(&mut self, cx: &mut Context<Shell>) {
        let (width, height) = self.listening_size;
        let requested = self.playing_cover().map(|path| ArtworkRequest {
            path: path.to_path_buf(),
            width,
            height,
        });
        if self.artwork_style.requested == requested {
            return;
        }
        self.artwork_style = ArtworkStyle {
            requested: requested.clone(),
            ..ArtworkStyle::default()
        };
        let Some(request) = requested else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let source = request.clone();
            let art = cx
                .background_executor()
                .spawn(async move { artwork_style(&source) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.artwork_style.requested.as_ref() != Some(&request) {
                    return;
                }
                if let Some((image, mini)) = art {
                    shell.artwork_style.image = Some(image);
                    shell.artwork_style.mini_background = Some(mini);
                    if shell.player.reference {
                        println!("reference-art-ready");
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn open_immersive(
        &mut self,
        tab: ListeningTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.immersive.is_none() {
            let was_fullscreen = window.is_fullscreen();
            self.immersive = Some(Immersive {
                tab,
                panel: self.settings.immersive_panel(),
                fullscreen_at_open: was_fullscreen,
                spectrum: {
                    let source = cx.weak_entity();
                    cx.new(|_| super::spectrum::Spectrum::new(source))
                },
            });
            if let Some(output) = &self.player.output {
                output.set_spectrum(self.settings.immersive_spectrum.unwrap_or(true));
            }
            if !was_fullscreen && self.settings.immersive_fullscreen {
                window.toggle_fullscreen();
            }
        }
        self.menu = None;
        self.focus.focus(window, cx);
        self.update_listening_art(cx);
        cx.notify();
    }

    pub(super) fn close_immersive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.immersive.take() else {
            return;
        };
        if let Some(output) = &self.player.output {
            output.set_spectrum(false);
        }
        if window.is_fullscreen() != state.fullscreen_at_open {
            window.toggle_fullscreen();
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_immersive_spectrum(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.settings.immersive_spectrum.unwrap_or(true);
        self.settings.immersive_spectrum = Some(enabled);
        if let Some(output) = &self.player.output {
            output.set_spectrum(enabled && self.immersive.is_some());
        }
        if let Some(stage) = &mut self.immersive {
            let source = cx.weak_entity();
            stage.spectrum = cx.new(|_| super::spectrum::Spectrum::new(source));
        }
        self.save();
        cx.notify();
    }
}

fn artwork_style(request: &ArtworkRequest) -> Option<(Arc<Image>, Arc<Image>)> {
    use image::{
        imageops::{crop_imm, resize, FilterType},
        GenericImageView as _,
    };
    // Use a zoomed cover-fit box, like the Tauri precomputed canvas. Keep it
    // small enough to blur and upload once, independently of the lyric clock.
    let asset = image::ImageReader::open(&request.path)
        .ok()?
        .decode()
        .ok()?;
    let w = request.width.clamp(1, 192);
    let h = (w * request.height)
        .div_ceil(request.width.max(1))
        .clamp(1, 320);
    let (source_w, source_h) = asset.dimensions();
    let scale = (w as f32 / source_w as f32).max(h as f32 / source_h as f32) * 1.5;
    let covered_w = ((source_w as f32 * scale).round() as u32).max(w);
    let covered_h = ((source_h as f32 * scale).round() as u32).max(h);
    let bounded = asset.thumbnail(768, 768).into_rgba8();
    // Crop in source coordinates first so panoramic covers don't allocate
    // an enormous intermediate image just to crop it back down.
    let crop_w =
        ((bounded.width() as f64 * f64::from(w) / f64::from(covered_w)).round() as u32).max(1);
    let crop_h =
        ((bounded.height() as f64 * f64::from(h) / f64::from(covered_h)).round() as u32).max(1);
    let zoomed = crop_imm(
        &bounded,
        (bounded.width() - crop_w) / 2,
        (bounded.height() - crop_h) / 2,
        crop_w,
        crop_h,
    )
    .to_image();
    let sized = resize(&zoomed, w, h, FilterType::Triangle);
    let blurred = image::imageops::blur(&sized, 64. * w as f32 / request.width.max(1) as f32);

    let sample = asset
        .resize_exact(64, 64, FilterType::Triangle)
        .into_rgba8();
    let tint = dominant_tint(sample.pixels().step_by(4).map(|rgba| rgba.0));
    let mini = image::RgbImage::from_fn(96, 130, |x, y| {
        let t = (0.342 * 280. * x as f32 / 95. + 0.94 * 380. * y as f32 / 129.)
            / (0.342 * 280. + 0.94 * 380.);
        let opacity = if t <= 0.7 {
            1. - t / 0.7 * 0.55
        } else {
            0.45 - (t - 0.7) / 0.3 * 0.25
        };
        image::Rgb(tint.map(|channel| (f32::from(channel) * opacity).round() as u8))
    });
    Some((
        encoded_image(image::DynamicImage::ImageRgba8(blurred))?,
        encoded_image(image::DynamicImage::ImageRgb8(mini))?,
    ))
}

fn encoded_image(data: image::DynamicImage) -> Option<Arc<Image>> {
    let mut bytes = Cursor::new(Vec::new());
    data.write_to(&mut bytes, image::ImageFormat::Png).ok()?;
    Some(Arc::new(Image::from_bytes(
        ImageFormat::Png,
        bytes.into_inner(),
    )))
}

fn dominant_tint(pixels: impl IntoIterator<Item = [u8; 4]>) -> [u8; 3] {
    let mut count = 0;
    let mut totals = [0u32; 3];
    for [r, g, b, a] in pixels {
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        if a < 128 || (max - min < 24 && !(32..=224).contains(&max)) {
            continue;
        }
        count += 1;
        for (sum, value) in totals.iter_mut().zip([r, g, b]) {
            *sum += u32::from(value);
        }
    }
    if count == 0 {
        return [39, 39, 42];
    }
    totals.map(|sum| ((sum + count / 2) / count) as u8)
}

pub(super) fn render(shell: &Shell, window: &Window, cx: &mut Context<Shell>) -> AnyElement {
    let state = shell.immersive.as_ref().unwrap();
    let size = window.viewport_size();
    let width = f32::from(size.width);
    let height = f32::from(size.height);
    let dual = state.panel && width >= 900.;
    let show_deck = dual || !state.panel;
    let theme = Theme::new(theme::find_theme("default-dark"), shell.theme.font.clone());
    let source = cx.weak_entity();
    let mut content = div()
        .size_full()
        .relative()
        .overflow_hidden()
        .bg(gpui::rgb(0x09090b));
    if let Some(image) = &shell.artwork_style.image {
        content = content
            .child(
                img(image.clone())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .child(div().absolute().inset_0().bg(gpui::rgba(0x000000a6)));
    } else {
        content = content.child(div().absolute().inset_0().bg(linear_gradient(
            150.,
            linear_color_stop(gpui::rgb(0x27272a), 0.),
            linear_color_stop(gpui::rgb(0x09090b), 1.),
        )));
    }
    content
        .child(
            div()
                .absolute()
                .inset_0()
                .size_full()
                .flex()
                .children(show_deck.then(|| {
                    let cover_size = (height * 0.42)
                        .min((if dual { width * 0.6 } else { width }) - 100.)
                        .max(80.);
                    now_playing(shell, state, &theme, &source, cover_size, cx)
                        .when(dual, |v| v.w(gpui::relative(0.60)))
                }))
                .children(state.panel.then(|| {
                    let quiet = WHITE.opacity(0.12);
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .when(dual, |v| v.border_l_1().border_color(quiet))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .h(px(86.))
                                .flex_shrink_0()
                                .px(px(24.))
                                .children(
                                    [
                                        ListeningTab::Lyrics,
                                        ListeningTab::Queue,
                                        ListeningTab::Tracklist,
                                    ]
                                    .into_iter()
                                    .map(|tab| {
                                        dim_button(tab.label(), tab.icon(), 42., 21., &theme)
                                            .when(tab == state.tab, |el| {
                                                el.bg(WHITE.opacity(0.24)).text_color(WHITE)
                                            })
                                            .on_click(cx.listener(move |shell, _, _, cx| {
                                                if let Some(stage) = &mut shell.immersive {
                                                    stage.tab = tab;
                                                    cx.notify();
                                                }
                                            }))
                                    }),
                                ),
                        )
                        .child(match state.tab {
                            ListeningTab::Lyrics => {
                                lyrics(shell, &theme, &source, height - 86., false)
                            }
                            ListeningTab::Queue => queue(shell, &theme, &source, false),
                            ListeningTab::Tracklist => tracklist(shell, &theme, cx),
                        })
                })),
        )
        .child(
            div()
                .absolute()
                .top(px(24.))
                .right(px(32.))
                .flex()
                .gap(px(12.))
                .child(
                    dim_button("immersive-panel", icons::COLUMNS_3, 42., 21., &theme).on_click(
                        cx.listener(|shell, _, _, cx| {
                            if let Some(stage) = &mut shell.immersive {
                                stage.panel = !stage.panel;
                                cx.notify();
                            }
                        }),
                    ),
                )
                .child(
                    dim_button("immersive-copy", icons::SHARE_2, 42., 21., &theme).on_click(
                        cx.listener(|shell, _, _, cx| {
                            if let Some(track) = shell.track() {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(format!(
                                    "{} — {}",
                                    track.title,
                                    track.artist_display()
                                )));
                            }
                        }),
                    ),
                )
                .child(
                    dim_button("immersive-fullscreen", icons::MAXIMIZE_2, 42., 21., &theme)
                        .on_click(cx.listener(|_, _, window, _| window.toggle_fullscreen())),
                )
                .child(
                    dim_button("immersive-close", icons::X, 42., 21., &theme).on_click(
                        cx.listener(|shell, _, window, cx| shell.close_immersive(window, cx)),
                    ),
                ),
        )
        .into_any_element()
}

fn now_playing(
    shell: &Shell,
    stage: &Immersive,
    theme: &Theme,
    source: &WeakEntity<Shell>,
    size: f32,
    cx: &mut Context<Shell>,
) -> Div {
    let show_spectrum = shell.settings.immersive_spectrum.unwrap_or(true);
    let track = shell.track();
    let album = track.map(|track| track.album.clone());
    let album_id = shell
        .player
        .current()
        .and_then(|id| shell.library.album_for(id));
    div()
        .size_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(26.))
        .px(px(46.))
        .child(cover(shell.playing_cover(), size, 16., theme))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_center()
                        .typeset(36., 45., FontWeight::BOLD)
                        .text_color(WHITE)
                        .child(shell.playing_title()),
                )
                .children(shell.player.podcast.as_ref().map(|episode| {
                    div()
                        .mt(px(10.))
                        .typeset(18., 28., FontWeight::NORMAL)
                        .text_color(WHITE.opacity(0.8))
                        .child(episode.show.clone())
                }))
                .children(track.map(|track| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .mt(px(10.))
                        .typeset(18., 28., FontWeight::NORMAL)
                        .text_color(WHITE.opacity(0.8))
                        .child(super::artist_links::credits(
                            "immersive-artist",
                            &track.artist,
                            theme,
                            true,
                            cx,
                        ))
                        .child(div().text_color(WHITE.opacity(0.4)).child("·"))
                        .child(
                            div()
                                .id("immersive-album")
                                .cursor_pointer()
                                .on_click(cx.listener(move |shell, _, window, cx| {
                                    if let Some(id) = album_id {
                                        shell.close_immersive(window, cx);
                                        shell.go(ViewId::Album(id), cx);
                                    }
                                }))
                                .child(album.unwrap_or_default()),
                        )
                })),
        )
        .child(
            div()
                .w_full()
                .max_w(px(672.))
                .mt(px(if show_spectrum { 12. } else { 56. }))
                .flex()
                .flex_col()
                .children(show_spectrum.then(|| stage.spectrum.clone()))
                .child(progress(&shell.player, source, theme, true, false))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .mt(px(8.))
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(like_button(shell, source, theme, false))
                                .child(
                                    icon_button(
                                        "immersive-spectrum",
                                        icons::AUDIO_WAVEFORM,
                                        28.,
                                        18.,
                                        theme,
                                    )
                                    .text_color(if show_spectrum {
                                        theme.studio.accent_text
                                    } else {
                                        WHITE.opacity(0.55)
                                    })
                                    .on_click(cx.listener(
                                        |shell, _, _, cx| shell.toggle_immersive_spectrum(cx),
                                    )),
                                ),
                        )
                        .child(transport(&shell.player, source, theme, false))
                        .child(volume(&shell.player, source, theme)),
                ),
        )
}

#[derive(Clone, Copy)]
pub(super) enum Command {
    Play,
    Previous,
    Next,
    Shuffle,
    Repeat,
    Like(usize),
    Jump(usize),
    Seek(f32),
    Mute,
}

impl Command {
    pub(super) fn apply(self, shell: &mut Shell, cx: &mut Context<Shell>) {
        match self {
            Self::Play => shell.toggle_play(cx),
            Self::Previous => shell.skip(true, false, cx),
            Self::Next => shell.skip(false, false, cx),
            Self::Shuffle => shell.toggle_shuffle(cx),
            Self::Repeat => shell.cycle_repeat(cx),
            Self::Like(id) => shell.toggle_like(id, cx),
            Self::Jump(index) => {
                shell.listening_history.begin_play();
                shell.start_track(index, 0, true);
                cx.notify();
            }
            Self::Seek(fraction) => shell.seek(fraction, cx),
            Self::Mute => shell.mute(cx),
        }
    }
    pub(super) fn listener(
        self,
        source: &WeakEntity<Shell>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let source = source.clone();
        move |_, _, cx| {
            let _ = source.update(cx, |shell, cx| self.apply(shell, cx));
        }
    }
}

pub(super) fn dim_button(
    id: &'static str,
    path: &'static str,
    width: f32,
    glyph: f32,
    theme: &Theme,
) -> Stateful<Div> {
    icon_button(id, path, width, glyph, theme)
        .rounded_full()
        .text_color(WHITE.opacity(0.82))
        .bg(WHITE.opacity(0.12))
}

pub(super) fn like_button(
    shell: &Shell,
    source: &WeakEntity<Shell>,
    theme: &Theme,
    compact: bool,
) -> Div {
    div().w(px(32.)).children(shell.player.current().map(|id| {
        icon_button(
            "stage-like",
            icons::HEART,
            if compact { 20. } else { 32. },
            if compact { 13. } else { 18. },
            theme,
        )
        .text_color(if shell.liked(id) {
            gpui::rgb(0xfc729e)
        } else {
            WHITE.opacity(0.7)
        })
        .on_click(Command::Like(id).listener(source))
    }))
}

pub(super) fn transport(p: &Player, source: &WeakEntity<Shell>, theme: &Theme, mini: bool) -> Div {
    let play = if p.playing { icons::PAUSE } else { icons::PLAY };
    let accent = theme.studio.accent;
    div()
        .flex()
        .items_center()
        .gap(px(if mini { 6. } else { 12. }))
        .child(
            icon_button("stage-shuffle", icons::SHUFFLE, 25., 18., theme)
                .text_color(if p.shuffled {
                    accent
                } else {
                    WHITE.opacity(0.68)
                })
                .on_click(Command::Shuffle.listener(source)),
        )
        .child(
            icon_button("stage-prev", icons::SKIP_BACK, 25., 20., theme)
                .text_color(WHITE.opacity(0.76))
                .on_click(Command::Previous.listener(source)),
        )
        .child(
            icon_button("stage-play", play, 42., 20., theme)
                .rounded_full()
                .bg(if mini { WHITE } else { theme.accent_mode(5, 5) })
                .text_color(if mini { gpui::rgb(0x09090b) } else { WHITE })
                .on_click(Command::Play.listener(source)),
        )
        .child(
            icon_button("stage-next", icons::SKIP_FORWARD, 25., 20., theme)
                .text_color(WHITE.opacity(0.76))
                .on_click(Command::Next.listener(source)),
        )
        .child(
            icon_button("stage-repeat", icons::REPEAT, 25., 18., theme)
                .relative()
                .text_color(if p.repeat == Repeat::Off {
                    WHITE.opacity(0.68)
                } else {
                    accent
                })
                .children((p.repeat == Repeat::One).then(|| {
                    div()
                        .absolute()
                        .right_0()
                        .bottom_0()
                        .typeset(8., 10., FontWeight::BOLD)
                        .child("1")
                }))
                .on_click(Command::Repeat.listener(source)),
        )
}

pub(super) fn volume(p: &Player, source: &WeakEntity<Shell>, theme: &Theme) -> Div {
    super::volume::wheel_group(
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .w(px(124.))
            .flex_shrink_0()
            .child(
                icon_button(
                    "stage-mute",
                    if p.volume == 0 {
                        icons::VOLUME_X
                    } else {
                        icons::VOLUME_2
                    },
                    25.,
                    17.,
                    theme,
                )
                .text_color(WHITE.opacity(0.7))
                .on_click(Command::Mute.listener(source)),
            )
            .child(
                super::volume::rail(
                    "stage-volume",
                    p.volume,
                    18.,
                    WHITE,
                    WHITE.opacity(0.22),
                    source,
                )
                .flex_1(),
            ),
        source,
    )
}

pub(super) fn progress(
    p: &Player,
    source: &WeakEntity<Shell>,
    theme: &Theme,
    labels: bool,
    mini: bool,
) -> Div {
    if p.radio.is_some() {
        return div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .typeset(11., 16., FontWeight::BOLD)
            .text_color(WHITE.opacity(0.7))
            .child(icon(icons::RADIO, 13.))
            .child("LIVE RADIO");
    }
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .typeset(12., 16., FontWeight::NORMAL)
        .text_color(WHITE.opacity(0.65))
        .children(labels.then(|| {
            div()
                .w(px(40.))
                .text_right()
                .child(Player::clock(p.position_ms))
        }))
        .child(
            slider(
                if mini {
                    "mini-progress"
                } else {
                    "stage-progress"
                },
                p.progress(),
                source,
                if mini { WHITE } else { theme.accent_mode(5, 5) },
            )
            .flex_1(),
        )
        .children(labels.then(|| div().w(px(40.)).child(Player::clock(p.duration_ms))))
}

fn slider(
    id: &'static str,
    fraction: f32,
    source: &WeakEntity<Shell>,
    tint: Rgba,
) -> Stateful<Div> {
    let handle = ScrollHandle::new();
    let source = source.clone();
    div()
        .id(id)
        .track_scroll(&handle)
        .min_w_0()
        .h(px(18.))
        .flex()
        .items_center()
        .cursor_pointer()
        .on_click(move |event: &ClickEvent, _, cx| {
            let bounds = handle.bounds();
            if bounds.size.width <= px(0.) {
                return;
            }
            let fraction =
                ((event.position().x - bounds.origin.x) / bounds.size.width).clamp(0., 1.);
            let _ = source.update(cx, |shell, cx| shell.seek(fraction, cx));
        })
        .child(
            div()
                .w_full()
                .h(px(if id == "mini-progress" { 4. } else { 6. }))
                .rounded_full()
                .overflow_hidden()
                .bg(WHITE.opacity(0.22))
                .child(
                    div()
                        .w(gpui::relative(fraction))
                        .h_full()
                        .bg(tint)
                        .rounded_full(),
                ),
        )
}

pub(super) fn lyrics(
    shell: &Shell,
    theme: &Theme,
    source: &WeakEntity<Shell>,
    height: f32,
    mini: bool,
) -> AnyElement {
    let Some(doc) = &shell.player.lyrics else {
        return div()
            .flex_1()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .text_color(WHITE.opacity(0.65))
            .child(icon(icons::MIC_VOCAL, 28.))
            .child(if shell.track().is_some() {
                "No lyrics for this track"
            } else {
                "Nothing playing"
            })
            .into_any_element();
    };
    let (surface, scroll) = if mini {
        (lyrics_view::Surface::Mini, &shell.player.lyrics_mini_scroll)
    } else {
        (
            lyrics_view::Surface::Immersive,
            &shell.player.lyrics_stage_scroll,
        )
    };
    let cursor = lyrics_view::Cursor::new(doc, shell.player.position_ms);
    let mode = shell.settings.lyrics_localization;
    scroll
        .track(
            surface,
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(surface.gap(cursor.synced)))
                .py(px(if cursor.synced && shell.settings.follow_lyrics() {
                    (height / 2. - if mini { 13. } else { 22.5 }).max(12.)
                } else {
                    12.
                }))
                .px(px(if mini { 16. } else { 24. }))
                .children(doc.lines.iter().enumerate().map(|(index, line)| {
                    let fraction = line
                        .effective_begin()
                        .map(|ms| (ms as f64 / shell.player.duration_ms.max(1) as f64) as f32);
                    lyrics_view::row(surface, index, line, &cursor, shell, theme)
                        .id(("stage-line", index))
                        .rounded(px(8.))
                        .when_some(fraction, |row, fraction| {
                            row.cursor_pointer()
                                .hover(|style| style.bg(WHITE.opacity(0.06)))
                                .on_click(Command::Seek(fraction).listener(source))
                        })
                })),
            doc,
            cursor.active,
            shell.settings.follow_lyrics(),
            mode,
        )
        .into_any_element()
}

pub(super) fn queue(
    shell: &Shell,
    theme: &Theme,
    source: &WeakEntity<Shell>,
    mini: bool,
) -> AnyElement {
    if let Some(body) = super::remote_music::queue_panel(shell, theme, source) {
        return body;
    }
    let player = &shell.player;
    let start = player.cursor;
    let Some(order) = player.order.get(start..) else {
        return div().child("Queue is empty").into_any_element();
    };
    if order.is_empty() {
        return div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_color(WHITE.opacity(0.65))
            .child("Queue is empty")
            .into_any_element();
    }
    let heading = |label: String| {
        div()
            .py(px(5.))
            .typeset(10., 15., FontWeight::BOLD)
            .text_color(WHITE.opacity(0.42))
            .child(label)
    };
    let row = |offset: usize, id: usize| {
        shell.library.tracks.get(id).map(|track| {
            let selected = offset == 0;
            let tone = WHITE.opacity(0.1);
            div()
                .id(("stage-queue-row", start + offset))
                .w_full()
                .min_w_0()
                .flex()
                .h(px(if mini { 48. } else { 58. }))
                .px(px(6.))
                .gap(px(10.))
                .items_center()
                .rounded(px(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(tone))
                .when(selected, |el| el.bg(WHITE.opacity(0.1)))
                .on_click(Command::Jump(start + offset).listener(source))
                .child(cover(
                    track.cover.as_deref(),
                    if mini { 32. } else { 40. },
                    6.,
                    theme,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .typeset(
                                    14.,
                                    20.,
                                    if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    },
                                )
                                .text_color(if selected {
                                    theme.accent_mode(3, 3)
                                } else {
                                    WHITE.opacity(0.9)
                                })
                                .child(track.title.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .typeset(12., 16., FontWeight::NORMAL)
                                .text_color(WHITE.opacity(0.49))
                                .child(track.artist_display()),
                        ),
                )
        })
    };
    div()
        .id("stage-queue")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .px(px(if mini { 0. } else { 24. }))
        .child(heading("NOW PLAYING".into()))
        .children(row(0, order[0]))
        .children((order.len() > 1).then(|| {
            heading(format!(
                "UP NEXT · {}",
                super::views::count(order.len() - 1, "track").to_uppercase()
            ))
            .mt(px(16.))
        }))
        .children(
            order
                .iter()
                .copied()
                .enumerate()
                .skip(1)
                .filter_map(|(offset, id)| row(offset, id)),
        )
        .into_any_element()
}

fn tracklist(shell: &Shell, theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    let Some(id) = shell.player.current() else {
        return div()
            .p(px(24.))
            .text_color(WHITE.opacity(0.6))
            .child("No album playing")
            .into_any_element();
    };
    let Some(album) = shell
        .library
        .albums
        .iter()
        .find(|album| album.tracks.contains(&id))
    else {
        return div()
            .p(px(24.))
            .text_color(WHITE.opacity(0.6))
            .child("No album playing")
            .into_any_element();
    };
    let tracks = Arc::new(album.tracks.clone());
    div()
        .id("stage-tracklist")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .px(px(24.))
        .child(
            div()
                .pb(px(14.))
                .text_color(WHITE)
                .typeset(20., 26., FontWeight::SEMIBOLD)
                .child(shell.library.tracks[id].album.clone()),
        )
        .children(tracks.iter().copied().map(|item| {
            let track = &shell.library.tracks[item];
            let queue = tracks.clone();
            let tone = WHITE.opacity(0.09);
            div()
                .id(("stage-track", item))
                .h(px(54.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(12.))
                .rounded(px(8.))
                .cursor_pointer()
                .hover(move |style| style.bg(tone))
                .on_click(
                    cx.listener(move |shell, _, _, cx| shell.play_queue(queue.to_vec(), item, cx)),
                )
                .child(
                    div()
                        .w(px(24.))
                        .text_color(if id == item {
                            theme.studio.accent
                        } else {
                            WHITE.opacity(0.5)
                        })
                        .child(track.number.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typeset(14., 20., FontWeight::MEDIUM)
                        .text_color(if id == item {
                            theme.studio.accent
                        } else {
                            WHITE
                        })
                        .child(track.title.clone()),
                )
                .child(
                    div()
                        .text_color(WHITE.opacity(0.6))
                        .typeset(12., 16., FontWeight::NORMAL)
                        .child(Player::clock(track.duration)),
                )
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn artwork_tint_ignores_near_black_borders() {
        let pixels = [
            [0, 0, 0, 255],
            [2, 2, 2, 255],
            [150, 60, 8, 255],
            [151, 63, 7, 255],
        ];
        let tint = dominant_tint(pixels);
        assert_eq!(tint, [151, 62, 8]);
    }
}
