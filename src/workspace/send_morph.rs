//! Adapted from Monocode send_morph.rs (MIT)
//!
//! The composer's submit button as one morphing control. Empty, it is a
//! small raised square holding its glyph; with something to send it grows
//! into a pill that names what will happen (Send, Queue, Continue, Run),
//! and while a turn runs with nothing typed it settles back into a square
//! with a stop mark. When the action changes the glyph and label roll.
//! The motion is frame-driven and stops requesting frames once it settles.
use super::ui::{icon, text_width};
use crate::icons::Glyph;
use crate::theme::Palette;
use gpui::{
    AnyElement, Bounds, BoxShadow, Corners, Edges, Hsla, MouseButton, Pixels, Window, canvas, div,
    point, prelude::*, px, rgb, size,
};
use gpui_component::IconName;
use std::time::{Duration, Instant};

const HEIGHT: f32 = 26.;
/// The same soft corner square or pill: it widens, it never turns round.
const RADIUS: f32 = 7.;
/// The collapsed square, and the glyph's slot inside the pill.
const SQUARE: f32 = 26.;
const GLYPH: f32 = 14.;
const LABEL_GAP: f32 = 6.;
const LABEL_SIZE: f32 = 12.;
const PAD_RIGHT: f32 = 10.;
const MORPH: Duration = Duration::from_millis(320);
const ROLL: Duration = Duration::from_millis(240);

/// What a click on the button does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Action {
    Send,
    Continue,
    Queue,
    Run,
    Stop,
}

impl Action {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Send => "Send",
            Self::Continue => "Continue",
            Self::Queue => "Queue",
            Self::Run => "Run",
            Self::Stop => "Stop",
        }
    }
    /// Where the action sits in the roll: a later one rises, an earlier one drops.
    fn rank(self) -> i32 {
        match self {
            Self::Send | Self::Continue => 0,
            Self::Queue => 1,
            Self::Run => 2,
            Self::Stop => 4,
        }
    }
}

/// What the button offers right now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Face {
    pub action: Action,
    /// Grown into a pill that shows the label.
    pub expanded: bool,
    pub enabled: bool,
}

impl Face {
    /// Picks the face from the composer's state, mirroring the old send button.
    pub(crate) fn pick(busy: bool, shell_mode: bool, shell_ready: bool, empty: bool, resume: bool) -> Self {
        let (action, expanded, enabled) = if shell_mode {
            (Action::Run, shell_ready, shell_ready)
        } else if busy {
            if empty { (Action::Stop, false, true) } else { (Action::Queue, true, true) }
        } else if resume {
            (Action::Continue, true, true)
        } else {
            (Action::Send, !empty, !empty)
        };
        Self { action, expanded, enabled }
    }
}

/// The button's motion between renders.
#[derive(Default)]
pub(crate) struct Morph {
    shown: Option<Face>,
    width: Option<(f32, f32, Instant)>,
    roll: Option<(Face, f32, Instant)>,
}

/// One render's worth of the morph.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    pub width: f32,
    /// How grown the pill is, 0 square to 1 full label.
    pub open: f32,
    /// The line rolling out, its direction and the eased progress.
    roll: Option<(Face, f32, f32)>,
    pub moving: bool,
}

fn ease(start: Instant, length: Duration, now: Instant) -> f32 {
    let t = now.saturating_duration_since(start).as_secs_f32() / length.as_secs_f32();
    crate::motion::ease_out_natural(t.clamp(0., 1.))
}

/// The pill's width for `label` in the interface font.
pub(crate) fn expanded_width(label: &str, window: &Window) -> f32 {
    // Measured at regular weight; the label is medium, so leave a little slack.
    let text = f32::from(text_width(window, label, crate::theme::scaled_ui(LABEL_SIZE)));
    SQUARE + text + PAD_RIGHT + 2.
}

impl Morph {
    /// Steps toward `face`, whose pill is `target` wide when expanded.
    pub(crate) fn frame(&mut self, face: Face, target: f32, animate: bool) -> Frame {
        self.frame_at(face, target, animate, Instant::now())
    }

    fn frame_at(&mut self, face: Face, target: f32, animate: bool, now: Instant) -> Frame {
        let to = if face.expanded { target } else { SQUARE };
        let previous = self.shown.replace(face);
        // Width: ease from wherever it is now toward the new size.
        let current = self
            .width
            .map_or(to, |(from, goal, start)| from + (goal - from) * ease(start, MORPH, now));
        match self.width {
            Some((_, goal, _)) if (goal - to).abs() < 0.5 => {}
            _ => self.width = Some((if animate { current } else { to }, to, now)),
        }
        if !animate {
            self.width = Some((to, to, now));
            self.roll = None;
        }
        // The line rolls when the action changes, not when it only grows.
        if let Some(previous) = previous.filter(|p| animate && p.action != face.action) {
            let dir = if face.action.rank() >= previous.action.rank() { 1. } else { -1. };
            self.roll = Some((previous, dir, now));
        }
        let (from, goal, start) = self.width.unwrap_or((to, to, now));
        let grow = ease(start, MORPH, now);
        let width = from + (goal - from) * grow;
        let roll = self.roll.and_then(|(face, dir, start)| {
            let p = ease(start, ROLL, now);
            (p < 1.).then_some((face, dir, p))
        });
        if roll.is_none() {
            self.roll = None;
        }
        let span = (target.max(from) - SQUARE).max(1.);
        Frame {
            width,
            open: ((width - SQUARE) / span).clamp(0., 1.),
            roll,
            // A width already at its goal needs no frames, so idle stays idle.
            moving: (grow < 1. && (goal - from).abs() >= 0.5) || roll.is_some(),
        }
    }
}

/// The fill and its ink.
fn palette(face: Face, colors: Palette) -> (Hsla, Hsla) {
    let c = |v: u32| Hsla::from(rgb(v));
    if !face.enabled {
        return (c(colors.hover), c(colors.quiet));
    }
    match face.action {
        Action::Run => (c(colors.green), c(colors.primary_text)),
        // The inverse of the surface, so the stop reads as its own control.
        Action::Stop => (c(colors.text), c(colors.background)),
        _ => (c(colors.blue), c(colors.primary_text)),
    }
}

fn shade(color: Hsla, by: f32) -> Hsla {
    let mut c = color;
    c.l = (c.l + by).clamp(0., 1.);
    c
}

fn black(a: f32) -> Hsla {
    gpui::black().opacity(a)
}

fn white(a: f32) -> Hsla {
    gpui::white().opacity(a)
}

/// The raised surface: a ring just outside, a contact shadow and soft drop,
/// a fill lighter at the top, a bright top rim and a hairline edge.
/// Disabled, it stays flat with only a faint ring.
fn surface(fill: Hsla, enabled: bool, open: f32, light: bool, radius: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let corners = Corners::all(px(radius));
            let inner = |by: f32| -> Bounds<Pixels> {
                Bounds::new(
                    bounds.origin + point(px(by), px(by)),
                    size(bounds.size.width - px(by * 2.), bounds.size.height - px(by * 2.)),
                )
            };
            let shadow = |y: f32, blur: f32, spread: f32, color: Hsla| BoxShadow {
                color,
                offset: point(px(0.), px(y)),
                blur_radius: px(blur),
                spread_radius: px(spread),
            };
            if enabled {
                window.paint_shadows(
                    bounds,
                    corners,
                    &[
                        shadow(1., 1., 0., black(if light { 0.1 } else { 0.22 })),
                        shadow(2., 4., -1., black(if light { 0.05 } else { 0.12 })),
                        shadow(2., 8., -2., fill.opacity(0.18 * open)),
                    ],
                );
            }
            let ring = match (light, enabled) {
                (true, true) => black(0.14),
                (true, false) => black(0.06),
                (false, true) => white(0.22),
                (false, false) => white(0.06),
            };
            window.paint_quad(gpui::fill(inner(-1.), ring).corner_radii(Corners::all(px(radius + 1.))));
            // White has nothing lighter, so its base settles a step below
            // white and the top keeps the white.
            let (top, bottom) = if enabled {
                let base = shade(fill, -(fill.l - 0.9).max(0.));
                (shade(base, 0.1), base)
            } else {
                (fill, fill)
            };
            window.paint_quad(
                gpui::fill(
                    bounds,
                    gpui::linear_gradient(
                        180.,
                        gpui::linear_color_stop(top, 0.),
                        gpui::linear_color_stop(bottom, 1.),
                    ),
                )
                .corner_radii(corners),
            );
            if enabled {
                let edge = |widths: Edges<Pixels>, color: Hsla| {
                    gpui::fill(inner(0.), gpui::transparent_black())
                        .corner_radii(corners)
                        .border_widths(widths)
                        .border_color(color)
                };
                let rim = Edges { top: px(1.), right: px(0.), bottom: px(0.), left: px(0.) };
                let base = Edges { top: px(0.), right: px(0.), bottom: px(1.), left: px(0.) };
                window.paint_quad(edge(rim, white(0.55)));
                window.paint_quad(edge(base, black(0.12)));
                window.paint_quad(edge(Edges::all(px(1.)), black(0.1)));
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// One line of the button: its glyph (or stop square) and, as the pill
/// opens, its label.
fn line(face: Face, ink: Hsla, open: f32) -> gpui::Div {
    let glyph: AnyElement = match face.action {
        Action::Stop => div().size(px(10.)).rounded(px(2.)).bg(ink).into_any_element(),
        Action::Run => icon(Glyph::Terminal).size(px(13.)).text_color(ink).into_any_element(),
        Action::Continue => icon(Glyph::Play).size(px(12.)).text_color(ink).into_any_element(),
        Action::Send | Action::Queue => {
            icon(IconName::ArrowUp).size(px(GLYPH)).text_color(ink).into_any_element()
        }
    };
    div()
        .h(px(HEIGHT))
        .flex()
        .items_center()
        .pl(px((SQUARE - GLYPH) / 2.))
        .gap(px(LABEL_GAP))
        .child(
            div()
                .size(px(GLYPH))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(glyph),
        )
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(crate::theme::scaled_ui(LABEL_SIZE)))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(ink)
                .opacity(open)
                .child(face.action.label()),
        )
}

/// The button for `face` at `frame`. The caller adds its click and tooltip.
pub(crate) fn button(id: &'static str, face: Face, frame: &Frame, colors: Palette) -> gpui::Stateful<gpui::Div> {
    let (fill, ink) = palette(face, colors);
    let open = frame.open;
    let radius = colors.corner(RADIUS);
    let lines: Vec<AnyElement> = match frame.roll {
        // The new action rises in as the old one leaves, or drops back.
        Some((old, dir, p)) => {
            let (_, old_ink) = palette(old, colors);
            vec![
                line(old, old_ink, open)
                    .absolute()
                    .left_0()
                    .top(px(-dir * p * HEIGHT))
                    .opacity(1. - p)
                    .into_any_element(),
                line(face, ink, open)
                    .absolute()
                    .left_0()
                    .top(px(dir * (1. - p) * HEIGHT))
                    .opacity(p.max(0.2))
                    .into_any_element(),
            ]
        }
        None => vec![line(face, ink, open).absolute().left_0().top_0().into_any_element()],
    };
    div()
        .id(id)
        .debug_selector(move || id.into())
        .group(id)
        .flex_shrink_0()
        .relative()
        .w(px(frame.width))
        .h(px(HEIGHT))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .child(surface(fill, face.enabled, open, !colors.dark, radius))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .rounded(px(radius))
                .overflow_hidden()
                .children(lines),
        )
        .when(face.enabled, |d| {
            d.cursor_pointer().active(|s| s.opacity(0.85)).child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .rounded(px(radius))
                    .group_hover(id, |s| s.bg(white(0.08))),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faces_follow_composer_state() {
        let pick = Face::pick;
        assert_eq!(pick(false, false, false, true, false), Face { action: Action::Send, expanded: false, enabled: false });
        assert_eq!(pick(false, false, false, false, false), Face { action: Action::Send, expanded: true, enabled: true });
        assert_eq!(pick(false, false, false, true, true).action, Action::Continue);
        assert_eq!(pick(true, false, false, true, false), Face { action: Action::Stop, expanded: false, enabled: true });
        assert_eq!(pick(true, false, false, false, false).action, Action::Queue);
        assert_eq!(pick(true, true, false, false, false), Face { action: Action::Run, expanded: false, enabled: false });
        assert_eq!(pick(false, true, true, false, false), Face { action: Action::Run, expanded: true, enabled: true });
    }

    #[test]
    fn morph_snaps_without_animation_and_settles() {
        let mut m = Morph::default();
        let now = Instant::now();
        let send = Face::pick(false, false, false, false, false);
        let f = m.frame_at(send, 80., false, now);
        assert_eq!((f.width, f.open, f.moving), (80., 1., false));
        let stop = Face::pick(true, false, false, true, false);
        let f = m.frame_at(stop, 70., false, now);
        assert_eq!((f.width, f.moving), (SQUARE, false));
        assert!(f.roll.is_none());
    }

    #[test]
    fn morph_rolls_on_action_change_only() {
        let mut m = Morph::default();
        let t0 = Instant::now();
        let empty = Face::pick(false, false, false, true, false);
        let typed = Face::pick(false, false, false, false, false);
        assert!(!m.frame_at(empty, 80., true, t0).moving);
        let f = m.frame_at(typed, 80., true, t0);
        assert!(f.moving && f.roll.is_none(), "growing alone does not roll");
        let f = m.frame_at(typed, 80., true, t0 + MORPH);
        assert_eq!((f.width, f.moving), (80., false));
        let queue = Face::pick(true, false, false, false, false);
        let f = m.frame_at(queue, 84., true, t0 + MORPH);
        assert!(f.roll.is_some_and(|(old, dir, _)| old.action == Action::Send && dir > 0.));
        let f = m.frame_at(queue, 84., true, t0 + MORPH * 3);
        assert!(!f.moving && f.roll.is_none());
    }
}
