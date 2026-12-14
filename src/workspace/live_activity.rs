//! Bounded live window for the activity group of a running turn.
//!
//! Adapted from Monocode live_phase.rs (MIT).
//!
//! While the agent works, the live activity group sits in a box no taller
//! than `min(280px, 45% of the viewport)`. The box has its own scroll that
//! follows the newest step. Scrolling up inside it pauses following until
//! the reader returns to the bottom. Clipped edges fade, and the fade lengths
//! ease over 160ms. Finished groups never use this box.
//!
//! GPUI 0.2.2 has no alpha mask, so the fades are gradients in the pane's
//! background color painted over the content. The list's wheel listener runs
//! before item listeners in the bubble phase, so the box takes wheel input in
//! the capture phase and only when it has room in that direction.
use gpui::{
    AnyElement, Bounds, DispatchPhase, HitboxBehavior, Hsla, Pixels, ScrollHandle, ScrollWheelEvent,
    canvas, div, fill, linear_color_stop, linear_gradient, point, prelude::*, px,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

/// Fade length at the top edge when content is clipped above.
const TOP_FADE: f32 = 24.;
/// Fade length at the bottom edge when content is clipped below.
const BOTTOM_FADE: f32 = 32.;
const EDGE_EASE: Duration = Duration::from_millis(160);

/// Peak alpha of the fades on glass, where the pane itself is translucent.
const GLASS_FADE_ALPHA: f32 = 0.6;

/// The fades' solid end: the gradient's end color on gradient themes, else
/// the background. Glass peaks below solid so no opaque band shows.
pub(super) fn fade_color(colors: &crate::theme::Palette) -> Hsla {
    fade_color_for(colors.background, colors.gradient.map(|g| g.to), colors.glass())
}

fn fade_color_for(background: u32, gradient_to: Option<u32>, glass: bool) -> Hsla {
    let color: Hsla = gpui::rgb(gradient_to.unwrap_or(background)).into();
    if glass { color.opacity(GLASS_FADE_ALPHA) } else { color }
}

/// `min(280px, 45% of the viewport height)`.
pub(super) fn max_height(viewport_height: Pixels) -> Pixels {
    px(280.).min(viewport_height * 0.45)
}

/// Animated top and bottom fade lengths, in logical pixels.
#[derive(Debug, Default)]
struct Edges {
    from: (f32, f32),
    to: (f32, f32),
    changed: Option<Instant>,
    frame: (f32, f32),
}

impl Edges {
    fn value(&self, now: Instant) -> (f32, f32) {
        let progress = self.changed.map_or(1., |at| {
            let t = (now.saturating_duration_since(at).as_secs_f32() / EDGE_EASE.as_secs_f32()).min(1.);
            // CSS `ease-out`.
            crate::motion::cubic_bezier(0., 0., 0.58, 1., t)
        });
        (
            self.from.0 + (self.to.0 - self.from.0) * progress,
            self.from.1 + (self.to.1 - self.from.1) * progress,
        )
    }

    /// Retarget from the current value, so a reversal never jumps.
    fn update(&mut self, target: (f32, f32), now: Instant, reduced: bool) -> (f32, f32) {
        if self.to != target {
            self.from = self.value(now);
            self.to = target;
            self.changed = Some(now);
        }
        if reduced {
            self.from = target;
            self.to = target;
            self.changed = None;
        }
        self.value(now)
    }

    fn animating(&self, now: Instant) -> bool {
        self.changed
            .is_some_and(|at| now.saturating_duration_since(at) < EDGE_EASE)
    }
}

/// Which edges are clipped. GPUI offsets are zero at the top and negative
/// toward the bottom.
fn edge_target(offset: Pixels, max: Pixels) -> (f32, f32) {
    (
        if -offset > px(1.) { TOP_FADE } else { 0. },
        if max + offset > px(1.) { BOTTOM_FADE } else { 0. },
    )
}

/// One wheel step inside the box. Returns the new offset and follow state
/// when the box consumes the step, or `None` to release it to the transcript.
/// GPUI deltas are negative toward the bottom. Only a direction with room is
/// consumed, so reaching an edge hands the next wheel to the outer list.
/// Upward input pauses following; reaching the bottom resumes it.
fn wheel_step(offset: Pixels, max: Pixels, delta: Pixels) -> Option<(Pixels, bool)> {
    let room_up = delta > px(0.) && offset < px(0.);
    let room_down = delta < px(0.) && offset > -max + px(1.);
    if max <= px(1.) || !(room_up || room_down) {
        return None;
    }
    let y = (offset + delta).clamp(-max, px(0.));
    Some((y, delta < px(0.) && -max + px(1.) >= y))
}

/// Scroll and fade state for the one live activity group in view.
#[derive(Default)]
pub(super) struct LiveActivityScroll {
    handle: ScrollHandle,
    /// The `(thread, start block)` of the group this state belongs to.
    key: Cell<Option<(usize, usize)>>,
    following: Rc<Cell<bool>>,
    edges: Rc<RefCell<Edges>>,
}

impl LiveActivityScroll {
    /// Bind to `key`. A new live group starts at the bottom and following.
    fn bind(&self, key: (usize, usize)) {
        if self.key.replace(Some(key)) != Some(key) {
            self.following.set(true);
            self.handle.set_offset(point(px(0.), px(0.)));
            *self.edges.borrow_mut() = Edges::default();
        }
        // Nothing to scroll means the reader is at the bottom.
        if self.handle.max_offset().height <= px(1.) {
            self.following.set(true);
        }
        if self.following.get() {
            // Applied during layout, so appends pin to this frame's bottom.
            self.handle.scroll_to_bottom();
        }
    }

    /// Wrap the live group's body in the bounded, following window.
    pub(super) fn window(
        &self,
        key: (usize, usize),
        body: AnyElement,
        max_height: Pixels,
        fade: Hsla,
        reduced: bool,
    ) -> AnyElement {
        self.bind(key);
        let id = format!("live-activity-{}-{}", key.0, key.1);
        div()
            .relative()
            .w_full()
            .min_w_0()
            .max_h(max_height)
            .child(
                div()
                    .id(gpui::SharedString::from(id))
                    .w_full()
                    .min_w_0()
                    .max_h(max_height)
                    .overflow_y_scroll()
                    .track_scroll(&self.handle)
                    .child(div().w_full().min_w_0().child(body)),
            )
            .child(self.overlay(fade, reduced))
            .into_any_element()
    }

    /// Paints both edge fades and owns nested wheel handling.
    fn overlay(&self, fade: Hsla, reduced: bool) -> AnyElement {
        let handle = self.handle.clone();
        let following = self.following.clone();
        let edges = self.edges.clone();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                // Read in paint, after the scroller clamped and measured.
                let now = Instant::now();
                let target = edge_target(handle.offset().y, handle.max_offset().height);
                let (top, bottom) = {
                    let mut edges = edges.borrow_mut();
                    edges.frame = edges.update(target, now, reduced);
                    if edges.animating(now) {
                        // Frames only while an edge moves; idle costs nothing.
                        window.request_animation_frame();
                    }
                    edges.frame
                };
                paint_fades(bounds, top, bottom, fade, window);

                let view = window.current_view();
                window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    let delta = event.delta.pixel_delta(window.line_height()).y;
                    let offset = handle.offset();
                    if let Some((y, follow)) = wheel_step(offset.y, handle.max_offset().height, delta) {
                        following.set(follow);
                        handle.set_offset(point(offset.x, y));
                        cx.notify(view);
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }
}

fn paint_fades(bounds: Bounds<Pixels>, top: f32, bottom: f32, color: Hsla, window: &mut gpui::Window) {
    let clear = Hsla { a: 0., ..color };
    let height = bounds.size.height;
    if top > 0. {
        let h = px(top).min(height);
        window.paint_quad(fill(
            Bounds::new(bounds.origin, gpui::size(bounds.size.width, h)),
            // 180° runs top to bottom: solid at the top edge.
            linear_gradient(180., linear_color_stop(color, 0.), linear_color_stop(clear, 1.)),
        ));
    }
    if bottom > 0. {
        let h = px(bottom).min(height);
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left(), bounds.bottom() - h),
                gpui::size(bounds.size.width, h),
            ),
            // 0° runs bottom to top: solid at the bottom edge.
            linear_gradient(0., linear_color_stop(color, 0.), linear_color_stop(clear, 1.)),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_color_matches_the_pane() {
        let solid = fade_color_for(0x101010, None, false);
        assert_eq!(solid, gpui::rgb(0x101010).into());
        let gradient = fade_color_for(0x101010, Some(0x202040), false);
        assert_eq!(gradient, gpui::rgb(0x202040).into());
        let glass = fade_color_for(0x101010, None, true);
        assert!((glass.a - GLASS_FADE_ALPHA).abs() < 1e-6);
        let glass_gradient = fade_color_for(0x101010, Some(0x202040), true);
        assert!((glass_gradient.a - GLASS_FADE_ALPHA).abs() < 1e-6);
    }

    #[test]
    fn max_height_is_280_or_45_percent_of_viewport() {
        assert_eq!(max_height(px(1000.)), px(280.));
        assert_eq!(max_height(px(400.)), px(180.));
        assert_eq!(max_height(px(0.)), px(0.));
    }

    #[test]
    fn edge_targets_follow_clipping() {
        // Short content: no fades.
        assert_eq!(edge_target(px(0.), px(0.)), (0., 0.));
        // At the top of tall content: bottom only.
        assert_eq!(edge_target(px(0.), px(300.)), (0., BOTTOM_FADE));
        // At the bottom: top only.
        assert_eq!(edge_target(px(-300.), px(300.)), (TOP_FADE, 0.));
        // In between: both.
        assert_eq!(edge_target(px(-100.), px(300.)), (TOP_FADE, BOTTOM_FADE));
    }

    #[test]
    fn fades_ease_for_160ms_and_reverse_from_the_current_value() {
        let mut edges = Edges::default();
        let now = Instant::now();
        assert_eq!(edges.update((24., 32.), now, false), (0., 0.));
        assert!(edges.animating(now));
        let halfway = now + Duration::from_millis(80);
        let (top, bottom) = edges.value(halfway);
        // Ease-out is past the linear midpoint at half time.
        assert!(top > 12. && top < 24., "{top}");
        assert!((bottom / top - 32. / 24.).abs() < 0.001);
        // Retarget mid-flight starts from where it is.
        assert_eq!(edges.update((0., 32.), halfway, false), (top, bottom));
        let done = halfway + Duration::from_millis(160);
        assert_eq!(edges.value(done), (0., 32.));
        assert!(!edges.animating(done));
        // Unchanged target does not restart the clock.
        edges.update((0., 32.), done, false);
        assert!(!edges.animating(done));
    }

    #[test]
    fn reduced_motion_snaps_edges_without_animating() {
        let mut edges = Edges::default();
        let now = Instant::now();
        assert_eq!(edges.update((24., 0.), now, true), (24., 0.));
        assert!(!edges.animating(now));
        assert_eq!(edges.update((0., 32.), now, true), (0., 32.));
    }

    #[test]
    fn wheel_pauses_on_scroll_up_and_resumes_at_bottom() {
        let max = px(300.);
        // At the bottom, scrolling up is consumed and pauses following.
        assert_eq!(wheel_step(-max, max, px(80.)), Some((px(-220.), false)));
        // Scrolling down without reaching the bottom keeps it paused.
        assert_eq!(wheel_step(px(-220.), max, px(-20.)), Some((px(-240.), false)));
        // Reaching the bottom resumes following, clamped.
        assert_eq!(wheel_step(px(-240.), max, px(-10_000.)), Some((-max, true)));
    }

    #[test]
    fn wheel_releases_at_edges_and_when_nothing_scrolls() {
        let max = px(300.);
        // At the bottom, further down goes to the transcript.
        assert_eq!(wheel_step(-max, max, px(-40.)), None);
        // At the top, further up goes to the transcript.
        assert_eq!(wheel_step(px(0.), max, px(40.)), None);
        // Up from the bottom clamps at the top.
        assert_eq!(wheel_step(-max, max, px(10_000.)), Some((px(0.), false)));
        // Short content never traps the wheel.
        assert_eq!(wheel_step(px(0.), px(0.), px(-40.)), None);
        assert_eq!(wheel_step(px(0.), px(0.5), px(40.)), None);
    }

    #[test]
    fn a_new_group_rebinds_to_following() {
        let scroll = LiveActivityScroll::default();
        scroll.bind((1, 4));
        assert!(scroll.following.get());
        scroll.following.set(false);
        // No overflow measured yet: the reader is at the bottom.
        scroll.bind((1, 4));
        assert!(scroll.following.get());
        scroll.following.set(false);
        scroll.edges.borrow_mut().frame = (24., 0.);
        scroll.bind((1, 9));
        assert!(scroll.following.get());
        assert_eq!(scroll.edges.borrow().frame, (0., 0.));
    }
}
