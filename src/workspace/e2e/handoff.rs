use super::{Driver, E2E, boot, fixture};
use crate::{handoff, model::Block};
use gpui_component::WindowExt;
use std::path::{Path, PathBuf};

/// The one session the stand-in agent lists and replays.
const SESSION: &str = "00000000-0000-4000-8000-000000000007";

/// The demo project with the stand-in agent registered as Claude Code: a
/// wrapper named `claude-agent-acp` makes `uses_claude_adapter()` true.
fn claude_fixture() -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let (project, config) = fixture();
    let adapter = config.parent().unwrap().join("claude-agent-acp");
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    std::fs::write(&adapter, format!("#!/bin/sh\nexec python3 \"{mock}\" \"$@\"\n")).unwrap();
    std::fs::set_permissions(&adapter, std::fs::Permissions::from_mode(0o755)).unwrap();
    let settings = serde_json::json!({
        "projects": [project],
        "agents": [{ "name": "Claude Code", "command": adapter, "args": [] }],
    });
    std::fs::write(config.join("settings.json"), settings.to_string()).unwrap();
    (project, config)
}

fn open(driver: &mut Driver, session: &str, cwd: &Path) {
    let (ws, url) = (driver.ws.clone(), handoff::handoff_url(session, cwd));
    driver.cx.update(|window, cx| ws.update(cx, |s, cx| s.open_handoff(&url, window, cx)));
}

/// Wait until the current thread has finished importing `SESSION`.
fn wait_imported(driver: &mut Driver) {
    driver.wait("the import", 30, |d| {
        d.read(|s| s.current_thread().is_some_and(|t| t.session_id.as_deref() == Some(SESSION) && t.ready && !t.importing))
    });
}

fn counts(driver: &mut Driver) -> (usize, usize) {
    driver.read(|s| (s.projects.len(), s.projects.iter().map(|p| p.threads.len()).sum()))
}

/// A link that arrives before the workspace exists is queued, then handled
/// (here: rejected with a notification) once the workspace is ready. It adds
/// no project and no thread.
#[gpui::test]
fn handoff_queue_drains_after_ready(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (_project, config) = fixture();
    let mut plain = boot(cx, &config);
    let expected = plain.read(|w| (w.projects.len(), w.current_project().threads.len()));
    drop(plain);

    // No workspace is listening, so only the next one's first drain can take the link.
    let (unheard, _rx) = futures::channel::mpsc::unbounded();
    handoff::set_waker(unheard);
    handoff::enqueue(vec!["uk.co.degreat.chat://handoff?session=nope&cwd=%2Ftmp".into()]);
    let mut driver = boot(cx, &config);
    driver.settle();

    assert!(handoff::take_queued().is_empty(), "the workspace takes queued links at start");
    let got = driver.read(|w| (w.projects.len(), w.current_project().threads.len()));
    assert_eq!(got, expected, "a rejected link changes nothing");
}

#[gpui::test]
fn handoff_imports_session_with_history(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = claude_fixture();
    let mut driver = boot(cx, &config);
    driver.settle();
    let projects = driver.read(|s| s.projects.len());

    open(&mut driver, SESSION, &project);
    wait_imported(&mut driver);

    driver.read(|s| {
        let t = s.current_thread().unwrap();
        let users: Vec<String> = t
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::User(m) => Some(m.text.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["first question", "second question"]);
        assert!(t.import_hint, "the reminder shows until the first prompt");
        assert_eq!(t.cwd, None, "the agent runs in the project's own folder");
        assert_eq!(t.title.as_ref(), "first question", "no title event, so the first prompt names it");
        assert_eq!(s.current_project().path.as_deref(), Some(project.as_path()));
        assert_eq!(s.projects.len(), projects, "no new project");
    });
}

#[gpui::test]
fn handoff_from_subfolder_joins_parent_project(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = claude_fixture();
    let mut driver = boot(cx, &config);
    driver.settle();
    let projects = driver.read(|s| s.projects.len());
    let src = std::fs::canonicalize(project.join("src")).unwrap();

    open(&mut driver, SESSION, &project.join("src"));
    wait_imported(&mut driver);

    driver.read(|s| {
        assert_eq!(s.projects.len(), projects, "no new project");
        assert_eq!(s.current_project().path.as_deref(), Some(project.as_path()));
        assert_eq!(s.current_thread().unwrap().cwd, Some(src));
    });
}

#[gpui::test]
fn handoff_twice_without_new_turns_selects_existing(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = claude_fixture();
    let mut driver = boot(cx, &config);
    driver.settle();
    open(&mut driver, SESSION, &project);
    wait_imported(&mut driver);
    let (id, generation) =
        driver.read(|s| s.current_thread().map(|t| (t.id, t.session.as_ref().unwrap().generation)).unwrap());
    // Look away, so selecting it again shows.
    driver.act(|s, cx| s.start_thread(cx));
    assert_ne!(driver.read(|s| s.current_thread().unwrap().id), id);
    let before = counts(&mut driver);

    open(&mut driver, SESSION, &project);
    driver.wait("the thread to be selected", 30, |d| d.read(|s| s.current_thread().is_some_and(|t| t.id == id)));

    assert_eq!(counts(&mut driver), before, "no new thread or project");
    let again = driver.read(|s| s.current_thread().unwrap().session.as_ref().unwrap().generation);
    assert_eq!(again, generation, "not reloaded");
}

#[gpui::test]
fn handoff_with_newer_session_reloads_the_thread(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = claude_fixture();
    let mut driver = boot(cx, &config);
    driver.settle();
    open(&mut driver, SESSION, &project);
    wait_imported(&mut driver);
    let (id, generation) =
        driver.read(|s| s.current_thread().map(|t| (t.id, t.session.as_ref().unwrap().generation)).unwrap());
    // The session's 2020 `updatedAt` is now newer than the thread's last activity.
    driver.act(|s, _| s.current_thread_mut().unwrap().active_at = Some(0));
    let before = counts(&mut driver);

    open(&mut driver, SESSION, &project);
    driver.wait("the reload", 30, |d| {
        d.read(|s| {
            s.current_thread().is_some_and(|t| {
                t.id == id && t.session.as_ref().is_some_and(|x| x.generation != generation) && t.ready && !t.importing
            })
        })
    });

    assert_eq!(counts(&mut driver), before, "the same thread, reloaded");
    let users = driver.read(|s| s.current_thread().unwrap().blocks.iter().filter(|b| matches!(b, Block::User(_))).count());
    assert_eq!(users, 2, "the history once, not appended");
}

/// The stand-in agent lists this session, but loading it fails.
const BROKEN: &str = "00000000-0000-4000-8000-000000000009";

#[gpui::test]
fn handoff_whose_load_fails_can_be_tried_again(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = claude_fixture();
    let mut driver = boot(cx, &config);
    driver.settle();

    open(&mut driver, BROKEN, &project);
    driver.wait("the failed load", 30, |d| d.read(|s| s.current_thread().is_some_and(|t| t.problem.is_some())));
    driver.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.importing, "the import has ended");
        assert_eq!(t.session_id, None, "a blank thread doesn't hold the session");
        assert!(t.problem.as_deref().unwrap().contains("Session not found"), "{:?}", t.problem);
    });

    // A second link isn't held back by the first, failed one.
    driver.act(|s, _| s.current_thread_mut().unwrap().problem = None);
    open(&mut driver, BROKEN, &project);
    driver.wait("the second try", 30, |d| d.read(|s| s.current_thread().is_some_and(|t| t.problem.is_some())));
}

/// A project added through a symlink: the agent runs in the folder Claude Code
/// reported, not in the project's own spelling of it.
#[gpui::test]
fn handoff_into_symlinked_project_runs_in_the_reported_folder(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = claude_fixture();
    let link = project.with_file_name("demo-link");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&project, &link).unwrap();
    let path = config.join("settings.json");
    let mut settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    settings["projects"] = serde_json::json!([link]);
    std::fs::write(&path, settings.to_string()).unwrap();
    let mut driver = boot(cx, &config);
    driver.settle();
    let projects = driver.read(|s| s.projects.len());

    open(&mut driver, SESSION, &project);
    wait_imported(&mut driver);

    driver.read(|s| {
        assert_eq!(s.projects.len(), projects, "no new project");
        assert_eq!(s.current_project().path.as_deref(), Some(link.as_path()));
        assert_eq!(s.current_thread().unwrap().cwd, Some(project.clone()));
    });
}

#[gpui::test]
fn handoff_with_unknown_session_creates_nothing(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = claude_fixture();
    let mut driver = boot(cx, &config);
    driver.settle();
    let before = counts(&mut driver);
    let shown = driver.cx.update(|window, cx| window.notifications(cx).len());

    open(&mut driver, "00000000-0000-4000-8000-000000000008", &project);
    driver.wait("the error", 30, |d| d.cx.update(|window, cx| window.notifications(cx).len()) > shown);

    assert_eq!(counts(&mut driver), before);
}
