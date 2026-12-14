//! Reasoning effort as a native 120fps GPUI `Element` slider: spring physics,
//! continuous drag tracking, and GPU quad painting all execute directly inside
//! `Element::paint` without forcing full-workspace re-renders on every frame.
use super::ui::*;
use super::*;
use crate::agent::Choice;
use crate::icons::Glyph;
use gpui_component::{IconName, tooltip::Tooltip};
use std::cell::Cell;

/// Vertical hit area for the slider element (generous grab zone around the rail).
const SLIDER_H: f32 = 38.;
/// Height of the recessed pill rail.
const RAIL_H: f32 = 10.;
/// Resting and active thumb diameters.
const THUMB_REST: f32 = 22.;
const THUMB_DRAG: f32 = 25.;
/// Horizontal inset from the element edges to the first and last stop centers.
const TRACK_INSET: f32 = THUMB_DRAG / 2. + 3.;
/// Natural frequency (rad/s) for critically-damped spring motion.
const SPRING_SNAP_OMEGA: f32 = 24.;
const SPRING_DRAG_OMEGA: f32 = 44.;
const SPRING_SCALE_OMEGA: f32 = 28.;

/// Advance a critically-damped spring `(pos, vel)` toward `target` over `dt` seconds.
/// Unconditionally stable for any frame delta and C1-continuous across target changes.
fn step_spring(pos: f32, vel: f32, target: f32, omega: f32, dt: f32) -> (f32, f32) {
    let dt = dt.clamp(0., 0.05);
    if dt <= 0. {
        return (pos, vel);
    }
    let x = pos - target;
    let exp = (-omega * dt).exp();
    let coeff = vel + omega * x;
    let next_x = (x + coeff * dt) * exp;
    let next_v = (vel - omega * coeff * dt) * exp;
    if next_x.abs() < 0.0004 && next_v.abs() < 0.004 {
        (target, 0.)
    } else {
        (target + next_x, next_v)
    }
}

/// Linearly blend two `0xRRGGBB` colors at `t` in `0.0..=1.0`.
fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0., 1.);
    let ch = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        (ca + (cb - ca) * t).round().clamp(0., 255.) as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Smoothly blended accent colors `(accent, grad_start, grad_end)` for `share` in `0.0..=1.0`.
fn effort_palette(colors: Palette, share: f32) -> (u32, u32, u32) {
    let s = share.clamp(0., 1.);
    let low = if colors.dark { 0x60a5fa } else { 0x3b82f6 };
    let mid = colors.blue;
    let high = 0x6366f1;
    let max = 0xa855f7;
    let end = if s < 0.5 {
        lerp_rgb(low, high, s * 2.)
    } else {
        lerp_rgb(high, max, (s - 0.5) * 2.)
    };
    let accent = if s < 0.35 {
        mid
    } else if s < 0.7 {
        lerp_rgb(mid, high, (s - 0.35) / 0.35)
    } else {
        lerp_rgb(high, max, (s - 0.7) / 0.3)
    };
    let start = lerp_rgb(0x3b82f6, 0x2563eb, s);
    (accent, start, end)
}

/// A calm one-line speed/thoroughness description for an effort choice.
fn effort_description(choice: &Choice) -> String {
    if let Some(detail) = choice.detail.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        return detail.to_string();
    }
    let key = choice.id.to_ascii_lowercase();
    let name = choice.name.to_ascii_lowercase();
    if key.contains("low") || name == "low" || key.contains("min") || key.contains("fast") {
        "Fastest responses, light reasoning".to_string()
    } else if key.contains("med") || name == "medium" || key.contains("bal") {
        "Balanced speed and depth".to_string()
    } else if key.contains("ultra") || name == "ultra" {
        "Deepest possible reasoning for the hardest tasks".to_string()
    } else if key.contains("max") || key.contains("xhigh") || name == "max" {
        "Maximum depth, slowest responses".to_string()
    } else if key.contains("high") || name == "high" {
        "Thorough reasoning for complex tasks".to_string()
    } else {
        format!("{} reasoning effort", choice.name)
    }
}

fn step_for_share(share: f32, steps: usize) -> usize {
    if steps <= 1 {
        return 0;
    }
    (share.clamp(0., 1.) * (steps - 1) as f32).round() as usize
}

fn share_for_step(step: usize, steps: usize) -> f32 {
    if steps <= 1 {
        1.0
    } else {
        (step.min(steps - 1) as f32 / (steps - 1) as f32).clamp(0., 1.)
    }
}

fn share_from_x(bounds: Bounds<Pixels>, x: Pixels) -> f32 {
    let span = (bounds.size.width - px(TRACK_INSET * 2.)).max(px(1.));
    ((x - bounds.left() - px(TRACK_INSET)) / span).clamp(0., 1.)
}

#[derive(Clone, Copy)]
struct SliderInner {
    current: f32,
    target: f32,
    velocity: f32,
    /// `0.0` at rest, `0.35` on hover, `1.0` while dragging.
    scale: f32,
    scale_velocity: f32,
    last_frame: Option<Instant>,
    dragging: bool,
    hovered: bool,
    preview_step: usize,
    last_committed: usize,
    initialized: bool,
}

impl Default for SliderInner {
    fn default() -> Self {
        Self {
            current: 0.,
            target: 0.,
            velocity: 0.,
            scale: 0.,
            scale_velocity: 0.,
            last_frame: None,
            dragging: false,
            hovered: false,
            preview_step: 0,
            last_committed: 0,
            initialized: false,
        }
    }
}

/// Shared paint-time slider state owned by `Workspace` so stop clicks and
/// pointer drags drive the exact same spring without losing momentum.
#[derive(Clone, Default)]
pub(super) struct SliderState(Rc<Cell<SliderInner>>);

impl SliderState {
    pub(super) fn reset(&self) {
        self.0.set(SliderInner::default());
    }

    pub(super) fn is_dragging(&self) -> bool {
        self.0.get().dragging
    }

    pub(super) fn preview_step(&self) -> Option<usize> {
        let inner = self.0.get();
        inner.dragging.then_some(inner.preview_step)
    }

    pub(super) fn set_target(&self, share: f32, step: usize) {
        let mut inner = self.0.get();
        if !inner.initialized {
            inner.current = share;
            inner.initialized = true;
        }
        inner.target = share;
        inner.preview_step = step;
        inner.last_committed = step;
        inner.dragging = false;
        inner.last_frame = Some(Instant::now());
        self.0.set(inner);
    }
}

struct EffortSlider {
    id: ElementId,
    state: SliderState,
    steps: usize,
    committed_at: usize,
    colors: Palette,
    workspace: WeakEntity<Workspace>,
}

impl IntoElement for EffortSlider {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

struct EffortSliderPrepaint {
    hitbox: Hitbox,
}

impl Element for EffortSlider {
    type RequestLayoutState = ();
    type PrepaintState = EffortSliderPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = px(SLIDER_H).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        EffortSliderPrepaint { hitbox }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        let now = Instant::now();
        let reduce = crate::motion::reduced();
        let committed_share = share_for_step(self.committed_at, self.steps);

        let mut inner = self.state.0.get();
        if !inner.initialized {
            inner.current = committed_share;
            inner.target = committed_share;
            inner.velocity = 0.;
            inner.preview_step = self.committed_at;
            inner.last_committed = self.committed_at;
            inner.initialized = true;
            inner.last_frame = Some(now);
        } else if !inner.dragging && inner.last_committed != self.committed_at {
            inner.target = committed_share;
            inner.preview_step = self.committed_at;
            inner.last_committed = self.committed_at;
        }

        let hovered_now = prepaint.hitbox.is_hovered(window);
        inner.hovered = hovered_now;
        window.set_cursor_style(
            if inner.dragging {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::PointingHand
            },
            &prepaint.hitbox,
        );

        let dt = inner
            .last_frame
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
            .unwrap_or(1. / 120.);
        inner.last_frame = Some(now);

        let scale_target = if inner.dragging {
            1.0
        } else if inner.hovered {
            0.35
        } else {
            0.0
        };

        if reduce {
            inner.current = inner.target;
            inner.velocity = 0.;
            inner.scale = scale_target;
            inner.scale_velocity = 0.;
        } else {
            let omega = if inner.dragging {
                SPRING_DRAG_OMEGA
            } else {
                SPRING_SNAP_OMEGA
            };
            let (next_pos, next_vel) =
                step_spring(inner.current, inner.velocity, inner.target, omega, dt);
            inner.current = next_pos;
            inner.velocity = next_vel;

            let (next_scale, next_svel) = step_spring(
                inner.scale,
                inner.scale_velocity,
                scale_target,
                SPRING_SCALE_OMEGA,
                dt,
            );
            inner.scale = next_scale;
            inner.scale_velocity = next_svel;
        }

        let pos_moving = (inner.current - inner.target).abs() > 0.0004 || inner.velocity.abs() > 0.004;
        let scale_moving =
            (inner.scale - scale_target).abs() > 0.002 || inner.scale_velocity.abs() > 0.01;
        if !pos_moving && !scale_moving {
            inner.last_frame = None;
        }
        self.state.0.set(inner);

        if pos_moving || scale_moving {
            window.request_animation_frame();
        }

        let (_, grad_start, grad_end) = effort_palette(self.colors, inner.current);
        paint_slider(
            bounds,
            inner.current,
            self.steps,
            inner.scale,
            grad_start,
            grad_end,
            self.colors,
            window,
        );

        // Mouse down on the slider starts a continuous drag or glides to the click point.
        let state_down = self.state.clone();
        let hitbox_down = prepaint.hitbox.clone();
        let steps_down = self.steps;
        let ws_down = self.workspace.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || e.button != MouseButton::Left
                || !hitbox_down.is_hovered(window)
            {
                return;
            }
            cx.stop_propagation();
            let share = share_from_x(bounds, e.position.x);
            let step = step_for_share(share, steps_down);
            let mut inner = state_down.0.get();
            let step_changed = !inner.dragging || step != inner.preview_step;
            inner.dragging = true;
            inner.target = share;
            inner.preview_step = step;
            inner.last_frame = Some(Instant::now());
            state_down.0.set(inner);
            if step_changed {
                let _ = ws_down.update(cx, |_, cx| cx.notify());
            }
            window.refresh();
        });

        // Mouse move anywhere in the window tracks the drag smoothly without full re-renders.
        let state_move = self.state.clone();
        let steps_move = self.steps;
        let ws_move = self.workspace.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let mut inner = state_move.0.get();
            if inner.dragging {
                if e.pressed_button != Some(MouseButton::Left) {
                    let step = step_for_share(inner.target, steps_move);
                    inner.dragging = false;
                    inner.target = share_for_step(step, steps_move);
                    inner.preview_step = step;
                    inner.last_committed = step;
                    inner.last_frame = Some(Instant::now());
                    state_move.0.set(inner);
                    let _ = ws_move.update(cx, |s, cx| s.commit_effort_step(step, cx));
                    window.refresh();
                    return;
                }
                let share = share_from_x(bounds, e.position.x);
                let step = step_for_share(share, steps_move);
                let step_changed = step != inner.preview_step;
                inner.target = share;
                inner.preview_step = step;
                if inner.last_frame.is_none() {
                    inner.last_frame = Some(Instant::now());
                }
                state_move.0.set(inner);
                if step_changed {
                    let _ = ws_move.update(cx, |_, cx| cx.notify());
                }
                window.refresh();
                return;
            }
            let over = bounds.contains(&e.position);
            if over != inner.hovered {
                inner.hovered = over;
                inner.last_frame = Some(Instant::now());
                state_move.0.set(inner);
                window.refresh();
            }
        });

        // Mouse up anywhere in the window snaps smoothly to the nearest stop and commits once.
        let state_up = self.state.clone();
        let steps_up = self.steps;
        let ws_up = self.workspace.clone();
        window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || e.button != MouseButton::Left {
                return;
            }
            let mut inner = state_up.0.get();
            if !inner.dragging {
                return;
            }
            let share = share_from_x(bounds, e.position.x);
            let step = step_for_share(share, steps_up);
            inner.dragging = false;
            inner.target = share_for_step(step, steps_up);
            inner.preview_step = step;
            inner.last_committed = step;
            inner.last_frame = Some(Instant::now());
            state_up.0.set(inner);
            let _ = ws_up.update(cx, |s, cx| s.commit_effort_step(step, cx));
            window.refresh();
        });
    }
}

/// Paint the track, stop pips, gradient fill, and floating thumb in one GPU pass.
fn paint_slider(
    bounds: Bounds<Pixels>,
    share: f32,
    steps: usize,
    scale: f32,
    grad_start: u32,
    grad_end: u32,
    colors: Palette,
    window: &mut Window,
) {
    let w = f32::from(bounds.size.width);
    if w <= TRACK_INSET * 2. {
        return;
    }
    let cy = f32::from(bounds.top()) + f32::from(bounds.size.height) * 0.5;
    let rail_left = f32::from(bounds.left()) + TRACK_INSET - RAIL_H * 0.5;
    let rail_w = w - TRACK_INSET * 2. + RAIL_H;
    let rail_top = cy - RAIL_H * 0.5;
    let rail_bounds = Bounds::new(point(px(rail_left), px(rail_top)), size(px(rail_w), px(RAIL_H)));

    // 1. Recessed rail background + hairline border.
    let rail_bg = Hsla::from(rgb(colors.hover));
    let rail_border = Hsla::from(rgb(colors.border)).opacity(if colors.dark { 0.7 } else { 0.85 });
    window.paint_quad(quad(
        rail_bounds,
        px(RAIL_H * 0.5),
        rail_bg,
        px(1.),
        rail_border,
        BorderStyle::Solid,
    ));

    // 2. Thumb center X along the usable travel span.
    let travel = (w - TRACK_INSET * 2.).max(1.);
    let thumb_cx = f32::from(bounds.left()) + TRACK_INSET + travel * share.clamp(0., 1.);

    // 3. Gradient fill from the left cap of the rail up to the thumb center.
    let fill_w = (thumb_cx - rail_left + RAIL_H * 0.5).clamp(RAIL_H, rail_w);
    let fill_bounds = Bounds::new(point(px(rail_left), px(rail_top)), size(px(fill_w), px(RAIL_H)));
    window.paint_quad(
        fill(
            fill_bounds,
            linear_gradient(
                90.,
                linear_color_stop(rgb(grad_start), 0.),
                linear_color_stop(rgb(grad_end), 1.),
            ),
        )
        .corner_radii(px(RAIL_H * 0.5)),
    );

    // 4. Subtle detent pips for every stop along the rail.
    if steps > 1 {
        let pip = 3.5_f32;
        for i in 0..steps {
            let stop_share = share_for_step(i, steps);
            let px_x = f32::from(bounds.left()) + TRACK_INSET + travel * stop_share;
            if (px_x - thumb_cx).abs() < THUMB_REST * 0.55 {
                continue;
            }
            let filled = px_x < thumb_cx;
            let pip_color = if filled {
                Hsla::from(rgb(0xffffff)).opacity(0.45)
            } else {
                Hsla::from(rgb(colors.muted)).opacity(if colors.dark { 0.45 } else { 0.35 })
            };
            let pip_bounds = Bounds::new(
                point(px(px_x - pip * 0.5), px(cy - pip * 0.5)),
                size(px(pip), px(pip)),
            );
            window.paint_quad(fill(pip_bounds, pip_color).corner_radii(px(pip * 0.5)));
        }
    }

    // 5. Smoothly interpolated thumb diameter + drag halo.
    let s = scale.clamp(0., 1.);
    let d = THUMB_REST + (THUMB_DRAG - THUMB_REST) * s;
    if s > 0.05 {
        let halo = d + 9. * s;
        let halo_bounds = Bounds::new(
            point(px(thumb_cx - halo * 0.5), px(cy - halo * 0.5)),
            size(px(halo), px(halo)),
        );
        window.paint_quad(
            fill(halo_bounds, Hsla::from(rgb(grad_end)).opacity(0.20 * s))
                .corner_radii(px(halo * 0.5)),
        );
    }

    // 6. Soft drop shadow under the floating thumb.
    let shadow_bounds = Bounds::new(
        point(px(thumb_cx - d * 0.5), px(cy - d * 0.5 + 1.5)),
        size(px(d), px(d)),
    );
    window.paint_quad(
        fill(
            shadow_bounds,
            Hsla::from(rgb(0x000000)).opacity(if colors.dark { 0.42 } else { 0.16 }),
        )
        .corner_radii(px(d * 0.5)),
    );

    // 7. Crisp floating thumb with smoothly blended border accent.
    let thumb_bounds = Bounds::new(
        point(px(thumb_cx - d * 0.5), px(cy - d * 0.5)),
        size(px(d), px(d)),
    );
    let thumb_border = if s > 0.4 {
        Hsla::from(rgb(grad_end)).opacity(0.25 + 0.45 * s)
    } else {
        Hsla::from(rgb(0x000000)).opacity(if colors.dark { 0.25 } else { 0.14 })
    };
    window.paint_quad(quad(
        thumb_bounds,
        px(d * 0.5),
        rgb(0xffffff),
        px(1. + 0.5 * s),
        thumb_border,
        BorderStyle::Solid,
    ));
}

impl Workspace {
    pub(super) fn toggle_effort(&mut self, pointer_opened: bool, cx: &mut Context<Self>) {
        if self
            .dismissed
            .take()
            .is_some_and(|(a, at)| a == "effort" && at.elapsed() < Duration::from_millis(400))
        {
            return;
        }
        if self.effort_open {
            self.close_effort(cx);
            return;
        }
        self.effort_open = true;
        self.effort_slider.reset();
        // Snapshot the anchor once so changing the badge label never shifts the open card.
        self.effort_anchor = self
            .anchors
            .borrow()
            .get("effort")
            .map(|b| b.top_right() - point(px(0.), px(6.)));
        self.effort_motion = pointer_opened.then(|| self.next_motion_action());
        cx.notify();
    }

    /// Commit a stop index chosen by dragging the slider.
    fn commit_effort_step(&mut self, step: usize, cx: &mut Context<Self>) {
        let Some(setting) = self.setting(Role::Effort).cloned() else {
            return;
        };
        let Some(choice) = setting.choices.get(step) else {
            return;
        };
        if choice.id != setting.current {
            self.set_setting(setting.id, choice.id.clone(), cx);
        } else {
            cx.notify();
        }
    }

    /// Spring smoothly to `choice_id` when clicking a stop label or Reset.
    fn animate_effort_to(&mut self, setting_id: String, choice_id: String, cx: &mut Context<Self>) {
        if let Some(setting) = self.setting(Role::Effort) {
            let steps = setting.choices.len();
            if let Some(step) = setting.choices.iter().position(|c| c.id == choice_id) {
                self.effort_slider
                    .set_target(share_for_step(step, steps), step);
            }
        }
        self.set_setting(setting_id, choice_id, cx);
    }

    pub(super) fn close_effort(&mut self, cx: &mut Context<Self>) {
        if self.effort_open {
            self.effort_open = false;
            self.effort_motion = None;
            self.effort_anchor = None;
            self.effort_slider.reset();
            cx.notify();
        }
    }

    pub(super) fn effort_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = palette(cx);
        let thread = self.current_thread()?;
        let setting = self.setting(Role::Effort)?;
        let steps = setting.choices.len();
        let committed_at = setting
            .choices
            .iter()
            .position(|c| c.id == setting.current)
            .unwrap_or(0);
        let active_at = self
            .effort_slider
            .preview_step()
            .filter(|&i| i < steps)
            .unwrap_or(committed_at);
        let active_choice = setting.choices.get(active_at);
        let active_name = active_choice
            .map(|c| c.name.clone())
            .unwrap_or_else(|| setting.current_name().to_string());
        let description = active_choice
            .map(effort_description)
            .unwrap_or_else(|| "Adjust reasoning depth".to_string());
        let model = self.setting(Role::Model).map(|m| m.current_name().to_string());

        let default = thread
            .defaults
            .iter()
            .find(|(id, _)| *id == setting.id)
            .map(|(_, v)| v.clone());
        let active_id = active_choice.map(|c| c.id.as_str()).unwrap_or(&setting.current);
        let can_reset = default.as_deref().is_some_and(|d| d != active_id);

        let (title_accent, _, _) = effort_palette(colors, share_for_step(active_at, steps));

        let slider = EffortSlider {
            id: ElementId::Name("effort-track".into()),
            state: self.effort_slider.clone(),
            steps,
            committed_at,
            colors,
            workspace: cx.weak_entity(),
        };

        let setting_id = setting.id.clone();
        let mut stops_row = row().w_full().px(px(2.));
        for (i, choice) in setting.choices.iter().enumerate() {
            let active = i == active_at;
            let choice_id = choice.id.clone();
            let id = setting_id.clone();
            let align = if steps <= 1 || (i > 0 && i + 1 < steps) {
                div().flex_1().min_w_0().flex().justify_center()
            } else if i == 0 {
                div().flex_1().min_w_0().flex().justify_start()
            } else {
                div().flex_1().min_w_0().flex().justify_end()
            };
            stops_row = stops_row.child(
                align.child(
                    div()
                        .id(("effort-stop", i))
                        .px(px(3.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .whitespace_nowrap()
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .cursor_pointer()
                        .text_color(rgb(if active { colors.text } else { colors.quiet }))
                        .when(active, |s| s.font_weight(FontWeight::MEDIUM))
                        .when(!active, |s| s.hover(|s| s.text_color(rgb(colors.muted))))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.animate_effort_to(id.clone(), choice_id.clone(), cx);
                        }))
                        .child(choice.name.clone()),
                ),
            );
        }

        let reset = {
            let (id, default) = (setting.id.clone(), default.clone());
            row()
                .id("effort-reset")
                .size(px(22.))
                .justify_center()
                .rounded(px(5.))
                .text_color(rgb(if can_reset { colors.muted } else { colors.quiet }))
                .when(can_reset, |s| {
                    s.cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                        .tooltip(|w, cx| Tooltip::new("Back to the default").build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(default) = &default {
                                s.animate_effort_to(id.clone(), default.clone(), cx);
                            }
                        }))
                })
                .child(icon(Glyph::RotateCcw).size(px(12.)))
        };

        let model_line = model.map(|name| {
            row()
                .id("effort-model")
                .h(px(crate::theme::scaled_ui(18.)))
                .gap(px(2.))
                .px_1()
                .rounded(px(4.))
                .whitespace_nowrap()
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(colors.text)))
                .child(name)
                .child(icon(IconName::ChevronRight).size(px(11.)))
                .on_click(cx.listener(|s, e: &ClickEvent, window, cx| {
                    s.close_effort(cx);
                    let weak = cx.weak_entity();
                    let build: crate::menu::Builder = Rc::new(move |cx: &App| {
                        weak.upgrade()
                            .and_then(|w| {
                                w.read(cx)
                                    .setting(Role::Model)
                                    .map(|m| chat::choices(m, weak.clone(), false))
                            })
                            .unwrap_or_default()
                    });
                    s.open_popover(
                        !e.is_keyboard(),
                        "model",
                        Point::default(),
                        Corner::BottomRight,
                        300.,
                        Some("Filter models…"),
                        build,
                        window,
                        cx,
                    );
                }))
        });

        Some(
            col()
                .id("effort-popover")
                .occlude()
                .w(px(320.))
                .px(px(14.))
                .pt(px(12.))
                .pb(px(12.))
                .gap(px(8.))
                .map(|s| colors.frosted(s, colors.popover_bg(), px(16.)))
                .border_1()
                .border_color(rgb(colors.popover_border))
                .rounded(px(16.))
                .shadow_lg()
                .on_mouse_down_out(cx.listener(|s, _, _, cx| {
                    if s.effort_open && !s.effort_slider.is_dragging() {
                        s.dismissed = Some(("effort", Instant::now()));
                        s.close_effort(cx);
                    }
                }))
                .child(
                    row()
                        .items_start()
                        .justify_between()
                        .child(
                            row()
                                .size(px(22.))
                                .justify_center()
                                .text_color(rgb(colors.quiet))
                                .child(icon(Glyph::Sparkle).size(px(14.))),
                        )
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .h(px(crate::theme::scaled_ui(22.)))
                                        .flex()
                                        .items_center()
                                        .whitespace_nowrap()
                                        .text_size(px(crate::theme::scaled_ui(16.)))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(title_accent))
                                        .child(active_name),
                                )
                                .children(model_line),
                        )
                        .child(reset),
                )
                .child(col().gap(px(2.)).child(slider).child(stops_row))
                .child(
                    div()
                        .w_full()
                        .h(px(crate::theme::scaled_ui(30.)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_center()
                        .text_size(px(crate::theme::scaled_ui(11.)))
                        .line_height(px(crate::theme::scaled_ui(15.)))
                        .text_color(rgb(colors.quiet))
                        .child(description),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{SPRING_SNAP_OMEGA, effort_description, lerp_rgb, step_spring};
    use crate::agent::Choice;

    fn choice(id: &str, name: &str, detail: Option<&str>) -> Choice {
        Choice {
            id: id.into(),
            name: name.into(),
            detail: detail.map(Into::into),
        }
    }

    #[test]
    fn effort_descriptions_prefer_detail_or_level_defaults() {
        assert_eq!(
            effort_description(&choice("low", "Low", None)),
            "Fastest responses, light reasoning"
        );
        assert_eq!(
            effort_description(&choice("medium", "Medium", None)),
            "Balanced speed and depth"
        );
        assert_eq!(
            effort_description(&choice("high", "High", None)),
            "Thorough reasoning for complex tasks"
        );
        assert_eq!(
            effort_description(&choice("max", "Max", None)),
            "Maximum depth, slowest responses"
        );
        assert_eq!(
            effort_description(&choice("custom", "Custom", Some("Provider detail"))),
            "Provider detail"
        );
    }

    #[test]
    fn lerp_rgb_blends_endpoints_and_midpoint() {
        assert_eq!(lerp_rgb(0x000000, 0xffffff, 0.0), 0x000000);
        assert_eq!(lerp_rgb(0x000000, 0xffffff, 1.0), 0xffffff);
        assert_eq!(lerp_rgb(0x000000, 0xffffff, 0.5), 0x808080);
    }

    #[test]
    fn critically_damped_spring_converges_monotonically_without_overshoot() {
        let mut pos = 0.0_f32;
        let mut vel = 0.0_f32;
        for _ in 0..120 {
            let (next_pos, next_vel) = step_spring(pos, vel, 1.0, SPRING_SNAP_OMEGA, 1. / 120.);
            assert!(next_pos >= pos && next_pos <= 1.0);
            pos = next_pos;
            vel = next_vel;
        }
        assert!((pos - 1.0).abs() < 1e-4);
        assert!(vel.abs() < 1e-3);
    }
}
