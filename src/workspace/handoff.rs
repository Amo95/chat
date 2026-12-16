//! Receiving `/chat` links: drain the queue once the workspace is ready, and on every wake,
//! then import the Claude Code session each link names.

use super::Workspace;
use crate::{
    agent,
    handoff::{self, Reimport},
    settings::AgentSpec,
};
use futures::{StreamExt, future::Either};
use gpui::{Context, Window};
use gpui_component::{WindowExt, notification::Notification};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const NO_AGENT: &str = "Add Claude Code in Settings, Agents, to use /chat.";
const NOT_FOUND: &str = "This Claude Code session wasn't found for that folder.";
/// How long the adapter gets to list its sessions.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// The agent imports run with: the first that talks through the Claude adapter.
pub(super) fn first_claude_agent(agents: &[AgentSpec]) -> Option<usize> {
    agents.iter().position(AgentSpec::uses_claude_adapter)
}

/// Where `cwd` sits in git, canonical: its checkout's top folder, and the main
/// checkout (the parent of the common git folder) when that folder is outside `cwd`,
/// as it is in a worktree.
#[derive(Default)]
struct Checkout {
    top: Option<PathBuf>,
    main: Option<PathBuf>,
}

fn checkout(cwd: &Path) -> Checkout {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"])
        .output()
        .ok()
        .filter(|out| out.status.success());
    let Some(out) = out else { return Checkout::default() };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(|l| std::fs::canonicalize(l).ok());
    let (top, common) = (lines.next().flatten(), lines.next().flatten());
    let main = common.filter(|c| !c.starts_with(cwd)).and_then(|c| c.parent().map(Path::to_path_buf));
    Checkout { top, main }
}

impl Workspace {
    /// Take links queued before the workspace existed, then every link that arrives.
    pub(super) fn start_handoff_listener(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        handoff::set_waker(tx);
        // The window's Root exists only after `new` returns, so the first drain waits for it.
        cx.spawn_in(window, async move |this, cx| {
            loop {
                if this.update_in(cx, |s, window, cx| s.drain_handoffs(window, cx)).is_err() {
                    break;
                }
                if rx.next().await.is_none() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn drain_handoffs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for url in handoff::take_queued() {
            self.open_handoff(&url, window, cx);
        }
    }

    /// Check the link against the adapter's own list of sessions, then import.
    /// Nothing is created until every check passes.
    pub(super) fn open_handoff(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        let checked = handoff::parse_handoff_url(url).and_then(|request| {
            if !request.cwd.is_dir() {
                return Err("That folder doesn't exist.".into());
            }
            let cwd = std::fs::canonicalize(&request.cwd).map_err(|e| e.to_string())?;
            Ok((request.session, cwd))
        });
        let (session, cwd) = match checked {
            Ok(checked) => checked,
            Err(message) => return window.push_notification(Notification::error(message), cx),
        };
        let Some(agent) = first_claude_agent(&self.settings.agents) else {
            return window.push_notification(Notification::error(NO_AGENT), cx);
        };
        let spec = self.settings.agents[agent].clone();
        cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            let listing = executor.spawn({
                let cwd = cwd.clone();
                async move { (agent::list_sessions(spec, cwd.clone()).await, checkout(&cwd)) }
            });
            let timeout = executor.timer(LIST_TIMEOUT);
            let listed = match futures::future::select(std::pin::pin!(listing), std::pin::pin!(timeout)).await {
                Either::Left((listed, _)) => Some(listed),
                Either::Right(_) => None,
            };
            let _ = this.update_in(cx, |s, window, cx| {
                let found = match listed {
                    None => Err("Claude Code took too long to answer. Try /chat again.".to_string()),
                    Some((Err(error), _)) => Err(format!("Couldn't check the session with Claude Code: {error}")),
                    Some((Ok(sessions), git)) => sessions
                        .into_iter()
                        .find(|s| s.id == session)
                        .map(|s| (s.updated_ms, git))
                        .ok_or_else(|| NOT_FOUND.to_string()),
                };
                // Settings may have changed while the adapter answered.
                let found = found.and_then(|found| {
                    first_claude_agent(&s.settings.agents).map(|agent| (agent, found)).ok_or_else(|| NO_AGENT.to_string())
                });
                match found {
                    Ok((agent, (updated_ms, git))) => s.import_session(agent, session, cwd, git, updated_ms, cx),
                    Err(message) => window.push_notification(Notification::error(message), cx),
                }
                window.activate_window();
            });
        })
        .detach();
    }

    /// Select the thread that already holds `session`, reload it, or import it
    /// into a new thread in the project for `cwd`.
    fn import_session(
        &mut self,
        agent: usize,
        session: String,
        cwd: PathBuf,
        git: Checkout,
        updated_ms: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        // The most recently active thread holding the session, if several do.
        let existing = self
            .projects
            .iter()
            .enumerate()
            .flat_map(|(p, project)| project.threads.iter().enumerate().map(move |(at, t)| (p, at, t)))
            .filter(|(_, _, t)| t.session_id.as_deref() == Some(session.as_str()))
            .max_by_key(|(_, _, t)| t.last_active())
            .map(|(p, at, _)| (p, at));
        if let Some((project, index)) = existing {
            let t = &mut self.projects[project].threads[index];
            // Still replaying from an earlier link: let it finish.
            if t.importing {
                return self.show_thread(project, index, cx);
            }
            if let Some(store) = &self.store {
                store.load_blocks(t);
            }
            match handoff::reimport_action(t.has_chat_only_blocks(), t.last_active(), updated_ms) {
                Reimport::Select => return self.show_thread(project, index, cx),
                Reimport::Replace => {
                    t.session = None;
                    t.reset_for_import();
                    t.importing = true;
                    t.import_hint = true;
                    self.connect(project, index, cx);
                    return self.show_thread(project, index, cx);
                }
            }
        }

        // Canonical on both sides, each folder kept with the path the project knows it by.
        let roots: Vec<Vec<(PathBuf, PathBuf)>> = self
            .projects
            .iter()
            .map(|p| p.roots().into_iter().filter_map(|r| Some((std::fs::canonicalize(&r).ok()?, r))).collect())
            .collect();
        let folders: Vec<_> = roots.iter().map(|r| r.iter().map(|(c, _)| c.clone()).collect()).enumerate().collect();
        let (project, main_root) = match handoff::match_project(&folders, &cwd, git.main.as_deref()) {
            Some(p) => {
                // A worktree of the project's repository, rather than a folder inside it.
                let worktree = !roots[p].iter().any(|(c, _)| cwd.starts_with(c));
                let main_root = git.main.as_ref().filter(|_| worktree).and_then(|main| {
                    let under = roots[p].iter().filter(|(c, _)| main.starts_with(c));
                    under.max_by_key(|(c, _)| c.components().count()).map(|(_, r)| r.clone())
                });
                (p, main_root)
            }
            None => {
                self.add_project_path(cwd.clone(), cx);
                self.save_projects_logged();
                (self.project, None)
            }
        };

        let path = self.projects[project].path.clone();
        let skills = path.as_deref().map(|p| self.settings.disabled_skills_for(p)).unwrap_or_default();
        // Compared as text: a project known through a symlink still runs where Claude Code did.
        let own_folder = path.as_deref() == Some(cwd.as_path());
        let index = self.prepare_fresh_thread(project, agent, skills, None, false, cx);
        let t = &mut self.projects[project].threads[index];
        // A reused blank thread may already be connected.
        t.session = None;
        t.session_id = Some(session);
        // The panels follow the worktree's top folder; the agent still runs in `cwd`.
        if let Some(root) = main_root {
            t.worktrees.insert(root, git.top.unwrap_or_else(|| cwd.clone()));
        }
        t.cwd = (!own_folder).then_some(cwd);
        t.importing = true;
        t.import_hint = true;
        self.connect(project, index, cx);
        self.show_thread(project, index, cx);
    }

    /// Bring a thread on screen, in whichever project it is.
    fn show_thread(&mut self, project: usize, index: usize, cx: &mut Context<Self>) {
        let id = self.projects[project].threads[index].id;
        if self.project != project {
            self.select_project(project, cx);
        }
        if let Some(index) = self.current_project().threads.iter().position(|t| t.id == id) {
            self.select_thread(index, cx);
        }
    }
}
