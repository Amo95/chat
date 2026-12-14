// Adapted from Monocode context_meter.rs (MIT)
//! 14px circular context gauge (2px stroke, 25% track, clockwise from twelve)
//! shifting from neutral to amber at 75% and red at 90%.

use crate::theme::Palette;
use gpui::{Bounds, Hsla, PathBuilder, Point, canvas, div, fill, point, prelude::*, px, rgb, size};
use std::f32::consts::{FRAC_PI_2, TAU};

const SIZE_PX: f32 = 14.;
const STROKE_PX: f32 = 2.;
const RADIUS_PX: f32 = 6.;
const TRACK_ALPHA: f32 = 0.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Neutral,
    Amber,
    Red,
}

/// Map a context usage ratio in `0.0..=1.0` to its semantic threshold tone.
pub(crate) fn tone(ratio: f32) -> Tone {
    let ratio = clamp_ratio(ratio);
    if ratio >= 0.9 {
        Tone::Red
    } else if ratio >= 0.75 {
        Tone::Amber
    } else {
        Tone::Neutral
    }
}

pub(crate) fn clamp_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(0., 1.)
    } else {
        0.
    }
}

pub(crate) fn meter_color(ratio: f32, colors: Palette) -> Hsla {
    match tone(ratio) {
        Tone::Red => rgb(colors.red).into(),
        Tone::Amber => rgb(colors.amber).into(),
        Tone::Neutral => Hsla::from(rgb(colors.text)).opacity(0.45),
    }
}

/// Point on the 6px-radius ring at normalized progress `fraction` in `0.0..=1.0`,
/// starting clockwise from 12 o'clock.
pub(crate) fn arc_point(center: Point<gpui::Pixels>, fraction: f32) -> Point<gpui::Pixels> {
    let angle = fraction * TAU - FRAC_PI_2;
    center + point(px(RADIUS_PX * angle.cos()), px(RADIUS_PX * angle.sin()))
}

pub(crate) fn ring(ratio: f32, colors: Palette) -> impl IntoElement {
    let ratio = clamp_ratio(ratio);
    let color = meter_color(ratio, colors);
    div().size(px(SIZE_PX)).flex_shrink_0().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let center = bounds.center();
                for (amount, alpha) in [(1., TRACK_ALPHA), (ratio, 1.)] {
                    if amount <= 0. {
                        continue;
                    }
                    let mut path = PathBuilder::stroke(px(STROKE_PX));
                    let steps = (amount * 100.).ceil().max(1.) as usize;
                    for step in 0..=steps {
                        let p = arc_point(center, (step as f32 / steps as f32) * amount);
                        if step == 0 {
                            path.move_to(p);
                        } else {
                            path.line_to(p);
                        }
                    }
                    let mut stroke = color;
                    stroke.a *= alpha;
                    if amount >= 1. {
                        path.close();
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, stroke);
                    }
                    if alpha == 1. && amount < 1. {
                        for frac in [0., amount] {
                            let angle = frac * TAU - FRAC_PI_2;
                            let p = center
                                + point(
                                    px(RADIUS_PX * angle.cos() - 1.),
                                    px(RADIUS_PX * angle.sin() - 1.),
                                );
                            window.paint_quad(
                                fill(Bounds::new(p, size(px(STROKE_PX), px(STROKE_PX))), stroke)
                                    .corner_radii(px(1.)),
                            );
                        }
                    }
                }
            },
        )
        .size_full(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::PixelsExt;

    #[test]
    fn thresholds_shift_at_75_and_90_percent() {
        assert_eq!(tone(0.0), Tone::Neutral);
        assert_eq!(tone(0.749), Tone::Neutral);
        assert_eq!(tone(0.75), Tone::Amber);
        assert_eq!(tone(0.899), Tone::Amber);
        assert_eq!(tone(0.90), Tone::Red);
        assert_eq!(tone(1.25), Tone::Red);
        assert_eq!(tone(f32::NAN), Tone::Neutral);
    }

    #[test]
    fn arc_starts_at_twelve_and_moves_clockwise() {
        let center = point(px(7.), px(7.));
        let top = arc_point(center, 0.0);
        assert!((top.x.as_f32() - 7.).abs() < 1e-4);
        assert!((top.y.as_f32() - 1.).abs() < 1e-4);

        let three = arc_point(center, 0.25);
        assert!((three.x.as_f32() - 13.).abs() < 1e-4);
        assert!((three.y.as_f32() - 7.).abs() < 1e-4);

        let six = arc_point(center, 0.5);
        assert!((six.x.as_f32() - 7.).abs() < 1e-4);
        assert!((six.y.as_f32() - 13.).abs() < 1e-4);

        let nine = arc_point(center, 0.75);
        assert!((nine.x.as_f32() - 1.).abs() < 1e-4);
        assert!((nine.y.as_f32() - 7.).abs() < 1e-4);
    }
}
