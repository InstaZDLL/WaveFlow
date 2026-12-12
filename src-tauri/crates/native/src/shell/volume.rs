use gpui::{
    canvas, div, prelude::*, px, Bounds, DispatchPhase, Div, MouseButton, MouseMoveEvent,
    MouseUpEvent, Pixels, Rgba, ScrollHandle, Stateful, WeakEntity, WindowId,
};

use super::Shell;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Drag {
    window: WindowId,
    control: &'static str,
}

impl Drag {
    pub(super) fn is_in(self, window: &gpui::Window) -> bool {
        self.window == window.window_handle().window_id()
    }
}

pub(super) fn wheel_group(group: Div, source: &WeakEntity<Shell>) -> Div {
    let source = source.clone();
    group.on_scroll(move |event, _, cx| {
        let vertical = event.delta.pixel_delta(px(16.)).y;
        if vertical == px(0.) {
            return;
        }
        cx.stop_propagation();
        let _ = source.update(cx, |shell, cx| {
            let volume = wheel_volume(shell.player.volume, vertical > px(0.));
            shell.set_volume(volume, cx);
        });
    })
}

fn wheel_volume(volume: u8, up: bool) -> u8 {
    if up {
        volume.saturating_add(5).min(100)
    } else {
        volume.saturating_sub(5)
    }
}

fn volume_at(bounds: Bounds<Pixels>, x: Pixels) -> Option<u8> {
    (bounds.size.width > px(0.)).then(|| {
        let fraction = ((x - bounds.origin.x) / bounds.size.width).clamp(0., 1.);
        (fraction * 100.).round() as u8
    })
}

pub(super) fn rail(
    id: &'static str,
    volume: u8,
    group_height: f32,
    tint: Rgba,
    background: Rgba,
    source: &WeakEntity<Shell>,
) -> Stateful<Div> {
    let handle = ScrollHandle::new();
    let press = source.clone();
    let motion = source.clone();
    let release = source.clone();
    let fraction = f32::from(volume) / 100.;
    div()
        .id(id)
        .group(id)
        .track_scroll(&handle)
        .relative()
        .min_w_0()
        .h(px(group_height))
        .flex()
        .items_center()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            if let Some(volume) = volume_at(handle.bounds(), event.position.x) {
                let drag = Drag { window: window.window_handle().window_id(), control: id };
                let _ = press.update(cx, |shell, cx| {
                    shell.player.volume_drag = Some(drag);
                    shell.apply_volume(volume, cx);
                });
                cx.stop_propagation();
            }
        })
        // Draw a bounds-only element that registers capture listeners for the
        // whole window. The pointer can leave the narrow rail while dragging.
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let drag = Drag { window: window.window_handle().window_id(), control: id };
                    window.on_mouse_event(
                        move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            let _ = motion.update(cx, |shell, cx| {
                                if shell.player.volume_drag != Some(drag) {
                                    return;
                                }
                                if event.pressed_button == Some(MouseButton::Left) {
                                    if let Some(volume) = volume_at(bounds, event.position.x) {
                                        shell.apply_volume(volume, cx);
                                    }
                                } else {
                                    shell.player.volume_drag = None;
                                    shell.persist_volume();
                                    cx.notify();
                                }
                            });
                        },
                    );
                    window.on_mouse_event(
                        move |event: &MouseUpEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture || event.button != MouseButton::Left
                            {
                                return;
                            }
                            let _ = release.update(cx, |shell, cx| {
                                if shell.player.volume_drag == Some(drag) {
                                    shell.player.volume_drag = None;
                                    if let Some(volume) = volume_at(bounds, event.position.x) {
                                        shell.apply_volume(volume, cx);
                                    }
                                    shell.persist_volume();
                                    cx.notify();
                                }
                            });
                        },
                    );
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .w_full()
                .h(px(6.))
                .rounded_full()
                .bg(background)
                .child(
                    div()
                        .w(gpui::relative(fraction))
                        .h_full()
                        .bg(tint)
                        .rounded_full(),
                ),
        )
        .child(
            div()
                .absolute()
                .left(gpui::relative(fraction))
                .top_0()
                .bottom_0()
                .w(px(12.))
                .ml(px(-6.))
                .flex()
                .items_center()
                .opacity(0.)
                .group_hover(id, |el| el.opacity(1.))
                .child(div().size(px(12.)).rounded_full().bg(gpui::white())),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn drag_uses_rail_bounds_and_clamps_both_ends() {
        let bounds = Bounds::new(point(px(100.), px(0.)), size(px(200.), px(16.)));
        assert_eq!(volume_at(bounds, px(70.)), Some(0));
        assert_eq!(volume_at(bounds, px(150.)), Some(25));
        assert_eq!(volume_at(bounds, px(380.)), Some(100));
        assert_eq!(volume_at(Bounds::default(), px(150.)), None);
    }

    #[test]
    fn wheel_changes_five_points_without_overflow() {
        assert_eq!(wheel_volume(36, true), 41);
        assert_eq!(wheel_volume(36, false), 31);
        assert_eq!(wheel_volume(98, true), 100);
        assert_eq!(wheel_volume(2, false), 0);
    }
}
