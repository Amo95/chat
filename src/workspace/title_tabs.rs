//! The top title bar, open tab strip, active tab content, and bottom status bar.
use super::chrome::{
    FocusArea, link_entries, open_with_item, permission_shortcut_hints, shortcut_hints, tab_glyph,
};
use super::ui::*;
use super::{particle_text, tab_motion, *};
use crate::icons::Glyph;
use gpui_component::{IconName, TitleBar, tooltip::Tooltip};

const TAB_LABEL: f32 = 200.;
/// Horizontal chrome outside the tab label: pl_3 (12) + pr_1 (4) + 2*gap(6) (12) + icon (13) + close (22).
const TAB_CHROME: f32 = 63.;

#[derive(Clone)]
pub(super) struct TabGhost {
    glyph: gpui_component::Icon,
    icon_color: u32,
    name: String,
    detail: String,
    stale: bool,
    label_width: Pixels,
    full_width: Pixels,
}

/// How long a project goes without activity before its colour greys out.

impl Workspace {
    fn tab_menu(&mut self, id: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else { return };
        let (kind, pinned) = (tab.kind.clone(), tab.pinned);
        let others = self.tabs.iter().any(|t| t.id != id && !t.fixed());
        let weak = cx.weak_entity();
        let editors = self.editors.clone();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let act = |f: fn(&mut Workspace, usize, &mut Context<Workspace>)| {
                let weak = weak.clone();
                move |_: &mut Window, cx: &mut App| {
                    let _ = weak.update(cx, |s, cx| {
                        if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                            f(s, i, cx);
                        }
                    });
                }
            };
            let mut entries = Vec::new();
            if let TabKind::Diff(path) | TabKind::GitDiff(path, _) = &kind {
                let open = weak.clone();
                let target = path.clone();
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new("View file").icon(Glyph::FileCode).disabled(!path.is_file()).on_click(move |_, cx| {
                        let _ = open.update(cx, |s, cx| s.open(TabKind::File(target.clone()), cx));
                    }),
                ));
            }
            if let TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) = &kind
                && path.is_file()
            {
                entries.push(open_with_item(&editors, path, false));
                entries.extend(link_entries(&weak, path, None, position));
            }
            if matches!(kind, TabKind::Terminal(_) | TabKind::TerminalSession { .. }) {
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new(if pinned { "Unpin" } else { "Pin" }).icon(Glyph::Pin).on_click(act(Workspace::toggle_pin)),
                ));
            }
            if !entries.is_empty() {
                entries.push(crate::menu::Entry::Separator);
            }
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Close others").icon(IconName::Close).disabled(!others).on_click(act(Workspace::close_others)),
            ));
            entries
        });
        self.open_popover(
            true,
            "tab-menu",
            position,
            Corner::TopLeft,
            180.,
            None,
            build,
            window,
            cx,
        );
    }

    /// A right-click on a file's code: links to the lines picked, or the one under the pointer.
    pub(super) fn title(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let project = self.current_project();
        let dashboard = self.dashboard_open();

        TitleBar::new()
            .bg(colors.shell_bg())
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .pr_2()
                    .gap_1()
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .child(
                        // "Chat" opens the dashboard, and closes it again.
                        row()
                            .id("open-dashboard")
                            .debug_selector(|| "open-dashboard".into())
                            .gap(px(6.))
                            .px(px(5.))
                            .ml(px(-5.))
                            .py(px(1.))
                            .rounded(px(colors.corner(5.)))
                            .when(dashboard, |s| s.bg(rgb(colors.hover)))
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                                s.toggle_dashboard(!e.is_keyboard(), cx)
                            }))
                            .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(if dashboard { "Back to threads" } else { "Usage dashboard" }).build(w, cx))
                            .child(icon(Glyph::Sparkle).text_color(rgb(colors.blue)))
                            .child(div().font_weight(FontWeight::MEDIUM).child("Chat")),
                    )
                    .child(div().text_color(rgb(colors.quiet)).child("/"))
                    .when(dashboard, |s| s.child(div().text_color(rgb(colors.muted)).child("Overview")))
                    .when(!dashboard, |s| s.child(div().text_color(rgb(colors.muted)).child(project.name.clone())))
                    .when_some(self.current_thread().filter(|_| !dashboard), |s, t| {
                        s.child(div().text_color(rgb(colors.quiet)).child("/"))
                            .child(particle_text::particle_text(
                                ("thread-title", t.id),
                                t.title.as_ref(),
                            ))
                    })
                    .child(div().flex_1())
                    .child(
                        self.anchor(
                            TERMINAL_BUTTON,
                            icon_button(colors, TERMINAL_BUTTON, Glyph::Terminal, "Terminal · ⌃ `")
                                .debug_selector(|| "terminal-button".into())
                                .on_click(cx.listener(|s, e: &ClickEvent, window, cx| {
                                    // Mouse-down outside already closed the folder picker: the click only closes it.
                                    if s.dismissed.take().is_some_and(|(a, at)| {
                                        a == TERMINAL_BUTTON
                                            && at.elapsed() < Duration::from_millis(400)
                                    }) {
                                        return;
                                    }
                                    s.open_terminal(!e.is_keyboard(), window, cx)
                                })),
                        ),
                    )
                    .child(
                        chrome_icon_button(
                            colors,
                            "toggle-side",
                            IconName::PanelRight,
                            "Toggle side panel · ⌘ L",
                            self.side_open,
                        )
                        .debug_selector(|| "toggle-side".into())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.set_side_open(!s.side_open, true, cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn tab_name(&self, kind: &TabKind) -> (String, String) {
        match kind {
            TabKind::Prototype(dir) => (crate::model::folder_name(dir), "Prototype".to_string()),
            TabKind::Commits(root) => ("Commits".to_string(), crate::model::folder_name(root)),
            TabKind::Chat => ("Chat".to_string(), String::new()),
            TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) => {
                let relative = self.current_project().relative(path);
                // Outside the project (a library's source), from home.
                let relative = if relative.is_absolute() {
                    crate::model::tilde(&relative)
                } else {
                    relative.to_string_lossy().into_owned()
                };
                let (name, dir) = split_path(&relative);
                let detail = match kind {
                    TabKind::GitDiff(_, staged) => {
                        let section = if *staged { "Staged" } else { "Unstaged" };
                        if dir.is_empty() {
                            section.to_string()
                        } else {
                            format!("{section} · {dir}")
                        }
                    }
                    _ => dir.to_string(),
                };
                (name.to_string(), detail)
            }
            TabKind::Terminal(cwd) => {
                // With several folders, which one it's in tells the terminals apart.
                let many = self.active_roots().len() > 1;
                (
                    "Terminal".to_string(),
                    if many {
                        crate::model::folder_name(cwd)
                    } else {
                        String::new()
                    },
                )
            }
            TabKind::TerminalSession { id, cwd } => {
                let many = self.active_roots().len() > 1;
                (
                    format!("Terminal {id}"),
                    if many {
                        crate::model::folder_name(cwd)
                    } else {
                        String::new()
                    },
                )
            }
            TabKind::ServerLog(name, root) => {
                let folder = root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (format!("{name} logs"), folder)
            }
            TabKind::DevServerLog(root) => {
                (format!("{} dev", crate::model::folder_name(root)), "Dev server".to_string())
            }
            TabKind::LoginTerminal { label, .. } => (format!("Sign in · {label}"), String::new()),
        }
    }

    pub(super) fn tabs_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let tab_count = self.tabs.len();
        // The chat stays put at the start; the other tabs scroll behind it.
        let mut fixed_tabs = Vec::new();
        let mut live_tabs = std::collections::HashMap::new();
        let mut motion_tabs = Vec::new();
        // Fixed heights, not `h_full`: percentages through the scroll strip can
        // resolve against an indefinite height and collapse the tabs to their content.
        let mut tabs = row()
            .id("tabs-scroll")
            .h(px(BAR))
            .gap_1()
            .overflow_x_scroll()
            .track_scroll(&self.tabs_scroll);
        // Bring the active tab into view when it changes. Children of the strip
        // are the unpinned tabs, so count those that come before it.
        if let Some(active) = self.tabs.get(self.active) {
            if self.tab_in_view.replace(Some(active.id)) != Some(active.id) && !active.fixed() {
                let index = self.tabs[..self.active].iter().filter(|t| !t.fixed()).count();
                self.tabs_scroll.scroll_to_item(index);
            }
        }
        for (i, t) in self.tabs.iter().enumerate() {
            let active = self.active == i;
            let pinned = t.fixed();
            let stale = self.stale(&t.kind).is_some();
            let group = SharedString::from(format!("tab-{}", t.id));
            let (name, detail) = self.tab_name(&t.kind);
            // What the tab holds in full: the label is cut short, the tooltip isn't.
            let tip = {
                let full = |path: &Path| crate::model::tilde(path);
                let what = match &t.kind {
                    TabKind::Chat => self.current_thread().map_or_else(|| "Chat".to_string(), |thread| thread.title.to_string()),
                    TabKind::File(path) => full(path),
                    TabKind::Diff(path) => format!("This thread's changes · {}", full(path)),
                    TabKind::GitDiff(path, staged) => format!("{} changes · {}", if *staged { "Staged" } else { "Unstaged" }, full(path)),
                    TabKind::Commits(root) => format!("Commit graph · {}", full(root)),
                    TabKind::Terminal(cwd) => format!("Terminal · {}", full(cwd)),
                    TabKind::TerminalSession { id, cwd } => format!("Terminal {id} · {}", full(cwd)),
                    TabKind::ServerLog(name, root) => format!("{name} logs · {}", full(root)),
                    TabKind::DevServerLog(root) => format!("Dev server logs · {}", full(root)),
                    TabKind::LoginTerminal { cwd, label, .. } => {
                        format!("Sign in · {label}\n{}", full(cwd))
                    }
                    TabKind::Prototype(dir) => format!("Prototype · {}", full(dir)),
                };
                SharedString::from(if stale { format!("{what}\nOut of date — open it to see why") } else { what })
            };
            let glyph = match (&t.kind, self.current_thread()) {
                // The chat wears its agent's mark.
                (TabKind::Chat, Some(thread)) => self.agent_glyph(thread.agent),
                (kind, _) => tab_glyph(kind),
            };
            let icon_color = match (&t.kind, active) {
                (TabKind::Diff(_) | TabKind::GitDiff(..), _) => colors.amber,
                (_, true) => colors.blue,
                _ => colors.muted,
            };
            let shown = if detail.is_empty() { name.clone() } else { format!("{name}  {detail}") };
            let label_width = (text_width(window, &shown, 13.) + px(2.)).min(px(TAB_LABEL));
            let detail_label = (!detail.is_empty()).then(|| (SharedString::from(detail.clone()), Hsla::from(rgb(colors.quiet))));
            let tab = row()
                .id(("tab", t.id))
                .group(group.clone())
                .h(px(26.))
                .my(px(4.))
                .pl_3()
                .pr_1()
                .gap(px(6.))
                .flex_shrink_0()
                .rounded(px(colors.corner(7.)))
                .cursor_pointer()
                .map(|s| {
                    if active {
                        s.bg(rgb(colors.selected)).text_color(rgb(colors.text))
                    } else {
                        s.text_color(rgb(colors.muted))
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    }
                })
                .child(icon(glyph.clone()).size(px(13.)).text_color(rgb(icon_color)))
                    .child(
                        // A stale tab's name is struck through (its text style reaches the label's runs).
                        line_with_detail(name.clone(), detail_label, 18.)
                            .w(label_width)
                            .flex_shrink_0()
                            .when(stale, |s| s.line_through()),
                    )
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(if pinned {
                        // The chat (or a pinned tab) can't be closed: a pin sits where the close button would.
                        row()
                            .size(px(22.))
                            .justify_center()
                            .child(icon(Glyph::Pin).size(px(11.)).text_color(rgb(colors.quiet)))
                    } else {
                        row().when(!active, |s| s.opacity(0.).group_hover(group, |s| s.opacity(1.))).child(
                            compact_icon_button(
                                colors,
                                ("close", t.id),
                                IconName::Close,
                                "Close tab · ⌘ W",
                            )
                            .debug_selector(move || format!("tab-close-{}", t.id))
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    cx.stop_propagation();
                                    s.close(i, cx);
                                },
                            )),
                        )
                    })
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |s, _, _, cx| s.close(i, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener({
                        let id = t.id;
                        move |s, e: &MouseDownEvent, window, cx| s.tab_menu(id, e.position, window, cx)
                    }))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.active = i;
                        s.focus_terminal(cx);
                        cx.notify();
                    }));
            if pinned {
                fixed_tabs.push(tab.flex_shrink_0());
            } else {
                let ghost = TabGhost {
                    glyph,
                    icon_color,
                    name,
                    detail,
                    stale,
                    label_width,
                    full_width: px(TAB_CHROME) + label_width,
                };
                motion_tabs.push((t.id, ghost.clone()));
                live_tabs.insert(t.id, (tab, ghost.full_width));
            }
        }
        let animate = !crate::motion::reduced() && !cfg!(test);
        let (slots, moving) = self
            .tab_motion
            .borrow_mut()
            .sync(motion_tabs, animate, Instant::now());
        if moving {
            window.request_animation_frame();
        }
        for slot in slots {
            match slot {
                tab_motion::Slot::Live { key, open } => {
                    if let Some((tab, full_width)) = live_tabs.remove(&key) {
                        if open < 1. {
                            tabs = tabs.child(
                                div()
                                    .overflow_hidden()
                                    .flex_shrink_0()
                                    .w(full_width * open)
                                    .mr(px(-tab_motion::GAP * (1. - open)))
                                    .child(tab.w(full_width)),
                            );
                        } else {
                            tabs = tabs.child(tab);
                        }
                    }
                }
                tab_motion::Slot::Closing { key, ghost, open } => {
                    let detail_label = (!ghost.detail.is_empty())
                        .then(|| (SharedString::from(ghost.detail), Hsla::from(rgb(colors.quiet))));
                    let closing_tab = row()
                        .id(("tab-closing", key))
                        .h(px(26.))
                        .my(px(4.))
                        .pl_3()
                        .pr_1()
                        .gap(px(6.))
                        .w(ghost.full_width)
                        .flex_shrink_0()
                        .rounded(px(colors.corner(7.)))
                        .text_color(rgb(colors.muted))
                        .opacity(open)
                        .child(icon(ghost.glyph).size(px(13.)).text_color(rgb(ghost.icon_color)))
                        .child(
                            line_with_detail(ghost.name, detail_label, 18.)
                                .w(ghost.label_width)
                                .flex_shrink_0()
                                .when(ghost.stale, |s| s.line_through()),
                        );
                    tabs = tabs.child(
                        div()
                            .overflow_hidden()
                            .flex_shrink_0()
                            .w(ghost.full_width * open)
                            .mr(px(-tab_motion::GAP * (1. - open)))
                            .child(closing_tab),
                    );
                }
            }
        }
        row()
            .h(px(BAR))
            .flex_shrink_0()
            .debug_selector(move || format!("tabs-strip-{tab_count}"))
            .px_2()
            .gap_1()
            .when(colors.gradient.is_none() && !colors.glass(), |s| s.bg(rgb(colors.background)))
            .border_b_1()
            .border_color(rgb(colors.border))
            .children(fixed_tabs)
            .child(div().min_w_0().h(px(BAR)).child(tabs))
            .child(div().flex_1().h_full())
            .into_any_element()
    }

    /// Why a tab no longer shows anything current — its file is gone, or the
    /// change it shows has been undone or committed — if it doesn't.
    pub(super) fn stale(&self, kind: &TabKind) -> Option<&'static str> {
        match kind {
            TabKind::File(path) => (!path.exists()).then_some("This file has been deleted. Showing it as it was when opened."),
            TabKind::Diff(path) => {
                let roots = self.active_roots();
                let changed = self.current_thread().is_some_and(|t| {
                    let in_changes = t.changes().iter().any(|c| {
                        &c.path == path || roots.iter().any(|r| r.join(&c.path) == *path)
                    });
                    let in_turn_diffs = t.turn_diffs.iter().any(|d| {
                        d.files.iter().any(|f| {
                            &f.path == path || roots.iter().any(|r| r.join(&f.path) == *path)
                        })
                    });
                    in_changes || in_turn_diffs
                });
                (!changed).then_some("This thread hasn't changed this file.")
            }
            TabKind::GitDiff(path, staged) => {
                // Only once the file's repository has been read; until then it's unknown.
                let snapshot = self.git_snapshots.values().filter_map(|s| s.as_ref().ok()).find(|s| path.starts_with(&s.root))?;
                let current = snapshot
                    .entries
                    .iter()
                    .any(|e| snapshot.root.join(&e.path) == *path && if *staged { e.staged() } else { e.unstaged() });
                (!current).then_some(if *staged {
                    "Nothing is staged in this file anymore. This diff is out of date."
                } else {
                    "Nothing is unstaged in this file anymore. This diff is out of date."
                })
            }
            TabKind::Chat
            | TabKind::Terminal(_)
            | TabKind::TerminalSession { .. }
            | TabKind::ServerLog(..)
            | TabKind::DevServerLog(_)
            | TabKind::Commits(_)
            | TabKind::Prototype(_)
            | TabKind::LoginTerminal { .. } => None,
        }
    }

    pub(super) fn content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tab = &self.tabs[self.active];
        let kind = tab.kind.clone();
        let tab_id = tab.id;
        self.content_for(&kind, tab_id, window, cx)
    }

    pub(super) fn content_for(
        &mut self,
        kind: &TabKind,
        tab_id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match kind {
            TabKind::Chat => self.chat_view(window, cx),
            TabKind::File(path) => self.file_view(path.clone(), window, cx),
            // With no change to show, the page itself already says why.
            TabKind::Diff(path) => self.diff_view(path.clone(), window, cx),
            TabKind::GitDiff(path, staged) => self.git_diff_view(path, *staged, window, cx),
            TabKind::Commits(root) => return self.history_view(root, window, cx),
            TabKind::Terminal(cwd) => return self.terminal_view(cwd, cx),
            TabKind::TerminalSession { id, cwd } => return self.terminal_session_view(*id, cwd, cx),
            TabKind::ServerLog(name, root) => return self.server_log_view(name, root, cx),
            TabKind::DevServerLog(root) => return self.dev_server_log_view(root, cx),
            TabKind::LoginTerminal { id, .. } => return self.login_terminal_view(*id, cx),
            TabKind::Prototype(dir) => {
                return self.prototype_view(tab_id, dir, window, cx);
            }
        };
        let colors = palette(cx);
        let body = if self.thread_find_open
            && matches!(kind, TabKind::File(_) | TabKind::Diff(_) | TabKind::GitDiff(..))
            && kind == &self.tabs[self.active].kind
        {
            div()
                .relative()
                .size_full()
                .child(body)
                .child(self.thread_find_bar(colors, cx))
                .into_any_element()
        } else {
            body
        };
        if matches!(kind, TabKind::Diff(_)) {
            return body;
        }
        // A Git diff that failed to load already says why in its place.
        let explained = match kind {
            TabKind::GitDiff(path, staged) => matches!(self.git_diffs.get(&(path.clone(), *staged)), Some(Err(_))),
            _ => false,
        };
        let Some(reason) = self.stale(kind).filter(|_| !explained) else { return body };
        col()
            .size_full()
            .child(
                row()
                    .flex_shrink_0()
                    .px_3()
                    .py(px(6.))
                    .gap(px(6.))
                    .bg(rgb(colors.amber_tint))
                    .border_b_1()
                    .border_color(rgb(colors.row_border))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .child(icon(IconName::TriangleAlert).size(px(13.)).text_color(rgb(colors.amber)))
                    .child(div().text_color(rgb(colors.text)).child(reason)),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn terminal_session_view(&self, id: usize, cwd: &Path, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        match self.terminals.get(&TerminalKey::Session(id, cwd.to_path_buf())) {
            Some(Ok(terminal)) => terminal.clone().into_any_element(),
            Some(Err(error)) => {
                empty(colors, Glyph::Terminal, "Could not start terminal", error.clone()).into_any_element()
            }
            None => empty(colors, Glyph::Terminal, "Terminal", "Open a terminal to start a shell.").into_any_element(),
        }
    }

    pub(super) fn status(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let focus_area = self.active_focus_area(window, cx);
        let current_thread = self.current_thread();
        let work_mode = current_thread.map_or(crate::model::WorkMode::Build, |t| t.work_mode);
        let running = current_thread.is_some_and(|t| t.state.busy());
        let can_steer = current_thread.is_some_and(|t| t.can_steer_now());
        let composer_focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        let hints = if focus_area == FocusArea::PermissionPrompt {
            permission_shortcut_hints(composer_focused)
        } else {
            shortcut_hints(focus_area, work_mode, running, can_steer)
        };
        let working = self.projects.iter().flat_map(|p| &p.threads).filter(|t| t.state.busy()).count();
        let (diag_errors, diag_warnings) = self.active_roots().into_iter().fold((0usize, 0usize), |(e, w), root| {
            let (re, rw) = self.diagnostic_summary(Some(root.as_path()));
            (e + re, w + rw)
        });
        let limit = self.limit_item(cx);
        let usage = self
            .current_thread()
            .and_then(|thread| thread.usage)
            .filter(|(_, size)| *size > 0);
        let has_usage = usage.is_some();
        let has_limit = limit.is_some();
        row()
            .h(px(32.))
            .flex_shrink_0()
            .pl_2()
            .pr_3()
            .gap_1()
            .bg(colors.shell_bg())
            .border_t_1()
            .border_color(rgb(colors.border))
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.muted))
            .child(
                toggle(
                    colors,
                    "toggle-threads",
                    IconName::PanelLeft,
                    "Toggle threads · ⌘ B",
                    self.threads_open,
                )
                .debug_selector(|| "toggle-threads".into())
                .on_click(cx.listener(|s, _, _, cx| {
                    s.set_threads_open(!s.threads_open, true, cx);
                })),
            )
            .when_some(self.mission_button(cx), |s, button| s.child(button))
            .when_some(self.servers_button(cx), |s, button| s.child(button))
            .child(self.dev_servers_button(cx))
            .when_some(self.active_live_crash(), |s, crash| {
                let tooltip_summary = crash.summary.clone();
                let dismiss_root = crash.root.clone();
                s.child(
                    row()
                        .gap(px(2.))
                        .items_center()
                        .flex_shrink_0()
                        .child(
                            row()
                                .id("fix-live-crash")
                                .h(px(22.))
                                .px(px(8.))
                                .gap(px(4.))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .rounded(px(colors.corner(6.)))
                                .bg(rgb(colors.red_tint))
                                .border_1()
                                .border_color(rgb(colors.red))
                                .text_color(rgb(colors.red))
                                .text_size(px(crate::theme::scaled_ui(11.)))
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.88))
                                .child(icon(IconName::TriangleAlert).size(px(12.)).text_color(rgb(colors.red)))
                                .child("Fix Live Crash")
                                .tooltip(move |w, cx| Tooltip::new(tooltip_summary.clone()).build(w, cx))
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    s.fix_live_crash(crash.clone(), window, cx);
                                })),
                        )
                        .child(
                            div()
                                .id("dismiss-live-crash")
                                .h(px(22.))
                                .w(px(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(colors.corner(6.)))
                                .text_color(rgb(colors.red))
                                .text_size(px(crate::theme::scaled_ui(12.)))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.red_tint)))
                                .child("×")
                                .tooltip(|w, cx| Tooltip::new("Dismiss crash").build(w, cx))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.dev_servers.dismiss_crash(&dismiss_root);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when(diag_errors > 0 || diag_warnings > 0, |s| {
                s.child(
                    row()
                        .id("status-diagnostics")
                        .gap(px(4.))
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(colors.corner(5.)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .when(diag_errors > 0, |s| {
                            s.child(icon(IconName::TriangleAlert).size(px(12.)).text_color(rgb(colors.red)))
                                .child(div().text_color(rgb(colors.red)).child(diag_errors.to_string()))
                        })
                        .when(diag_warnings > 0, |s| {
                            s.child(icon(IconName::TriangleAlert).size(px(12.)).text_color(rgb(colors.amber)))
                                .child(div().text_color(rgb(colors.amber)).child(diag_warnings.to_string()))
                        })
                        .tooltip(|w, cx| Tooltip::new("Fix diagnostics in Chat").build(w, cx))
                        .on_click(cx.listener(|s, _, window, cx| {
                            s.active = 0;
                            s.composer.update(cx, |input, cx| {
                                input.set_value("Fix the current LSP diagnostics in this project.", window, cx);
                                input.focus(window, cx);
                            });
                            cx.notify();
                        })),
                )
            })
            .child(self.remote_button(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .px_2()
                    .child(
                        div()
                            .id("status-keybind-hints")
                            .debug_selector(|| "status-keybind-hints".into())
                            .w_full()
                            .truncate()
                            .whitespace_nowrap()
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .text_color(rgb(colors.quiet))
                            .child(hints),
                    ),
            )
            .when(working > 0, |s| {
                s.child(
                    row()
                        .gap(px(6.))
                        .child(spinner(colors))
                        .child(format!("{working} thread{} working", if working == 1 { "" } else { "s" })),
                )
                .when(has_limit || has_usage, |s| s.child(divider(colors)))
            })
            .when_some(limit, |s, item| {
                s.child(item).when(has_usage, |s| s.child(divider(colors)))
            })
            .when_some(usage, |s, (used, size)| {
                let ratio = (used as f32 / size as f32).clamp(0., 1.);
                let percent = (ratio * 100.).round() as u64;
                s.child(
                    row()
                        .id("status-context-usage")
                        .gap_1()
                        .rounded(px(colors.corner(5.)))
                        .px_1()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                        .child(super::context_meter::ring(ratio, colors))
                        .child(format!(
                            "{} / {} · {percent}%",
                            super::dashboard::fmt_tokens(used),
                            super::dashboard::fmt_tokens(size)
                        ))
                        .tooltip(|w, cx| Tooltip::new("Open context").build(w, cx))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.side = Side::Context;
                            s.set_side_open(true, true, cx);
                        })),
                )
            })
            .when_some(self.install_button(cx), |s, button| s.child(button))
            .into_any_element()
    }

    /// The current agent's shortest usage limit window (Claude's five-hour one)
    /// in the status bar, or whichever has run out.
    fn limit_item(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::agent::LimitStatus;
        let colors = palette(cx);
        let thread = self.current_thread()?;
        let is_antigravity = self.current_agent_is_antigravity();
        let now = chrono::Utc::now().timestamp();
        // A window that has reset no longer says anything.
        let limit = if is_antigravity {
            self.gemini_weekly_limit()
        } else {
            self.limits.get(&thread.agent).and_then(|limits| {
                limits
                    .values()
                    .filter(|limit| limit.resets_at.is_none_or(|at| at > now))
                    .min_by_key(|limit| (limit.status != LimitStatus::Rejected, limit.rank()))
                    .cloned()
            })
        };
        let (tint, text, tip, warning) = if is_antigravity && limit.is_none() {
            let loading = self.antigravity_snapshot().is_some_and(|snapshot| snapshot.refreshing);
            let label = if loading { "Week …" } else { "Week unavailable" };
            (colors.muted, label.to_owned(), "Antigravity usage".to_owned(), false)
        } else {
            let limit = limit?;
            let resets = limit
                .resets_at
                .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
                .map(|at| {
                    let at = at.with_timezone(&chrono::Local);
                    if at.date_naive() == chrono::Local::now().date_naive() {
                        at.format("%-I:%M %p").to_string()
                    } else {
                        at.format("%a %-I:%M %p").to_string()
                    }
                });
            let used = limit.used.map(|used| format!("{}%", used.round() as u32));
            let (tint, mut text) = match limit.status {
                LimitStatus::Rejected => {
                    (colors.red, format!("{} limit reached", limit.short_name()))
                }
                LimitStatus::Warning => (
                    colors.amber,
                    format!(
                        "{} {}",
                        limit.short_name(),
                        used.clone().unwrap_or_else(|| "near limit".into())
                    ),
                ),
                LimitStatus::Allowed => (
                    colors.muted,
                    format!(
                        "{} {}",
                        limit.short_name(),
                        used.clone().unwrap_or_else(|| "OK".into())
                    ),
                ),
            };
            if let Some(resets) = &resets {
                text.push_str(&format!(" · resets {resets}"));
            }
            let mut tip = limit.long_name();
            match (&used, limit.status) {
                (_, LimitStatus::Rejected) => tip.push_str(" reached"),
                (Some(used), _) => tip.push_str(&format!(" · {used} used")),
                (None, _) => {}
            }
            if let Some(resets) = &resets {
                tip.push_str(&format!(" · resets {resets}"));
            }
            (tint, text, tip, limit.status != LimitStatus::Allowed)
        };
        let tip: SharedString = tip.into();
        let open = self.usage_open();
        Some(
            self.anchor(
                "usage",
                row()
                    .id("rate-limit")
                    .debug_selector(|| "rate-limit".into())
                    .gap(px(4.))
                    .px(px(6.))
                    .mx(px(-6.))
                    .rounded(px(colors.corner(5.)))
                    .cursor_pointer()
                    .text_color(rgb(tint))
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .when(open, |s| s.bg(rgb(colors.hover)))
                    .when(warning, |s| {
                        s.child(
                            icon(IconName::TriangleAlert)
                                .size(px(12.))
                                .text_color(rgb(tint)),
                        )
                    })
                    .child(text)
                    .when(!open, |s| {
                        s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    })
                    .on_click(
                        cx.listener(|s, e: &ClickEvent, _, cx| {
                            s.toggle_usage(!e.is_keyboard(), cx)
                        }),
                    ),
            )
            .into_any_element(),
        )
    }
}
