use std::time::Instant;

use gpui::{
    canvas, linear_color_stop, linear_gradient, point, prelude::*, px, rgb, Bounds, Context,
    PathBuilder, Pixels, Point, WeakEntity, Window,
};
use waveflow_core::playback::spectrum::BAND_COUNT;

use super::Shell;

pub(super) struct Spectrum {
    source: WeakEntity<Shell>,
    drawn: [f32; BAND_COUNT],
    last_frame: Option<Instant>,
}

impl Spectrum {
    pub(super) fn new(source: WeakEntity<Shell>) -> Self {
        Self {
            source,
            drawn: [0.; BAND_COUNT],
            last_frame: None,
        }
    }
}

impl Render for Spectrum {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (target, playing) = self
            .source
            .read_with(cx, |shell, _| {
                (
                    shell.player.output.as_ref().map(|output| output.spectrum()),
                    shell.player.playing,
                )
            })
            .unwrap_or((None, false));
        let now = Instant::now();
        let reduced_motion = cx.reduce_motion();
        if let Some(target) = target {
            if let Some(before) = self.last_frame.filter(|_| playing && !reduced_motion) {
                let dt = now.duration_since(before).as_secs_f32();
                let attack = 1. - (-dt / 0.021).exp();
                let release = 1. - (-dt / 0.080).exp();
                for (old, new) in self.drawn.iter_mut().zip(target) {
                    let alpha = if new > *old { attack } else { release };
                    *old += (new - *old) * alpha;
                }
            } else {
                self.drawn = target;
            }
            self.last_frame = Some(now);
            if playing && !reduced_motion {
                window.request_animation_frame();
            }
        } else {
            self.drawn.fill(0.);
            self.last_frame = None;
        }

        let bands = self.drawn;
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| paint(bounds, &bands, window),
        )
        .w_full()
        .h(px(64.))
        .flex_shrink_0()
    }
}

fn paint(bounds: Bounds<Pixels>, bands: &[f32; BAND_COUNT], window: &mut Window) {
    if !bands.iter().any(|&value| value > 0.001) {
        return;
    }

    // Adjacent gradient segments share their endpoint color and tangent.
    let colors = [
        0xef524c, 0xf0a948, 0xb4d44c, 0x45ce67, 0x32b8d4, 0x6054e9, 0xc34adb,
    ];
    let base = bounds.bottom() - px(2.);
    let height = (bounds.size.height - px(4.)).max(px(0.));
    let step = bounds.size.width / (BAND_COUNT - 1) as f32;
    let at = |i: usize| {
        point(
            bounds.left() + step * i as f32,
            base - height * bands[i].clamp(0., 1.),
        )
    };

    let segment_count = colors.len() - 1;
    for segment in 0..segment_count {
        let start = segment * (BAND_COUNT - 1) / segment_count;
        let end = (segment + 1) * (BAND_COUNT - 1) / segment_count;
        let from = at(start);
        let to = at(end);
        let a = rgb(colors[segment]);
        let b = rgb(colors[segment + 1]);
        let mut fill = PathBuilder::fill();
        let mut stroke = PathBuilder::stroke(px(1.4));
        for builder in [&mut fill, &mut stroke] {
            builder.move_to(from);
            for i in start..end {
                let p0 = at(i.saturating_sub(1));
                let p1 = at(i);
                let p2 = at(i + 1);
                let p3 = at((i + 2).min(BAND_COUNT - 1));
                let clamp = |p: Point<Pixels>| point(p.x, p.y.clamp(bounds.top() + px(1.), base));
                builder.cubic_bezier_to(p2, clamp(p1 + (p2 - p0) / 6.), clamp(p2 - (p3 - p1) / 6.));
            }
        }
        fill.line_to(point(to.x, base));
        fill.line_to(point(from.x, base));
        fill.close();
        if let Ok(path) = fill.build() {
            window.paint_path(
                path,
                linear_gradient(
                    90.,
                    linear_color_stop(a.opacity(0.29), 0.),
                    linear_color_stop(b.opacity(0.29), 1.),
                ),
            );
        }
        if let Ok(path) = stroke.build() {
            window.paint_path(
                path,
                linear_gradient(90., linear_color_stop(a, 0.), linear_color_stop(b, 1.)),
            );
        }
    }
}
