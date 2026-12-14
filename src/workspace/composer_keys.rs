//! Composer-only edits layered over the native text input.
//!
//! The input owns ordinary typing, IME, undo history, wrapping, and vertical
//! cursor movement. This module only converts a selected UTF-16 range at the
//! platform boundary, applies the point engine's one contiguous edit, and
//! returns the cursor to the engine's UTF-8 caret.

use super::*;
use gpui_component::RopeExt as _;

/// Priority decision for `Tab` (`IndentInline`) inside the chat composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerTabOutcome {
    AcceptCommand,
    AcceptMention,
    ToggleWorkMode,
}

/// Returns `true` when the composer draft starts with `!` (ignoring leading
/// whitespace), indicating inline shell mode.
pub fn is_shell_input(text: &str) -> bool {
    text.trim_start().starts_with('!')
}

/// Extracts the trimmed shell command following a leading `!`, or `None` when
/// `text` is not shell input or contains no command after `!`.
pub fn extract_shell_command(text: &str) -> Option<&str> {
    let cmd = text.trim_start().strip_prefix('!')?.trim();
    (!cmd.is_empty()).then_some(cmd)
}

/// Priority order for `Tab` inside the composer:
/// 1. Active `/` command menu accepts the highlighted command.
/// 2. Active `@` mention menu accepts the highlighted mention.
/// 3. Otherwise toggle Build <-> Plan mode without moving focus out of the composer.
pub const fn route_composer_tab(
    command_menu_open: bool,
    mention_menu_open: bool,
) -> ComposerTabOutcome {
    if command_menu_open {
        ComposerTabOutcome::AcceptCommand
    } else if mention_menu_open {
        ComposerTabOutcome::AcceptMention
    } else {
        ComposerTabOutcome::ToggleWorkMode
    }
}

/// Routes `Tab` (`IndentInline`) inside the composer according to
/// `route_composer_tab`, invoking `toggle_work_mode` only when neither popup is active.
pub fn handle_composer_tab(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    toggle_work_mode: impl FnOnce(&mut Workspace, &mut Context<Workspace>),
) -> ComposerTabOutcome {
    let outcome = workspace.resolve_composer_tab(window, cx);
    if outcome == ComposerTabOutcome::ToggleWorkMode {
        toggle_work_mode(workspace, cx);
    }
    outcome
}

impl Workspace {
    pub(super) fn resolve_composer_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ComposerTabOutcome {
        let outcome = route_composer_tab(
            self.is_command_menu_open(window, cx),
            self.is_mention_menu_open(window, cx),
        );
        match outcome {
            ComposerTabOutcome::AcceptCommand => {
                self.accept_command(window, cx);
            }
            ComposerTabOutcome::AcceptMention => {
                self.accept_mention(None, window, cx);
                cx.stop_propagation();
            }
            ComposerTabOutcome::ToggleWorkMode => {
                cx.stop_propagation();
            }
        }
        outcome
    }

    pub(super) fn apply_composer_command(
        &mut self,
        command: points::Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.try_apply_composer_command(command, window, cx);
    }

    pub(super) fn try_apply_composer_command(
        &mut self,
        command: points::Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.composer.update(cx, |input, cx| {
            if input.marked_text_range(window, cx).is_some() {
                return false;
            }
            let Some(selection) = input.selected_text_range(false, window, cx) else {
                return false;
            };
            let text = input.value().to_string();
            let range = input.text().offset_utf16_to_offset(selection.range.start)
                ..input.text().offset_utf16_to_offset(selection.range.end);
            let Some(edit) = points::edit(&text, range, command) else {
                return false;
            };

            input.replace_text_in_range(
                Some(
                    input.text().offset_to_offset_utf16(edit.range.start)
                        ..input.text().offset_to_offset_utf16(edit.range.end),
                ),
                &edit.replacement,
                window,
                cx,
            );

            // `set_cursor_position` takes a rope Position whose column counts
            // Unicode scalars, unlike the UTF-16 range used by the platform
            // edit API. Derive it from the updated rope so emoji stay exact.
            input.set_cursor_position(input.text().offset_to_position(edit.caret), window, cx);
            true
        })
    }

    /// Standard macOS/chat Up arrow behavior when no picker owns the key:
    /// - On an empty composer, recall the last sent user prompt in the thread.
    /// - On the first visual line, jump to the beginning of the text.
    /// - Otherwise let the native input move up one visual line.
    pub(super) fn handle_composer_move_up(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let recalled = self.current_thread().and_then(|thread| {
            thread.blocks.iter().rev().find_map(|block| match block {
                Block::User(msg) if !msg.text.is_empty() => Some(msg.text.clone()),
                _ => None,
            })
        });
        self.composer.update(cx, |input, cx| {
            if input.marked_text_range(window, cx).is_some() {
                return false;
            }
            let text = input.value().to_string();
            if text.is_empty() {
                if let Some(previous) = recalled {
                    let end = previous.len();
                    input.set_value(previous, window, cx);
                    input.set_cursor_position(input.text().offset_to_position(end), window, cx);
                    return true;
                }
                return false;
            }
            let head = input.cursor();
            if picker_owns_arrows(&text, head) {
                return false;
            }
            let Some(current) = caret_bounds(input, head, window, cx) else {
                return false;
            };
            if adjacent_visual_row(input, &text, current.top(), current.left(), false, window, cx)
                .is_none()
            {
                input.set_cursor_position(input.text().offset_to_position(0), window, cx);
                return true;
            }
            false
        })
    }

    /// Standard macOS Down arrow behavior when no picker owns the key:
    /// - On the last visual line, jump to the end of the text.
    /// - Otherwise let the native input move down one visual line.
    pub(super) fn handle_composer_move_down(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.composer.update(cx, |input, cx| {
            if input.marked_text_range(window, cx).is_some() {
                return false;
            }
            let text = input.value().to_string();
            if text.is_empty() {
                return false;
            }
            let head = input.cursor();
            if picker_owns_arrows(&text, head) {
                return false;
            }
            let Some(current) = caret_bounds(input, head, window, cx) else {
                return false;
            };
            if adjacent_visual_row(input, &text, current.top(), current.left(), true, window, cx)
                .is_none()
            {
                input.set_cursor_position(input.text().offset_to_position(text.len()), window, cx);
                return true;
            }
            false
        })
    }

    pub(super) fn select_composer_visual_row(
        &mut self,
        down: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_x = self.composer_visual_x.clone();
        let composer = self.composer.clone();
        let plan = self.composer.update(cx, |input, cx| {
            if input.marked_text_range(window, cx).is_some() {
                return None;
            }
            let text = input.value().to_string();
            let head = input.cursor();
            let current = caret_bounds(input, head, window, cx)?;
            let selection_empty = input
                .selected_text_range(false, window, cx)
                .is_some_and(|selection| selection.range.is_empty());
            let preferred_x = previous_x
                .filter(|(previous_composer, previous_head, _)| {
                    previous_composer == &composer && *previous_head == head
                })
                .map(|(_, _, x)| x)
                .unwrap_or_else(|| current.left());
            let target = adjacent_visual_row(input, &text, current.top(), preferred_x, down, window, cx)
                .unwrap_or_else(|| if down { text.len() } else { 0 });
            (target != head).then(|| {
                (
                    input.focus_handle(cx),
                    head,
                    target,
                    preferred_x,
                    selection_empty,
                )
            })
        });
        let Some((focus, head, mut target, preferred_x, selection_empty)) = plan else {
            return;
        };

        // The native input owns its first vertical move's preferred column.
        // Sample it before a selection exists, then restore the caret and grow
        // the selection through the exact one-row delta below.
        if selection_empty && !picker_owns_arrows(&self.composer.read(cx).value(), head) {
            let move_name = if down {
                "input::MoveDown"
            } else {
                "input::MoveUp"
            };
            if let Ok(move_action) = cx.build_action(move_name, None) {
                focus.dispatch_action(move_action.as_ref(), window, cx);
                target = self.composer.read(cx).cursor();
                self.composer.update(cx, |input, cx| {
                    input.set_cursor_position(input.text().offset_to_position(head), window, cx);
                });
            }
        }
        if target == head {
            return;
        }

        let action_name = if target < head {
            "ui::SelectLeft"
        } else {
            "ui::SelectRight"
        };
        let Ok(action) = cx.build_action(action_name, None) else {
            return;
        };

        // InputState keeps the anchor and reverses/shrinks a selection itself.
        // Only the newly crossed visual row is traversed; we never rebuild a
        // growing selection from its anchor.
        let limit = text_steps_between(self.composer.read(cx).value().as_ref(), head, target);
        if limit > MAX_VISUAL_STEPS {
            return;
        }
        for _ in 0..limit {
            focus.dispatch_action(action.as_ref(), window, cx);
            if self.composer.read(cx).cursor() == target {
                break;
            }
        }
        self.composer_visual_x = Some((composer, target, preferred_x));
    }

    pub(super) fn observe_composer_visual_selection(&mut self, cx: &mut Context<Self>) {
        let composer = self.composer.clone();
        let observed = composer.clone();
        let subscription = cx.subscribe(
            &composer,
            move |workspace, _, event: &gpui_component::input::InputEvent, _| {
                if workspace.composer == observed
                    && matches!(
                        event,
                        gpui_component::input::InputEvent::Change
                            | gpui_component::input::InputEvent::Blur
                    )
                {
                    workspace.composer_visual_x = None;
                }
            },
        );
        self.composer_subscriptions.push(subscription);
    }
}

const MAX_VISUAL_STEPS: usize = 512;

fn adjacent_visual_row(
    input: &mut InputState,
    text: &str,
    current_top: Pixels,
    preferred_x: Pixels,
    down: bool,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> Option<usize> {
    let head = input.cursor();
    let (start, end) = if down {
        let mut offset = head;
        let mut found = false;
        for _ in 0..MAX_VISUAL_STEPS {
            let next = next_boundary(text, offset)?;
            if caret_bounds(input, next, window, cx)?.top() != current_top {
                offset = next;
                found = true;
                break;
            }
            offset = next;
        }
        if !found {
            return None;
        }
        let target_top = caret_bounds(input, offset, window, cx)?.top();
        (
            offset,
            row_end(input, text, offset, target_top, window, cx)?,
        )
    } else {
        let mut offset = head;
        let mut found = false;
        for _ in 0..MAX_VISUAL_STEPS {
            let previous = previous_boundary(text, offset)?;
            if caret_bounds(input, previous, window, cx)?.top() != current_top {
                offset = previous;
                found = true;
                break;
            }
            offset = previous;
        }
        if !found {
            return None;
        }
        let target_top = caret_bounds(input, offset, window, cx)?.top();
        (
            row_start(input, text, offset, target_top, window, cx)?,
            offset,
        )
    };

    closest_x(input, text, start, end, preferred_x, window, cx)
}

fn row_start(
    input: &mut InputState,
    text: &str,
    mut offset: usize,
    top: Pixels,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> Option<usize> {
    for _ in 0..MAX_VISUAL_STEPS {
        let Some(previous) = previous_boundary(text, offset) else {
            break;
        };
        if caret_bounds(input, previous, window, cx)?.top() != top {
            break;
        }
        offset = previous;
    }
    Some(offset)
}

fn row_end(
    input: &mut InputState,
    text: &str,
    mut offset: usize,
    top: Pixels,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> Option<usize> {
    for _ in 0..MAX_VISUAL_STEPS {
        let Some(next) = next_boundary(text, offset) else {
            break;
        };
        if caret_bounds(input, next, window, cx)?.top() != top {
            break;
        }
        offset = next;
    }
    Some(offset)
}

fn closest_x(
    input: &mut InputState,
    text: &str,
    start: usize,
    end: usize,
    preferred_x: Pixels,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> Option<usize> {
    let mut best = start;
    let mut best_distance = (caret_bounds(input, start, window, cx)?.left() - preferred_x).abs();
    let mut offset = start;
    for _ in 0..MAX_VISUAL_STEPS {
        if offset == end {
            return Some(best);
        }
        offset = next_boundary(text, offset)?;
        let distance = (caret_bounds(input, offset, window, cx)?.left() - preferred_x).abs();
        if distance <= best_distance {
            best = offset;
            best_distance = distance;
        }
    }
    None
}

fn caret_bounds(
    input: &mut InputState,
    offset: usize,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> Option<Bounds<Pixels>> {
    let origin = Bounds {
        origin: point(px(0.), px(0.)),
        size: Size::default(),
    };
    let offset = input.text().offset_to_offset_utf16(offset);
    input.bounds_for_range(offset..offset, origin, window, cx)
}

fn next_boundary(text: &str, offset: usize) -> Option<usize> {
    text.get(offset..)
        .and_then(|rest| rest.chars().next())
        .map(|character| offset + character.len_utf8())
}

fn previous_boundary(text: &str, offset: usize) -> Option<usize> {
    text[..offset]
        .char_indices()
        .next_back()
        .map(|(offset, _)| offset)
}

fn text_steps_between(text: &str, start: usize, end: usize) -> usize {
    text[start.min(end)..start.max(end)]
        .chars()
        .take(MAX_VISUAL_STEPS + 1)
        .count()
}

/// Keep native movement out of the composer while one of its pickers owns
/// ordinary vertical arrows. Geometry still provides the visual-row target.
fn picker_owns_arrows(text: &str, cursor: usize) -> bool {
    if is_shell_input(text) {
        return false;
    }
    let Some(before) = text.get(..cursor) else {
        return false;
    };
    if before
        .strip_prefix('/')
        .is_some_and(|command| !command.chars().any(char::is_whitespace))
    {
        return true;
    }
    let Some(at) = before.rfind('@') else {
        return false;
    };
    let query = &before[at + 1..];
    !query.chars().any(char::is_whitespace)
        && before[..at]
            .chars()
            .next_back()
            .is_none_or(|character| character.is_whitespace() || character == '(')
}

#[cfg(test)]
mod tests {
    use super::{
        ComposerTabOutcome, extract_shell_command, is_shell_input, picker_owns_arrows,
        route_composer_tab,
    };

    #[test]
    fn shell_input_detection_and_command_extraction() {
        assert!(is_shell_input("!ls"));
        assert!(is_shell_input("   !git status"));
        assert!(is_shell_input("!"));
        assert!(is_shell_input("  !  "));
        assert!(!is_shell_input(""));
        assert!(!is_shell_input("/review"));
        assert!(!is_shell_input("hello !ls"));

        assert_eq!(extract_shell_command("!echo hello"), Some("echo hello"));
        assert_eq!(extract_shell_command("  !  git status  "), Some("git status"));
        assert_eq!(extract_shell_command("!"), None);
        assert_eq!(extract_shell_command("  !   "), None);
        assert_eq!(extract_shell_command("echo !hi"), None);
        assert_eq!(extract_shell_command(""), None);
    }

    #[test]
    fn composer_tab_priority_prefers_command_then_mention_then_work_mode() {
        assert_eq!(route_composer_tab(true, true), ComposerTabOutcome::AcceptCommand);
        assert_eq!(route_composer_tab(true, false), ComposerTabOutcome::AcceptCommand);
        assert_eq!(route_composer_tab(false, true), ComposerTabOutcome::AcceptMention);
        assert_eq!(route_composer_tab(false, false), ComposerTabOutcome::ToggleWorkMode);
    }

    #[test]
    fn picker_owns_arrows_suppresses_pickers_in_shell_mode() {
        assert!(!picker_owns_arrows("!/review", 8));
        assert!(!picker_owns_arrows("!cat @src/main.rs", 17));
        assert!(!picker_owns_arrows("  !@main", 8));
        assert!(picker_owns_arrows("/review", 7));
        assert!(picker_owns_arrows("read @src/main", 14));
    }
}
