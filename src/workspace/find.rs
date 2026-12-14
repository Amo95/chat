//! Finding things: text in the thread showing (⌘ F), marked where it's drawn
//! and stepped through with ↵ and ⇧ ↵; and files by name (⌘ ⇧ O), listed on
//! the Files page from the same index `@` mentions use.
use super::ui::*;
use super::*;
use gpui_component::{Icon, IconName, Sizable, input::Input};

/// Files listed for a query; past these, typing more narrows it.
const SHOWN_FILES: usize = 100;

impl Workspace {
    // ── In the thread ───────────────────────────────────────────────────────

    pub(super) fn open_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // When a File, Diff, or GitDiff tab is active, search that pane instead
        // of jumping back to the Chat tab.
        if self.active_pane_lines().is_none() {
            // The transcript is the chat tab's: bring it forward.
            if let Some(chat) = self.tabs.iter().position(|t| t.kind == TabKind::Chat) {
                self.active = chat;
            }
            self.pane_find = None;
        }
        self.thread_find_open = true;
        self.thread_find.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        self.sync_thread_find(true, cx);
    }

    pub(super) fn close_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.thread_find_open = false;
        self.pane_find = None;
        self.selection.borrow_mut().find = None;
        self.focus.focus(window);
        cx.notify();
    }

    /// Mark what the find bar holds, and when `pick`, make the first match
    /// from the top of the view current.
    pub(super) fn sync_thread_find(&mut self, pick: bool, cx: &mut Context<Self>) {
        let raw_query = self.thread_find.read(cx).value().to_string();
        if self.thread_find_open
            && let Some(pane_state) = self.find_in_active_pane(&raw_query)
        {
            self.selection.borrow_mut().find = None;
            let scroll_line = pick.then(|| pane_state.current_line()).flatten();
            self.pane_find = Some(pane_state);
            if let Some(line) = scroll_line
                && let TabKind::File(path) = &self.tabs[self.active].kind
                && let Some(scroll) = self.file_scroll.get(path)
            {
                scroll.scroll_to_item(line, ScrollStrategy::Center);
            }
            cx.notify();
            return;
        }
        self.pane_find = None;
        let needle = raw_query.to_lowercase();
        let colors = palette(cx);
        {
            let mut selection = self.selection.borrow_mut();
            if !self.thread_find_open || needle.trim().is_empty() {
                selection.find = None;
                cx.notify();
                return;
            }
            let current = selection.find.as_ref().filter(|f| f.needle == needle).and_then(|f| f.current);
            selection.find = Some(select::Find {
                needle,
                current,
                tint: Hsla::from(rgb(colors.amber)).opacity(0.28),
                current_tint: Hsla::from(rgb(colors.amber)).opacity(0.6),
            });
        }
        if pick {
            let top = self.transcript.bounds().top();
            let matches = self.selection.borrow().matches();
            let first = {
                let selection = self.selection.borrow();
                matches
                    .iter()
                    .find(|(key, r)| selection.position((*key, r.start)).is_some_and(|(p, _)| p.y >= top))
                    .or(matches.first())
                    .map(|(key, r)| (*key, r.start))
            };
            self.set_current_match(first);
        }
        cx.notify();
    }

    /// Step to the next match (or the previous one), wrapping at the ends.
    pub(super) fn thread_find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.thread_find_open {
            return;
        }
        if self.active_pane_lines().is_some()
            && let Some(pane_find) = self.pane_find.as_mut()
        {
            if let Some(line) = pane_find.step(forward)
                && let TabKind::File(path) = &self.tabs[self.active].kind
                && let Some(scroll) = self.file_scroll.get(path)
            {
                scroll.scroll_to_item(line, ScrollStrategy::Center);
            }
            cx.notify();
            return;
        }
        let matches = self.selection.borrow().matches();
        if matches.is_empty() {
            return;
        }
        let current = self.selection.borrow().find.as_ref().and_then(|f| f.current);
        let at = current.and_then(|c| matches.iter().position(|(key, r)| (*key, r.start) == c));
        let n = matches.len();
        let next = match (at, forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        let (key, range) = &matches[next];
        self.set_current_match(Some((*key, range.start)));
        cx.notify();
    }

    /// Make `current` the lit match and scroll it into view.
    fn set_current_match(&mut self, current: Option<select::Point2>) {
        let position = {
            let mut selection = self.selection.borrow_mut();
            let Some(find) = selection.find.as_mut() else {
                return;
            };
            find.current = current;
            current.and_then(|point| selection.position(point))
        };

        // A virtual row has no TextLayout until it is mounted. Locate it by
        // stable block-to-row mapping before asking the list to refine it.
        let Some((at, line)) = position else {
            if let Some(row) = current.and_then(|(key, _)| self.transcript_row_for_block(key.0)) {
                self.transcript.reveal_row(row);
                self.follow = false;
                if let Some((key, _)) = current {
                    let needle = self
                        .selection
                        .borrow()
                        .find
                        .as_ref()
                        .map(|find| find.needle.clone())
                        .unwrap_or_default();
                    self.selection.borrow_mut().reveal = Some(select::Reveal {
                        block: key.0,
                        nth: 0,
                        key: Some(key),
                        needle,
                        frames: 4,
                    });
                }
            }
            return;
        };
        let view = self.transcript.bounds();
        let margin = px(48.);
        if at.y >= view.top() + margin && at.y + line <= view.bottom() - margin {
            return;
        }
        scroll_to_third(&self.transcript, at.y);
        self.follow = false;
    }

    // ── From a search result ────────────────────────────────────────────────

    /// Open thread `index` at the paragraph a search result came from: the
    /// `nth` paragraph holding the query in block `block`. It's found once the
    /// transcript has drawn, then scrolled to and lit for a moment.
    pub(super) fn reveal_hit(&mut self, index: usize, block: usize, nth: usize, cx: &mut Context<Self>) {
        self.select_thread(index, cx);
        self.follow = false;
        let needle = self.thread_search.read(cx).value().trim().to_lowercase();
        let mut selection = self.selection.borrow_mut();
        // Logical transcript records survive same-thread reveals. A different
        // thread is cleared by its incremental transcript sync before reveal.
        selection.begin_virtual_frame();
        selection.flash = None;
        selection.reveal = Some(select::Reveal {
            block,
            nth,
            key: None,
            needle,
            frames: 4,
        });
        cx.notify();
    }

    /// Bring a pending search result into view and light it, once drawn.
    /// Run before the segments are forgotten for the next frame.
    pub(super) fn resolve_reveal(&self, window: &Window, colors: Palette) {
        let mut selection = self.selection.borrow_mut();
        let Some(reveal) = selection.reveal.take() else { return };
        let Some(key) = selection.revealed(&reveal) else {
            if reveal.frames > 0 {
                selection.reveal = Some(select::Reveal { frames: reveal.frames - 1, ..reveal });
                window.request_animation_frame();
            }
            return;
        };
        let bounds = selection.bounds(key);
        drop(selection);

        if bounds.is_none() {
            if let Some(row) = self.transcript_row_for_block(key.0) {
                self.transcript.reveal_row(row);
            }
        }

        let mut selection = self.selection.borrow_mut();
        let Some(bounds) = bounds else {
            if reveal.frames > 0 {
                selection.reveal = Some(select::Reveal {
                    frames: reveal.frames - 1,
                    ..reveal
                });
                window.request_animation_frame();
            }
            return;
        };
        scroll_to_third(&self.transcript, bounds.top());
        selection.flash = Some(select::Flash {
            key,
            needle: reveal.needle,
            tint: Hsla::from(rgb(colors.amber)).opacity(0.6),
            began: std::time::Instant::now(),
        });
        window.request_animation_frame();
    }

    /// Where the current match is among them all, as the bar shows it.
    pub(super) fn thread_find_count(&self) -> Option<(Option<usize>, usize)> {
        if let Some(pane_find) = &self.pane_find {
            if pane_find.query.trim().is_empty() {
                return None;
            }
            return Some((pane_find.current, pane_find.matches.len()));
        }
        let selection = self.selection.borrow();
        let find = selection.find.as_ref()?;
        let matches = selection.matches();
        let at = find.current.and_then(|c| matches.iter().position(|(key, r)| (*key, r.start) == c));
        Some((at, matches.len()))
    }

    /// The bar floating over the transcript's top corner.
    pub(super) fn thread_find_bar(&self, colors: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let count = match self.thread_find_count() {
            None => String::new(),
            Some((_, 0)) => "No matches".into(),
            Some((Some(i), n)) => format!("{} of {n}", i + 1),
            Some((None, n)) => format!("{n} found"),
        };
        row()
            .id("thread-find")
            .key_context("ThreadFind")
            .absolute()
            .top_2()
            .right(px(18.))
            .w(px(340.))
            .h(px(34.))
            .pl(px(6.))
            .pr_1()
            .gap(px(2.))
            .map(|s| colors.frosted(s, colors.popover_bg(), px(8.)))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(8.))
            .shadow_md()
            .occlude()
            .child(
                Input::new(&self.thread_find)
                    .flex_1()
                    .small()
                    .appearance(false)
                    .prefix(icon(IconName::Search).text_color(rgb(colors.muted))),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_1()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.quiet))
                    .child(count),
            )
            .child(
                compact_icon_button(
                    colors,
                    "find-previous",
                    IconName::ChevronUp,
                    "Previous match · ⇧ ↵",
                )
                .on_click(cx.listener(|s, _, _, cx| s.thread_find_step(false, cx))),
            )
            .child(
                compact_icon_button(colors, "find-next", IconName::ChevronDown, "Next match · ↵")
                    .on_click(cx.listener(|s, _, _, cx| s.thread_find_step(true, cx))),
            )
            .child(
                compact_icon_button(colors, "find-close", IconName::Close, "Close · esc")
                    .on_click(cx.listener(|s, _, window, cx| s.close_thread_find(window, cx))),
            )
    }

}

/// Scroll the transcript so what's drawn at `y` sits a third of the way down,
/// where the eye looks first.
fn scroll_to_third(transcript: &super::transcript::TranscriptScroll, y: Pixels) {
    let view = transcript.bounds();
    let offset = transcript.offset();
    let max = transcript.max_offset().height;
    let to = (offset.y - (y - (view.top() + view.size.height / 3.))).clamp(-max, px(0.));
    transcript.set_offset(point(offset.x, to));
}

impl Workspace {
    // ── Files by name ───────────────────────────────────────────────────────

    pub(super) fn open_file_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_side_open(true, true, cx);
        self.side = Side::Files;
        self.file_find_open = true;
        self.file_find_selected = 0;
        self.file_find.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        self.ensure_mention_index(cx);
        cx.notify();
    }

    pub(super) fn close_file_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_find_open = false;
        self.focus.focus(window);
        cx.notify();
    }

    pub(super) fn file_query_changed(&mut self, cx: &mut Context<Self>) {
        self.file_find_selected = 0;
        self.file_find_scroll.scroll_to_item(0);
        self.ensure_mention_index(cx);
        cx.notify();
    }

    /// The files matching what the box holds, best first.
    pub(super) fn found_files(&self, cx: &App) -> Vec<&super::mentions::Candidate> {
        self.file_matches(&self.file_find.read(cx).value(), SHOWN_FILES)
    }

    /// Move the pick up or down the list, stopping at its ends.
    pub(super) fn file_find_step(&mut self, step: isize, cx: &mut Context<Self>) {
        let n = self.found_files(cx).len();
        if n == 0 {
            return;
        }
        self.file_find_selected = (self.file_find_selected as isize + step).clamp(0, n as isize - 1) as usize;
        self.file_find_scroll.scroll_to_item(self.file_find_selected);
        cx.notify();
    }

    /// Open the picked file.
    pub(super) fn open_found(&mut self, cx: &mut Context<Self>) {
        let found = self.found_files(cx);
        let Some(path) = found.get(self.file_find_selected.min(found.len().saturating_sub(1))).map(|c| c.path.clone()) else {
            return;
        };
        self.open(TabKind::File(path), cx);
    }

    /// The search box pinned atop the Files page.
    pub(super) fn file_find_box(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        row()
            .key_context("FileFind")
            .flex_shrink_0()
            .h(px(36.))
            .pl(px(8.))
            .pr_1()
            .gap(px(2.))
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                Input::new(&self.file_find)
                    .flex_1()
                    .small()
                    .appearance(false)
                    .prefix(icon(IconName::Search).text_color(rgb(colors.muted))),
            )
            .when(self.mention_indexing, |s| s.child(spinner(colors)))
            .child(
                compact_icon_button(colors, "file-find-close", IconName::Close, "Close · esc")
                    .on_click(cx.listener(|s, _, window, cx| s.close_file_find(window, cx))),
            )
    }

    /// The files matching the box, the picked one lit; a click opens one.
    pub(super) fn file_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let found = self.found_files(cx);
        if found.is_empty() {
            let why = if self.mention_indexing { "Looking through the files…" } else { "No file matches." };
            return label(colors, why).p_3().into_any_element();
        }
        let selected = self.file_find_selected.min(found.len() - 1);
        let mut list = col().py_1();
        for (i, file) in found.into_iter().enumerate() {
            let (glyph, tint) = super::file_kind::file_kind(&file.path);
            let detail = (!file.detail.is_empty()).then(|| (SharedString::from(file.detail.clone()), Hsla::from(rgb(colors.quiet))));
            list = list.child(
                row()
                    .id(("found-file", i))
                    .h(px(26.))
                    .mx_1()
                    .px_2()
                    .gap(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(i == selected, |s| s.bg(rgb(colors.selected)))
                    .when(i != selected, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                    .child(icon(Icon::empty().path(glyph)).text_color(rgb(tint.color(colors))))
                    .child(line_with_detail(file.label.clone(), detail, 18.).flex_1().min_w_0())
                    .on_click(cx.listener({
                        let path = file.path.clone();
                        move |s, _, _, cx| {
                            s.file_find_selected = i;
                            s.open(TabKind::File(path.clone()), cx)
                        }
                    })),
            );
        }
        div()
            .relative()
            .size_full()
            .flex_1()
            .min_h_0()
            .child(div().id("found-files").size_full().overflow_y_scroll().track_scroll(&self.file_find_scroll).child(list))
            .slim_vertical_scrollbar(&self.file_find_scroll)
            .into_any_element()
    }
}

/// A line in an active `File` or `Diff` tab that matches an in-pane find query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneFindMatch {
    /// Zero-based line index within the pane.
    pub line: usize,
    /// Byte ranges on that line matching the query.
    pub ranges: Vec<std::ops::Range<usize>>,
}

/// State for in-pane find (`Cmd+F`) when a `File` or `Diff` tab is active.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneFindState {
    pub query: String,
    pub matches: Vec<PaneFindMatch>,
    pub current: Option<usize>,
}

impl PaneFindState {
    /// Search `lines` case-insensitively for `query`, selecting the first match if any.
    pub fn search_lines<'a>(query: &str, lines: impl IntoIterator<Item = &'a str>) -> Self {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Self {
                query: query.to_owned(),
                matches: Vec::new(),
                current: None,
            };
        }
        let mut matches = Vec::new();
        for (line_idx, line) in lines.into_iter().enumerate() {
            let ranges = super::search::find(line, &needle);
            if !ranges.is_empty() {
                matches.push(PaneFindMatch {
                    line: line_idx,
                    ranges,
                });
            }
        }
        let current = (!matches.is_empty()).then_some(0);
        Self {
            query: query.to_owned(),
            matches,
            current,
        }
    }

    /// Step to the next or previous matching line, wrapping at the ends.
    pub fn step(&mut self, forward: bool) -> Option<usize> {
        let n = self.matches.len();
        if n == 0 {
            self.current = None;
            return None;
        }
        let next = match (self.current, forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        self.current = Some(next);
        self.current_line()
    }

    /// Zero-based line index of the currently selected match, if any.
    pub fn current_line(&self) -> Option<usize> {
        self.current
            .and_then(|idx| self.matches.get(idx))
            .map(|m| m.line)
    }

    /// Total number of individual match ranges across all matching lines.
    pub fn match_count(&self) -> usize {
        self.matches.iter().map(|m| m.ranges.len()).sum()
    }
}

impl Workspace {
    /// Collect the searchable lines of the active `File`, `Diff`, or `GitDiff` tab.
    pub(super) fn active_pane_lines(&self) -> Option<Vec<String>> {
        let kind = &self.tabs.get(self.active)?.kind;
        match kind {
            TabKind::File(path) => self
                .files
                .get(path)
                .and_then(|res| res.as_ref().ok())
                .map(|fv| fv.lines.iter().map(|l| l.to_string()).collect()),
            TabKind::Diff(path) => self
                .current_thread()
                .and_then(|t| t.changes().into_iter().find(|c| &c.path == path))
                .map(|c| c.new.lines().map(str::to_owned).collect()),
            TabKind::GitDiff(path, staged) => self
                .git_diffs
                .get(&(path.clone(), *staged))
                .and_then(|res| res.as_ref().ok())
                .and_then(|diff| match diff {
                    crate::git::Diff::Text { new, .. } => {
                        Some(new.lines().map(str::to_owned).collect())
                    }
                    _ => None,
                }),
            _ => None,
        }
    }

    /// Search within the active `File` or `Diff` tab lines without switching to Chat.
    pub(super) fn find_in_active_pane(&self, query: &str) -> Option<PaneFindState> {
        let lines = self.active_pane_lines()?;
        Some(PaneFindState::search_lines(
            query,
            lines.iter().map(String::as_str),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::rust_2024::test]
    fn pane_find_searches_and_steps_with_wrap() {
        let lines = ["alpha beta", "gamma", "BETA alpha beta", "delta"];
        let mut state = PaneFindState::search_lines("Beta", lines);
        assert_eq!(state.matches.len(), 2);
        assert_eq!(state.match_count(), 3);
        assert_eq!(state.current_line(), Some(0));
        assert_eq!(state.matches[0].ranges, [6..10]);
        assert_eq!(state.matches[1].ranges, [0..4, 11..15]);

        assert_eq!(state.step(true), Some(2));
        assert_eq!(state.step(true), Some(0));
        assert_eq!(state.step(false), Some(2));
    }

    #[core::prelude::rust_2024::test]
    fn pane_find_handles_empty_or_unmatched_query() {
        let lines = ["hello world"];
        let empty = PaneFindState::search_lines("   ", lines);
        assert!(empty.matches.is_empty());
        assert_eq!(empty.current_line(), None);

        let mut none = PaneFindState::search_lines("missing", lines);
        assert!(none.matches.is_empty());
        assert_eq!(none.step(true), None);
    }
}
