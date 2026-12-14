//! Project dev servers: auto-detected or user-configured run commands and
//! ports for the primary project and its companions, live process logs, and
//! external port detection via `lsof`.
use super::ui::*;
use super::*;
use crate::dev_server::{DevServerEvent, ProjectRole, ProjectRunConfig, RootRuntimeStatus};
use crate::icons::Glyph;
use gpui_component::{Sizable, input::Input, tooltip::Tooltip};
use std::collections::{HashSet, VecDeque};

/// The anchor the dev servers popover opens at.
pub(super) const DEV_SERVERS: &str = "dev-servers";
const POPOVER_WIDTH: f32 = 400.;

fn folder(root: &Path) -> String {
    crate::model::folder_name(root)
}

fn resolve_crash_file(
    crash_root: &Path,
    active_roots: &[PathBuf],
    hint: &Path,
) -> Option<(PathBuf, PathBuf)> {
    let mut roots: Vec<PathBuf> = Vec::with_capacity(active_roots.len() + 1);
    roots.push(crash_root.to_path_buf());
    for r in active_roots {
        if !roots.contains(r) {
            roots.push(r.clone());
        }
    }

    if hint.is_absolute() {
        let Ok(canon_hint) = std::fs::canonicalize(hint) else {
            return None;
        };
        if !canon_hint.is_file() {
            return None;
        }
        for r in &roots {
            if let Ok(canon_root) = std::fs::canonicalize(r)
                && canon_hint.starts_with(&canon_root)
            {
                return Some((canon_root, canon_hint));
            }
        }
        return None;
    }

    for r in &roots {
        let candidate = r.join(hint);
        if let Ok(canon_root) = std::fs::canonicalize(r)
            && let Ok(canon_target) = std::fs::canonicalize(&candidate)
            && canon_target.starts_with(&canon_root)
            && canon_target.is_file()
        {
            return Some((canon_root, canon_target));
        }
    }
    None
}

fn role_colors(role: ProjectRole, colors: Palette) -> (u32, u32) {
    match role {
        ProjectRole::Frontend => (colors.blue, colors.blue_tint),
        ProjectRole::Backend => (colors.green, colors.green_tint),
        ProjectRole::Custom => (colors.amber, colors.amber_tint),
    }
}

fn status_summary(
    status: &RootRuntimeStatus,
    config: Option<&ProjectRunConfig>,
    colors: Palette,
) -> (u32, String) {
    match status {
        RootRuntimeStatus::RunningManaged { pid, port, .. } => {
            let port_part = port.map(|p| format!(" · :{p}")).unwrap_or_default();
            (colors.green, format!("Running{port_part} · PID {pid}"))
        }
        RootRuntimeStatus::RunningExternal {
            pid,
            process_name,
            port,
        } => (
            colors.blue,
            format!("External · :{port} · {process_name} (PID {pid})"),
        ),
        RootRuntimeStatus::Stopped => {
            let port_part = config
                .and_then(ProjectRunConfig::effective_port)
                .map(|p| format!(" · :{p}"))
                .unwrap_or_default();
            (colors.quiet, format!("Stopped{port_part}"))
        }
    }
}

fn small_pill_button(
    colors: Palette,
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    fg: u32,
    bg: u32,
) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(22.))
        .px(px(8.))
        .gap(px(4.))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(px(colors.corner(6.)))
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .text_size(px(crate::theme::scaled_ui(11.)))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|s| s.opacity(0.88))
        .child(text.into())
}

impl Workspace {
    /// Effective run configuration for `root`: user override in `settings.run_configs`
    /// first, otherwise cached auto-detection from `detect_run_config`.
    pub(super) fn effective_run_config(&self, root: &Path) -> Option<ProjectRunConfig> {
        if let Some(cfg) = self.settings.run_configs.get(root) {
            return Some(cfg.clone());
        }
        if let Some(cached) = self.dev_detect_cache.borrow().get(root).cloned() {
            return cached;
        }
        let detected = crate::dev_server::detect_run_config(root);
        self.dev_detect_cache
            .borrow_mut()
            .insert(root.to_path_buf(), detected.clone());
        detected
    }

    /// Persist a custom or edited run configuration for `root`.
    pub(super) fn save_run_config(
        &mut self,
        root: PathBuf,
        config: ProjectRunConfig,
        cx: &mut Context<Self>,
    ) {
        self.settings.run_configs.insert(root, config);
        let _ = self.settings.save();
        self.refresh_dev_ports(cx);
        cx.notify();
    }

    /// Remove any user override for `root` and re-run auto-detection.
    pub(super) fn reset_run_config(&mut self, root: &Path, cx: &mut Context<Self>) {
        self.settings.run_configs.remove(root);
        let _ = self.settings.save();
        self.dev_detect_cache.borrow_mut().remove(root);
        let _ = self.effective_run_config(root);
        self.dev_servers.last_error.remove(root);
        self.refresh_dev_ports(cx);
        cx.notify();
    }

    /// Cycle a root's role (`Frontend` -> `Backend` -> `Custom`) and persist it.
    pub(super) fn cycle_dev_role(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(mut cfg) = self.effective_run_config(root) else {
            return;
        };
        cfg.role = cfg.role.next();
        cfg.auto_detected = false;
        self.save_run_config(root.to_path_buf(), cfg, cx);
    }

    /// Probe listening TCP ports in the background for all active roots and managed processes.
    pub(super) fn refresh_dev_ports(&self, cx: &mut Context<Self>) {
        let mut ports = HashSet::new();
        for root in self.active_roots() {
            if let Some(port) = self
                .effective_run_config(&root)
                .and_then(|c| c.effective_port())
            {
                ports.insert(port);
            }
        }
        for proc in self.dev_servers.managed.values() {
            if let Some(port) = proc.port {
                ports.insert(port);
            }
        }
        let port_list: Vec<u16> = ports.into_iter().collect();
        if port_list.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { crate::dev_server::probe_listening_ports(&port_list) })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.dev_servers.external_ports = found;
                cx.notify();
            });
        })
        .detach();
    }

    /// Drain logs, check process exits, and probe ports while managed processes exist
    /// or the Dev Servers popover is open. Stops automatically when idle.
    fn ensure_dev_poll_loop(&mut self, cx: &mut Context<Self>) {
        if self.dev_poll_running {
            return;
        }
        self.dev_poll_running = true;
        cx.spawn(async move |this, cx| {
            let mut tick: u32 = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                tick = tick.wrapping_add(1);

                let step = this.update(cx, |s, cx| {
                    let mut changed = false;

                    // 1. Drain output/exit events from pipe readers.
                    let mut drained = Vec::new();
                    if let Some(rx) = s.dev_servers.rx.as_ref() {
                        while let Ok(ev) = rx.try_recv() {
                            drained.push(ev);
                        }
                    }
                    let mut updated_roots = HashSet::new();
                    for ev in drained {
                        changed = true;
                        match ev {
                            DevServerEvent::Output { root, line } => {
                                s.dev_servers.push_log(&root, &line);
                                updated_roots.insert(root);
                            }
                            DevServerEvent::Exited { root, pid, code } => {
                                let msg = match code {
                                    Some(c) => format!("Process (pid {pid}) exited with code {c}"),
                                    None => format!("Process (pid {pid}) exited"),
                                };
                                s.dev_servers.push_log(&root, &msg);
                                updated_roots.insert(root);
                            }
                        }
                    }

                    // Follow active log tab if scrolled to bottom.
                    for root in updated_roots {
                        let showing = matches!(
                            &s.tabs[s.active].kind,
                            TabKind::DevServerLog(r) if r == &root
                        );
                        if showing
                            && let Some(scroll) = s.dev_log_scroll.get(&root)
                            && let Some(lines) = s.dev_servers.logs.get(&root)
                        {
                            let len = lines.len();
                            let at_bottom = {
                                let state = scroll.0.borrow();
                                let handle = &state.base_handle;
                                -handle.offset().y >= handle.max_offset().height - px(48.)
                            };
                            if at_bottom {
                                scroll.scroll_to_item(
                                    len.saturating_sub(1),
                                    ScrollStrategy::Bottom,
                                );
                            }
                        }
                    }

                    // 2. Reap exited managed processes.
                    let mut exited = Vec::new();
                    for (root, proc) in &mut s.dev_servers.managed {
                        if let Some(code) = proc.try_wait() {
                            exited.push((root.clone(), proc.pid, code));
                        }
                    }
                    for (root, pid, code) in exited {
                        changed = true;
                        s.dev_servers.managed.remove(&root);
                        let msg = match code {
                            Some(c) => format!("Process (pid {pid}) exited with code {c}"),
                            None => format!("Process (pid {pid}) exited"),
                        };
                        s.dev_servers.push_log(&root, &msg);
                    }

                    // 3. Stop polling when nothing is managed and the popover is closed.
                    let keep_polling = s.dev_servers_open || !s.dev_servers.managed.is_empty();
                    if !keep_polling {
                        s.dev_poll_running = false;
                        if changed {
                            cx.notify();
                        }
                        return None;
                    }

                    if changed {
                        cx.notify();
                    }

                    // 4. Refresh external ports every 3 seconds.
                    if tick % 3 == 0 {
                        let mut ports = HashSet::new();
                        for root in s.active_roots() {
                            if let Some(port) = s
                                .effective_run_config(&root)
                                .and_then(|c| c.effective_port())
                            {
                                ports.insert(port);
                            }
                        }
                        for proc in s.dev_servers.managed.values() {
                            if let Some(port) = proc.port {
                                ports.insert(port);
                            }
                        }
                        Some(ports.into_iter().collect::<Vec<u16>>())
                    } else {
                        Some(Vec::new())
                    }
                });

                let Ok(Some(ports)) = step else {
                    break;
                };
                if !ports.is_empty() {
                    let found = cx
                        .background_executor()
                        .spawn(async move { crate::dev_server::probe_listening_ports(&ports) })
                        .await;
                    let updated = this.update(cx, |s, cx| {
                        if s.dev_servers.external_ports != found {
                            s.dev_servers.external_ports = found;
                            cx.notify();
                        }
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    pub(super) fn start_dev_root(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(cfg) = self.effective_run_config(root) else {
            self.dev_servers
                .last_error
                .insert(root.to_path_buf(), "No run command configured".to_string());
            cx.notify();
            return;
        };
        match self.dev_servers.status_for(root, Some(&cfg)) {
            RootRuntimeStatus::RunningManaged { .. } => return,
            RootRuntimeStatus::RunningExternal {
                pid,
                process_name,
                port,
            } => {
                self.dev_servers.last_error.insert(
                    root.to_path_buf(),
                    format!("Port {port} is already in use by {process_name} (PID {pid})"),
                );
                cx.notify();
                return;
            }
            RootRuntimeStatus::Stopped => {}
        }
        if let Err(err) = self.dev_servers.start(root, &cfg) {
            self.dev_servers.last_error.insert(root.to_path_buf(), err);
        } else {
            self.ensure_dev_poll_loop(cx);
            self.refresh_dev_ports(cx);
        }
        cx.notify();
    }

    fn clear_external_port_for_root(&mut self, root: &Path) {
        if let Some(port) = self.dev_servers.managed.get(root).and_then(|p| p.port) {
            self.dev_servers.external_ports.remove(&port);
        }
        if let Some(port) = self
            .effective_run_config(root)
            .and_then(|c| c.effective_port())
        {
            self.dev_servers.external_ports.remove(&port);
        }
    }

    pub(super) fn stop_dev_root(&mut self, root: &Path, cx: &mut Context<Self>) {
        self.clear_external_port_for_root(root);
        self.dev_servers.stop(root);
        self.dev_servers.last_error.remove(root);
        self.refresh_dev_ports(cx);
        cx.notify();
    }

    pub(super) fn restart_dev_root(&mut self, root: &Path, cx: &mut Context<Self>) {
        self.clear_external_port_for_root(root);
        self.dev_servers.stop(root);
        self.start_dev_root(root, cx);
    }

    pub(super) fn stop_external_dev_root(
        &mut self,
        root: &Path,
        pid: u32,
        cx: &mut Context<Self>,
    ) {
        self.clear_external_port_for_root(root);
        self.dev_servers.last_error.remove(root);
        let root_buf = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move { crate::dev_server::stop_external_pid(pid) })
                .await;
            let _ = this.update(cx, |s, cx| {
                if ok {
                    s.dev_servers.push_log(
                        &root_buf,
                        &format!("Sent SIGTERM to external process (pid {pid})"),
                    );
                } else {
                    s.dev_servers.last_error.insert(
                        root_buf.clone(),
                        format!("Could not stop external process (PID {pid})"),
                    );
                }
                cx.notify();
            });
            if ok {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let _ = this.update(cx, |s, cx| {
                    s.refresh_dev_ports(cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn start_all_dev_roots(&mut self, cx: &mut Context<Self>) {
        for root in self.active_roots() {
            if let Some(cfg) = self.effective_run_config(&root)
                && matches!(
                    self.dev_servers.status_for(&root, Some(&cfg)),
                    RootRuntimeStatus::Stopped
                )
            {
                self.start_dev_root(&root, cx);
            }
        }
    }

    pub(super) fn stop_all_dev_roots(&mut self, cx: &mut Context<Self>) {
        for root in self.active_roots() {
            self.clear_external_port_for_root(&root);
            self.dev_servers.stop(&root);
            self.dev_servers.last_error.remove(&root);
        }
        self.refresh_dev_ports(cx);
        cx.notify();
    }

    pub(super) fn open_dev_server_log(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let scroll = self.dev_log_scroll.entry(root.clone()).or_default().clone();
        let len = self.dev_servers.logs.get(&root).map_or(0, VecDeque::len);
        self.open(TabKind::DevServerLog(root), cx);
        scroll.scroll_to_item(len.saturating_sub(1), ScrollStrategy::Bottom);
    }

    pub(super) fn dev_server_log_view(
        &self,
        root: &Path,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let cfg = self.effective_run_config(root);
        let status = self.dev_servers.status_for(root, cfg.as_ref());
        let (dot_color, status_text) = status_summary(&status, cfg.as_ref(), colors);
        let lines: Rc<Vec<SharedString>> = Rc::new(
            self.dev_servers
                .logs
                .get(root)
                .map(|l| l.iter().cloned().map(SharedString::from).collect())
                .unwrap_or_default(),
        );
        let scroll = self
            .dev_log_scroll
            .get(root)
            .cloned()
            .unwrap_or_default();

        let is_managed = matches!(status, RootRuntimeStatus::RunningManaged { .. });
        let root_start = root.to_path_buf();
        let root_stop = root.to_path_buf();
        let root_restart = root.to_path_buf();

        let controls = row()
            .gap(px(4.))
            .when(!is_managed && cfg.is_some(), |s| {
                s.child(
                    small_pill_button(
                        colors,
                        "dev-log-start",
                        "Start",
                        colors.green,
                        colors.green_tint,
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.start_dev_root(&root_start, cx);
                    })),
                )
            })
            .when(is_managed, |s| {
                s.child(
                    small_pill_button(
                        colors,
                        "dev-log-restart",
                        "Restart",
                        colors.blue,
                        colors.blue_tint,
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.restart_dev_root(&root_restart, cx);
                    })),
                )
                .child(
                    small_pill_button(
                        colors,
                        "dev-log-stop",
                        "Stop",
                        colors.red,
                        colors.red_tint,
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.stop_dev_root(&root_stop, cx);
                    })),
                )
            });

        let header = super::panes::pane_header(
            colors,
            Glyph::Terminal,
            &format!("{} — dev server", folder(root)),
            row()
                .gap_3()
                .font_family(crate::theme::ui_font())
                .child(
                    row()
                        .gap(px(6.))
                        .child(div().size(px(7.)).rounded_full().bg(rgb(dot_color)))
                        .child(label(colors, status_text)),
                )
                .child(label(colors, format!("{} lines", lines.len())))
                .child(controls),
        );

        let count = lines.len();
        let body = if count == 0 {
            div()
                .p_4()
                .text_color(rgb(colors.muted))
                .child("Nothing logged yet. Start the dev server to stream stdout/stderr.")
                .into_any_element()
        } else {
            uniform_list("dev-server-log", count, move |range, _, _| {
                range
                    .map(|i| {
                        let line = lines[i].clone();
                        div()
                            .debug_selector(move || format!("dev-log-line:{i}"))
                            .h(px(20.))
                            .px_3()
                            .flex()
                            .items_center()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_color(rgb(colors.code))
                            .child(line)
                    })
                    .collect()
            })
            .track_scroll(scroll.clone())
            .size_full()
            .py_2()
            .font_family(mono())
            .text_size(px(crate::theme::mono_size()))
            .into_any_element()
        };

        col()
            .size_full()
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(body)
                    .slim_vertical_scrollbar(&scroll),
            )
            .into_any_element()
    }

    pub(super) fn open_dev_servers(&mut self, cx: &mut Context<Self>) {
        self.dev_servers_open = true;
        self.refresh_dev_ports(cx);
        self.ensure_dev_poll_loop(cx);
        cx.notify();
    }

    pub(super) fn close_dev_servers(&mut self, cx: &mut Context<Self>) {
        if self.dev_servers_open {
            self.dev_servers_open = false;
            self.dev_config_editing = None;
            cx.notify();
        }
    }

    pub(super) fn toggle_dev_servers(&mut self, cx: &mut Context<Self>) {
        if let Some((who, at)) = self.dismissed
            && who == DEV_SERVERS
            && at.elapsed() < Duration::from_millis(200)
        {
            self.dismissed = None;
            return;
        }
        if self.dev_servers_open {
            self.close_dev_servers(cx);
        } else {
            self.open_dev_servers(cx);
        }
    }

    fn begin_edit_dev_config(
        &mut self,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dev_config_editing.as_ref() == Some(&root) {
            self.dev_config_editing = None;
            cx.notify();
            return;
        }
        let cfg = self.effective_run_config(&root);
        let cmd_val = cfg
            .as_ref()
            .map(|c| c.command.clone())
            .unwrap_or_default();
        let port_val = cfg
            .as_ref()
            .and_then(|c| c.port)
            .map(|p| p.to_string())
            .unwrap_or_default();
        let port_placeholder = cfg
            .as_ref()
            .and_then(|c| c.default_port)
            .map(|p| p.to_string())
            .unwrap_or_else(|| "none".to_string());

        self.dev_cmd_input.update(cx, |input, cx| {
            input.set_value(cmd_val, window, cx);
        });
        self.dev_port_input.update(cx, |input, cx| {
            *input = InputState::new(window, cx)
                .placeholder(port_placeholder)
                .validate(|v, _| v.chars().all(|c| c.is_ascii_digit()));
            input.set_value(port_val, window, cx);
        });
        self.dev_config_editing = Some(root);
        cx.notify();
    }

    fn save_edited_dev_config(
        &mut self,
        root: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cmd = self.dev_cmd_input.read(cx).value().trim().to_string();
        let port_str = self.dev_port_input.read(cx).value().trim().to_string();
        let port = if port_str.is_empty() {
            None
        } else {
            match port_str.parse::<u16>() {
                Ok(p) if p > 0 => Some(p),
                _ => {
                    self.dev_servers.last_error.insert(
                        root.to_path_buf(),
                        "Port must be between 1 and 65535".to_string(),
                    );
                    cx.notify();
                    return;
                }
            }
        };

        let existing = self.effective_run_config(root);
        let cfg = ProjectRunConfig {
            role: existing.as_ref().map_or(ProjectRole::Custom, |c| c.role),
            command: cmd,
            port,
            default_port: existing.as_ref().and_then(|c| c.default_port),
            env: existing.map(|c| c.env).unwrap_or_default(),
            auto_detected: false,
            from_repo_config: false,
        };
        self.dev_servers.last_error.remove(root);
        self.dev_config_editing = None;
        self.dev_cmd_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.dev_port_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.save_run_config(root.to_path_buf(), cfg, cx);
    }

    /// Most recent live dev-server crash across the current project's active roots.
    pub(super) fn active_live_crash(&self) -> Option<crate::dev_server::LiveCrash> {
        self.active_roots()
            .into_iter()
            .filter_map(|root| self.dev_servers.live_crashes.get(&root))
            .max_by_key(|crash| crash.at_unix_ms)
            .cloned()
    }

    /// Dismiss the crash badge, switch to Chat, and populate the composer with a
    /// compact (<1,000-token) fix prompt including trace and file/line context.
    pub(super) fn fix_live_crash(
        &mut self,
        crash: crate::dev_server::LiveCrash,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dev_servers.dismiss_crash(&crash.root);

        let mut prompt = format!(
            "Fix this live dev-server crash in `{}`:\n\nSummary: {}\n",
            folder(&crash.root),
            crash.summary.trim()
        );

        let trace = crash.trace_excerpt.trim();
        if !trace.is_empty() {
            let capped_trace: String = trace.chars().take(1200).collect();
            prompt.push_str("\nTrace:\n```\n");
            prompt.push_str(&capped_trace);
            if !capped_trace.ends_with('\n') {
                prompt.push('\n');
            }
            prompt.push_str("```\n");
        }

        if let Some(hint) = &crash.file_hint {
            let roots = self.active_roots();
            let resolved = resolve_crash_file(&crash.root, &roots, hint);
            if let Some((matched_root, full_path)) = resolved
                && std::fs::metadata(&full_path).is_ok_and(|m| m.len() <= 256 * 1024)
                && let Ok(content) = std::fs::read_to_string(&full_path)
            {
                let rel = full_path
                    .strip_prefix(&matched_root)
                    .unwrap_or(&full_path)
                    .to_string_lossy()
                    .to_string();
                let snippet = if let Some(line_no) = crash.line_hint {
                    let all_lines: Vec<&str> = content.lines().collect();
                    if line_no >= 1 && line_no <= all_lines.len() {
                        let start = line_no.saturating_sub(25).max(1);
                        let end = (start + 59).min(all_lines.len());
                        let mut block = String::new();
                        for idx in start..=end {
                            block.push_str(&format!("L{idx}: {}\n", all_lines[idx - 1]));
                        }
                        block
                    } else {
                        let outline = crate::codebase_index::extract_numbered_outline(&rel, &content);
                        outline.lines().take(60).collect::<Vec<_>>().join("\n")
                    }
                } else {
                    let outline = crate::codebase_index::extract_numbered_outline(&rel, &content);
                    outline.lines().take(60).collect::<Vec<_>>().join("\n")
                };

                let capped_snippet: String = snippet.chars().take(1600).collect();
                if !capped_snippet.trim().is_empty() {
                    prompt.push_str(&format!("\nContext (`{rel}`):\n```\n{capped_snippet}"));
                    if !capped_snippet.ends_with('\n') {
                        prompt.push('\n');
                    }
                    prompt.push_str("```\n");
                }
            }
        }

        self.active = 0;
        self.composer.update(cx, |input, cx| {
            let existing = input.value().to_string();
            if existing.trim().is_empty() {
                input.set_value(prompt, window, cx);
            } else {
                let sep = if existing.ends_with("\n\n") {
                    ""
                } else if existing.ends_with('\n') {
                    "\n"
                } else {
                    "\n\n"
                };
                input.set_value(format!("{existing}{sep}{prompt}"), window, cx);
            }
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Status bar button for project dev servers.
    pub(super) fn dev_servers_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let roots = self.active_roots();
        let mut managed_count = 0usize;
        let mut external_count = 0usize;
        for root in &roots {
            let cfg = self.effective_run_config(root);
            match self.dev_servers.status_for(root, cfg.as_ref()) {
                RootRuntimeStatus::RunningManaged { .. } => managed_count += 1,
                RootRuntimeStatus::RunningExternal { .. } => external_count += 1,
                RootRuntimeStatus::Stopped => {}
            }
        }
        let active_count = managed_count + external_count;
        let dot_color = if managed_count > 0 {
            Some(colors.green)
        } else if external_count > 0 {
            Some(colors.blue)
        } else {
            None
        };

        let trigger = row()
            .id("dev-servers-button")
            .debug_selector(|| "dev-servers-button".into())
            .h(px(CHROME_BUTTON))
            .px(px(6.))
            .gap(px(5.))
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .cursor_pointer()
            .when(self.dev_servers_open, |s| s.bg(rgb(colors.blue_tint)))
            .hover(|s| s.bg(rgb(colors.hover)))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|s, _, _, cx| s.toggle_dev_servers(cx)))
            .child(
                icon(Glyph::Play)
                    .size(px(14.))
                    .text_color(rgb(if let Some(c) = dot_color {
                        c
                    } else if self.dev_servers_open {
                        colors.blue
                    } else {
                        colors.muted
                    })),
            )
            .when(active_count > 0, |s| {
                s.child(
                    div()
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_ui(11.)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(dot_color.unwrap_or(colors.muted)))
                        .child(active_count.to_string()),
                )
            })
            .tooltip(|w, cx| Tooltip::new("Project dev servers").build(w, cx));

        self.anchor(DEV_SERVERS, trigger).into_any_element()
    }

    /// Custom frosted popover for managing dev servers of the active project and companions.
    pub(super) fn dev_servers_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let roots = self.active_roots();
        let small = px(crate::theme::scaled_ui(11.));

        let mut any_stopped_with_cfg = false;
        let mut any_managed = false;
        for root in &roots {
            let cfg = self.effective_run_config(root);
            match self.dev_servers.status_for(root, cfg.as_ref()) {
                RootRuntimeStatus::RunningManaged { .. } => any_managed = true,
                RootRuntimeStatus::Stopped if cfg.is_some() => any_stopped_with_cfg = true,
                _ => {}
            }
        }

        let mut list = col().gap(px(6.));
        if roots.is_empty() {
            list = list.child(
                div()
                    .px(px(8.))
                    .py(px(10.))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.muted))
                    .child("Open a project folder to run dev servers."),
            );
        } else {
            for (i, root) in roots.iter().enumerate() {
                let cfg = self.effective_run_config(root);
                let status = self.dev_servers.status_for(root, cfg.as_ref());
                let (dot_color, status_text) = status_summary(&status, cfg.as_ref(), colors);
                let is_editing = self.dev_config_editing.as_ref() == Some(root);
                let err = self.dev_servers.last_error.get(root).cloned();
                let is_primary = i == 0;

                let root_role = root.clone();
                let root_start = root.clone();
                let root_stop = root.clone();
                let root_restart = root.clone();
                let root_logs = root.clone();
                let root_edit = root.clone();
                let root_save = root.clone();
                let root_reset = root.clone();
                let root_ext = root.clone();

                let mut card = col()
                    .p(px(8.))
                    .gap(px(6.))
                    .rounded(px(colors.corner(8.)))
                    .bg(rgb(super::side::blend(colors.background, colors.panel, 0.45)))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        row()
                            .gap(px(6.))
                            .justify_between()
                            .child(
                                row()
                                    .gap(px(6.))
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_size(px(crate::theme::scaled_ui(12.5)))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(if is_primary {
                                                format!("{} (Primary)", folder(root))
                                            } else {
                                                folder(root)
                                            }),
                                    )
                                    .when_some(cfg.as_ref(), |s, c| {
                                        let (fg, bg) = role_colors(c.role, colors);
                                        s.child(
                                            small_pill_button(
                                                colors,
                                                ("dev-role", i),
                                                c.role.label(),
                                                fg,
                                                bg,
                                            )
                                            .tooltip(|w, cx| {
                                                Tooltip::new("Click to cycle role").build(w, cx)
                                            })
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                s.cycle_dev_role(&root_role, cx);
                                            })),
                                        )
                                    })
                                    .when(
                                        cfg.as_ref().is_some_and(|c| c.from_repo_config),
                                        |s| {
                                            s.child(
                                                div()
                                                    .h(px(20.))
                                                    .px(px(6.))
                                                    .flex()
                                                    .items_center()
                                                    .flex_shrink_0()
                                                    .rounded(px(colors.corner(5.)))
                                                    .bg(rgb(colors.hover))
                                                    .text_color(rgb(colors.quiet))
                                                    .text_size(px(crate::theme::scaled_ui(10.5)))
                                                    .child("repo .chat/run.json"),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                row()
                                    .gap(px(2.))
                                    .when(
                                        matches!(status, RootRuntimeStatus::Stopped)
                                            && cfg.is_some(),
                                        |s| {
                                            s.child(
                                                compact_icon_button(
                                                    colors,
                                                    ("dev-start", i),
                                                    Glyph::Play,
                                                    "Start dev server",
                                                )
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    s.start_dev_root(&root_start, cx);
                                                })),
                                            )
                                        },
                                    )
                                    .when(
                                        matches!(status, RootRuntimeStatus::RunningManaged { .. }),
                                        |s| {
                                            s.child(
                                                compact_icon_button(
                                                    colors,
                                                    ("dev-restart", i),
                                                    Glyph::RotateCcw,
                                                    "Restart dev server",
                                                )
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    s.restart_dev_root(&root_restart, cx);
                                                })),
                                            )
                                            .child(
                                                compact_icon_button(
                                                    colors,
                                                    ("dev-stop", i),
                                                    Glyph::Stop,
                                                    "Stop dev server",
                                                )
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    s.stop_dev_root(&root_stop, cx);
                                                })),
                                            )
                                        },
                                    )
                                    .when_some(
                                        match status {
                                            RootRuntimeStatus::RunningExternal { pid, .. } => {
                                                Some(pid)
                                            }
                                            _ => None,
                                        },
                                        |s, pid| {
                                            s.child(
                                                small_pill_button(
                                                    colors,
                                                    ("dev-kill-ext", i),
                                                    "Kill external",
                                                    colors.red,
                                                    colors.red_tint,
                                                )
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    s.stop_external_dev_root(&root_ext, pid, cx);
                                                })),
                                            )
                                        },
                                    )
                                    .child(
                                        compact_icon_button(
                                            colors,
                                            ("dev-logs", i),
                                            Glyph::Terminal,
                                            "View dev server logs",
                                        )
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.open_dev_server_log(root_logs.clone(), cx);
                                        })),
                                    )
                                    .child(
                                        compact_icon_button(
                                            colors,
                                            ("dev-cfg", i),
                                            Glyph::FileSliders,
                                            if cfg.is_some() {
                                                "Configure command & port"
                                            } else {
                                                "Add custom run config"
                                            },
                                        )
                                        .on_click(cx.listener(move |s, _, window, cx| {
                                            s.begin_edit_dev_config(root_edit.clone(), window, cx);
                                        })),
                                    ),
                            ),
                    )
                    .child(
                        row()
                            .gap(px(6.))
                            .child(div().size(px(7.)).rounded_full().bg(rgb(dot_color)))
                            .child(
                                div()
                                    .text_size(small)
                                    .text_color(rgb(colors.muted))
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(status_text),
                            ),
                    );

                if let Some(c) = cfg.as_ref() {
                    card = card.child(
                        div()
                            .font_family(mono())
                            .text_size(px(crate::theme::scaled_ui(10.5)))
                            .text_color(rgb(colors.quiet))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(c.command.clone()),
                    );
                } else {
                    card = card.child(
                        row().justify_between().child(
                            div()
                                .text_size(small)
                                .text_color(rgb(colors.quiet))
                                .child("No run config detected"),
                        ),
                    );
                }

                if let Some(error) = err {
                    card = card.child(
                        div()
                            .px(px(6.))
                            .py(px(4.))
                            .rounded(px(colors.corner(5.)))
                            .bg(rgb(colors.red_tint))
                            .text_size(small)
                            .text_color(rgb(colors.red))
                            .child(error),
                    );
                }

                if is_editing {
                    let has_override = self.settings.run_configs.contains_key(root);
                    card = card.child(
                        col()
                            .pt(px(6.))
                            .mt(px(2.))
                            .gap(px(6.))
                            .border_t_1()
                            .border_color(rgb(colors.row_border))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .child(
                                        col()
                                            .w(px(86.))
                                            .gap(px(3.))
                                            .child(label(colors, "Port").text_size(small))
                                            .child(Input::new(&self.dev_port_input).small()),
                                    )
                                    .child(
                                        col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(3.))
                                            .child(label(colors, "Command").text_size(small))
                                            .child(Input::new(&self.dev_cmd_input).small()),
                                    ),
                            )
                            .child(
                                row()
                                    .justify_end()
                                    .gap(px(6.))
                                    .when(has_override, |s| {
                                        s.child(
                                            small_pill_button(
                                                colors,
                                                ("dev-reset", i),
                                                "Reset default",
                                                colors.muted,
                                                colors.hover,
                                            )
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                s.reset_run_config(&root_reset, cx);
                                            })),
                                        )
                                    })
                                    .child(
                                        small_pill_button(
                                            colors,
                                            ("dev-save", i),
                                            "Save",
                                            colors.blue,
                                            colors.blue_tint,
                                        )
                                        .on_click(cx.listener(move |s, _, window, cx| {
                                            s.save_edited_dev_config(&root_save, window, cx);
                                        })),
                                    ),
                            ),
                    );
                }

                list = list.child(card);
            }
        }

        col()
            .id("dev-servers-popover")
            .debug_selector(|| "dev-servers-popover".into())
            .occlude()
            .w(px(POPOVER_WIDTH))
            .max_h(px(520.))
            .p(px(8.))
            .gap(px(8.))
            .map(|s| colors.frosted(s, colors.popover_bg(), px(colors.corner(12.))))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(colors.corner(12.)))
            .shadow_lg()
            .text_size(px(crate::theme::scaled_ui(13.)))
            .text_color(rgb(colors.text))
            .on_mouse_down_out(cx.listener(|s, _, _, cx| {
                if s.dev_servers_open {
                    s.dismissed = Some((DEV_SERVERS, Instant::now()));
                    s.close_dev_servers(cx);
                }
            }))
            .child(
                row()
                    .justify_between()
                    .px(px(4.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Dev Servers"),
                    )
                    .child(
                        row()
                            .gap(px(6.))
                            .when(any_stopped_with_cfg, |s| {
                                s.child(
                                    small_pill_button(
                                        colors,
                                        "dev-start-all",
                                        "Start All",
                                        colors.green,
                                        colors.green_tint,
                                    )
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.start_all_dev_roots(cx);
                                    })),
                                )
                            })
                            .when(any_managed, |s| {
                                s.child(
                                    small_pill_button(
                                        colors,
                                        "dev-stop-all",
                                        "Stop All",
                                        colors.red,
                                        colors.red_tint,
                                    )
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.stop_all_dev_roots(cx);
                                    })),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .id("dev-servers-scroll")
                    .overflow_y_scroll()
                    .max_h(px(440.))
                    .child(list),
            )
            .into_any_element()
    }

    /// Compact Dev Servers bar rendered in the Companions side panel.
    pub(super) fn companions_dev_servers_bar(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let roots = self.active_roots();
        let card_bg = super::side::blend(colors.background, colors.panel, 0.45);
        let small = px(crate::theme::scaled_ui(11.));

        let mut any_stopped_with_cfg = false;
        let mut any_managed = false;
        let mut rows = col().gap(px(4.));

        for (i, root) in roots.iter().enumerate() {
            let cfg = self.effective_run_config(root);
            let status = self.dev_servers.status_for(root, cfg.as_ref());
            match status {
                RootRuntimeStatus::RunningManaged { .. } => any_managed = true,
                RootRuntimeStatus::Stopped if cfg.is_some() => any_stopped_with_cfg = true,
                _ => {}
            }
            let (dot_color, status_text) = status_summary(&status, cfg.as_ref(), colors);
            let root_start = root.clone();
            let root_stop = root.clone();
            let root_logs = root.clone();

            rows = rows.child(
                row()
                    .h(px(26.))
                    .px(px(6.))
                    .gap(px(6.))
                    .rounded(px(colors.corner(6.)))
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .child(div().size(px(6.)).rounded_full().bg(rgb(dot_color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(folder(root)),
                    )
                    .child(
                        div()
                            .text_size(small)
                            .text_color(rgb(colors.muted))
                            .child(status_text),
                    )
                    .when(
                        matches!(status, RootRuntimeStatus::Stopped) && cfg.is_some(),
                        |s| {
                            s.child(
                                compact_icon_button(
                                    colors,
                                    ("comp-dev-start", i),
                                    Glyph::Play,
                                    "Start dev server",
                                )
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.start_dev_root(&root_start, cx);
                                })),
                            )
                        },
                    )
                    .when(
                        matches!(status, RootRuntimeStatus::RunningManaged { .. }),
                        |s| {
                            s.child(
                                compact_icon_button(
                                    colors,
                                    ("comp-dev-stop", i),
                                    Glyph::Stop,
                                    "Stop dev server",
                                )
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.stop_dev_root(&root_stop, cx);
                                })),
                            )
                        },
                    )
                    .child(
                        compact_icon_button(
                            colors,
                            ("comp-dev-logs", i),
                            Glyph::Terminal,
                            "View logs",
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.open_dev_server_log(root_logs.clone(), cx);
                        })),
                    ),
            );
        }

        col()
            .mx_3()
            .mt(px(8.))
            .p(px(8.))
            .gap(px(6.))
            .rounded(px(colors.corner(9.)))
            .bg(rgb(card_bg))
            .border_1()
            .border_color(rgb(colors.row_border))
            .child(
                row()
                    .justify_between()
                    .px(px(4.))
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.muted))
                            .child("Dev Servers"),
                    )
                    .child(
                        row()
                            .gap(px(4.))
                            .when(any_stopped_with_cfg, |s| {
                                s.child(
                                    small_pill_button(
                                        colors,
                                        "comp-dev-start-all",
                                        "Start All",
                                        colors.green,
                                        colors.green_tint,
                                    )
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.start_all_dev_roots(cx);
                                    })),
                                )
                            })
                            .when(any_managed, |s| {
                                s.child(
                                    small_pill_button(
                                        colors,
                                        "comp-dev-stop-all",
                                        "Stop All",
                                        colors.red,
                                        colors.red_tint,
                                    )
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.stop_all_dev_roots(cx);
                                    })),
                                )
                            }),
                    ),
            )
            .child(rows)
    }
}
