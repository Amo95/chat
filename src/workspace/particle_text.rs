// Adapted from Monocode particle_text.rs (MIT)
//! Particle title transitions: reveal the new title while the previous glyphs drift away.
use gpui::{
    AnyElement, App, Bounds, ContentMask, Element, ElementId, Font, GlobalElementId, Hsla,
    InspectorElementId, LayoutId, Pixels, ShapedLine, Size, Style, TextRun, Window, div, fill,
    point, prelude::*, px,
};
use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    time::Instant,
};

const PAD: f32 = 20.;
const STEP: f32 = 1.5;
const DENSITY: f32 = 0.9;
const SWEEP: f32 = 1.1;
const EDGE: f32 = 18.;
const PARTICLE_LIFE: f32 = 0.85;

pub(crate) fn particle_text(id: impl Into<ElementId>, text: impl Into<String>) -> impl IntoElement {
    ParticleText {
        id: id.into(),
        text: text.into(),
    }
}

struct ParticleText {
    id: ElementId,
    text: String,
}

#[derive(Clone, PartialEq)]
struct LabelStyle {
    width: Pixels,
    font: Font,
    font_size: Pixels,
    color: Hsla,
}

struct State {
    shown: String,
    style: LabelStyle,
    line: ShapedLine,
    transition: Option<Transition>,
}

struct Transition {
    start: Instant,
    previous: ShapedLine,
    size: Size<Pixels>,
    color: Hsla,
    particles: Vec<Particle>,
}

struct Particle {
    x: f32,
    y: f32,
    alpha: f32,
    vx: f32,
    vy: f32,
    life: f32,
    born: Option<f32>,
}

struct Frame {
    line: ShapedLine,
    previous: Option<(ShapedLine, Size<Pixels>, f32)>,
    particles: Vec<(Bounds<Pixels>, Hsla)>,
}

fn edge_at(elapsed: f32, width: f32) -> f32 {
    let t = (elapsed / SWEEP).clamp(0., 1.);
    let eased = if t < 0.5 {
        4. * t.powi(3)
    } else {
        1. - (-2. * t + 2.).powi(3) / 2.
    };
    -EDGE + (width + EDGE * 2.) * eased
}

impl Particle {
    fn frame(&mut self, elapsed: f32, edge: f32) -> (bool, Option<(Bounds<Pixels>, f32)>) {
        let born = match self.born {
            Some(born) => born,
            None if self.x > edge => return (true, None),
            None => *self.born.insert(elapsed.min(SWEEP)),
        };
        let t = ((elapsed - born) / self.life).clamp(0., 1.);
        if t >= 1. {
            return (false, None);
        }
        let drift = 1. - (1. - t).powi(3);
        let alpha = (self.alpha * 1.2).min(1.) * (1. - t).powf(1.2);
        let side = px(1.8 * (1. - t * 0.5));
        (
            true,
            Some((
                Bounds::new(
                    point(px(self.x + self.vx * drift), px(self.y + self.vy * drift)),
                    gpui::size(side, side),
                ),
                alpha,
            )),
        )
    }
}

fn fit_text(text: &str, style: &LabelStyle, window: &Window) -> ShapedLine {
    let shape = |text: &str| {
        window.text_system().shape_line(
            text.to_owned().into(),
            style.font_size,
            &[TextRun {
                len: text.len(),
                font: style.font.clone(),
                color: style.color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        )
    };
    let line = shape(text);
    if line.width <= style.width {
        return line;
    }
    // Match the reference's measured ellipsis, retaining complete UTF-8 chars.
    let mut end = text.len();
    while end > 0 && shape(&format!("{}…", &text[..end])).width > style.width {
        end = text[..end].char_indices().next_back().unwrap().0;
    }
    shape(&format!("{}…", text[..end].trim_end()))
}

/// Sample particles along each shaped glyph's bounds on a 1.5 CSS-pixel grid.
/// GPUI 0.2.2 keeps `RenderGlyphParams` crate-private, so we derive glyph ink
/// boxes from the shaped layout and `TextSystem` typographic bounds.
fn sample_text(line: &ShapedLine, size: Size<Pixels>, window: &Window) -> Vec<Particle> {
    let width = f32::from(size.width);
    let height = f32::from(size.height);
    if width <= 0. || height <= 0. {
        return Vec::new();
    }
    let baseline = (height - f32::from(line.ascent) - f32::from(line.descent)) / 2.
        + f32::from(line.ascent);
    let text_system = window.text_system();
    let mut random = RandomState::new().build_hasher();
    let mut next = || {
        random.write_u8(1);
        (random.finish() >> 40) as f32 / (1_u32 << 24) as f32
    };

    let mut particles = Vec::new();
    for run in &line.runs {
        for glyph in &run.glyphs {
            let Some(ch) = line.text.get(glyph.index..).and_then(|s| s.chars().next()) else {
                continue;
            };
            if ch.is_whitespace() {
                continue;
            }
            let gx = f32::from(glyph.position.x);
            let gy = baseline + f32::from(glyph.position.y);
            let (x0, y0, x1, y1) = match text_system.typographic_bounds(run.font_id, line.font_size, ch) {
                Ok(tb) => {
                    let bw = f32::from(tb.size.width).max(f32::from(line.font_size) * 0.22);
                    let bh = f32::from(tb.size.height).max(f32::from(line.font_size) * 0.3);
                    let bx = gx + f32::from(tb.origin.x);
                    let by = gy - f32::from(tb.origin.y) - bh;
                    (bx, by, bx + bw, by + bh)
                }
                Err(_) => {
                    let adv = text_system
                        .advance(run.font_id, line.font_size, ch)
                        .map_or(f32::from(line.font_size) * 0.55, |s| f32::from(s.width));
                    let bh = f32::from(line.ascent) * 0.8;
                    (gx, gy - bh, gx + adv, gy)
                }
            };
            let x0 = x0.max(0.);
            let y0 = y0.max(0.);
            let x1 = x1.min(width);
            let y1 = y1.min(height);
            let mut y = (y0 / STEP).floor() * STEP;
            while y < y1 {
                let mut x = (x0 / STEP).floor() * STEP;
                while x < x1 {
                    if x >= x0 && y >= y0 && next() <= DENSITY {
                        let angle =
                            -std::f32::consts::FRAC_PI_2 + (next() - 0.3) * std::f32::consts::PI;
                        let speed = 6. + next() * 12.;
                        let alpha = 0.65 + next() * 0.35;
                        particles.push(Particle {
                            x,
                            y,
                            alpha,
                            vx: angle.cos() * speed + 4.,
                            vy: angle.sin() * speed * 0.8,
                            life: PARTICLE_LIFE * (0.7 + next() * 0.5),
                            born: None,
                        });
                    }
                    x += STEP;
                }
                y += STEP;
            }
        }
    }
    particles
}

/// Pure transition state helper for unit testing without a GPUI window.
#[derive(Default)]
struct TransitionTracker {
    shown: String,
    active: Option<(Instant, Vec<Particle>, f32)>,
}

impl TransitionTracker {
    fn update(&mut self, text: &str, width: f32, now: Instant, reduce_motion: bool) -> bool {
        if self.shown != text {
            let had_previous = !self.shown.is_empty();
            self.shown = text.to_owned();
            self.active = None;
            if !reduce_motion && had_previous && width > 0. {
                let mut particles = Vec::new();
                let mut x = 0.;
                while x < width {
                    particles.push(Particle {
                        x,
                        y: 4.,
                        alpha: 0.9,
                        vx: 8.,
                        vy: -6.,
                        life: PARTICLE_LIFE,
                        born: None,
                    });
                    x += STEP * 2.;
                }
                self.active = Some((now, particles, width));
            }
        }
        if reduce_motion {
            self.active = None;
        }
        let Some((start, particles, width)) = &mut self.active else {
            return false;
        };
        let elapsed = now.saturating_duration_since(*start).as_secs_f32();
        let edge = edge_at(elapsed, *width);
        let mut alive = elapsed < SWEEP;
        for particle in particles {
            let (active, _) = particle.frame(elapsed, edge);
            alive |= active;
        }
        if !alive {
            self.active = None;
        }
        alive
    }
}

impl State {
    fn prepare(
        &mut self,
        text: &str,
        style: LabelStyle,
        bounds: Bounds<Pixels>,
        now: Instant,
        window: &mut Window,
    ) -> Frame {
        let reduce_motion = crate::motion::reduced() || cfg!(test);
        let changed = self.shown != text;
        if changed || self.style != style {
            self.line = fit_text(text, &style, window);
        }
        if changed {
            let previous = std::mem::replace(&mut self.shown, text.to_owned());
            // A second change restarts from the last target.
            self.transition = None;
            if !reduce_motion && bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                let previous = fit_text(&previous, &style, window);
                let particles = sample_text(&previous, bounds.size, window);
                self.transition = Some(Transition {
                    start: now,
                    previous,
                    size: bounds.size,
                    color: style.color,
                    particles,
                });
            }
        }
        self.style = style;
        if reduce_motion {
            self.transition = None;
        }
        let mut frame = Frame {
            line: self.line.clone(),
            previous: None,
            particles: Vec::new(),
        };
        if let Some(transition) = &mut self.transition {
            let elapsed = now
                .saturating_duration_since(transition.start)
                .as_secs_f32();
            let edge = edge_at(elapsed, transition.size.width.into());
            let mut alive = elapsed < SWEEP;
            for particle in &mut transition.particles {
                let (active, painted) = particle.frame(elapsed, edge);
                alive |= active;
                if let Some((bounds, alpha)) = painted {
                    frame
                        .particles
                        .push((bounds, transition.color.opacity(alpha)));
                }
            }
            if alive {
                frame.previous = Some((transition.previous.clone(), transition.size, edge));
                window.request_animation_frame();
            } else {
                self.transition = None;
            }
        }
        frame
    }
}

impl IntoElement for ParticleText {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for ParticleText {
    type RequestLayoutState = AnyElement;
    type PrepaintState = Frame;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = text_style.line_height_in_pixels(window.rem_size());
        let line = window.text_system().shape_line(
            self.text.clone().into(),
            font_size,
            &[TextRun {
                len: self.text.len(),
                font: text_style.font(),
                color: text_style.color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        let mut space = div()
            .w(line.width)
            .min_w_0()
            .h(line_height)
            .into_any_element();
        let layout_id = space.request_layout(window, cx);
        (layout_id, space)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut AnyElement,
        window: &mut Window,
        _cx: &mut App,
    ) -> Frame {
        let text_style = window.text_style();
        let style = LabelStyle {
            width: bounds.size.width,
            font: text_style.font(),
            font_size: text_style.font_size.to_pixels(window.rem_size()),
            color: text_style.color,
        };
        window.with_element_state(id.unwrap(), |state: Option<State>, window| {
            let mut state = state.unwrap_or_else(|| State {
                shown: self.text.clone(),
                line: fit_text(&self.text, &style, window),
                style: style.clone(),
                transition: None,
            });
            let frame = state.prepare(&self.text, style, bounds, Instant::now(), window);
            (frame, state)
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut AnyElement,
        frame: &mut Frame,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some((previous, size, edge)) = &frame.previous {
            paint_text(&frame.line, bounds, Some((edge - EDGE, *edge)), window, cx);
            let ghost = Bounds::new(bounds.origin, *size);
            paint_text(
                previous,
                ghost,
                Some((edge + EDGE / 2., edge - EDGE / 2.)),
                window,
                cx,
            );
            let canvas = ghost.dilate(px(PAD));
            window.paint_layer(canvas, |window| {
                window.with_content_mask(Some(ContentMask { bounds: canvas }), |window| {
                    for (particle, color) in &frame.particles {
                        window.paint_quad(fill(
                            Bounds::new(bounds.origin + particle.origin, particle.size),
                            *color,
                        ));
                    }
                });
            });
        } else {
            paint_text(&frame.line, bounds, None, window, cx);
        }
    }
}

fn paint_text(
    line: &ShapedLine,
    bounds: Bounds<Pixels>,
    mask: Option<(f32, f32)>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        if let Some((start, end)) = mask {
            const STRIP_W: f32 = 6.0;
            let width = f32::from(bounds.size.width).max(0.);
            let count = (width / STRIP_W).ceil() as usize;
            for i in 0..count {
                let left = i as f32 * STRIP_W;
                let strip_w = STRIP_W.min(width - left);
                let alpha = ((end - (left + strip_w * 0.5)) / (end - start)).clamp(0., 1.);
                if alpha <= 0. {
                    continue;
                }
                let strip = Bounds::new(
                    bounds.origin + point(px(left), px(0.)),
                    gpui::size(px(strip_w), bounds.size.height),
                );
                window.with_content_mask(Some(ContentMask { bounds: strip }), |window| {
                    Style {
                        opacity: Some(alpha),
                        ..Default::default()
                    }
                    .paint(strip, window, cx, |window, cx| {
                        let _ = line.paint(bounds.origin, bounds.size.height, window, cx);
                    });
                });
            }
        } else {
            let _ = line.paint(bounds.origin, bounds.size.height, window, cx);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn edge_sweeps_across_width_with_padding() {
        assert!((edge_at(0., 120.) + EDGE).abs() < 1e-4);
        assert!((edge_at(SWEEP, 120.) - (120. + EDGE)).abs() < 1e-4);
        assert!((edge_at(SWEEP * 0.5, 120.) - 60.).abs() < 1e-4);
    }

    #[test]
    fn particle_stays_unborn_before_edge_then_drifts_and_expires() {
        let mut p = Particle {
            x: 30.,
            y: 10.,
            alpha: 0.8,
            vx: 10.,
            vy: -5.,
            life: 0.5,
            born: None,
        };
        assert_eq!(p.frame(0.1, 20.), (true, None));
        assert!(p.born.is_none());

        let (alive, painted) = p.frame(0.2, 35.);
        assert!(alive);
        assert!(painted.is_some());
        assert_eq!(p.born, Some(0.2));

        let (alive, painted) = p.frame(0.7, 100.);
        assert!(!alive);
        assert!(painted.is_none());
    }

    #[test]
    fn transition_tracker_animates_then_settles_and_respects_reduced_motion() {
        let mut tracker = TransitionTracker::default();
        let t0 = Instant::now();

        // Initial title does not animate.
        assert!(!tracker.update("New thread", 120., t0, false));
        // Unchanged title stays idle.
        assert!(!tracker.update("New thread", 120., t0 + Duration::from_millis(50), false));

        // Renaming starts a transition.
        assert!(tracker.update("Fix tab motion", 120., t0, false));
        assert!(tracker.update("Fix tab motion", 120., t0 + Duration::from_millis(500), false));

        // After sweep + particle lifetime, transition settles to idle.
        let done = t0 + Duration::from_secs_f32(SWEEP + PARTICLE_LIFE + 0.1);
        assert!(!tracker.update("Fix tab motion", 120., done, false));
        assert!(tracker.active.is_none());

        // Reduced motion snaps immediately with no transition.
        assert!(!tracker.update("Another title", 120., done, true));
        assert!(tracker.active.is_none());
    }
}
