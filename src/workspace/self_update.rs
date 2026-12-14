//! Explicit local builds for a trusted Chat checkout.
use super::*;
use gpui_component::IconName;
use std::{
    collections::VecDeque,
    io::{BufReader, Read},
    process::{Command, Output, Stdio},
};

const REPOS: &[&str] = &["blackmann/chat", "Elvis020/chat"];

/// What the status-bar update control can safely offer next.
#[derive(Default)]
pub(super) enum UpdateStatus {
    #[default]
    Idle,
    Building(BuildProgress),
    Installed,
    Deferred,
    Failed,
}

const STAGES: [(&str, &str); 6] = [
    ("Check", "Checking the checkout and installed app"),
    ("Compile", "Building Chat"),
    ("Bundle", "Packaging the application"),
    ("Sign", "Signing and checking the bundle"),
    ("Install", "Copying Chat to the install folder"),
    ("Verify", "Verifying the installed signature"),
];

pub(super) struct BuildProgress {
    started: Instant,
    stage: usize,
    detail: String,
    targets: Option<(u32, u32)>,
}

impl BuildProgress {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            stage: 0,
            detail: STAGES[0].1.into(),
            targets: None,
        }
    }

    fn apply(&mut self, update: BuildUpdate) {
        match update {
            BuildUpdate::Stage(stage) => {
                self.stage = stage;
                self.detail = STAGES[stage].1.into();
                self.targets = None;
            }
            BuildUpdate::Compile(detail, targets) => {
                self.stage = 1;
                self.detail = detail;
                self.targets = targets.or(self.targets);
            }
        }
    }

    fn fraction(&self) -> f32 {
        match self.stage {
            0 => 0.03,
            1 => {
                let compile = self
                    .targets
                    .map_or(0.02, |(done, total)| done as f32 / total as f32);
                0.05 + 0.85 * compile
            }
            2 => 0.92,
            3 => 0.95,
            4 => 0.98,
            _ => 1.0,
        }
    }
}

enum BuildUpdate {
    Stage(usize),
    Compile(String, Option<(u32, u32)>),
}

fn parse_update(line: &str) -> Option<BuildUpdate> {
    let line = line.trim();
    if let Some(label) = line.strip_prefix("CHAT_BUILD_STAGE ") {
        return STAGES
            .iter()
            .position(|(name, _)| *name == label)
            .map(BuildUpdate::Stage);
    }
    if let Some(crate_name) = line
        .strip_prefix("Compiling ")
        .and_then(|rest| rest.split_whitespace().next())
    {
        return Some(BuildUpdate::Compile(
            format!("Compiling {crate_name}"),
            None,
        ));
    }
    if line.starts_with("Blocking") && line.contains("file lock") {
        return Some(BuildUpdate::Compile(
            "Waiting for Cargo’s build lock".into(),
            None,
        ));
    }

    let (_, rest) = line.strip_prefix("Building [")?.split_once(']')?;
    let mut fields = rest.trim().splitn(2, ':');
    let (done, total) = fields.next()?.trim().split_once('/')?;
    let (done, total) = (done.parse::<u32>().ok()?, total.parse::<u32>().ok()?);
    if total == 0 || done > total {
        return None;
    }

    let target = fields.next().unwrap_or_default().trim();
    let detail = if target == "chat(bin)" || (total > 1 && done + 1 >= total) {
        format!("Linking Chat ({done}/{total})…")
    } else if !target.is_empty() {
        format!("Compiling {target} ({done}/{total})")
    } else {
        format!("Compiling ({done}/{total})")
    };
    Some(BuildUpdate::Compile(detail, Some((done, total))))
}

trait CommandRunner {
    fn output(&self, program: &Path, args: &[&str], cwd: Option<&Path>) -> std::io::Result<Output>;
}

struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn output(&self, program: &Path, args: &[&str], cwd: Option<&Path>) -> std::io::Result<Output> {
        let mut command = Command::new(program);
        command.args(args).stdin(Stdio::null());
        if let Some(path) = crate::agent::shell_path() {
            command.env("PATH", path);
        }
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        command.output()
    }
}

fn recognized_origin(origin: &str) -> bool {
    let origin = origin.trim().trim_end_matches('/').trim_end_matches(".git");
    REPOS.iter().any(|repo| {
        [
            format!("https://github.com/{repo}"),
            format!("git@github.com:{repo}"),
            format!("ssh://git@github.com/{repo}"),
        ]
        .iter()
        .any(|allowed| origin == allowed)
    })
}

fn is_own_repo_with(folder: &Path, runner: &impl CommandRunner) -> bool {
    if !folder.join(".git").exists() || !folder.join("scripts/install-app.sh").is_file() {
        return false;
    }

    let folder_text = folder.to_string_lossy();
    let output = runner.output(
        Path::new("git"),
        &["-C", &folder_text, "remote", "get-url", "origin"],
        None,
    );
    output.is_ok_and(|out| {
        out.status.success() && recognized_origin(&String::from_utf8_lossy(&out.stdout))
    })
}

fn is_own_repo(folder: &Path) -> bool {
    is_own_repo_with(folder, &SystemRunner)
}

fn discover_own_repo_with(
    build_checkout: &Path,
    folders: impl IntoIterator<Item = PathBuf>,
    runner: &impl CommandRunner,
) -> Option<PathBuf> {
    std::iter::once(build_checkout.to_path_buf())
        .chain(folders)
        .find(|folder| is_own_repo_with(folder, runner))
}

fn installed_app() -> PathBuf {
    std::env::var_os("CHAT_INSTALL_DIR")
        .map_or_else(|| PathBuf::from("/Applications"), PathBuf::from)
        .join("Chat.app")
}

fn build_and_install(repo: &Path, mut progress: impl FnMut(BuildUpdate)) -> Result<(), String> {
    // Merge both streams before reading so diagnostics stay ordered and neither pipe can block.
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", r#"exec "$1" 2>&1"#, "chat-installer"])
        .arg(repo.join("scripts/install-app.sh"))
        .current_dir(repo)
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_TERM_PROGRESS_WHEN", "always")
        .env("CARGO_TERM_PROGRESS_WIDTH", "90")
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    if let Some(path) = crate::agent::shell_path() {
        command.env("PATH", path);
    }

    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let output = child.stdout.take().expect("piped installer output");
    let mut tail = VecDeque::with_capacity(6);
    let mut line = Vec::new();
    let mut emit = |bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        if let Some(update) = parse_update(&text) {
            progress(update);
        } else if !text.trim().is_empty() {
            if tail.len() == 6 {
                tail.pop_front();
            }
            tail.push_back(text.trim().to_owned());
        }
    };
    // Cargo rewrites progress with carriage returns. Shell stages end with newlines.
    let read_result = BufReader::new(output).bytes().try_for_each(|byte| {
        let byte = byte?;
        if matches!(byte, b'\r' | b'\n') {
            emit(&line);
            line.clear();
        } else if line.len() < 4096 {
            line.push(byte);
        }
        Ok::<(), std::io::Error>(())
    });
    emit(&line);

    let status = child.wait().map_err(|error| error.to_string())?;
    read_result.map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else if tail.is_empty() {
        Err(format!("Installer exited with {status}"))
    } else {
        Err(tail.into_iter().collect::<Vec<_>>().join("\n"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestartBlockerKind {
    ActiveTurn,
    QueuedMessage(usize),
    UnsentDraft,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RestartBlocker {
    kind: RestartBlockerKind,
    thread_id: Option<usize>,
    project_name: String,
    thread_title: String,
}

impl RestartBlocker {
    fn kind_label(&self) -> String {
        match self.kind {
            RestartBlockerKind::ActiveTurn => "Turn in progress".into(),
            RestartBlockerKind::QueuedMessage(1) => "1 queued".into(),
            RestartBlockerKind::QueuedMessage(n) => format!("{n} queued"),
            RestartBlockerKind::UnsentDraft => "Unsent draft".into(),
        }
    }

    fn short_reason(&self) -> String {
        if self.thread_title.is_empty() {
            self.kind_label()
        } else {
            format!("{} in {}", self.kind_label(), self.thread_title)
        }
    }

    fn menu_label(&self) -> String {
        let title = if self.thread_title.is_empty() {
            "Current draft"
        } else {
            self.thread_title.as_str()
        };
        if self.project_name.is_empty() {
            format!("{title} · {}", self.kind_label())
        } else {
            format!("{title} · {} · {}", self.project_name, self.kind_label())
        }
    }

    fn glyph(&self) -> crate::icons::Glyph {
        match self.kind {
            RestartBlockerKind::ActiveTurn => crate::icons::Glyph::CircleDot,
            RestartBlockerKind::QueuedMessage(_) => crate::icons::Glyph::Message,
            RestartBlockerKind::UnsentDraft => crate::icons::Glyph::Pencil,
        }
    }
}

impl Workspace {
    pub(super) fn find_own_repo(&mut self, cx: &mut Context<Self>) {
        let build_checkout = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let folders: Vec<PathBuf> = self
            .projects
            .iter()
            .enumerate()
            .filter(|(i, _)| self.project_visible(*i))
            .filter_map(|(_, p)| p.path.clone())
            .collect();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(
                    async move { discover_own_repo_with(&build_checkout, folders, &SystemRunner) },
                )
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.own_repo = found;
                cx.notify();
            });
        })
        .detach();
    }

    fn restart_blockers(&self, cx: &App) -> Vec<RestartBlocker> {
        let mut blockers = Vec::new();
        let mut seen_threads = std::collections::HashSet::new();

        for project in &self.projects {
            for thread in &project.threads {
                if thread.is_active() {
                    seen_threads.insert(thread.id);
                    blockers.push(RestartBlocker {
                        kind: RestartBlockerKind::ActiveTurn,
                        thread_id: Some(thread.id),
                        project_name: project.name.clone(),
                        thread_title: thread.title.to_string(),
                    });
                } else if !thread.queued.is_empty() {
                    seen_threads.insert(thread.id);
                    blockers.push(RestartBlocker {
                        kind: RestartBlockerKind::QueuedMessage(thread.queued.len()),
                        thread_id: Some(thread.id),
                        project_name: project.name.clone(),
                        thread_title: thread.title.to_string(),
                    });
                }
            }
        }

        let find_thread = |id: usize| -> Option<(String, String)> {
            self.projects.iter().find_map(|project| {
                project
                    .threads
                    .iter()
                    .find(|t| t.id == id)
                    .map(|t| (project.name.clone(), t.title.to_string()))
            })
        };

        // Active composer draft
        if !self.composer.read(cx).value().trim().is_empty() {
            match self.draft_owner {
                Some(id) if seen_threads.contains(&id) => {}
                Some(id) => {
                    if let Some((project_name, thread_title)) = find_thread(id) {
                        seen_threads.insert(id);
                        blockers.push(RestartBlocker {
                            kind: RestartBlockerKind::UnsentDraft,
                            thread_id: Some(id),
                            project_name,
                            thread_title,
                        });
                    } else {
                        blockers.push(RestartBlocker {
                            kind: RestartBlockerKind::UnsentDraft,
                            thread_id: None,
                            project_name: self.current_project().name.clone(),
                            thread_title: String::new(),
                        });
                    }
                }
                None => {
                    blockers.push(RestartBlocker {
                        kind: RestartBlockerKind::UnsentDraft,
                        thread_id: None,
                        project_name: self.current_project().name.clone(),
                        thread_title: String::new(),
                    });
                }
            }
        }

        // Stashed drafts in other threads (ignore orphaned drafts whose thread was deleted)
        let mut stashed_ids: Vec<usize> = self
            .drafts
            .iter()
            .filter(|(id, draft)| {
                !seen_threads.contains(id)
                    && !draft.composer.read(cx).value().trim().is_empty()
            })
            .map(|(&id, _)| id)
            .collect();
        stashed_ids.sort_unstable();
        for id in stashed_ids {
            if let Some((project_name, thread_title)) = find_thread(id) {
                seen_threads.insert(id);
                blockers.push(RestartBlocker {
                    kind: RestartBlockerKind::UnsentDraft,
                    thread_id: Some(id),
                    project_name,
                    thread_title,
                });
            }
        }

        blockers
    }

    fn restart_blocker(&self, cx: &App) -> Option<String> {
        let blockers = self.restart_blockers(cx);
        match blockers.len() {
            0 => None,
            1 => Some(blockers[0].short_reason()),
            n => Some(format!("{n} chats need attention")),
        }
    }

    fn clear_unsent_drafts_and_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |c, cx| c.set_value("", window, cx));
        for draft in self.drafts.values() {
            draft.composer.update(cx, |c, cx| c.set_value("", window, cx));
        }
        self.restart_installed_update(cx);
    }

    fn open_restart_blockers_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .dismissed
            .take()
            .is_some_and(|(a, at)| a == "restart-feedback" && at.elapsed() < Duration::from_millis(400))
        {
            return;
        }
        let blockers = self.restart_blockers(cx);
        if blockers.is_empty() {
            self.restart_installed_update(cx);
            return;
        }
        let searchable = (blockers.len() > 5).then_some("Filter chats…");
        let weak = cx.entity().downgrade();
        let build: popover::Builder = Rc::new(move |cx| {
            let Some(ws_entity) = weak.upgrade() else {
                return Vec::new();
            };
            let current = ws_entity.read(cx).restart_blockers(cx);
            let mut entries = Vec::new();
            entries.push(crate::menu::Entry::Label(
                format!("Unfinished business ({})", current.len()).into(),
            ));
            for blocker in &current {
                let target = weak.clone();
                let tid = blocker.thread_id;
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new(blocker.menu_label())
                        .icon(blocker.glyph())
                        .on_click(move |window, cx| {
                            let _ = target.update(cx, |s, cx| {
                                if let Some(id) = tid {
                                    s.reveal_thread(id, window, cx);
                                }
                                s.composer.update(cx, |c, cx| c.focus(window, cx));
                                cx.notify();
                            });
                        }),
                ));
            }
            entries.push(crate::menu::Entry::Separator);
            let drafts_only = !current.is_empty()
                && current
                    .iter()
                    .all(|b| matches!(b.kind, RestartBlockerKind::UnsentDraft));
            if drafts_only {
                let target = weak.clone();
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new("Clear unsent drafts & restart")
                        .icon(IconName::Delete)
                        .on_click(move |window, cx| {
                            let _ = target.update(cx, |s, cx| {
                                s.clear_unsent_drafts_and_restart(window, cx);
                            });
                        }),
                ));
            }
            let force = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Restart anyway")
                    .icon(IconName::ArrowDown)
                    .on_click(move |_, cx| {
                        let _ = force.update(cx, |s, cx| {
                            s.force_restart_installed_update(cx);
                        });
                    }),
            ));
            entries
        });
        self.open_popover(
            true,
            "restart-feedback",
            position,
            Corner::BottomRight,
            320.,
            searchable,
            build,
            window,
            cx,
        );
    }

    #[cfg(test)]
    pub(super) fn set_building_for_test(
        &mut self,
        building: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if building {
            self.update_status = UpdateStatus::Building(BuildProgress::new());
            self.building_focus.focus(window);
        } else {
            self.update_status = UpdateStatus::Failed;
            self.focus.focus(window);
        }
        cx.notify();
    }

    pub(super) fn is_rebuilding(&self) -> bool {
        matches!(self.update_status, UpdateStatus::Building(_))
    }

    pub(super) fn install_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.own_repo.clone() else {
            return;
        };
        if self.is_rebuilding() {
            return;
        }
        self.update_status = UpdateStatus::Building(BuildProgress::new());
        self.building_focus.focus(window);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let (send, receive) = futures::channel::mpsc::unbounded();
            let (finished, result) = futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let outcome = if is_own_repo(&repo) {
                    build_and_install(&repo, |update| {
                        let _ = send.unbounded_send(update);
                    })
                } else {
                    Err("Chat checkout is no longer a trusted origin".into())
                };
                let _ = finished.send(outcome);
            });
            let mut events = receive.ready_chunks(32);
            let outcome = loop {
                let tick = cx.background_executor().timer(Duration::from_secs(1));
                let updates = match futures::future::select(events.next(), tick).await {
                    futures::future::Either::Left((Some(updates), _)) => updates,
                    futures::future::Either::Left((None, _)) => {
                        break result
                            .await
                            .unwrap_or_else(|_| Err("Installer stopped unexpectedly".into()));
                    }
                    futures::future::Either::Right(_) => Vec::new(),
                };
                let _ = this.update(cx, |workspace, cx| {
                    if let UpdateStatus::Building(progress) = &mut workspace.update_status {
                        for update in updates {
                            progress.apply(update);
                        }
                        cx.notify();
                    }
                });
            };
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |workspace, cx| {
                    workspace.update_status = match outcome {
                        Ok(()) if workspace.restart_blocker(cx).is_some() => {
                            workspace.focus.focus(window);
                            UpdateStatus::Deferred
                        }
                        Ok(()) => {
                            workspace.restart_installed_update(cx);
                            UpdateStatus::Installed
                        }
                        Err(error) => {
                            eprintln!("chat: install failed: {error}");
                            workspace.focus.focus(window);
                            UpdateStatus::Failed
                        }
                    };
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn restart_installed_update(&mut self, cx: &mut Context<Self>) {
        if !self.restart_blockers(cx).is_empty() {
            self.update_status = UpdateStatus::Deferred;
            cx.notify();
            return;
        }
        self.force_restart_installed_update(cx);
    }

    pub(super) fn force_restart_installed_update(&mut self, cx: &mut Context<Self>) {
        let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; open \"$2\"";
        match Command::new("sh")
            .args(["-c", script, "sh", &std::process::id().to_string()])
            .arg(installed_app())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => cx.quit(),
            Err(error) => {
                eprintln!("chat: installed but could not restart: {error}");
                self.update_status = UpdateStatus::Installed;
                cx.notify();
            }
        }
    }

    pub(super) fn install_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.own_repo.as_ref()?;
        let (tip, action) = match self.update_status {
            UpdateStatus::Building(_) => ("Building and installing Chat…", None),
            UpdateStatus::Installed | UpdateStatus::Deferred => {
                ("Restart Chat to use the installed build", Some(true))
            }
            UpdateStatus::Failed => ("Build and install failed — retry", Some(false)),
            UpdateStatus::Idle => ("Build, install and restart Chat", Some(false)),
        };
        let button =
            super::ui::icon_button(palette(cx), "install-update", IconName::ArrowDown, tip)
                .debug_selector(|| "install-update".into());
        let button = match action {
            Some(true) => button
                .on_click(cx.listener(|s, ev: &ClickEvent, window, cx| {
                    if !s.restart_blockers(cx).is_empty() {
                        s.update_status = UpdateStatus::Deferred;
                        s.open_restart_blockers_menu(ev.position(), window, cx);
                        cx.notify();
                    } else {
                        s.restart_installed_update(cx);
                    }
                }))
                .into_any_element(),
            Some(false) => button
                .on_click(cx.listener(|s, _, window, cx| s.install_update(window, cx)))
                .into_any_element(),
            None => button.opacity(0.5).into_any_element(),
        };
        let colors = palette(cx);
        let blockers = if matches!(self.update_status, UpdateStatus::Deferred) {
            self.restart_blockers(cx)
        } else {
            Vec::new()
        };
        let status = match self.update_status {
            UpdateStatus::Deferred => Some(match blockers.len() {
                0 => ("Ready to restart".to_string(), false),
                1 => (format!("Restart paused · {}", blockers[0].short_reason()), true),
                n => (format!("Restart paused · {n} chats need attention"), true),
            }),
            UpdateStatus::Failed => Some(("Rebuild failed · click to retry".into(), false)),
            UpdateStatus::Installed => Some(("Ready to restart".into(), false)),
            _ => None,
        };
        Some(
            ui::row()
                .gap(px(4.))
                .when_some(status, |row, (status, interactive)| {
                    let tip = if interactive {
                        format!("{status} · click to jump to chat or restart")
                    } else {
                        status.clone()
                    };
                    let pill = ui::row()
                        .id("restart-feedback")
                        .debug_selector(|| "restart-feedback".into())
                        .max_w(px(280.))
                        .h(px(20.))
                        .px(px(6.))
                        .gap(px(4.))
                        .items_center()
                        .rounded(px(6.))
                        .when(interactive, |s| {
                            s.bg(rgb(colors.amber_tint))
                                .text_color(rgb(colors.amber))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .on_click(cx.listener(|s, ev: &ClickEvent, window, cx| {
                                    s.open_restart_blockers_menu(ev.position(), window, cx);
                                }))
                        })
                        .when(!interactive, |s| s.text_color(rgb(colors.muted)))
                        .child(div().flex_1().min_w_0().truncate().child(status))
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                        });
                    row.child(self.anchor("restart-feedback", pill))
                })
                .child(button)
                .into_any_element(),
        )
    }

    pub(super) fn rebuild_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let UpdateStatus::Building(progress) = &self.update_status else {
            return div().into_any_element();
        };
        let (stage_name, _) = STAGES[progress.stage];
        let elapsed = progress.started.elapsed().as_secs();
        let elapsed = format!("{}:{:02}", elapsed / 60, elapsed % 60);
        let fraction = progress.fraction().clamp(0., 1.);
        let percent = format!("{}%", (fraction * 100.).round() as u32);
        let colors = palette(cx);
        div()
            .id("rebuild-lock")
            .debug_selector(|| "rebuild-lock".into())
            .absolute()
            .inset_0()
            .occlude()
            .track_focus(&self.building_focus)
            .key_context("Rebuilding")
            .bg(Hsla::from(rgb(colors.chrome)).opacity(0.65))
            .flex()
            .items_center()
            .justify_center()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .capture_key_down(|_, _, cx| cx.stop_propagation())
            .on_key_down(|_, _, cx| cx.stop_propagation())
            .on_key_up(|_, _, cx| cx.stop_propagation())
            .child(
                ui::col()
                    .w(px(380.))
                    .max_w(relative(0.94))
                    .px_4()
                    .py_3()
                    .gap(px(10.))
                    .rounded(px(8.))
                    .bg(rgb(colors.popover))
                    .border_1()
                    .border_color(rgb(colors.popover_border))
                    .shadow_lg()
                    .child(
                        ui::row()
                            .justify_between()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Rebuilding Chat"),
                            )
                            .child(div().text_color(rgb(colors.muted)).child(elapsed)),
                    )
                    .child(
                        div()
                            .debug_selector(|| "rebuild-progress-bar".into())
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(rgb(colors.row_border))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fraction))
                                    .rounded_full()
                                    .bg(rgb(colors.blue)),
                            ),
                    )
                    .child(
                        ui::row()
                            .gap(px(8.))
                            .justify_between()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .debug_selector(move || format!("rebuild-current-{stage_name}"))
                                    .child(progress.detail.clone()),
                            )
                            .child(div().flex_shrink_0().child(percent)),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CommandRunner, build_and_install, discover_own_repo_with, is_own_repo_with,
        recognized_origin,
    };
    use std::{
        os::unix::process::ExitStatusExt,
        path::{Path, PathBuf},
        process::Output,
    };
    struct FakeRunner(Output);
    impl CommandRunner for FakeRunner {
        fn output(&self, _: &Path, _: &[&str], _: Option<&Path>) -> std::io::Result<Output> {
            Ok(Output {
                status: self.0.status,
                stdout: self.0.stdout.clone(),
                stderr: self.0.stderr.clone(),
            })
        }
    }

    fn repo_fixture(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("chat-own-repo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("scripts")).unwrap();
        std::fs::create_dir(path.join(".git")).unwrap();
        std::fs::write(path.join("scripts/install-app.sh"), "#!/bin/sh\n").unwrap();
        path
    }

    fn trusted_runner() -> FakeRunner {
        FakeRunner(Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: b"git@github.com:Elvis020/chat.git\n".to_vec(),
            stderr: Vec::new(),
        })
    }
    #[test]
    fn matches_only_the_trusted_origins() {
        assert!(recognized_origin("git@github.com:Elvis020/chat.git"));
        assert!(recognized_origin("https://github.com/blackmann/chat/"));
        assert!(!recognized_origin("https://github.com/example/chat"));
        assert!(!recognized_origin(
            "https://attacker.invalid/github.com/Elvis020/chat"
        ));
    }
    #[test]
    fn installer_streams_cargo_and_stage_updates_and_preserves_the_failure_tail() {
        use super::{BuildProgress, BuildUpdate};
        use std::os::unix::fs::PermissionsExt;
        let repo = repo_fixture("progress");
        let script = repo.join("scripts/install-app.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
printf 'CHAT_BUILD_STAGE Compile\nBuilding [==>] 2/3: chat(bin)\r' >&2
printf 'CHAT_BUILD_STAGE Bundle\none\ntwo\nthree\nfour\nfive\nsix\nseven\nbroken'
exit 1
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut state = BuildProgress::new();
        let mut stages = Vec::new();
        let mut counts = Vec::new();

        let result = build_and_install(&repo, |event| {
            if let BuildUpdate::Stage(stage) = &event {
                stages.push(*stage);
            }
            state.apply(event);
            if let Some(count) = state.targets {
                counts.push(count);
            }
        });
        assert_eq!(stages, [1, 2]);
        assert_eq!(counts, [(2, 3)]);
        assert_eq!(state.targets, None);
        assert_eq!(result, Err("three\nfour\nfive\nsix\nseven\nbroken".into()));
        let _ = std::fs::remove_dir_all(repo);
    }

    #[test]
    fn fake_runner_accepts_only_a_matching_origin() {
        let base = repo_fixture("accepts-origin");
        let runner = trusted_runner();
        assert!(is_own_repo_with(&base, &runner));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn discovery_prefers_the_validated_build_checkout() {
        let build = repo_fixture("build-checkout");
        let visible = repo_fixture("visible-project");
        let found = discover_own_repo_with(&build, [visible.clone()], &trusted_runner());
        assert_eq!(found, Some(build.clone()));
        let _ = std::fs::remove_dir_all(build);
        let _ = std::fs::remove_dir_all(visible);
    }

    #[test]
    fn progress_weights_compile_realistically_and_reach_full_at_verify() {
        use super::{BuildProgress, BuildUpdate};
        let mut progress = BuildProgress::new();
        assert!(progress.fraction() < 0.05);

        progress.apply(BuildUpdate::Compile("Linking Chat (1026/1027)…".into(), Some((1026, 1027))));
        assert!(progress.fraction() > 0.85 && progress.fraction() <= 0.90);

        progress.apply(BuildUpdate::Stage(5));
        assert_eq!(progress.fraction(), 1.0);
    }

    #[test]
    fn discovery_falls_back_to_a_visible_validated_checkout() {
        let build = std::env::temp_dir().join(format!("chat-not-a-repo-{}", std::process::id()));
        let visible = repo_fixture("fallback-project");
        let found = discover_own_repo_with(&build, [visible.clone()], &trusted_runner());
        assert_eq!(found, Some(visible.clone()));
        let _ = std::fs::remove_dir_all(visible);
    }
}
