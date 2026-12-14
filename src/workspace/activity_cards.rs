//! Activity cards, shell/tool/thought blocks, kanban board, and changes card.
use super::chat::{COLUMN, duration, middle_truncate};
use super::ui::*;
use super::*;
use crate::{
    agent::{Kind, Status},
    icons::Glyph,
    model::ToolCall,
};
use gpui_component::{Icon, IconName, tooltip::Tooltip};

/// How much of a tool's output an opened tool call shows: the end, where results are.
const TOOL_OUTPUT_LINES: usize = 200;

/// How big an image a tool returned is drawn when its call is opened.
const TOOL_IMAGE: (f32, f32) = (180., 120.);

/// Agent thought updates often arrive as short lines separated by blank lines.
/// Empty lines are spacing, not another selectable update.
pub(super) fn thought_lines(text: &str) -> Vec<SharedString> {
    let lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| SharedString::from(line.to_string()))
        .collect::<Vec<_>>();
    if lines.is_empty() { vec![SharedString::default()] } else { lines }
}

/// Files a run changed, merged by path with summed line counts. Failed edit
/// attempts are left out because they changed nothing.
pub(super) fn run_edits(blocks: &[Block]) -> Vec<(PathBuf, usize, usize)> {
    let mut out: Vec<(PathBuf, usize, usize)> = Vec::new();
    for block in blocks {
        let Block::Tool(tool) = block else { continue };
        if tool.status == Status::Failed {
            continue;
        }
        for diff in &tool.diffs {
            let (adds, dels) = crate::model::count(diff.old.as_deref().unwrap_or(""), &diff.new);
            if let Some(entry) = out.iter_mut().find(|e| e.0 == diff.path) {
                entry.1 += adds;
                entry.2 += dels;
            } else {
                out.push((diff.path.clone(), adds, dels));
            }
        }
    }
    out
}

/// Look up the turn's duration for an activity run: live active work duration
/// while running, or the enclosing `TurnEnded` duration once finished.
pub(super) fn turn_duration_for_run(
    blocks: &[Block],
    end: usize,
    live: bool,
    live_worked_ms: Option<u64>,
) -> Option<u64> {
    if live {
        return live_worked_ms;
    }
    for block in blocks.get(end..).unwrap_or(&[]) {
        match block {
            Block::TurnEnded { worked_ms, .. } => return Some(*worked_ms),
            Block::User(_) => break,
            // A later run in the same turn carries the time instead, so the
            // total is not repeated on every run.
            Block::Tool(_) | Block::Thought(_) => break,
            _ => {}
        }
    }
    None
}

/// Largest estimated tool output token count in `blocks` when at or above `HEAVY_TOOL_OUTPUT_TOKENS`.
pub(super) fn heavy_tool_spike_tokens(blocks: &[Block]) -> Option<u64> {
    blocks
        .iter()
        .filter_map(|block| match block {
            Block::Tool(tool) => Some(crate::model::est_tokens_bytes(tool.output.len() as u64)),
            _ => None,
        })
        .filter(|&tokens| tokens >= crate::model::HEAVY_TOOL_OUTPUT_TOKENS)
        .max()
}

/// Quiet inline summary for an activity timeline: "3 steps · 12s" or "Running · 5s".
pub(super) fn action_card_summary(blocks: &[Block], live: bool, elapsed_ms: Option<u64>) -> String {
    if live {
        return match elapsed_ms {
            Some(ms) if ms >= 1000 => format!("Running · {}", duration(ms)),
            _ => "Running…".to_string(),
        };
    }
    let mut steps = 0usize;
    let mut thoughts = 0usize;
    let mut failed = 0usize;
    for block in blocks {
        match block {
            Block::Tool(tool) => {
                steps += 1;
                if tool.status == Status::Failed {
                    failed += 1;
                }
            }
            Block::Thought(_) => thoughts += 1,
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if steps > 0 {
        parts.push(format!(
            "{steps} {}",
            if steps == 1 { "step" } else { "steps" }
        ));
    } else if thoughts > 0 {
        parts.push("Thought".to_string());
    } else {
        parts.push("Activity".to_string());
    }
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    if let Some(ms) = elapsed_ms
        && ms >= 1000
    {
        parts.push(duration(ms));
    }
    parts.join(" · ")
}

fn heavy_tool_pill(colors: Palette, id: SharedString, tokens: u64) -> Stateful<Div> {
    let formatted = super::side::compact_tokens_label(tokens);
    let tip = format!(
        "Heavy tool output (~{formatted} tokens) — remains in context on subsequent turns"
    );
    div()
        .id(id)
        .px(px(5.))
        .py(px(1.))
        .flex_shrink_0()
        .rounded(px(4.))
        .bg(rgb(colors.amber_tint))
        .font_family(mono())
        .text_size(px(crate::theme::scaled_mono(10.)))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(colors.amber))
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .child(format!("{formatted} tok"))
}

/// A tool's output without the lines that are just an image, `![alt](<path>)`
/// or `![alt](path)` to a file here, and those images' paths in order.
pub(super) fn output_images(output: &str) -> (String, Vec<std::path::PathBuf>) {
    let mut pictures = Vec::new();
    let mut rest = Vec::new();
    for line in output.lines() {
        match image_line(line.trim()) {
            Some(path) => pictures.push(path),
            None => rest.push(line),
        }
    }
    if pictures.is_empty() {
        return (output.to_string(), pictures);
    }
    // Drop the blank lines left around where the images were.
    let text = rest.join("\n");
    let mut text = text.trim().to_string();
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    (text, pictures)
}

fn image_line(line: &str) -> Option<std::path::PathBuf> {
    let rest = line.strip_prefix("![")?;
    let (_, target) = rest.split_once("](")?;
    let target = target.strip_suffix(')')?;
    let target = target.strip_prefix('<').and_then(|t| t.strip_suffix('>')).unwrap_or(target);
    let target = target.strip_prefix("file://").unwrap_or(target);
    let path = std::path::PathBuf::from(target);
    (path.is_absolute() && path.is_file()).then_some(path)
}

impl Workspace {
    /// Semantic icon for each tool kind in the action timeline card.
    #[allow(dead_code)]
    fn tool_kind_icon(kind: Kind) -> Icon {
        match kind {
            Kind::Think => Glyph::Brain.into(),
            Kind::Read | Kind::Move => Glyph::FileText.into(),
            Kind::Search => IconName::Search.into(),
            Kind::Execute => Glyph::Terminal.into(),
            Kind::Edit => Glyph::Pencil.into(),
            Kind::Delete => IconName::Delete.into(),
            Kind::Fetch => IconName::Globe.into(),
            Kind::Other => Glyph::Plug.into(),
        }
    }

    /// Relative weights for proportional duration bars inside an action timeline card.
    #[cfg(test)]
    pub(super) fn tool_step_weights(blocks: &[Block]) -> Vec<u64> {
        blocks
            .iter()
            .map(|block| match block {
                Block::Tool(tool) => {
                    let output_weight = (tool.output.len() as u64 / 40).clamp(1, 20);
                    let kind_weight = match tool.kind {
                        Kind::Execute => 4,
                        Kind::Search | Kind::Fetch => 3,
                        Kind::Edit => 3,
                        _ => 2,
                    };
                    output_weight + kind_weight
                }
                Block::Thought(text) => (text.len() as u64 / 80).clamp(1, 10),
                _ => 1,
            })
            .collect()
    }

    pub(super) fn shell_block(
        &self,
        colors: Palette,
        thread_id: usize,
        block_idx: usize,
        shell: &crate::model::ShellExecution,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = (thread_id, block_idx);
        let has_output = !shell.output.trim().is_empty();
        let collapsed = self.open_tools.contains(&key);
        let show_output = has_output && !collapsed;
        let cwd_label = super::tilde(&shell.cwd);
        let cmd_tip = format!("$ {}\n{}", shell.command, cwd_label);
        let attach_tip = if !shell.attached_to_agent {
            "Detached from agent context · Click to attach to next prompt"
        } else if shell.consumed {
            "Already sent to agent · Click to re-attach"
        } else {
            "Attached to next prompt · Click to detach"
        };
        let attach_label = if !shell.attached_to_agent {
            "Detach"
        } else if shell.consumed {
            "Sent"
        } else {
            "Attached"
        };

        let status_badge: AnyElement = if shell.running {
            row()
                .gap(px(4.))
                .items_center()
                .flex_shrink_0()
                .child(spinner(colors))
                .child(
                    div()
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(10.5)))
                        .text_color(rgb(colors.amber))
                        .child("Running…"),
                )
                .into_any_element()
        } else if let Some(code) = shell.exit_code {
            let ok = code == 0;
            div()
                .flex_shrink_0()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(colors.corner(4.)))
                .bg(rgb(if ok { colors.green_tint } else { colors.red_tint }))
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(10.5)))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if ok { colors.green } else { colors.red }))
                .child(format!("exit {code}"))
                .into_any_element()
        } else {
            div()
                .flex_shrink_0()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(colors.corner(4.)))
                .bg(rgb(colors.hover))
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(10.5)))
                .text_color(rgb(colors.quiet))
                .child("stopped")
                .into_any_element()
        };

        let header = row()
            .id(SharedString::from(format!("shell-header-{thread_id}-{block_idx}")))
            .h(px(30.))
            .px_3()
            .gap_2()
            .items_center()
            .when(has_output, |s| {
                s.cursor_pointer()
                    .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.5)))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if !s.open_tools.remove(&key) {
                            s.open_tools.insert(key);
                        }
                        cx.notify();
                    }))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(mono())
                    .text_size(px(crate::theme::scaled_mono(11.5)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if shell.running { colors.amber } else { colors.green }))
                    .child("$"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("shell-cmd-{thread_id}-{block_idx}")))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono())
                    .text_size(px(crate::theme::scaled_mono(11.5)))
                    .text_color(rgb(colors.text))
                    .tooltip(move |w, cx| Tooltip::new(cmd_tip.clone()).build(w, cx))
                    .child(shell.command.clone()),
            )
            .child(status_badge)
            .child(
                row()
                    .id(SharedString::from(format!("shell-attach-{thread_id}-{block_idx}")))
                    .debug_selector(move || format!("shell-attach-{block_idx}"))
                    .flex_shrink_0()
                    .h(px(20.))
                    .px(px(6.))
                    .items_center()
                    .rounded(px(colors.corner(4.)))
                    .border_1()
                    .border_color(rgb(if shell.attached_to_agent && !shell.consumed {
                        colors.green
                    } else {
                        colors.border
                    }))
                    .bg(rgb(if shell.attached_to_agent && !shell.consumed {
                        colors.green_tint
                    } else {
                        colors.chrome
                    }))
                    .font_family(mono())
                    .text_size(px(crate::theme::scaled_mono(10.)))
                    .text_color(rgb(if shell.attached_to_agent && !shell.consumed {
                        colors.green
                    } else {
                        colors.quiet
                    }))
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .tooltip(move |w, cx| Tooltip::new(attach_tip).build(w, cx))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(t) = s.current_thread_mut()
                            && let Some(Block::Shell(exec)) = t.blocks.get_mut(block_idx)
                        {
                            exec.attached_to_agent = !exec.attached_to_agent;
                            if exec.attached_to_agent {
                                exec.consumed = false;
                            }
                            t.invalidate_transcript();
                            s.save_soon(cx);
                            cx.notify();
                        }
                    }))
                    .child(attach_label),
            )
            .when(has_output, |s| {
                s.child(
                    icon(if show_output {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(11.5))
                    .text_color(rgb(colors.quiet))
                    .flex_shrink_0(),
                )
            });

        let mut card = col()
            .id(SharedString::from(format!("shell-block-{thread_id}-{block_idx}")))
            .debug_selector(move || format!("shell-block-{block_idx}"))
            .my(px(4.))
            .w_full()
            .rounded(px(colors.corner(4.)))
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.panel))
            .overflow_hidden()
            .child(header);

        if show_output {
            let trimmed = shell.output.trim_end();
            let mut lines = trimmed.lines().map(super::syntax::expand_tabs).collect::<Vec<_>>();
            let hidden = lines.len().saturating_sub(TOOL_OUTPUT_LINES);
            lines.drain(..hidden);
            card = card.child(
                div()
                    .id(SharedString::from(format!("shell-output-{thread_id}-{block_idx}")))
                    .max_h(px(220.))
                    .overflow_scroll()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(colors.row_border))
                    .bg(rgb(colors.background))
                    .font_family(mono())
                    .text_size(px(crate::theme::mono_size()))
                    .line_height(relative(1.45))
                    .text_color(rgb(colors.muted))
                    .when(hidden > 0, |s| {
                        s.child(
                            div()
                                .text_color(rgb(colors.quiet))
                                .child(format!("… {hidden} earlier lines")),
                        )
                    })
                    .children(
                        lines
                            .into_iter()
                            .map(|l| div().whitespace_nowrap().min_h(px(4.)).child(l)),
                    ),
            );
        }
        card
    }

    /// Thought progress stays one flush-left row tall, showing the latest
    /// update with middle truncation so long thoughts never indent or clip the end.
    pub(super) fn thought_block(&self, colors: Palette, _thread: usize, _block: usize, text: &str, _cx: &mut Context<Self>) -> Div {
        let lines = thought_lines(text);
        let latest = lines.last().map(|s| s.as_ref()).unwrap_or("");
        let shown = middle_truncate(latest, 76);
        row()
            .h(px(24.))
            .px(px(8.))
            .gap(px(6.))
            .items_center()
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.quiet))
            .child(one_line(shown, 18.).flex_1().min_w_0())
            .when(lines.len() > 1, |s| {
                s.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .text_color(Hsla::from(rgb(colors.quiet)).opacity(0.7))
                        .child(format!("{}", lines.len())),
                )
            })
    }

    /// Compact OpenCode status glyph for a tool step: ● running, ✓ done, ✗ failed, ○ pending.
    fn tool_status_glyph(colors: Palette, status: Status) -> AnyElement {
        match status {
            Status::Running => div()
                .flex_shrink_0()
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.)))
                .text_color(rgb(colors.amber))
                .child("●")
                .into_any_element(),
            Status::Done => div()
                .flex_shrink_0()
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.)))
                .text_color(rgb(colors.green))
                .child("✓")
                .into_any_element(),
            Status::Failed => div()
                .flex_shrink_0()
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.)))
                .text_color(rgb(colors.red))
                .child("✗")
                .into_any_element(),
            Status::Pending => div()
                .flex_shrink_0()
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.)))
                .text_color(rgb(colors.quiet))
                .child("○")
                .into_any_element(),
        }
    }

    /// One line per tool call: what ran, on what, and how it went. A call that
    /// edited files gets a line per file instead, each opening its diff.
    pub(super) fn tool_block(&self, window: &Window, colors: Palette, thread: usize, index: usize, tool: &ToolCall, cx: &mut Context<Self>) -> Div {
        let verb = match tool.kind {
            Kind::Think => "Think",
            Kind::Read => "Read",
            Kind::Search => "Search",
            Kind::Execute => "Run",
            Kind::Edit => "Edit",
            Kind::Delete => "Delete",
            Kind::Move => "Move",
            Kind::Fetch => "Fetch",
            Kind::Other => "Tool",
        };
        if !tool.diffs.is_empty() {
            let mut lines = col().gap(px(2.));
            for (i, diff) in tool.diffs.iter().enumerate() {
                let (adds, dels) = crate::model::count(diff.old.as_deref().unwrap_or(""), &diff.new);
                let path = diff.path.clone();
                let (kind_icon, kind_tint) = super::file_kind::file_kind(&path);
                let file_mark = Icon::empty()
                    .path(kind_icon)
                    .size(px(12.5))
                    .text_color(rgb(kind_tint.color(colors)));
                lines = lines.child(
                    row()
                        .id(("edit", index * 1000 + i))
                        .h(px(24.))
                        .px(px(6.))
                        .gap(px(6.))
                        .rounded(px(colors.corner(4.)))
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(11.5)))
                        .cursor_pointer()
                        .when(tool.status == Status::Running, |s| {
                            s.bg(Hsla::from(rgb(colors.hover)).opacity(0.45))
                        })
                        .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.7)))
                        .child(Self::tool_status_glyph(colors, tool.status))
                        .child(div().text_color(rgb(colors.quiet)).child(match (tool.status, diff.old.is_some()) {
                            (Status::Pending, _) => "Wants to edit",
                            (Status::Failed, _) => "Didn't edit",
                            (_, false) => "Created",
                            _ => "Edited",
                        }))
                        .child(file_mark)
                        .child(self.path_label(window, colors, &diff.path, px(COLUMN - 250.)))
                        .when(adds > 0 || dels > 0, |s| {
                            s.child(
                                row()
                                    .flex_shrink_0()
                                    .gap(px(4.))
                                    .font_family(mono())
                                    .text_size(px(crate::theme::scaled_mono(11.)))
                                    .when(adds > 0, |s| s.child(div().text_color(rgb(colors.green)).child(format!("+{adds}"))))
                                    .when(dels > 0, |s| s.child(div().text_color(rgb(colors.red)).child(format!("-{dels}")))),
                            )
                        })
                        .on_mouse_down(MouseButton::Right, {
                            let path = path.clone();
                            cx.listener(move |s, e: &MouseDownEvent, window, cx| s.diff_menu(path.clone(), e.position, window, cx))
                        })
                        .on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::Diff(path.clone()), cx))),
                );
            }
            return lines;
        }
        // Command output and the like: its last line says how the call went.
        // Images it returned are drawn, not shown as their markdown.
        let (output, pictures) = output_images(&tool.output);
        let output = output.trim_end();
        let detail = match output.lines().last().map(str::trim).filter(|l| !l.is_empty()) {
            Some(last) => last.to_string(),
            None if pictures.len() == 1 => "1 image".to_string(),
            None if !pictures.is_empty() => format!("{} images", pictures.len()),
            None => String::new(),
        };
        let key = (thread, index);
        let open = self.open_tools.contains(&key);
        let prose = tool.kind == Kind::Think;
        let read_path = (tool.kind == Kind::Read).then(|| tool.locations.first()).flatten();
        let group = SharedString::from(format!("tool-{thread}-{index}"));
        let line = row()
            .id(("tool", index))
            .group(group.clone())
            .h(px(24.))
            .px(px(6.))
            .gap(px(6.))
            .rounded(px(colors.corner(4.)))
            .font_family(mono())
            .text_size(px(crate::theme::scaled_mono(11.5)))
            .text_color(rgb(colors.muted))
            .cursor_pointer()
            .when(tool.status == Status::Running, |s| {
                s.bg(Hsla::from(rgb(colors.hover)).opacity(0.45))
            })
            .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.7)))
            .when(open, |s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.7)))
            .child(Self::tool_status_glyph(colors, tool.status))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(colors.quiet))
                    .child(verb),
            )
            .when_some(read_path, |s, path| {
                let (kind_icon, kind_tint) = super::file_kind::file_kind(path);
                s.child(
                    Icon::empty()
                        .path(kind_icon)
                        .size(px(12.5))
                        .text_color(rgb(kind_tint.color(colors))),
                )
            })
            .child(
                line_with_detail(
                    self.compact_title(&tool.title, 72),
                    (!detail.is_empty() && (open || tool.status == Status::Failed))
                        .then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet)))),
                    18.,
                )
                .flex_1()
                .min_w_0()
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.5)))
                .text_color(rgb(if open { colors.text } else { colors.muted })),
            )
            // The chevron shows on hover, and stays while the call is open.
            .child(
                div()
                    .flex_shrink_0()
                    .when(!open, |s| s.opacity(0.).group_hover(group, |s| s.opacity(1.)))
                    .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(11.5)).text_color(rgb(colors.quiet))),
            )
            .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                if !s.open_tools.remove(&key) {
                    s.open_tools.insert(key);
                    if !e.is_keyboard() {
                        let motion_id = s.next_motion_action();
                        s.tool_detail_motion.insert(key, motion_id);
                    }
                } else {
                    s.tool_detail_motion.remove(&key);
                }
                cx.notify();
            }));
        if !open {
            return div().child(line);
        }
        // Opened: the whole command, wrapped, and what it printed.
        let mut lines = output.lines().map(super::syntax::expand_tabs).collect::<Vec<_>>();
        let hidden = lines.len().saturating_sub(TOOL_OUTPUT_LINES);
        lines.drain(..hidden);
        let motion_id = self.tool_detail_motion.get(&key).copied();
        let surface =
            if motion_id.is_some_and(super::MotionAction::active) && !crate::motion::reduced() {
                crate::motion::Surface::Accordion
            } else {
                crate::motion::Surface::Instant
            };
        col().child(line).child(
            crate::motion::entrance(
                SharedString::from(format!(
                    "tool-detail-{thread}-{index}-{}",
                    motion_id.map_or(0, super::MotionAction::id)
                )),
                true,
                surface,
                col()
                    .mt_1()
                    .mb_2()
                    .ml(px(16.))
                    .rounded(px(colors.corner(4.)))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .bg(rgb(colors.panel))
                    .overflow_hidden()
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .line_height(relative(1.5))
                            .when(!prose, |s| {
                                s.font_family(mono())
                                    .text_size(px(crate::theme::mono_size()))
                            })
                            .child(tool.title.clone()),
                    )
                    .when(!lines.is_empty(), |s| {
                        s.child(
                            div()
                                .id(("tool-output", index))
                                .max_h(px(260.))
                                .overflow_scroll()
                                .px_3()
                                .py_2()
                                .border_t_1()
                                .border_color(rgb(colors.row_border))
                                .font_family(mono())
                                .text_size(px(crate::theme::mono_size()))
                                .line_height(relative(1.5))
                                .text_color(rgb(colors.muted))
                                .when(hidden > 0, |s| {
                                    s.child(
                                        div()
                                            .text_color(rgb(colors.quiet))
                                            .child(format!("… {hidden} earlier lines")),
                                    )
                                })
                                .children(
                                    lines
                                        .into_iter()
                                        .map(|l| div().whitespace_nowrap().min_h(px(4.)).child(l)),
                                ),
                        )
                    })
                    .when(!pictures.is_empty(), |s| {
                        s.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .px_3()
                                .py_2()
                                .border_t_1()
                                .border_color(rgb(colors.row_border))
                                .children(pictures.into_iter().enumerate().map(|(n, path)| {
                                    let open = path.clone();
                                    div()
                                        .id(("tool-image", index * 100 + n))
                                        .w(px(TOOL_IMAGE.0))
                                        .h(px(TOOL_IMAGE.1))
                                        .rounded(px(colors.corner(4.)))
                                        .overflow_hidden()
                                        .border_1()
                                        .border_color(rgb(colors.border))
                                        .bg(rgb(colors.background))
                                        .cursor_pointer()
                                        .hover(|s| s.border_color(rgb(colors.quiet)))
                                        .tooltip({
                                            let tip = super::tilde(&path);
                                            move |w, cx| Tooltip::new(tip.clone()).build(w, cx)
                                        })
                                        .child(img(path).size_full().object_fit(ObjectFit::Contain))
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.open(TabKind::File(open.clone()), cx)
                                        }))
                                })),
                        )
                    }),
            )
            .started_at(
                motion_id.map_or_else(std::time::Instant::now, super::MotionAction::started_at),
            ),
        )
    }

    pub(super) fn working_header(&self, colors: Palette, ready: bool, worked_ms: Option<u64>) -> Stateful<Div> {
        let label = if !ready {
            "Starting…".to_string()
        } else if let Some(elapsed) = worked_ms {
            if elapsed >= 1000 {
                format!("Running · {}", duration(elapsed))
            } else {
                "Running…".to_string()
            }
        } else {
            "Running…".to_string()
        };
        row()
            .id("working-header")
            .h(px(24.))
            .pl(px(4.))
            .gap(px(6.))
            .font_family(mono())
            .text_size(px(crate::theme::scaled_mono(11.5)))
            .text_color(rgb(colors.quiet))
            .child(pulsating_dot(("working-header-dot", 0usize), colors.amber))
            .child(label)
    }

    fn short_tool_pill_label(&self, tool: &ToolCall) -> String {
        if let Some(diff) = tool.diffs.first() {
            return diff
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| self.compact_title(&tool.title, 26));
        }
        if tool.kind == Kind::Read
            && let Some(path) = tool.locations.first()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
        {
            return name.to_string();
        }
        self.compact_title(&tool.title, 28)
    }

    /// One compact, clickable file chip: kind icon, name, and line counts.
    /// Opens the file's diff. Shared by the collapsed work row and the board.
    fn edit_chip(
        &self,
        colors: Palette,
        id: SharedString,
        path: &Path,
        adds: usize,
        dels: usize,
        full: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let open_path = path.to_path_buf();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| path.display().to_string());
        let tip = super::tilde(path);
        let (kind_icon, kind_tint) = super::file_kind::file_kind(path);
        row()
            .id(id)
            .h(px(22.))
            .px(px(7.))
            .gap(px(5.))
            .items_center()
            .flex_shrink_0()
            .rounded(px(colors.corner(6.)))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .font_family(mono())
            .text_size(px(crate::theme::scaled_mono(11.)))
            .cursor_pointer()
            .hover(|s| s.border_color(rgb(colors.border)).bg(rgb(colors.hover)))
            .active(|s| s.opacity(0.8))
            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
            .on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::Diff(open_path.clone()), cx)))
            .child(
                Icon::empty()
                    .path(kind_icon)
                    .size(px(12.))
                    .text_color(rgb(kind_tint.color(colors))),
            )
            .child(div().max_w(px(180.)).truncate().text_color(rgb(colors.text)).child(name))
            .when(full, |s| s.child(div().flex_1()))
            .when(adds > 0, |s| s.child(div().text_color(rgb(colors.green)).child(format!("+{adds}"))))
            .when(dels > 0, |s| s.child(div().text_color(rgb(colors.red)).child(format!("−{dels}"))))
    }

    /// A small quiet link that opens the Changes panel, for "+N more" overflow.
    fn more_changes_link(colors: Palette, id: SharedString, label: String, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id(id)
            .h(px(22.))
            .px(px(6.))
            .flex()
            .items_center()
            .flex_shrink_0()
            .rounded(px(colors.corner(6.)))
            .font_family(mono())
            .text_size(px(crate::theme::scaled_mono(10.5)))
            .text_color(rgb(colors.quiet))
            .cursor_pointer()
            .hover(|s| s.text_color(rgb(colors.text)).bg(rgb(colors.hover)))
            .active(|s| s.opacity(0.8))
            .tooltip(|w, cx| Tooltip::new("Open the Changes panel").build(w, cx))
            .on_click(cx.listener(|s, _, _, cx| {
                s.side = Side::Changes;
                s.set_side_open(true, true, cx);
            }))
            .child(label)
    }

    fn kanban_column(
        colors: Palette,
        title: &'static str,
        dot_color: u32,
        count: usize,
        cards: Vec<AnyElement>,
    ) -> Div {
        col()
            .flex_1()
            .min_w(px(170.))
            .rounded(px(colors.corner(10.)))
            .bg(Hsla::from(rgb(colors.chrome)).opacity(0.58))
            .border_1()
            .border_color(rgb(colors.row_border))
            .p(px(8.))
            .gap(px(6.))
            .child(
                row()
                    .w_full()
                    .h(px(18.))
                    .gap(px(6.))
                    .items_center()
                    .child(div().size(px(7.)).rounded_full().bg(rgb(dot_color)))
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .font_family(mono())
                            .text_size(px(crate::theme::scaled_mono(10.5)))
                            .text_color(rgb(colors.quiet))
                            .child(count.to_string()),
                    ),
            )
            .children(cards)
    }

    fn kanban_card(colors: Palette, id: SharedString) -> Stateful<Div> {
        row()
            .id(id)
            .w_full()
            .px(px(8.))
            .py(px(6.))
            .gap(px(6.))
            .items_center()
            .rounded(px(colors.corner(7.)))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .cursor_pointer()
            .hover(|s| s.border_color(rgb(colors.border)))
            .active(|s| s.opacity(0.8))
    }

    /// The agent's plan as a calm checklist card: a muted check for done
    /// tasks, the animated dot grid for the active one, a hollow ring for
    /// tasks still to come. Used in the live board and the strip above the
    /// composer so tasks always look the same.
    pub(super) fn plan_checklist(
        colors: Palette,
        thread_id: usize,
        key: &'static str,
        plan: &[(crate::agent::Step, String)],
        busy: bool,
    ) -> Div {
        use crate::agent::Step;
        let mut card = col()
            .w_full()
            .px(px(14.))
            .py(px(8.))
            .rounded(px(colors.corner(12.)))
            .border_1()
            .border_color(rgb(colors.row_border))
            .bg(Hsla::from(rgb(colors.panel)).opacity(0.6));
        for (idx, (step, text)) in plan.iter().enumerate() {
            let mark: AnyElement = match step {
                Step::Done => icon(IconName::CircleCheck)
                    .size(px(14.))
                    .text_color(rgb(colors.quiet))
                    .into_any_element(),
                Step::Doing if busy => working_dots((key, thread_id.saturating_mul(256).saturating_add(idx)), colors.muted),
                // Left in progress by a stop: a still ring, no motion.
                Step::Doing | Step::Todo => div()
                    .size(px(14.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(colors.muted))
                    .into_any_element(),
            };
            card = card.child(
                row()
                    .min_h(px(28.))
                    .py(px(4.))
                    .gap(px(12.))
                    .items_center()
                    .child(
                        div()
                            .w(px(16.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(mark),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(crate::theme::scaled_ui(13.)))
                            .line_height(px(19.))
                            .text_color(rgb(if *step == Step::Done { colors.quiet } else { colors.text }))
                            .child(text.clone()),
                    ),
            );
        }
        card
    }

    /// "+N more" under a column. Clicking shows every card in this board.
    fn overflow_note(colors: Palette, key: (usize, usize), more: usize, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(SharedString::from(format!("board-more-{}-{}-{more}", key.0, key.1)))
            .h(px(22.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(px(colors.corner(6.)))
            .font_family(mono())
            .text_size(px(crate::theme::scaled_mono(10.5)))
            .text_color(rgb(colors.quiet))
            .cursor_pointer()
            .hover(|s| s.text_color(rgb(colors.text)).bg(rgb(colors.hover)))
            .active(|s| s.opacity(0.8))
            .on_click(cx.listener(move |s, _, _, cx| {
                s.open_boards.insert(key);
                s.transcript_summary_revision
                    .set(s.transcript_summary_revision.get().wrapping_add(1));
                cx.notify();
            }))
            .child(format!("+{more} more"))
            .into_any_element()
    }

    /// The Board: work grouped by what it did. Empty columns are left out so
    /// the rest fill the width, and columns wrap in narrow panes. While live,
    /// columns keep the newest cards so running tools stay in view. `None`
    /// when the run has no tool calls to show.
    fn activity_kanban_board(
        &self,
        colors: Palette,
        thread: &Thread,
        start: usize,
        end: usize,
        live: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let thread_id = thread.id;
        let slice = &thread.blocks[start..end];
        let board_key = (thread_id, start);
        let cap = if self.open_boards.contains(&board_key) { usize::MAX } else { 6 };

        // Collect matching tool indices first, then keep the first or the
        // newest `cap` of them.
        let mut explore_ix = Vec::new();
        let mut run_ix = Vec::new();
        for (offset, block) in slice.iter().enumerate() {
            let Block::Tool(tool) = block else { continue };
            if !tool.diffs.is_empty() {
                continue;
            }
            if matches!(tool.kind, Kind::Read | Kind::Search | Kind::Fetch) {
                explore_ix.push(start + offset);
            } else {
                run_ix.push(start + offset);
            }
        }
        let window_of = |all: &[usize]| -> Vec<usize> {
            if all.len() <= cap {
                all.to_vec()
            } else if live {
                all[all.len() - cap..].to_vec()
            } else {
                all[..cap].to_vec()
            }
        };

        let mut explored: Vec<AnyElement> = Vec::new();
        for index in window_of(&explore_ix) {
            let Some(Block::Tool(tool)) = thread.blocks.get(index) else { continue };
            let key = (thread_id, index);
            let verb = match tool.kind {
                Kind::Read => "Read",
                Kind::Search => "Search",
                _ => "Fetch",
            };
            let tip = middle_truncate(&tool.title, 180);
            explored.push(
                Self::kanban_card(colors, SharedString::from(format!("kanban-explore-{thread_id}-{index}")))
                    .when(self.open_tools.contains(&key), |s| s.border_color(rgb(colors.border)))
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        if !s.open_tools.remove(&key) {
                            s.open_tools.insert(key);
                        }
                        cx.notify();
                    }))
                    .when(tool.status == Status::Running, |s| s.child(Self::tool_status_glyph(colors, tool.status)))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono())
                            .text_size(px(crate::theme::scaled_mono(10.5)))
                            .text_color(rgb(colors.blue))
                            .child(verb),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono())
                            .text_size(px(crate::theme::scaled_mono(11.)))
                            .text_color(rgb(colors.text))
                            .child(self.short_tool_pill_label(tool)),
                    )
                    .into_any_element(),
            );
        }

        let mut runs: Vec<AnyElement> = Vec::new();
        for index in window_of(&run_ix) {
            let Some(Block::Tool(tool)) = thread.blocks.get(index) else { continue };
            let key = (thread_id, index);
            let failed = tool.status == Status::Failed;
            let tip = middle_truncate(&tool.title, 180);
            runs.push(
                Self::kanban_card(colors, SharedString::from(format!("kanban-run-{thread_id}-{index}")))
                    .when(failed, |s| s.border_color(Hsla::from(rgb(colors.red)).opacity(0.6)))
                    .when(self.open_tools.contains(&key) && !failed, |s| s.border_color(rgb(colors.border)))
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        if !s.open_tools.remove(&key) {
                            s.open_tools.insert(key);
                        }
                        cx.notify();
                    }))
                    .child(Self::tool_status_glyph(colors, tool.status))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono())
                            .text_size(px(crate::theme::scaled_mono(11.)))
                            .text_color(rgb(if failed { colors.red } else { colors.text }))
                            .child(self.compact_title(&tool.title, 40)),
                    )
                    .into_any_element(),
            );
        }

        let edits = run_edits(slice);
        let edit_cap = cap.min(6);
        let mut edited: Vec<AnyElement> = edits
            .iter()
            .take(edit_cap)
            .enumerate()
            .map(|(i, (path, adds, dels))| {
                self.edit_chip(
                    colors,
                    SharedString::from(format!("kanban-edit-{thread_id}-{start}-{i}")),
                    path,
                    *adds,
                    *dels,
                    true,
                    cx,
                )
                .w_full()
                .h(px(28.))
                .rounded(px(colors.corner(7.)))
                .into_any_element()
            })
            .collect();
        if edits.len() > edit_cap {
            edited.push(
                Self::more_changes_link(
                    colors,
                    SharedString::from(format!("kanban-edit-more-{thread_id}-{start}")),
                    format!("+{} more in Changes", edits.len() - edit_cap),
                    cx,
                )
                .into_any_element(),
            );
        }
        if explore_ix.len() > explored.len() {
            let more = explore_ix.len() - explored.len();
            explored.push(Self::overflow_note(colors, board_key, more, cx));
        }
        if run_ix.len() > runs.len() {
            let more = run_ix.len() - runs.len();
            runs.push(Self::overflow_note(colors, board_key, more, cx));
        }

        if explore_ix.is_empty() && edits.is_empty() && run_ix.is_empty() {
            return None;
        }
        let mut out = row().w_full().flex_wrap().gap(px(8.)).items_start();
        if !explore_ix.is_empty() {
            out = out.child(Self::kanban_column(colors, "Explored", colors.blue, explore_ix.len(), explored));
        }
        if !edits.is_empty() {
            out = out.child(Self::kanban_column(colors, "Edited", colors.green, edits.len(), edited));
        }
        if !run_ix.is_empty() {
            out = out.child(Self::kanban_column(colors, "Run & checks", colors.amber, run_ix.len(), runs));
        }
        Some(out)
    }

    /// One row per stretch of agent work: reads, thoughts, commands and file
    /// edits together. Collapsed, it is a single summary line plus the files
    /// it changed. Expanded or live, it opens the Board. The plan checklist
    /// lives in the strip above the composer only, so it never shows twice.
    pub(super) fn action_timeline_card(
        &self,
        window: &Window,
        colors: Palette,
        thread: &Thread,
        start: usize,
        end: usize,
        live: bool,
        collapsible: bool,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let thread_id = thread.id;
        let slice = &thread.blocks[start..end];
        let elapsed_ms = turn_duration_for_run(&thread.blocks, end, live, thread.active_turn_worked_ms());
        let edits = run_edits(slice);
        let (adds, dels) = edits.iter().fold((0, 0), |(a, d), e| (a + e.1, d + e.2));
        let summary = action_card_summary(slice, live, elapsed_ms);
        let heavy_tok = heavy_tool_spike_tokens(slice);

        let mut header = row()
            .id(SharedString::from(format!("summary-{thread_id}-{start}")))
            .h(px(24.))
            .px(px(6.))
            .gap(px(6.))
            .items_center()
            .rounded(px(colors.corner(4.)))
            .font_family(mono())
            .text_size(px(crate::theme::scaled_mono(11.5)))
            .text_color(rgb(if expanded && collapsible { colors.text } else { colors.muted }))
            .map(|s| {
                if live {
                    s.child(pulsating_dot(("work-live-dot", thread_id * 100_000 + start), colors.amber))
                } else if collapsible {
                    s.child(
                        icon(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                            .size(px(11.5))
                            .text_color(rgb(colors.quiet)),
                    )
                } else {
                    s
                }
            })
            .child(div().min_w_0().truncate().child(summary))
            .when(!live && !edits.is_empty(), |s| s.child(stat(colors, adds as u32, dels as u32)))
            .when_some(heavy_tok, |s, tok| {
                s.child(div().text_color(rgb(colors.quiet)).child("·")).child(heavy_tool_pill(
                    colors,
                    SharedString::from(format!("heavy-tool-summary-{thread_id}-{start}")),
                    tok,
                ))
            });
        if collapsible {
            header = header
                .cursor_pointer()
                .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.5)).text_color(rgb(colors.text)))
                .active(|s| s.opacity(0.8))
                .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                    let key = (thread_id, start);
                    if !s.open_summaries.remove(&key) {
                        s.open_summaries.insert(key);
                        if !e.is_keyboard() {
                            let motion_id = s.next_motion_action();
                            s.summary_detail_motion.insert(key, motion_id);
                        }
                    } else {
                        s.summary_detail_motion.remove(&key);
                    }
                    s.transcript_summary_revision
                        .set(s.transcript_summary_revision.get().wrapping_add(1));
                    cx.notify();
                }));
        }

        if !live && !expanded {
            // Collapsed: the outcome stays visible as file chips under the line.
            const CHIPS: usize = 5;
            let chips = (!edits.is_empty()).then(|| {
                let mut chips_row = row().pl(px(23.)).pt(px(2.)).gap(px(5.)).flex_wrap();
                for (i, (path, a, d)) in edits.iter().take(CHIPS).enumerate() {
                    chips_row = chips_row.child(self.edit_chip(
                        colors,
                        SharedString::from(format!("work-chip-{thread_id}-{start}-{i}")),
                        path,
                        *a,
                        *d,
                        false,
                        cx,
                    ));
                }
                if edits.len() > CHIPS {
                    chips_row = chips_row.child(Self::more_changes_link(
                        colors,
                        SharedString::from(format!("work-chip-more-{thread_id}-{start}")),
                        format!("+{} more", edits.len() - CHIPS),
                        cx,
                    ));
                }
                chips_row
            });
            return col().my(px(2.)).child(header).children(chips);
        }

        let body = match self.activity_kanban_board(colors, thread, start, end, live, cx) {
            Some(board) => {
                let mut panel = col().w_full().gap(px(6.)).child(board);
                // Tool output opened from a card shows under the board.
                for (offset, block) in slice.iter().enumerate() {
                    let index = start + offset;
                    if let Block::Tool(tool) = block
                        && tool.diffs.is_empty()
                        && self.open_tools.contains(&(thread_id, index))
                    {
                        panel = panel.child(self.tool_timeline_step(window, colors, thread_id, index, tool, cx));
                    }
                }
                panel
            }
            // Thinking only, no tool calls yet: show the thought lines.
            None => {
                let mut thoughts = col().pl(px(10.)).gap(px(2.));
                for (offset, block) in slice.iter().enumerate() {
                    if let Block::Thought(text) = block {
                        thoughts = thoughts.child(self.thought_block(colors, thread_id, start + offset, text, cx));
                    }
                }
                thoughts
            }
        };

        // While the turn runs, only the live group is bounded and follows its
        // newest step. When the turn ends it falls back to the normal card.
        let body = if live {
            self.live_activity.window(
                (thread_id, start),
                body.into_any_element(),
                super::live_activity::max_height(window.viewport_size().height),
                super::live_activity::fade_color(&colors),
                crate::motion::reduced(),
            )
        } else {
            body.into_any_element()
        };

        let summary_key = (thread_id, start);
        let motion_id = self.summary_detail_motion.get(&summary_key).copied();
        let surface = if collapsible
            && motion_id.is_some_and(super::MotionAction::active)
            && !crate::motion::reduced()
        {
            crate::motion::Surface::Accordion
        } else {
            crate::motion::Surface::Instant
        };

        col().my(px(4.)).gap(px(6.)).child(header).child(crate::motion::entrance(
            SharedString::from(format!(
                "timeline-body-{thread_id}-{start}-{}",
                motion_id.map_or(0, super::MotionAction::id)
            )),
            true,
            surface,
            body,
        ))
    }

    fn tool_timeline_step(
        &self,
        window: &Window,
        colors: Palette,
        thread: usize,
        index: usize,
        tool: &ToolCall,
        cx: &mut Context<Self>,
    ) -> Div {
        if !tool.diffs.is_empty() {
            return self.tool_block(window, colors, thread, index, tool, cx);
        }
        let (output, pictures) = output_images(&tool.output);
        let output = output.trim_end();
        let detail = match output
            .lines()
            .last()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            Some(last) => last.to_string(),
            None if pictures.len() == 1 => "1 image".to_string(),
            None if !pictures.is_empty() => format!("{} images", pictures.len()),
            None => String::new(),
        };
        let key = (thread, index);
        let open = self.open_tools.contains(&key);
        let prose = tool.kind == Kind::Think;
        let read_path = (tool.kind == Kind::Read)
            .then(|| tool.locations.first())
            .flatten();
        let verb = match tool.kind {
            Kind::Think => "Think",
            Kind::Read => "Read",
            Kind::Search => "Search",
            Kind::Execute => "Run",
            Kind::Edit => "Edit",
            Kind::Delete => "Delete",
            Kind::Move => "Move",
            Kind::Fetch => "Fetch",
            Kind::Other => "Tool",
        };

        let group = SharedString::from(format!("tool-{thread}-{index}"));
        let row_line = row()
            .id(("tool", index))
            .group(group.clone())
            .h(px(24.))
            .px(px(6.))
            .gap(px(6.))
            .rounded(px(colors.corner(4.)))
            .items_center()
            .font_family(mono())
            .text_size(px(crate::theme::scaled_mono(11.5)))
            .text_color(rgb(colors.muted))
            .cursor_pointer()
            .when(tool.status == Status::Running, |s| {
                s.bg(Hsla::from(rgb(colors.hover)).opacity(0.45))
            })
            .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.65)))
            .when(open, |s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.65)))
            .child(Self::tool_status_glyph(colors, tool.status))
            .child(div().flex_shrink_0().text_color(rgb(colors.quiet)).child(verb))
            .when_some(read_path, |s, path| {
                let (kind_icon, kind_tint) = super::file_kind::file_kind(path);
                s.child(
                    Icon::empty()
                        .path(kind_icon)
                        .size(px(12.5))
                        .text_color(rgb(kind_tint.color(colors))),
                )
            })
            .child(
                line_with_detail(
                    self.compact_title(&tool.title, 72),
                    (!detail.is_empty() && (open || tool.status == Status::Failed))
                        .then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet)))),
                    18.,
                )
                .flex_1()
                .min_w_0()
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.5)))
                .text_color(rgb(if open { colors.text } else { colors.muted })),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .when(!open, |s| s.opacity(0.).group_hover(group, |s| s.opacity(1.)))
                    .child(
                        icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(11.))
                        .text_color(rgb(colors.quiet)),
                    ),
            )
            .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                if !s.open_tools.remove(&key) {
                    s.open_tools.insert(key);
                    if !e.is_keyboard() {
                        let motion_id = s.next_motion_action();
                        s.tool_detail_motion.insert(key, motion_id);
                    }
                } else {
                    s.tool_detail_motion.remove(&key);
                }
                cx.notify();
            }));

        if !open {
            return div().child(row_line);
        }

        let mut lines = output
            .lines()
            .map(super::syntax::expand_tabs)
            .collect::<Vec<_>>();
        let hidden = lines.len().saturating_sub(TOOL_OUTPUT_LINES);
        lines.drain(..hidden);
        let motion_id = self.tool_detail_motion.get(&key).copied();
        let surface = if motion_id.is_some_and(super::MotionAction::active)
            && !crate::motion::reduced()
        {
            crate::motion::Surface::Accordion
        } else {
            crate::motion::Surface::Instant
        };

        col().child(row_line).child(crate::motion::entrance(
            SharedString::from(format!(
                "tool-detail-{thread}-{index}-{}",
                motion_id.map_or(0, super::MotionAction::id)
            )),
            true,
            surface,
            col()
                .mt_1()
                .mb_1()
                .ml(px(16.))
                .rounded(px(colors.corner(4.)))
                .border_1()
                .border_color(rgb(colors.row_border))
                .bg(rgb(colors.panel))
                .overflow_hidden()
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .line_height(relative(1.5))
                        .when(!prose, |s| {
                            s.font_family(mono())
                                .text_size(px(crate::theme::mono_size()))
                        })
                        .child(tool.title.clone()),
                )
                .when(!lines.is_empty(), |s| {
                    s.child(
                        div()
                            .id(("tool-output", index))
                            .max_h(px(240.))
                            .overflow_scroll()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(rgb(colors.row_border))
                            .font_family(mono())
                            .text_size(px(crate::theme::mono_size()))
                            .line_height(relative(1.5))
                            .text_color(rgb(colors.muted))
                            .when(hidden > 0, |s| {
                                s.child(
                                    div()
                                        .text_color(rgb(colors.quiet))
                                        .child(format!("… {hidden} earlier lines")),
                                )
                            })
                            .children(
                                lines
                                    .into_iter()
                                    .map(|l| div().whitespace_nowrap().min_h(px(4.)).child(l)),
                            ),
                    )
                })
                .when(!pictures.is_empty(), |s| {
                    s.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(rgb(colors.row_border))
                            .children(pictures.into_iter().enumerate().map(|(n, path)| {
                                let open = path.clone();
                                div()
                                    .id(("tool-image", index * 100 + n))
                                    .w(px(TOOL_IMAGE.0))
                                    .h(px(TOOL_IMAGE.1))
                                    .rounded(px(colors.corner(4.)))
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(rgb(colors.border))
                                    .bg(rgb(colors.background))
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(rgb(colors.quiet)))
                                    .tooltip({
                                        let tip = super::tilde(&path);
                                        move |w, cx| Tooltip::new(tip.clone()).build(w, cx)
                                    })
                                    .child(img(path).size_full().object_fit(ObjectFit::Contain))
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.open(TabKind::File(open.clone()), cx)
                                    }))
                            })),
                    )
                }),
        ))
    }

    /// What a finished turn left behind, with the way into reviewing it.
    pub(super) fn changes_card(&self, colors: Palette, files: usize, adds: usize, dels: usize, cx: &mut Context<Self>) -> Div {
        card(colors).rounded(px(colors.corner(10.))).mt_2().child(
            row()
                .h(px(36.))
                .pl_3()
                .pr_2()
                .gap_2()
                .child(icon(Glyph::FileDiff).text_color(rgb(colors.amber)))
                .child(div().font_weight(FontWeight::MEDIUM).child(format!("{files} file{} changed", if files == 1 { "" } else { "s" })))
                .child(stat(colors, adds as u32, dels as u32))
                .child(div().flex_1())
                .child(
                    row()
                        .id("review-changes")
                        .h(px(24.))
                        .px(px(8.))
                        .rounded(px(colors.corner(6.)))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .active(|s| s.opacity(0.8))
                        .child("Review changes")
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.side = Side::Changes;
                            s.set_side_open(true, true, cx);
                        })),
                ),
        )
    }
}
