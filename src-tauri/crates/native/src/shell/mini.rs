//! A second GPUI window over the same player. It holds a weak handle to
//! the main session, so closing the main window also closes the mini-player.

use gpui::{
    div, img, linear_color_stop, linear_gradient, prelude::*, px, size, Bounds, Context,
    FocusHandle, FontWeight, IntoElement, MouseButton, Render, Subscription, WeakEntity, Window,
    WindowBounds, WindowDecorations, WindowKind, WindowOptions,
};

use super::{
    listening::{self, Command, ListeningTab},
    Shell, WHITE,
};
use crate::{
    assets::icons,
    theme::{self, Theme},
    ui::{cover, icon_button, StudioStyled as _},
};

pub(super) const TITLE: &str = "WaveFlow Mini Player";
pub(super) const APP_ID: &str = "waveflow-native-mini";

impl Shell {
    pub(super) fn open_mini(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.mini_window {
            // A closed handle is invalid. Opening again should also raise
            // the already open window instead of starting another player.
            if handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
        }
        if self.mini_opening {
            return;
        }
        self.mini_opening = true;
        self.menu = None;
        self.update_listening_art(cx);
        let source = cx.weak_entity();
        let options = options(cx, self.settings.float_mini());
        let state = source.clone();
        let task = cx.open_window(options, move |window, app| {
            app.new(|cx| MiniPlayer::new(state, window, cx))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if this
                .update(cx, |shell, cx| {
                    shell.mini_opening = false;
                    match &result {
                        Ok(window) => shell.mini_window = Some(*window),
                        Err(error) => {
                            shell.notice = Some(format!("Could not open the mini-player: {error}"))
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                if let Ok(handle) = result {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            }
        })
        .detach();
        cx.notify();
    }
}

fn options(app: &gpui::App, floating: bool) -> WindowOptions {
    let initial = size(px(280.), px(380.));
    let mut bounds = Bounds::centered(None, initial, app);
    if let Some(display) = app.primary_display() {
        let screen = display.bounds();
        bounds.origin.x = (screen.right() - initial.width - px(30.)).max(screen.origin.x);
        bounds.origin.y = (screen.bottom() - initial.height - px(64.)).max(screen.origin.y);
    }
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(240.), px(320.))),
        titlebar: None,
        window_decorations: Some(WindowDecorations::Client),
        kind: if floating {
            WindowKind::Floating
        } else {
            WindowKind::Normal
        },
        app_id: Some(APP_ID.into()),
        ..Default::default()
    }
}

pub(super) struct MiniPlayer {
    source: WeakEntity<Shell>,
    _lifetime: Vec<Subscription>,
    focus: FocusHandle,
    panel: Option<ListeningTab>,
    show_controls: bool,
}

impl MiniPlayer {
    fn new(source: WeakEntity<Shell>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        window.set_window_title(TITLE);
        let mut subscriptions = Vec::new();
        if let Some(owner) = source.upgrade() {
            subscriptions.push(cx.observe_in(&owner, window, |_, _, _, cx| cx.notify()));
            subscriptions.push(
                cx.observe_release_in(&owner, window, |_, _, window, _| window.remove_window()),
            );
        }
        Self {
            source,
            focus,
            panel: None,
            show_controls: false,
            _lifetime: subscriptions,
        }
    }

    fn select_panel(&mut self, panel: ListeningTab, cx: &mut Context<Self>) {
        self.panel = (self.panel != Some(panel)).then_some(panel);
        cx.notify();
    }

    fn restore_main(&self, app: &mut gpui::App) {
        let Some(owner) = self.source.upgrade() else {
            return;
        };
        let handle = owner.read(app).main_window;
        if let Some(handle) = handle {
            let _ = handle.update(app, |_, window, _| {
                window.activate_window();
            });
        }
    }
}

impl Render for MiniPlayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(source) = self.source.upgrade() else {
            return div().into_any_element();
        };
        let source_handle = self.source.clone();
        let shell = source.read(cx);
        let p = &shell.player;
        let theme = Theme::new(theme::find_theme("default-dark"), shell.theme.font.clone());
        let size = window.viewport_size();
        let cover_size = (f32::from(size.width) - 24.)
            .min(f32::from(size.height) - 118.)
            .clamp(128., 256.);
        let mini_background = shell.artwork_style.mini_background.clone();
        let start = gpui::rgb(0x27272a);
        let end = gpui::rgb(0x09090b);
        let pinned = shell.settings.float_mini();
        let buttons = div()
            .flex()
            .items_center()
            .gap(px(3.))
            .child(
                mini_button(
                    "mini-lyrics",
                    icons::MIC_VOCAL,
                    self.panel == Some(ListeningTab::Lyrics),
                    &theme,
                )
                .on_click(
                    cx.listener(|mini, _, _, cx| mini.select_panel(ListeningTab::Lyrics, cx)),
                ),
            )
            .child(
                mini_button(
                    "mini-queue",
                    icons::LIST_MUSIC,
                    self.panel == Some(ListeningTab::Queue),
                    &theme,
                )
                .on_click(cx.listener(|mini, _, _, cx| mini.select_panel(ListeningTab::Queue, cx))),
            )
            .child(
                mini_button("mini-main", icons::MAXIMIZE_2, false, &theme).on_click(cx.listener(
                    |mini, _, window, cx| {
                        mini.restore_main(cx);
                        window.remove_window();
                    },
                )),
            )
            .child(
                mini_button("mini-close", icons::X, false, &theme)
                    .on_click(|_, window, _| window.remove_window()),
            );
        let pin = mini_button("mini-pin", icons::PIN, pinned, &theme).on_click(cx.listener(
            |mini, _, window, cx| {
                let source = mini.source.clone();
                let _ = source.update(cx, |shell, cx| {
                    shell.settings.mini_floating = Some(!shell.settings.float_mini());
                    shell.save();
                    shell.mini_window = None;
                    shell.open_mini(cx);
                });
                window.remove_window();
            },
        ));
        let body = match self.panel {
            Some(ListeningTab::Lyrics) => {
                listening::lyrics(shell, &theme, &source_handle, cover_size, true)
            }
            Some(_) => listening::queue(shell, &theme, &source_handle, true),
            None => {
                let art = cover(shell.playing_cover(), cover_size, 12., &theme)
                    .id("mini-artwork")
                    .on_hover(cx.listener(|mini, hovered: &bool, _, cx| {
                        if mini.show_controls != *hovered {
                            mini.show_controls = *hovered;
                            cx.notify();
                        }
                    }))
                    .children(
                        (self.show_controls
                            || p.volume_drag.is_some_and(|drag| drag.is_in(window)))
                        .then(|| {
                            div()
                                .absolute()
                                .inset_0()
                                .size_full()
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(10.))
                                .bg(gpui::rgba(0x00000066))
                                .child(listening::transport(p, &source_handle, &theme, true))
                                .child(listening::volume(p, &source_handle, &theme))
                        }),
                    );
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_center()
                    .pt(px(1.))
                    .child(art)
                    .into_any_element()
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus)
            .font_family(theme.font.clone())
            .text_color(WHITE)
            .bg(linear_gradient(
                180.,
                linear_color_stop(start, 0.),
                linear_color_stop(end, 1.),
            ))
            .on_key_down(cx.listener(|mini, event: &gpui::KeyDownEvent, window, cx| {
                let command = match event.keystroke.key.as_str() {
                    "space" => Some(Command::Play),
                    "left" => Some(Command::Previous),
                    "right" => Some(Command::Next),
                    "escape" => {
                        if mini.panel.is_some() {
                            mini.panel = None;
                            cx.notify();
                        } else {
                            window.remove_window();
                        }
                        None
                    }
                    _ => None,
                };
                if let Some(command) = command {
                    let _ = mini.source.update(cx, |shell, cx| command.apply(shell, cx));
                }
            }))
            .children(
                mini_background.map(|background| img(background).absolute().inset_0().size_full()),
            )
            .child(
                div()
                    .h(px(32.))
                    .px(px(6.))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_shrink_0()
                    .child(pin)
                    .child(
                        div()
                            .id("mini-drag")
                            .flex_1()
                            .h_full()
                            .flex()
                            .justify_center()
                            .items_center()
                            .cursor_move()
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.start_window_move()
                            })
                            .child(
                                div()
                                    .typeset(10., 14., FontWeight::BOLD)
                                    .text_color(WHITE.opacity(0.42))
                                    .child("···  ···"),
                            ),
                    )
                    .child(buttons),
            )
            .child(
                div()
                    .px(px(12.))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(body),
            )
            .child(
                div()
                    .pb(px(18.))
                    .px(px(12.))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        div()
                                            .truncate()
                                            .typeset(14., 17.5, FontWeight::SEMIBOLD)
                                            .child(shell.playing_title()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .typeset(11., 16.5, FontWeight::NORMAL)
                                            .text_color(WHITE.opacity(0.75))
                                            .child(shell.playing_artist()),
                                    ),
                            )
                            .child(listening::like_button(shell, &source_handle, &theme, true)),
                    )
                    .child(listening::progress(p, &source_handle, &theme, false, true)),
            )
            .into_any_element()
    }
}

fn mini_button(
    id: &'static str,
    path: &'static str,
    active: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    icon_button(id, path, 20., 12., theme).text_color(if active {
        theme.studio.accent
    } else {
        WHITE.opacity(0.74)
    })
}
