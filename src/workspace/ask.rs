//! Inline permission prompts and agent question cards.
use super::chat::{collapse_lines, middle_truncate};
use super::ui::*;
use super::*;
use crate::{
    agent::{Answer, QuestionKind},
    icons::Glyph,
    model::{Ask, AskOutcome, Permission},
};
use gpui_component::{IconName, input::Input, tooltip::Tooltip};

/// A choice's mark: a round one for pick-one, a square one for pick-any.
fn mark(colors: Palette, square: bool, on: bool) -> Div {
    div()
        .size(px(13.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(if square { px(3.) } else { px(7.) })
        .border_1()
        .border_color(rgb(if on { colors.blue } else { colors.quiet }))
        .when(on, |s| s.bg(rgb(colors.blue)))
        .when(on && square, |s| s.child(icon(IconName::Check).size(px(10.)).text_color(rgb(colors.primary_text))))
        .when(on && !square, |s| s.child(div().size(px(5.)).rounded(px(3.)).bg(rgb(colors.primary_text))))
}

/// "Question: answer", the question muted. Long questions wrap cleanly above
/// the answer so they never push the answer off-screen.
fn span_pair(colors: Palette, name: &str, answer: &str) -> Div {
    if name.chars().count() > 42 {
        col()
            .w_full()
            .min_w_0()
            .gap(px(2.))
            .child(div().min_w_0().text_color(rgb(colors.muted)).child(name.to_string()))
            .child(div().min_w_0().text_color(rgb(colors.text)).child(answer.to_string()))
    } else {
        row()
            .w_full()
            .min_w_0()
            .items_start()
            .gap_1()
            .child(div().min_w_0().text_color(rgb(colors.muted)).child(format!("{name}:")))
            .child(div().flex_1().min_w_0().child(answer.to_string()))
    }
}

impl Workspace {
    /// Inline permission prompt when pending, or quiet muted/red tag when denied/blocked.
    /// Settled allowed permissions are suppressed so green "Allow" pills never stack.
    pub(super) fn permission_block(&self, colors: Palette, permission: &Permission, cx: &mut Context<Self>) -> Div {
        let id = permission.id;
        let full_title = permission.title.trim();
        let tip_text = (full_title.chars().count() > 76 || full_title.contains(['\n', '\r']))
            .then(|| middle_truncate(full_title, 600));
        let title = self.compact_title(&permission.title, 76);
        if let Some(chosen) = &permission.chosen {
            let allowed = permission.allowed();
            if allowed == Some(true) {
                return div();
            }
            let blocked_plan = chosen == "Blocked (Plan)";
            let (tag_label, tint_bg, tint_fg) = if blocked_plan {
                ("Blocked in Plan mode", colors.amber_tint, colors.amber)
            } else if allowed == Some(false) {
                ("Denied", colors.red_tint, colors.red)
            } else {
                ("Dismissed", colors.hover, colors.quiet)
            };
            let settled = row()
                .id(SharedString::from(format!("permission-settled-{id}")))
                .h(px(22.))
                .px(px(6.))
                .gap(px(6.))
                .overflow_hidden()
                .items_center()
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.)))
                .when_some(tip_text, |s, tip| {
                    s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(colors.corner(4.)))
                        .bg(rgb(tint_bg))
                        .text_size(px(crate::theme::scaled_mono(10.)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(tint_fg))
                        .child(tag_label),
                )
                .child(
                    one_line(title, 18.)
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(colors.quiet)),
                );
            return div().child(settled);
        }

        let mut actions = row().flex_wrap().items_center().gap_2();
        let has_allow = permission.answers.iter().any(|a| a.allow);
        let mut tagged_allow = false;
        let mut tagged_deny = false;
        for (i, Answer { id: answer, name, allow }) in permission.answers.iter().enumerate() {
            let (answer, name, allow) = (answer.clone(), name.clone(), *allow);
            let (btn_label, tip) = if allow && !tagged_allow {
                tagged_allow = true;
                (format!("[Y] {name}"), Some("Allow · Y or ↵"))
            } else if !allow && !tagged_deny {
                tagged_deny = true;
                (format!("[N] {name}"), Some("Deny · N"))
            } else {
                (name.clone(), None)
            };
            let is_primary = allow && i == 0;
            actions = actions.child(
                row()
                    .id(SharedString::from(format!("answer-{id}-{i}")))
                    .h(px(24.))
                    .px(px(8.))
                    .rounded(px(colors.corner(4.)))
                    .font_family(mono())
                    .text_size(px(crate::theme::scaled_mono(11.5)))
                    .cursor_pointer()
                    .map(|s| {
                        if is_primary {
                            s.bg(rgb(colors.blue))
                                .text_color(rgb(colors.primary_text))
                                .font_weight(FontWeight::MEDIUM)
                                .hover(|s| s.opacity(0.9))
                        } else {
                            s.border_1()
                                .border_color(rgb(colors.border))
                                .text_color(rgb(colors.muted))
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                        }
                    })
                    .when_some(tip, |s, tip| {
                        s.tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                    })
                    .child(btn_label)
                    .on_click(cx.listener(move |s, _, _, cx| s.answer(id, Some((answer.clone(), name.clone())), cx))),
            );
        }
        if has_allow {
            actions = actions.child(
                row()
                    .id(SharedString::from(format!("allow-all-{id}")))
                    .debug_selector(move || format!("allow-all-{id}"))
                    .h(px(24.))
                    .px(px(8.))
                    .rounded(px(colors.corner(4.)))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .font_family(mono())
                    .text_size(px(crate::theme::scaled_mono(11.5)))
                    .text_color(rgb(colors.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .tooltip(|w, cx| Tooltip::new("Auto-approve all permissions in this thread · A").build(w, cx))
                    .child("[A] Allow all")
                    .on_click(cx.listener(|s, _, _, cx| s.allow_all_for_thread(cx))),
            );
        }
        actions = actions.child(
            row()
                .id(SharedString::from(format!("permission-cancel-{id}")))
                .h(px(24.))
                .px(px(8.))
                .rounded(px(colors.corner(4.)))
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.5)))
                .text_color(rgb(colors.quiet))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.red)))
                .tooltip(|w, cx| Tooltip::new("Interrupt active turn · Esc").build(w, cx))
                .child("[Esc] Cancel")
                .on_click(cx.listener(|s, _, _, cx| s.stop(cx))),
        );

        let show_preview = !full_title.is_empty()
            && (full_title != title || full_title.contains('\n'));
        let preview_text = show_preview.then(|| middle_truncate(full_title, 220));

        col()
            .my_1()
            .ml(px(4.))
            .px_3()
            .py_2()
            .gap(px(8.))
            .rounded(px(colors.corner(4.)))
            .border_1()
            .border_color(rgb(colors.amber))
            .bg(Hsla::from(rgb(colors.amber_tint)).opacity(0.24))
            .child(
                row()
                    .gap(px(6.))
                    .items_center()
                    .child(icon(Glyph::ShieldCheck).size(px(13.)).flex_shrink_0().text_color(rgb(colors.amber)))
                    .child(
                        div()
                            .id(SharedString::from(format!("permission-pending-title-{id}")))
                            .flex_1()
                            .min_w_0()
                            .text_size(px(crate::theme::scaled_ui(12.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                            .when_some(tip_text, |s, tip| {
                                s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            })
                            .child(one_line(title, 18.)),
                    ),
            )
            .when_some(preview_text, |s, preview| {
                s.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded(px(colors.corner(4.)))
                        .bg(rgb(colors.panel))
                        .border_1()
                        .border_color(rgb(colors.row_border))
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(11.)))
                        .text_color(rgb(colors.muted))
                        .child(preview),
                )
            })
            .child(actions)
    }

    /// The agent's questions: one-of and many-of choices, yes or no, and
    /// typed answers, sent together. Once settled, the answers given.
    pub(super) fn ask_block(&self, window: &Window, colors: Palette, thread: usize, ask: &Ask, cx: &mut Context<Self>) -> Div {
        let id = ask.id;
        // Only the first waiting card takes keys; the cursor shows while it has them.
        let keyed = self.waiting_ask().is_some_and(|(t, a)| t == thread && a.id == id);
        let cursor = self
            .ask_position()
            .filter(|_| keyed && self.ask_focus.is_focused(window))
            .map(|(_, _, q, c)| (q, c));
        let small = px(crate::theme::scaled_ui(12.5));
        match &ask.outcome {
            Some(outcome) => {
                let (summary_text, answers) = match outcome {
                    AskOutcome::Answered(answers) if answers.len() == 1 => {
                        (format!("Answered · {}", collapse_lines(&answers[0].1)), Some(answers))
                    }
                    AskOutcome::Answered(answers) if !answers.is_empty() => {
                        (format!("Answered · {} questions", answers.len()), Some(answers))
                    }
                    AskOutcome::Answered(_) => ("Sent with no answers".to_string(), None),
                    AskOutcome::Skipped => ("Skipped question".to_string(), None),
                    AskOutcome::Dismissed => ("Dismissed question".to_string(), None),
                };
                let expandable = answers.is_some();
                let open = expandable && self.open_asks.contains(&(thread, id));
                let summary_row = row()
                    .id(SharedString::from(format!("ask-settled-{thread}-{id}")))
                    .items_center()
                    .gap_2()
                    .py(px(4.))
                    .text_size(small)
                    .text_color(rgb(colors.muted))
                    .when(expandable, |s| {
                        s.cursor_pointer()
                            .hover(|h| h.text_color(rgb(colors.text)))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if !s.open_asks.remove(&(thread, id)) {
                                    s.open_asks.insert((thread, id));
                                }
                                cx.notify();
                            }))
                    })
                    .child(icon(Glyph::Message).size(px(13.)).text_color(rgb(colors.quiet)))
                    .child(one_line(summary_text, 18.).flex_1().min_w_0())
                    .when(expandable, |s| {
                        s.child(
                            icon(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                                .size(px(12.))
                                .text_color(rgb(colors.quiet)),
                        )
                    });
                return col()
                    .my_1()
                    .child(summary_row)
                    .when(open, |s| {
                        let mut list = col().px_3().py_2().gap(px(8.)).text_size(small);
                        if let Some(answers) = answers {
                            for (name, answer) in answers {
                                list = list.child(div().line_height(relative(1.45)).child(span_pair(colors, name, answer)));
                            }
                        }
                        s.child(card(colors).mb_1().child(list))
                    });
            }
            None => {}
        }
        let header = row()
            .items_start()
            .gap_2()
            .child(row().h(px(20.)).child(icon(Glyph::Message).text_color(rgb(colors.blue))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_height(relative(1.5))
                    .child(ask.message.clone()),
            );
        let mut body = col().px_3().py(px(8.)).gap(px(10.)).child(header);
        let several = ask.questions.len() > 1;
        for (qi, q) in ask.questions.iter().enumerate() {
            let field = q.field.clone();
            let picked = ask.picks.get(&q.field).cloned().unwrap_or_default();
            let mut section = col().pl(px(22.)).gap(px(4.));
            let mut heading = row().gap_1().items_start().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted));
            if let Some(title) = &q.title {
                heading = heading.child(div().flex_1().min_w_0().line_height(relative(1.45)).font_weight(FontWeight::MEDIUM).child(title.clone()));
            }
            if q.required {
                heading = heading.child(div().flex_shrink_0().text_color(rgb(colors.quiet)).child("required"));
            }
            section = section.child(heading);
            let choice_kind = matches!(q.kind, QuestionKind::Single(_) | QuestionKind::Multi(_) | QuestionKind::Yes);
            if let Some(prompt) = &q.prompt
                && choice_kind
                && (several || q.title.is_none())
            {
                section = section.child(div().line_height(relative(1.5)).child(prompt.clone()));
            }
            match &q.kind {
                QuestionKind::Single(choices) | QuestionKind::Multi(choices) => {
                    let multi = matches!(q.kind, QuestionKind::Multi(_));
                    for (n, choice) in choices.iter().enumerate() {
                        let on = picked.contains(&choice.value);
                        let here = cursor == Some((qi, n));
                        let (field, value) = (field.clone(), choice.value.clone());
                        section = section.child(
                            row()
                                .id(SharedString::from(format!("ask-{thread}-{id}-{}-{n}", q.field)))
                                .items_start()
                                .gap_2()
                                .px_2()
                                .py(px(5.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(if on { colors.blue } else { colors.border }))
                                .when(here, |s| s.bg(rgb(colors.hover)))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(row().h(px(19.)).child(mark(colors, multi, on)))
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .line_height(relative(1.5))
                                        .child(choice.label.clone())
                                        .when_some(choice.description.clone(), |s, d| {
                                            s.child(div().text_size(small).text_color(rgb(colors.muted)).child(d))
                                        }),
                                )
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    s.ask_cursor = Some((thread, id, qi, n));
                                    s.ask_focus.focus(window);
                                    s.pick(id, field.clone(), value.clone(), cx)
                                })),
                        );
                    }
                }
                QuestionKind::Yes => {
                    let mut buttons = row().gap_2();
                    for (n, (value, name)) in [("true", "Yes"), ("false", "No")].into_iter().enumerate() {
                        let on = picked.iter().any(|p| p == value);
                        let here = cursor == Some((qi, n));
                        let field = field.clone();
                        buttons = buttons.child(
                            row()
                                .id(SharedString::from(format!("ask-{thread}-{id}-{}-{value}", q.field)))
                                .h(px(26.))
                                .px(px(10.))
                                .gap_1()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(if on { colors.blue } else { colors.border }))
                                .text_size(small)
                                .when(here, |s| s.bg(rgb(colors.hover)))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(mark(colors, false, on))
                                .child(name)
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    s.ask_cursor = Some((thread, id, qi, n));
                                    s.ask_focus.focus(window);
                                    s.pick(id, field.clone(), value.into(), cx)
                                })),
                        );
                    }
                    section = section.child(buttons);
                }
                QuestionKind::Text | QuestionKind::Number { .. } => {
                    if let Some(input) = self.ask_inputs.get(&(thread, id, q.field.clone())) {
                        section = section.child(
                            div()
                                .px_2()
                                .py(px(3.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .child(Input::new(input).appearance(false).p_0()),
                        );
                    }
                }
            }
            body = body.child(section);
        }
        if let Some(error) = self.ask_errors.get(&(thread, id)) {
            body = body.child(div().pl(px(22.)).text_size(small).text_color(rgb(colors.red)).child(error.clone()));
        }
        let button = |name: &'static str, primary: bool| {
            row()
                .id(SharedString::from(format!("ask-{thread}-{id}-{name}")))
                .h(px(26.))
                .px(px(10.))
                .rounded(px(8.))
                .text_size(small)
                .cursor_pointer()
                .map(|s| {
                    if primary {
                        s.bg(rgb(colors.blue)).text_color(rgb(colors.primary_text)).font_weight(FontWeight::MEDIUM).hover(|s| s.opacity(0.9))
                    } else {
                        s.border_1().border_color(rgb(colors.border)).hover(|s| s.bg(rgb(colors.hover)))
                    }
                })
                .child(name)
        };
        body = body.child(
            row()
                .pl(px(22.))
                .gap_2()
                .child(button("Submit", true).on_click(cx.listener(move |s, _, _, cx| s.reply(id, false, cx))))
                .child(button("Skip", false).on_click(cx.listener(move |s, _, _, cx| s.reply(id, true, cx))))
                .when(keyed, |s| {
                    s.child(div().flex_1()).child(label(colors, "↑↓ choose · Space pick · Tab next · ⌘↩ send · Esc skip").text_color(rgb(colors.quiet)))
                }),
        );
        card(colors)
            .my_1()
            .border_color(rgb(colors.blue))
            .when(keyed, |s| s.key_context("Ask").track_focus(&self.ask_focus))
            .child(body)
    }
}
