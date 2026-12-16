//! The workspace driven as a person would drive it, against a real language
//! server: clicks, ⌘-hover, ⌘-click, keys and diffs, on a small Rust project
//! with tabs, a non-ASCII name and an uncommitted change. Runs only where
//! rust-analyzer is installed.
// Not `super::*`: gpui's own `test` attribute would shadow the built-in one.
use super::panes::{LineKind, LineSource, diff_lines};
use super::{ImageAttachment, TabKind, TerminalKey, Workspace, lsp};
use gpui::{
    AppContext as _, Context, Entity, Focusable, Modifiers, MouseButton, MouseDownEvent, Pixels,
    Point, TestAppContext, VisualTestContext, point, px,
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

mod agent_handoff;
mod branch_switcher;
mod history_graph;
mod queue_tray;
mod borrowed_launcher;
mod composer_drafts;
mod composer_keyboard;
mod handoff;
mod opencode;
mod prototypes;
mod remote_companion;

const COMMITTED_MAIN: &str = "mod util;\n\nfn main() {\n\tlet total = util::twice(21);\n\tlet unused = util::twice(1);\n\tlet café = total + 1;\n\tprintln!(\"{total} {café}\");\n}\n";
/// The working copy: `unused` removed, `again` added.
const MAIN: &str = "mod util;\n\nfn main() {\n\tlet total = util::twice(21);\n\tlet café = total + 1;\n\tlet again = util::twice(total);\n\tprintln!(\"{total} {café} {again}\");\n}\n";
const UTIL: &str = "/// Doubles a number.\npub fn twice(x: i32) -> i32 {\n    x * 2\n}\n";

fn sh(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new(args[0]).args(&args[1..]).current_dir(dir).output().unwrap().status.success();
    assert!(ok, "{args:?} failed");
}

/// A Cargo project committed once, then edited, and a config folder that
/// opens it with the stand-in agent.
fn fixture() -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("chat-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let project = base.join("demo");
    std::fs::create_dir_all(project.join("src")).unwrap();
    // macOS reaches the temporary folder through a symlink; git and the
    // server report the real path, so the test uses it too.
    let project = std::fs::canonicalize(&project).unwrap();
    std::fs::write(project.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    std::fs::write(project.join("src/main.rs"), COMMITTED_MAIN).unwrap();
    std::fs::write(project.join("src/util.rs"), UTIL).unwrap();
    std::fs::write(project.join("notes.go"), "package main\n\nfunc main() {}\n").unwrap();
    sh(&project, &["git", "init", "-q"]);
    sh(&project, &["git", "add", "."]);
    sh(&project, &["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]);
    std::fs::write(project.join("src/main.rs"), MAIN).unwrap();

    let config = config_for(&base, &project);
    (project, config)
}

/// These tests share the settings folder's environment variable: one at a time.
static E2E: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Settings that open `project` with the stand-in agent.
fn config_for(base: &Path, project: &Path) -> PathBuf {
    let config = base.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    let settings = serde_json::json!({
        "projects": [project],
        "agents": [{ "name": "Mock", "command": "python3", "args": [mock] }],
    });
    std::fs::write(config.join("settings.json"), settings.to_string()).unwrap();
    config
}

/// The app, in a window, reading settings from `config`.
fn boot<'a>(cx: &'a mut TestAppContext, config: &Path) -> Driver<'a> {
    // SAFETY: tests that read settings from disk hold `E2E` while they do.
    unsafe { std::env::set_var("CHAT_CONFIG_DIR", config) };
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx);
        cx.bind_keys(crate::key_bindings());
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Rc::default();
    let made = slot.clone();
    let (_root, vcx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| Workspace::new(window, cx));
        *made.borrow_mut() = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let ws = slot.borrow().clone().unwrap();
    Driver { cx: vcx, ws }
}

struct Driver<'a> {
    cx: &'a mut VisualTestContext,
    ws: Entity<Workspace>,
}

impl Driver<'_> {
    fn read<R>(&mut self, f: impl FnOnce(&Workspace) -> R) -> R {
        let ws = self.ws.clone();
        self.cx.update(|_, cx| f(ws.read(cx)))
    }

    fn act(&mut self, f: impl FnOnce(&mut Workspace, &mut Context<Workspace>)) {
        let ws = self.ws.clone();
        self.cx.update(|_, cx| ws.update(cx, f));
        self.settle();
    }

    /// Let queued work run and draw a fresh frame.
    fn settle(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, _| window.refresh());
        self.cx.run_until_parked();
    }

    /// Wait for a server or a thread to get somewhere.
    fn wait(&mut self, what: &str, secs: u64, mut done: impl FnMut(&mut Self) -> bool) {
        let start = Instant::now();
        loop {
            self.settle();
            if done(self) {
                return;
            }
            assert!(start.elapsed().as_secs() < secs, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn active(&mut self) -> TabKind {
        self.read(|s| s.tabs[s.active].kind.clone())
    }

    /// The middle of character `col` (counted in characters, as shown) of a
    /// pane's row.
    fn point(&mut self, row: usize, col: usize) -> Point<Pixels> {
        let key: &'static str = Box::leak(format!("code:{row}").into_boxed_str());
        let bounds = self.cx.debug_bounds(key).unwrap_or_else(|| panic!("row {row} isn't drawn"));
        let glyph = self.cx.update(|window, _| super::panes::glyph_width(window));
        point(bounds.left() + glyph * (col as f32 + 0.5), bounds.center().y)
    }

    fn click(&mut self, row: usize, col: usize, modifiers: Modifiers) {
        let at = self.point(row, col);
        self.cx.simulate_mouse_move(at, None, modifiers);
        self.cx.simulate_click(at, modifiers);
        self.settle();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.settle();
    }

    fn input(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.settle();
    }

    fn picked(&mut self) -> Option<(String, usize)> {
        self.read(|s| s.symbol.as_ref().map(|m| (m.word.to_string(), m.row)))
    }

    /// The server's ranges for the picked symbol, as the text each covers, by row.
    fn server_marks(&mut self) -> Option<Vec<(usize, String, bool)>> {
        self.read(|s| {
            let mark = s.symbol.as_ref()?;
            let server = mark.server.as_ref()?;
            let mut out = Vec::new();
            for (row, ranges) in &server.rows {
                let line = s.pane_line(&mark.source, *row)?;
                for (r, write) in ranges {
                    out.push((*row, line.get(r.clone()).unwrap_or("<out of range>").to_string(), *write));
                }
            }
            out.sort();
            Some(out)
        })
    }

    /// The row of a diff pane whose text contains `needle` and is of `kind`.
    fn diff_row(&mut self, source: &LineSource, kind: LineKind, needle: &str) -> usize {
        let source = source.clone();
        let needle = needle.to_string();
        self.read(move |s| {
            let (old, new) = s.diff_sides(&source).expect("diff loaded");
            diff_lines(&old, &new).iter().position(|l| l.kind == kind && l.text.contains(&needle)).expect("row in diff")
        })
    }
}

fn cmd() -> Modifiers {
    Modifiers::command()
}

/// The titlebar Files action remains available while the single Chat tab keeps
/// the canvas strip-free. Opening and closing a file restores and removes the
/// strip without moving either primary action.
#[gpui::test]
fn keeps_single_chat_chrome_actions_while_tabs_come_and_go(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();

    assert!(
        d.cx.debug_bounds("tabs-strip-1").is_none(),
        "one Chat tab hides the strip"
    );
    let files =
        d.cx.debug_bounds("title-open-files")
            .expect("the Files action stays in the titlebar");
    d.cx.simulate_click(files.center(), Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.side_open && s.side == super::Side::Files));

    // Make the initial blank thread non-blank, so the sidebar action must make
    // a fresh thread rather than simply focusing this one again.
    d.act(|s, _| {
        s.current_thread_mut()
            .unwrap()
            .blocks
            .push(Block::User(Message {
                text: "existing thread".into(),
                at: None,
            }));
    });
    let threads_before = d.read(|s| s.current_project().threads.len());
    let new_thread =
        d.cx.debug_bounds("sidebar-new-thread")
            .expect("the sidebar action is drawn");
    d.cx.simulate_click(new_thread.center(), Modifiers::none());
    d.settle();
    assert_eq!(
        d.read(|s| s.current_project().threads.len()),
        threads_before + 1,
        "the sidebar starts a new thread"
    );
    assert!(
        d.cx.debug_bounds("title-open-files").is_some(),
        "title actions do not depend on the tab strip"
    );

    let src =
        d.cx.debug_bounds("file-row:src")
            .expect("the source folder is listed");
    d.cx.simulate_click(src.center(), Modifiers::none());
    d.settle();
    let main =
        d.cx.debug_bounds("file-row:main.rs")
            .expect("the source file appears after expanding its folder");
    d.cx.simulate_click(main.center(), Modifiers::none());
    d.settle();
    assert!(matches!(d.active(), TabKind::File(path) if path == project.join("src/main.rs")));
    assert!(
        d.cx.debug_bounds("tabs-strip-2").is_some(),
        "an opened file restores the strip"
    );
    let close =
        d.cx.debug_bounds("tab-close-1")
            .expect("the file tab has a compact close control");
    assert_eq!(close.size.width, px(22.));
    assert_eq!(close.size.height, px(22.));

    d.keys("cmd-w");
    assert_eq!(d.active(), TabKind::Chat);
    assert!(
        d.cx.debug_bounds("tabs-strip-1").is_none(),
        "closing the file returns to the single-tab layout",
    );
    assert!(d.cx.debug_bounds("title-open-files").is_some());
    assert!(d.cx.debug_bounds("sidebar-new-thread").is_some());
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn copy_file_contents_uses_the_cached_text_verbatim(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let file = project.join("copy-fixture.txt");
    let expected = "\tfirst\r\nsecond\r\n";
    std::fs::write(&file, expected).unwrap();
    let mut d = boot(cx, &config);
    d.act(|s, cx| s.open(TabKind::File(file.clone()), cx));
    d.wait("the file copy control", 10, |d| d.cx.debug_bounds("copy-file-contents").is_some());
    let copy = d.cx.debug_bounds("copy-file-contents").unwrap();
    d.cx.simulate_click(copy.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.cx.read_from_clipboard().and_then(|item| item.text()).as_deref(), Some(expected));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn unused_new_thread_deletion_requires_confirmation_and_allows_an_empty_project(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let id = d.read(|s| s.current_thread().unwrap().id);
    let delete = format!("delete-unused-thread-{id}");
    let first = d.cx.debug_bounds(Box::leak(delete.clone().into_boxed_str())).unwrap();
    d.cx.simulate_click(first.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.current_project().threads.len()), 1, "first click only arms deletion");
    let second = d.cx.debug_bounds(Box::leak(delete.into_boxed_str())).unwrap();
    d.cx.simulate_click(second.center(), Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.current_project().threads.is_empty()));
    assert!(d.read(|s| s.drafts.get(&id).is_none() && !s.live.contains(&id)));
    assert!(d.cx.debug_bounds("delete-unused-thread-0").is_none());
    d.keys("cmd-n");
    assert_eq!(d.read(|s| s.current_project().threads.len()), 1, "the empty state creates a thread only when asked");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn image_only_composer_draft_cannot_be_deleted(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let id = d.read(|s| s.current_thread().unwrap().id);
    d.cx.update(|_, cx| {
        d.ws.update(cx, |workspace, _| {
            workspace.composer_images.push(ImageAttachment {
                path: PathBuf::from("/tmp/image-only-draft.png"),
                label: "image-only-draft.png".into(),
            });
        });
    });
    assert!(!d.cx.update(|_, app| d.ws.read(app).can_delete_unused_thread(id, app)));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// An unrelated project config cannot affect the status layout. Seed the
/// already-tested checkout result rather than relying on this test process
/// itself having a trusted Git remote.
#[gpui::test]
fn install_control_uses_the_build_checkout_and_is_rightmost(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(900.), px(700.)));
    d.settle();
    d.act(|s, cx| {
        s.own_repo = Some(project.clone());
        for thread in s.projects.iter_mut().flat_map(|project| &mut project.threads) {
            thread.usage = Some((60_000, 200_000));
        }
        cx.notify();
    });

    let install = d.cx.debug_bounds("install-update").unwrap();
    assert!(
        d.read(|s| s.current_thread().and_then(|thread| thread.usage)) == Some((60_000, 200_000)),
        "the layout includes fixture usage before the install control"
    );
    assert!(
        (install.right() - px(888.)).abs() <= px(1.),
        "the install control is the rightmost status-bar item"
    );

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// During a self-update rebuild, the app shows a full-window lock overlay and
/// ignores keyboard, shortcut, and mouse input until the rebuild finishes.
#[gpui::test]
fn rebuild_blocks_all_input(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(900.), px(700.)));
    d.settle();

    d.cx.simulate_input("before");
    d.settle();
    let (before, initial_threads) = d.cx.update(|_, cx| {
        let ws = d.ws.read(cx);
        (
            ws.composer.read(cx).value().to_string(),
            ws.projects[0].threads.len(),
        )
    });
    assert_eq!(before, "before");

    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| s.set_building_for_test(true, window, cx));
    });
    d.settle();

    assert!(
        d.cx.debug_bounds("rebuild-lock").is_some(),
        "rebuild lock overlay must be rendered"
    );

    assert!(d.cx.debug_bounds("rebuild-progress-bar").is_some());
    assert!(d.cx.debug_bounds("rebuild-current-Check").is_some());

    d.cx.simulate_input("during");
    d.cx.simulate_keystrokes("cmd-k cmd-n");
    d.cx.simulate_mouse_move(point(px(20.), px(20.)), None, Modifiers::none());
    d.cx.simulate_click(point(px(20.), px(20.)), Modifiers::none());
    d.settle();

    let (value_during, launcher_open, thread_count) = d.cx.update(|_, cx| {
        let s = d.ws.read(cx);
        (
            s.composer.read(cx).value().to_string(),
            s.launcher.open,
            s.projects[0].threads.len(),
        )
    });
    assert_eq!(value_during, "before");
    assert!(!launcher_open, "shortcuts must not open the launcher during rebuild");
    assert_eq!(thread_count, initial_threads, "shortcuts must not create a thread during rebuild");

    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| s.set_building_for_test(false, window, cx));
    });
    d.settle();

    assert!(
        d.read(|s| !s.is_rebuilding()),
        "rebuilding state must clear after rebuild finishes"
    );

    d.cx.simulate_input(" after");
    d.settle();
    let after = d.cx.update(|_, cx| {
        let s = d.ws.read(cx);
        s.composer.read(cx).value().to_string()
    });
    assert_eq!(after, "before after");

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A controlled installer pauses during compilation until the visible stage is verified.
#[gpui::test]
fn rebuild_shows_progress_before_the_installer_exits(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    sh(&project, &["git", "remote", "add", "origin", "https://github.com/blackmann/chat"]);
    let scripts = project.join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let installer = scripts.join("install-app.sh");
    std::fs::write(&installer, r#"#!/bin/sh
printf 'CHAT_BUILD_STAGE Compile\nBuilding [==>] 2/3: chat(bin)\r' >&2
wait_for_test() {
  count=0
  while [ ! -f "$1" ]; do
    count=$((count + 1))
    [ "$count" -lt 200 ] || exit 1
    sleep 0.1
  done
}
wait_for_test continue-build
printf 'CHAT_BUILD_STAGE Verify\n'
wait_for_test finish-build
"#).unwrap();
    std::fs::set_permissions(&installer, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut d = boot(cx, &config);
    d.settle();
    d.cx.simulate_input("keep my draft");
    d.act(|s, cx| {
        s.own_repo = Some(project.clone());
        cx.notify();
    });

    let button = d.cx.debug_bounds("install-update").unwrap();
    d.cx.simulate_click(button.center(), Modifiers::none());
    d.wait("live compilation stage", 10, |d| d.cx.debug_bounds("rebuild-current-Compile").is_some());
    std::fs::write(project.join("continue-build"), "").unwrap();
    d.wait("live verification stage", 10, |d| d.cx.debug_bounds("rebuild-current-Verify").is_some());
    std::fs::write(project.join("finish-build"), "").unwrap();
    d.wait("installer to finish", 10, |d| !d.read(|s| s.is_rebuilding()));
    assert!(d.read(|s| matches!(s.update_status, super::self_update::UpdateStatus::Deferred)));
    let restart = d.cx.debug_bounds("install-update").unwrap();
    d.cx.simulate_click(restart.center(), Modifiers::none());
    d.settle();
    assert!(d.cx.debug_bounds("restart-feedback").is_some());
    assert_eq!(d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).value()), "keep my draft");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Smart-focus notifications:
/// - Active visible thread plays the category sound (when `sound_when_focused` is on)
///   while suppressing duplicate OS banners and in-app toasts.
/// - Out-of-view threads (another thread, a non-Chat tab, or unfocused window) post
///   OS notifications, play distinct sounds for Done / Attention / Error, and render
///   clickable in-app toast cards that jump straight to the thread and clear on open/answer.
#[gpui::test]
fn smart_focus_notifications_sounds_and_toasts(cx: &mut TestAppContext) {
    use crate::settings::{NotificationKind, NotificationSound};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let _ = crate::notify::take_posted_for_test();
    let _ = crate::notify::take_sounds_for_test();
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(900.), px(700.)));
    d.settle();

    // 1. Active visible thread: plays Done chime (`Glass`), suppresses visual banner & toast.
    let mut first_id = 0usize;
    let mut first_gen = 0u64;
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.new_thread(&super::NewThread, window, cx);
            s.window_active = true;
            let t = s.current_thread_mut().unwrap();
            t.state = crate::model::ThreadState::Running;
            first_id = t.id;
            first_gen = t.session.as_ref().unwrap().generation;
            s.on_event(first_id, first_gen, crate::agent::Event::Text("All done.".into()), cx);
            s.on_event(
                first_id,
                first_gen,
                crate::agent::Event::TurnEnded(Ok(crate::agent::Stop::Finished)),
                cx,
            );
        });
    });
    d.settle();

    assert!(
        crate::notify::take_posted_for_test().is_empty(),
        "active visible thread must suppress duplicate OS banner"
    );
    assert!(
        !d.read(|s| s.has_toast_for(first_id)),
        "active visible thread must not show an in-app toast"
    );
    assert_eq!(
        crate::notify::take_sounds_for_test(),
        vec![NotificationSound::Bloom],
        "active visible thread still plays Done chime by default"
    );

    // Turning off `sound_when_focused` silences chimes on the active visible thread.
    d.act(|s, cx| {
        s.settings.sound_when_focused = Some(false);
        let t = s.current_thread_mut().unwrap();
        t.state = crate::model::ThreadState::Running;
        s.on_event(
            first_id,
            first_gen,
            crate::agent::Event::TurnEnded(Ok(crate::agent::Stop::Finished)),
            cx,
        );
    });
    assert!(crate::notify::take_sounds_for_test().is_empty());

    // 2. Background thread (while viewing a second thread): Done, Attention, and Error
    //    post OS banners, play their distinct sounds, and render clickable in-app toasts.
    let mut second_id = 0usize;
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.settings.sound_when_focused = None;
            s.new_thread(&super::NewThread, window, cx);
            s.window_active = true;
            second_id = s.current_thread().unwrap().id;
        });
    });
    d.settle();
    assert_ne!(first_id, second_id);

    // Background thread finishes -> Done banner + Glass sound + toast card.
    d.act(|s, cx| {
        let t = s.projects[s.project]
            .threads
            .iter_mut()
            .find(|t| t.id == first_id)
            .unwrap();
        t.state = crate::model::ThreadState::Running;
        s.on_event(
            first_id,
            first_gen,
            crate::agent::Event::Text("Background build finished.".into()),
            cx,
        );
        s.on_event(
            first_id,
            first_gen,
            crate::agent::Event::TurnEnded(Ok(crate::agent::Stop::Finished)),
            cx,
        );
    });
    d.settle();

    let posted = crate::notify::take_posted_for_test();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].thread, first_id);
    assert_eq!(posted[0].kind, NotificationKind::Done);
    assert!(posted[0].body.contains("Background build finished."));
    assert_eq!(
        crate::notify::take_sounds_for_test(),
        vec![NotificationSound::Bloom]
    );
    let toast_sel: &'static str =
        Box::leak(format!("notification-toast-{first_id}").into_boxed_str());
    assert!(
        d.cx.debug_bounds(toast_sel).is_some(),
        "background completion must render an in-app toast card"
    );

    // Background thread needs attention -> replaces toast in place, plays Ping, posts Attention banner.
    d.act(|s, cx| {
        let t = s.projects[s.project]
            .threads
            .iter_mut()
            .find(|t| t.id == first_id)
            .unwrap();
        t.state = crate::model::ThreadState::Running;
        s.on_event(
            first_id,
            first_gen,
            crate::agent::Event::Permission {
                id: 99,
                tool: "bash".into(),
                title: "Run deploy script".into(),
                kind: Some(crate::agent::Kind::Execute),
                answers: vec![crate::agent::Answer {
                    id: "allow".into(),
                    name: "Allow".into(),
                    allow: true,
                }],
            },
            cx,
        );
    });
    d.settle();

    let attn = crate::notify::take_posted_for_test();
    assert_eq!(attn.len(), 1);
    assert_eq!(attn[0].kind, NotificationKind::Attention);
    assert!(attn[0].body.contains("Needs permission: Run deploy script"));
    assert_eq!(
        crate::notify::take_sounds_for_test(),
        vec![NotificationSound::Pulse]
    );
    assert_eq!(
        d.read(|s| s.toasts.len()),
        1,
        "newer notification on the same thread must replace its toast in place"
    );

    // Clicking the in-app toast jumps straight to that background thread and clears the toast.
    let center = d.cx.debug_bounds(toast_sel).unwrap().center();
    d.cx.simulate_click(center, gpui::Modifiers::none());
    d.settle();
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().id),
        first_id,
        "clicking an in-app toast must open its thread"
    );
    assert!(
        !d.read(|s| s.has_toast_for(first_id)),
        "opening the thread must dismiss its toast"
    );

    // 3. Unfocused window (`window_active = false`) on Error -> posts Error banner + Basso sound,
    //    and category / master toggles selectively suppress events.
    d.act(|s, cx| {
        s.window_active = false;
        let t = s.current_thread_mut().unwrap();
        t.state = crate::model::ThreadState::Running;
        s.on_event(
            first_id,
            first_gen,
            crate::agent::Event::TurnEnded(Err(crate::agent::Failure::Other(
                "Rate limit exceeded".into(),
            ))),
            cx,
        );
    });
    d.settle();

    let err_posted = crate::notify::take_posted_for_test();
    assert_eq!(err_posted.len(), 1);
    assert_eq!(err_posted[0].kind, NotificationKind::Error);
    assert!(err_posted[0].body.contains("Rate limit exceeded"));
    assert_eq!(
        crate::notify::take_sounds_for_test(),
        vec![NotificationSound::Ember]
    );

    // Per-category toggle disables Attention while leaving Done active with a custom sound.
    d.act(|s, cx| {
        s.settings.set_category_flag(NotificationKind::Attention, false);
        s.settings.set_sound_for(NotificationKind::Done, NotificationSound::Hero);
        s.on_event(
            first_id,
            first_gen,
            crate::agent::Event::Ask {
                id: 2,
                message: "Muted attention?".into(),
                questions: Vec::new(),
            },
            cx,
        );
    });
    assert!(
        crate::notify::take_posted_for_test().is_empty()
            && crate::notify::take_sounds_for_test().is_empty(),
        "disabled Attention category must suppress both banner and sound"
    );

    d.act(|s, cx| {
        let t = s.current_thread_mut().unwrap();
        t.state = crate::model::ThreadState::Running;
        s.on_event(
            first_id,
            first_gen,
            crate::agent::Event::TurnEnded(Ok(crate::agent::Stop::Finished)),
            cx,
        );
    });
    assert_eq!(crate::notify::take_posted_for_test().len(), 1);
    assert_eq!(
        crate::notify::take_sounds_for_test(),
        vec![NotificationSound::Hero]
    );

    // Master switch disables everything.
    d.act(|s, cx| {
        s.settings.notifications = Some(false);
        let t = s.current_thread_mut().unwrap();
        t.state = crate::model::ThreadState::Running;
        s.on_event(
            first_id,
            first_gen,
            crate::agent::Event::TurnEnded(Ok(crate::agent::Stop::Finished)),
            cx,
        );
    });
    assert!(
        crate::notify::take_posted_for_test().is_empty()
            && crate::notify::take_sounds_for_test().is_empty(),
        "master notifications switch off must silence all banners and sounds"
    );

    // 4. Preferences exposes all OpenCode-style notification rows under Chat -> Notifications.
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.open_prefs(&super::OpenPreferences, window, cx);
            s.prefs_search.update(cx, |i, cx| i.set_value("notify", window, cx));
        });
    });
    d.settle();
    assert!(d.cx.debug_bounds("pref-row:Turn finished").is_some());
    assert!(d.cx.debug_bounds("pref-row:Needs attention").is_some());
    assert!(d.cx.debug_bounds("pref-row:Errors").is_some());

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Read-only permission prompts auto-approve by default, while mutating prompts
/// support Y/N/A keyboard shortcuts and per-thread Allow all.
#[gpui::test]
fn auto_approves_read_only_and_supports_allow_all_and_shortcuts(cx: &mut TestAppContext) {
    use crate::agent::{Answer, Event, Kind};
    use crate::model::{Block, ThreadState};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();

    let (tid, session_gen) = d.read(|s| {
        let t = s.current_thread().unwrap();
        (t.id, t.session.as_ref().map_or(0, |sess| sess.generation))
    });
    let answers = || {
        vec![
            Answer { id: "allow".into(), name: "Allow".into(), allow: true },
            Answer { id: "deny".into(), name: "Deny".into(), allow: false },
        ]
    };

    // 1. Read-only tool permission auto-approves immediately without waiting.
    d.act(|s, cx| {
        s.current_thread_mut().unwrap().state = ThreadState::Running;
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 1,
                tool: "read-1".into(),
                title: "Read Cargo.toml".into(),
                kind: Some(Kind::Read),
                answers: answers(),
            },
            cx,
        );
    });
    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.awaiting_user(), "read-only tool must auto-approve");
        assert!(matches!(
            t.blocks.last(),
            Some(Block::Permission(p)) if p.id == 1 && p.chosen.as_deref() == Some("Allow")
        ));
    });

    // 2. Execute tool prompts and can be approved via Enter on an empty composer,
    //    or via Y / N / A when workspace focus is active.
    d.act(|s, cx| {
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 2,
                tool: "bash-2".into(),
                title: "Run cargo test".into(),
                kind: Some(Kind::Execute),
                answers: answers(),
            },
            cx,
        );
    });
    assert!(d.read(|s| s.current_thread().unwrap().awaiting_user()));
    assert!(d.cx.debug_bounds("allow-all-2").is_some());
    d.keys("enter");
    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.awaiting_user());
        assert!(matches!(
            t.blocks.last(),
            Some(Block::Permission(p)) if p.id == 2 && p.chosen.as_deref() == Some("Allow")
        ));
    });

    // Focus the workspace root so single-letter Y / N / A shortcuts apply.
    let ws_focus = d.read(|s| s.focus.clone());
    d.cx.update(|window, _| ws_focus.focus(window));
    d.settle();

    d.act(|s, cx| {
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 3,
                tool: "bash-3".into(),
                title: "Run rm -rf".into(),
                kind: Some(Kind::Execute),
                answers: answers(),
            },
            cx,
        );
    });
    d.keys("n");
    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.awaiting_user());
        assert!(matches!(
            t.blocks.last(),
            Some(Block::Permission(p)) if p.id == 3 && p.chosen.as_deref() == Some("Deny")
        ));
    });

    // 3. Pressing `a` enables per-thread Allow all, approves pending cards, shows the badge,
    //    and auto-approves subsequent Execute prompts until disabled.
    d.act(|s, cx| {
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 4,
                tool: "bash-4".into(),
                title: "Run build".into(),
                kind: Some(Kind::Execute),
                answers: answers(),
            },
            cx,
        );
    });
    d.keys("a");
    assert!(d.read(|s| s.current_thread().unwrap().allow_all_permissions));
    assert!(d.cx.debug_bounds("composer-allow-all").is_some());

    d.act(|s, cx| {
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 5,
                tool: "bash-5".into(),
                title: "Run clippy".into(),
                kind: Some(Kind::Execute),
                answers: answers(),
            },
            cx,
        );
    });
    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.awaiting_user(), "allow_all_permissions must auto-approve Execute");
        assert!(matches!(
            t.blocks.last(),
            Some(Block::Permission(p)) if p.id == 5 && p.chosen.as_deref() == Some("Allow")
        ));
    });

    // Clicking the composer Allow all pill turns it off.
    let pill = d.cx.debug_bounds("composer-allow-all").unwrap();
    d.cx.simulate_click(pill.center(), Modifiers::none());
    d.settle();
    assert!(!d.read(|s| s.current_thread().unwrap().allow_all_permissions));

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Snow renders hitlessly over the chat column, records composer rim bounds,
/// and can be toggled via ToggleSnow while persisting to settings.json.
#[gpui::test]
fn snow_renders_hitlessly_and_toggle_persists_setting(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(900.), px(700.)));
    d.settle();

    assert!(!d.read(|s| s.snow_on()), "snow is disabled by default");
    assert!(
        d.read(|s| s.anchors.borrow().contains_key("composer-box")),
        "composer bounds are recorded for the snowbank"
    );
    assert!(
        d.cx.debug_bounds("hide-snow").is_none(),
        "hide-snow pill is not rendered in the chat pane"
    );

    d.cx.dispatch_action(super::ToggleSnow);
    d.settle();

    assert!(d.read(|s| s.snow_on()), "ToggleSnow enables snow");
    let saved: crate::settings::Settings =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved.snow, Some(true));

    d.cx.dispatch_action(super::ToggleSnow);
    d.settle();
    assert!(!d.read(|s| s.snow_on()), "ToggleSnow disables snow again");

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Allow git push and PRs defaults on, renders on the Agents preferences page,
/// persists to settings.json, and reconnects idle threads so the updated
/// session instructions take effect right away.
#[gpui::test]
fn git_push_pr_preference_persists_and_reconnects_idle_thread(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(900.), px(700.)));
    d.settle();

    assert!(
        !d.read(|s| s.allow_git_push_pr_on()),
        "Allow git push and PRs is disabled by default"
    );

    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.new_thread(&super::NewThread, window, cx);
            s.open_prefs(&super::OpenPreferences, window, cx);
            s.prefs_section = super::preferences::Section::Agents;
            cx.notify();
        });
    });
    d.settle();

    assert!(
        d.cx.debug_bounds("pref-git-push-pr").is_some(),
        "Agents preferences page renders the Allow git push and PRs switch"
    );
    let gen_before = d.read(|s| s.current_thread().unwrap().session.as_ref().unwrap().generation);

    d.act(|s, cx| s.set_allow_git_push_pr(true, cx));
    assert!(d.read(|s| s.allow_git_push_pr_on()));
    let saved: crate::settings::Settings =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved.allow_git_push_pr, Some(true));

    let gen_after = d.read(|s| s.current_thread().unwrap().session.as_ref().unwrap().generation);
    assert!(
        gen_after > gen_before,
        "toggling Allow git push and PRs reconnects the idle thread with updated launch options"
    );

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Codebase indexer defaults on, renders on the Agents preferences page,
/// persists to settings.json, reconnects idle threads, and drives both the
/// Context/Budget side panel status row and Workspace index/P-Stack actions.
#[gpui::test]
fn codebase_indexer_preference_side_panel_and_actions(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(900.), px(700.)));
    d.settle();

    assert!(
        d.read(|s| s.codebase_indexer_on()),
        "Codebase indexer is enabled by default"
    );
    assert!(
        d.cx.debug_bounds("codebase-index-eligible").is_none()
            && d.cx.debug_bounds("codebase-index-stale").is_none()
            && d.cx.debug_bounds("codebase-index-fresh").is_none(),
        "small Skip repo renders nothing in the Context side panel"
    );

    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.new_thread(&super::NewThread, window, cx);
            s.composer
                .update(cx, |input, cx| input.set_value("twice", window, cx));
            s.start_pstack_phase(crate::pstack::PStackPhase::Plan, window, cx);
        });
    });
    d.settle();
    let plan_prompt = d
        .cx
        .update(|_, cx| ws.read(cx).composer.read(cx).value().to_string());
    assert!(
        plan_prompt.contains("Ranked codebase context:") && plan_prompt.contains("util.rs"),
        "Plan uses prompt_for_project with composer text as query: {plan_prompt}"
    );

    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.start_pstack_phase(crate::pstack::PStackPhase::Polish, window, cx);
        });
    });
    d.settle();
    let polish_prompt = d
        .cx
        .update(|_, cx| ws.read(cx).composer.read(cx).value().to_string());
    assert!(
        polish_prompt.contains("Diff summary:") && polish_prompt.contains("src/main.rs"),
        "Polish uses prompt_for_project with L2 diff summary: {polish_prompt}"
    );

    // Add 25 source files and commit so cached_evaluate_project observes a fresh HEAD.
    for i in 0..25 {
        std::fs::write(project.join(format!("src/extra_{i}.rs")), "pub fn extra() {}\n").unwrap();
    }
    sh(&project, &["git", "add", "."]);
    sh(
        &project,
        &[
            "git",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "grow repo",
        ],
    );
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.side = super::Side::Budget;
            cx.notify();
            let _ = window;
        });
    });
    d.wait("codebase index row", 30, |d| {
        d.cx.debug_bounds("codebase-index-eligible").is_some()
    });
    assert!(
        d.cx.debug_bounds("codebase-index-eligible").is_some()
            && d.cx.debug_bounds("codebase-index-action").is_some()
            && d.cx.debug_bounds("codebase-index-fresh").is_none(),
        "Eligible repo shows status and Index Codebase button near Token Depletion / Compact & Continue"
    );

    // Non-blank thread triggers a fresh thread when invoking index_codebase or update_codebase_index.
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            let thread = s.current_thread_mut().unwrap();
            thread
                .blocks
                .push(crate::model::Block::User(crate::model::Message::now("existing")));
            let before_count = s.current_project().threads.len();
            s.index_codebase(window, cx);
            assert_eq!(s.current_project().threads.len(), before_count + 1);
        });
    });
    d.settle();
    let index_seeded = d
        .cx
        .update(|_, cx| ws.read(cx).composer.read(cx).value().to_string());
    assert!(index_seeded.contains(".codebase-indexer/docs/"));

    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            let thread = s.current_thread_mut().unwrap();
            thread
                .blocks
                .push(crate::model::Block::User(crate::model::Message::now("existing")));
            let before_count = s.current_project().threads.len();
            s.update_codebase_index(window, cx);
            assert_eq!(s.current_project().threads.len(), before_count + 1);
        });
    });
    d.settle();
    let update_seeded = d
        .cx
        .update(|_, cx| ws.read(cx).composer.read(cx).value().to_string());
    assert!(update_seeded.contains("Update existing index docs"));

    // Create .codebase-indexer/docs/ and commit so Fresh pill (no button) shows.
    std::fs::create_dir_all(project.join(".codebase-indexer/docs")).unwrap();
    std::fs::write(
        project.join(".codebase-indexer/docs/architecture.md"),
        "# Architecture\n",
    )
    .unwrap();
    sh(&project, &["git", "add", "."]);
    sh(
        &project,
        &[
            "git",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "indexed",
        ],
    );
    d.act(|_, cx| cx.notify());
    assert!(
        d.cx.debug_bounds("codebase-index-fresh").is_some(),
        "Fresh indexed repo shows status pill"
    );

    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.open_prefs(&super::OpenPreferences, window, cx);
            s.prefs_section = super::preferences::Section::Agents;
            cx.notify();
        });
    });
    d.settle();
    assert!(
        d.cx.debug_bounds("pref-codebase-indexer").is_some(),
        "Agents preferences page renders the Codebase indexer switch"
    );
    let gen_before = d.read(|s| s.current_thread().unwrap().session.as_ref().unwrap().generation);
    d.act(|s, cx| s.set_codebase_indexer(false, cx));
    assert!(!d.read(|s| s.codebase_indexer_on()));
    let saved: crate::settings::Settings =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved.codebase_indexer, Some(false));
    let gen_after = d.read(|s| s.current_thread().unwrap().session.as_ref().unwrap().generation);
    assert!(
        gen_after > gen_before,
        "toggling Codebase indexer reconnects the idle thread"
    );
    d.cx.update(|_, cx| {
        ws.update(cx, |s, cx| {
            assert!(
                s.codebase_index_row(cx).is_none(),
                "disabling Codebase indexer hides the side panel status row"
            );
        });
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Skill labels are canvas-drawn, so they have no intrinsic width. Even without
/// a Codex policy action beside them, the catalog row must claim the available
/// sidebar width for the text canvas to truncate naturally.
#[gpui::test]
fn skills_catalog_rows_fill_available_width_without_policy_controls(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let skill = project.join(".agents/skills/long-fixture-skill/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: a-very-long-fixture-skill-name-that-needs-an-end-ellipsis\ndescription: UI fixture skill\n---\n\nUse the test fixture skill.\n",
    )
    .unwrap();

    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(900.), px(700.)));
    d.settle();
    d.keys("cmd-5");
    d.wait("the non-Codex skill catalog", 10, |d| {
        d.read(|s| s.skills.contains_key(&Some(project.clone())))
            && d.cx.debug_bounds("catalog-skill-row").is_some()
    });

    let row =
        d.cx.debug_bounds("catalog-skill-row")
            .expect("the catalog skill item is drawn");
    assert!(
        row.size.width > px(180.),
        "the catalog item fills the sidebar even without a policy action"
    );
    assert!(
        d.cx.debug_bounds("catalog-skill-policy").is_none(),
        "a non-Codex agent does not render policy controls"
    );

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Skills policy is a project default, not a retroactive edit to existing
/// conversations. The measured input comparison also has to be a real pair of
/// read-only Codex-adapter launches, rather than a catalog estimate.
#[gpui::test]
fn skills_policy_snapshots_and_measured_input_use_real_ui_actions(cx: &mut TestAppContext) {
    use super::skill_usage::{InputImpact, MeasurementState};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let base = project.parent().unwrap();
    let skill = project.join(".agents/skills/e2e-skill/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: e2e-skill\ndescription: UI fixture skill\n---\n\nUse the test fixture skill.\n",
    )
    .unwrap();
    let skill = std::fs::canonicalize(&skill).unwrap();

    // The command name deliberately identifies as Codex, but the executable
    // is only a local wrapper around the checked-in ACP fixture.
    let adapter = base.join("codex-acp");
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    std::fs::write(&adapter, "#!/bin/sh\nexec python3 \"$@\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&adapter).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&adapter, permissions).unwrap();
    }
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({
            "projects": [project.clone()],
            "agents": [{ "name": "Codex fixture", "command": adapter, "args": [mock] }],
        })
        .to_string(),
    )
    .unwrap();

    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(1440.), px(1100.)));
    d.settle();
    d.keys("cmd-5");
    d.wait("the fixture skill catalog", 10, |d| {
        d.read(|s| s.skills.contains_key(&Some(project.clone())))
    });
    d.act(|s, cx| {
        let catalog = s
            .skills
            .get_mut(&Some(project.clone()))
            .expect("opening Skills discovers the project catalog");
        catalog.retain(|entry| entry.path == skill);
        cx.notify();
    });

    // A completed regular turn makes the project's skill appear in the real
    // history section, so this clicks the loaded-policy action, not a helper.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer
                .update(cx, |c, cx| c.set_value("Use $e2e-skill", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    d.wait("the fixture skill turn", 10, |d| {
        d.read(|s| {
            s.current_thread()
                .is_some_and(|thread| !thread.state.busy() && !thread.blocks.is_empty())
        })
    });
    let original_id = d.read(|s| s.current_thread().unwrap().id);

    if !d.read(|s| s.side_open && s.side == super::Side::Skills) {
        d.keys("cmd-5");
    }
    d.wait("the loaded skill policy", 10, |d| {
        d.cx.debug_bounds("loaded-skill-policy").is_some()
            && d.cx.debug_bounds("loaded-skill-row").is_some()
    });
    let loaded_row = d.cx.debug_bounds("loaded-skill-row").unwrap();
    let disable = d.cx.debug_bounds("loaded-skill-policy").unwrap();
    assert!(
        loaded_row.size.width > px(150.),
        "the loaded item fills the width left of its optional policy action"
    );
    assert!(
        (loaded_row.right() + px(8.) - disable.left()).abs() <= px(1.),
        "the loaded item leaves only its existing right margin before the policy action"
    );
    d.cx.simulate_click(disable.center(), Modifiers::none());
    d.settle();
    assert_eq!(
        d.read(|s| s.settings.disabled_skills_for(&project)),
        vec![skill.clone()],
        "the clicked project policy is saved as a canonical skill path"
    );
    assert!(
        d.read(|s| s.current_thread().unwrap().disabled_skills.is_empty()),
        "the original/resumed conversation keeps its pre-policy snapshot"
    );

    let new_thread = d.cx.debug_bounds("sidebar-new-thread").unwrap();
    d.cx.simulate_click(new_thread.center(), Modifiers::none());
    d.settle();
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().disabled_skills.clone()),
        vec![skill.clone()],
        "New Thread takes the disabled-skill policy snapshot"
    );

    if !d.read(|s| s.side_open && s.side == super::Side::Skills) {
        d.keys("cmd-5");
    }
    d.wait("the enabled input-impact button", 10, |d| {
        d.read(|s| s.side_open && s.side == super::Side::Skills)
            && d.cx.debug_bounds("measure-skill-input-impact").is_some()
            && d.read(|s| s.measurement_key().is_some())
    });
    let measure = d.cx.debug_bounds("measure-skill-input-impact").unwrap();
    d.cx.simulate_click(measure.center(), Modifiers::none());
    d.settle();
    assert!(
        d.read(|s| matches!(
            s.skill_measurement,
            MeasurementState::Running { .. }
                | MeasurementState::Result(_)
                | MeasurementState::Failed(_)
        )),
        "the enabled measurement button starts a disposable probe"
    );
    d.wait("the paired Codex measurement", 30, |d| {
        d.read(|s| {
            matches!(
                s.skill_measurement,
                MeasurementState::Result(_) | MeasurementState::Failed(_)
            )
        })
    });
    d.read(|s| match &s.skill_measurement {
        MeasurementState::Result(comparison) => {
            assert_eq!(comparison.baseline.input, 330);
            assert_eq!(comparison.changed.input, 190);
            assert_eq!(comparison.impact, InputImpact::Lower(140));
        }
        MeasurementState::Failed(error) => panic!("the read-only paired probe failed: {error:?}"),
        MeasurementState::Idle | MeasurementState::Running { .. } => {
            unreachable!("the wait requires a terminal measurement state")
        }
    });

    assert!(d.read(|s| s.side_open && s.side == super::Side::Skills));
    let catalog_row =
        d.cx.debug_bounds("catalog-skill-row")
            .expect("the catalog skill item remains drawn");
    let enable =
        d.cx.debug_bounds("catalog-skill-policy")
            .expect("the disabled catalog skill has an enable action");
    assert!(
        catalog_row.size.width > px(150.),
        "the catalog item fills the width left of its optional policy action"
    );
    assert!(
        (catalog_row.right() + px(8.) - enable.left()).abs() <= px(1.),
        "the catalog item leaves only its existing right margin before the policy action"
    );
    d.cx.simulate_click(enable.center(), Modifiers::none());
    d.settle();
    assert!(
        d.read(|s| s.settings.disabled_skills_for(&project).is_empty()),
        "re-enabling through the catalog clears the project default"
    );
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().disabled_skills.clone()),
        vec![skill.clone()],
        "a policy change does not rewrite the already-created new chat"
    );

    // Make this snapshot-owning thread non-blank before clicking New Thread
    // again; the next one must pick up the enabled default.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer
                .update(cx, |c, cx| c.set_value("Use $e2e-skill again", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    d.wait("the snapshot thread turn", 30, |d| {
        d.read(|s| {
            s.current_thread()
                .is_some_and(|thread| !thread.state.busy())
        })
    });
    let new_thread = d.cx.debug_bounds("sidebar-new-thread").unwrap();
    d.cx.simulate_click(new_thread.center(), Modifiers::none());
    d.settle();
    assert!(
        d.read(|s| s.current_thread().unwrap().disabled_skills.is_empty()),
        "future chats use the re-enabled default"
    );

    d.act(|s, cx| {
        let original = s
            .current_project()
            .threads
            .iter()
            .position(|thread| thread.id == original_id)
            .unwrap();
        s.select_thread(original, cx);
        s.save_now();
    });
    assert!(
        d.read(|s| s.current_thread().unwrap().disabled_skills.is_empty()),
        "resuming the original chat still retains its original enabled snapshot"
    );
    let settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert!(
        settings
            .get("project_disabled_skills")
            .is_none_or(|value| value.as_object().is_none_or(|entries| entries.is_empty())),
        "the enabled policy persists to settings"
    );
    let _ = std::fs::remove_dir_all(base);
}

/// Projects, their add action, and Settings now live together with threads in
/// one sidebar. Hiding it must return its full width to the chat canvas, while
/// the keyboard route to Settings stays available.
#[gpui::test]
fn unified_sidebar_switches_projects_and_keeps_settings_available_when_hidden(
    cx: &mut TestAppContext,
) {
    use crate::model::{Block, Message};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let second_project = project.parent().unwrap().join("second-project");
    std::fs::create_dir_all(&second_project).unwrap();
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    let settings = serde_json::json!({
        "projects": [project.clone(), second_project],
        "agents": [{ "name": "Mock", "command": "python3", "args": [mock] }],
    });
    std::fs::write(config.join("settings.json"), settings.to_string()).unwrap();
    let mut d = boot(cx, &config);
    d.act(|s, _| {
        s.current_thread_mut()
            .unwrap()
            .blocks
            .push(Block::User(Message {
                text: "A visible prompt gives the transcript a measurable canvas.".into(),
                at: None,
            }));
    });
    d.cx.simulate_resize(gpui::size(px(1100.), px(800.)));
    d.settle();

    assert_eq!(
        d.read(|s| s.project),
        1,
        "the fixture opens its real project, with Chats at index zero"
    );
    assert_eq!(d.read(|s| s.projects[0].name.to_string()), "Chats");

    let sidebar =
        d.cx.debug_bounds("unified-sidebar")
            .expect("threads, projects, and settings share a sidebar");
    let chats =
        d.cx.debug_bounds("sidebar-project-0")
            .expect("the default Chats project is in the unified sidebar");
    let current =
        d.cx.debug_bounds("sidebar-project-1")
            .expect("the configured project is in the unified sidebar");
    let settings =
        d.cx.debug_bounds("open-prefs")
            .expect("Settings is a footer action in the unified sidebar");
    let add =
        d.cx.debug_bounds("add-project")
            .expect("the compact project add action is drawn");
    let title_toggle =
        d.cx.debug_bounds("toggle-side")
            .expect("the titlebar side toggle is drawn");
    let footer_toggle =
        d.cx.debug_bounds("toggle-threads")
            .expect("the status-bar sidebar toggle is drawn");

    for (name, bounds) in [
        ("Chats", chats),
        ("current project", current),
        ("Settings", settings),
        ("add project", add),
    ] {
        assert!(
            bounds.left() >= sidebar.left()
                && bounds.right() <= sidebar.right()
                && bounds.top() >= sidebar.top()
                && bounds.bottom() <= sidebar.bottom(),
            "{name} should sit inside the unified sidebar: {bounds:?} / {sidebar:?}"
        );
    }
    assert_eq!(add.size.width, px(24.));
    assert_eq!(add.size.height, px(24.));
    for (name, bounds) in [
        ("titlebar toggle", title_toggle),
        ("status-bar toggle", footer_toggle),
    ] {
        assert_eq!(bounds.size.width, px(28.), "{name} has a uniform width");
        assert_eq!(bounds.size.height, px(28.), "{name} has a uniform height");
    }

    let first_project =
        d.cx.debug_bounds("sidebar-project-1")
            .expect("the first folder project is drawn");
    let second_project =
        d.cx.debug_bounds("sidebar-project-2")
            .expect("the second folder project is drawn");
    let drag_to = point(second_project.center().x, second_project.bottom() - px(4.));
    d.cx.simulate_mouse_move(first_project.center(), None, Modifiers::none());
    d.cx.simulate_mouse_down(first_project.center(), MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_move(
        first_project.center() + point(px(0.), px(10.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    d.settle();
    d.cx.simulate_mouse_move(drag_to, MouseButton::Left, Modifiers::none());
    d.settle();
    d.cx.simulate_mouse_up(drag_to, MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(
        d.read(|s| s
            .projects
            .iter()
            .map(|p| p.name.to_string())
            .collect::<Vec<_>>()),
        ["Chats", "second-project", "demo"],
        "dropping a folder project below its neighbor reorders it without moving Chats"
    );

    // A quick direct drag has only one movement after mouse-down. It must
    // still set its slot before the drop event, as this is how a person can
    // reorder adjacent projects without pausing over an intermediate point.
    let demo =
        d.cx.debug_bounds("sidebar-project-2")
            .expect("the moved project is drawn at its new position");
    let second_project =
        d.cx.debug_bounds("sidebar-project-1")
            .expect("the adjacent project remains a drop target");
    let quick_drop = point(second_project.center().x, second_project.top() + px(4.));
    d.cx.simulate_mouse_move(demo.center(), None, Modifiers::none());
    d.cx.simulate_mouse_down(demo.center(), MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_move(quick_drop, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(quick_drop, MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(
        d.read(|s| s
            .projects
            .iter()
            .map(|p| p.name.to_string())
            .collect::<Vec<_>>()),
        ["Chats", "demo", "second-project"],
        "a one-move drag reorders adjacent folder projects"
    );
    assert_eq!(
        d.read(|s| {
            s.settings
                .projects
                .iter()
                .map(|entry| {
                    entry
                        .path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>()
        }),
        ["demo", "second-project"],
        "the reordered folder projects are saved in their displayed order"
    );

    d.cx.simulate_click(chats.center(), Modifiers::none());
    d.settle();
    assert_eq!(
        d.read(|s| s.project),
        0,
        "clicking Chats selects its project"
    );

    let current =
        d.cx.debug_bounds("sidebar-project-1")
            .expect("the real project remains selectable");
    d.cx.simulate_click(current.center(), Modifiers::none());
    d.settle();
    assert_eq!(
        d.read(|s| s.project),
        1,
        "clicking the project row switches back"
    );

    let settings =
        d.cx.debug_bounds("open-prefs")
            .expect("the Settings footer remains after switching projects");
    d.cx.simulate_click(settings.center(), Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.prefs_open), "the footer opens Preferences");
    d.keys("escape");

    let expanded_sidebar = d
        .cx
        .debug_bounds("unified-sidebar")
        .expect("expanded sidebar is drawn");
    let canvas_with_sidebar = d.read(|s| s.transcript.bounds().size.width);
    assert!(
        canvas_with_sidebar > px(0.),
        "a visible prompt should create a measurable transcript canvas"
    );
    d.keys("cmd-b");
    assert!(
        !d.read(|s| s.threads_open),
        "⌘B collapses the unified sidebar into the folder strip"
    );
    d.cx.executor().advance_clock(Duration::from_millis(280));
    d.settle();
    let collapsed_sidebar = d
        .cx
        .debug_bounds("unified-sidebar")
        .expect("collapsed folder strip remains drawn");
    assert_eq!(
        collapsed_sidebar.size.width,
        px(super::ui::RAIL),
        "collapsing snaps the sidebar down to the folder strip width"
    );
    assert!(
        expanded_sidebar.size.width >= collapsed_sidebar.size.width + px(140.),
        "collapsing frees the expanded sidebar width: {expanded_sidebar:?} -> {collapsed_sidebar:?}"
    );
    let canvas_without_sidebar = d.read(|s| s.transcript.bounds().size.width);
    assert!(
        canvas_without_sidebar > canvas_with_sidebar,
        "collapsing the sidebar grows the transcript canvas up to its prose cap: {canvas_with_sidebar:?} -> {canvas_without_sidebar:?}"
    );

    // Clicking a folder icon in the collapsed strip opens its floating thread flyout.
    let collapsed_project = d
        .cx
        .debug_bounds("sidebar-project-1")
        .expect("collapsed folder icon is drawn");
    d.cx.simulate_click(collapsed_project.center(), Modifiers::none());
    d.settle();
    assert!(
        d.read(|s| s.rail_flyout == Some((1, true))),
        "clicking a collapsed folder icon opens its pinned thread flyout"
    );

    d.keys("cmd-,");
    assert!(
        d.read(|s| s.prefs_open),
        "⌘, still opens Preferences while the sidebar is hidden"
    );
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Removing a folder project is a reversible sidebar/configuration change: it
/// falls back to Chats, keeps the live project object available to re-add, and
/// does not erase unrelated unavailable configuration entries.
#[gpui::test]
fn remove_project_from_sidebar_is_reversible_and_persists(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let missing = project.parent().unwrap().join("offline-project");
    let extra = project.parent().unwrap().join("extra-root");
    std::fs::create_dir_all(&extra).unwrap();
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({
            "projects": [
                { "path": project.clone(), "name": "Pinned demo", "folders": [extra.clone()] },
                missing.clone()
            ],
            "agents": [{ "name": "Mock", "command": "python3", "args": [mock] }],
        })
        .to_string(),
    )
    .unwrap();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(900.), px(700.)));
    d.settle();

    d.act(|s, _| {
        let thread = s
            .current_thread_mut()
            .expect("the opened project has a thread");
        thread.title = "Recovered sidebar thread".into();
        thread
            .blocks
            .push(Block::User(Message::now("This survives sidebar removal.")));
        s.save_now();
    });
    assert!(
        d.read(|s| {
            let Some(store) = &s.store else { return false };
            crate::store::search(
                store.path(),
                &crate::store::search_key(&s.projects[1]),
                "survives",
            )
            .is_ok_and(|matches| !matches.is_empty())
        }),
        "the fixture's thread content is saved before sidebar removal"
    );

    let original_threads = d.read(|s| {
        s.projects[1]
            .threads
            .iter()
            .map(|thread| thread.id)
            .collect::<Vec<_>>()
    });
    let selected =
        d.cx.debug_bounds("sidebar-project-1")
            .expect("the folder project is shown");
    d.cx.simulate_mouse_move(selected.center(), None, Modifiers::none());
    d.cx.simulate_mouse_down(selected.center(), MouseButton::Right, Modifiers::none());
    d.cx.simulate_mouse_up(selected.center(), MouseButton::Right, Modifiers::none());
    d.settle();
    let ws = d.ws.clone();
    let menu_labels = d.cx.update(|_, cx| {
        ws.read(cx)
            .popup
            .clone()
            .map(|menu| menu.read(cx).labels(cx).0)
    });
    assert_eq!(
        menu_labels,
        Some(vec![
            "Rename…".into(),
            "Add folder…".into(),
            "Remove from sidebar".into()
        ]),
        "the project menu exposes the reversible removal action"
    );
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        let menu = ws
            .read(cx)
            .popup
            .clone()
            .expect("the project menu remains open");
        menu.read(cx).focus_handle(cx).focus(window);
    });
    d.keys("down down down enter");

    assert_eq!(
        d.read(|s| s.project),
        0,
        "removing the selected project falls back to Chats"
    );
    assert!(
        d.read(|s| !s.project_visible(1)),
        "the removed folder is no longer in the sidebar"
    );
    assert_eq!(
        d.read(|s| s
            .settings
            .projects
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>()),
        vec![missing.clone()],
        "the removed project is omitted, while an unavailable configured project is preserved"
    );

    // Notification and dashboard routes use select_project too. Selecting a
    // still-live hidden project is an intentional reveal, not an invisible
    // workspace switch.
    d.act(|s, cx| s.select_project(1, cx));
    assert!(
        d.read(|s| s.project_visible(1)),
        "a global project selection reveals it again"
    );
    assert_eq!(
        d.read(|s| s
            .settings
            .projects
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>()),
        vec![project.clone(), missing.clone()],
        "an intentional reveal is persisted"
    );
    d.act(|s, cx| s.remove_project(1, cx));

    d.act(|s, cx| {
        s.add_project_path(project.clone(), cx);
        s.save_projects().unwrap();
    });
    assert_eq!(
        d.read(|s| s.project),
        1,
        "re-adding a hidden folder selects it"
    );
    assert_eq!(
        d.read(|s| s.projects[1]
            .threads
            .iter()
            .map(|thread| thread.id)
            .collect::<Vec<_>>()),
        original_threads,
        "same-run re-add uses the existing project and leaves its sessions alone"
    );

    d.act(|s, cx| s.remove_project(1, cx));
    drop(d);

    let mut d = boot(cx, &config);
    assert_eq!(
        d.read(|s| s.projects.len()),
        1,
        "a new workspace honors the saved sidebar removal"
    );
    assert_eq!(
        d.read(|s| s
            .settings
            .projects
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>()),
        vec![missing],
        "reopening keeps unavailable entries rather than silently dropping them"
    );
    d.act(|s, cx| s.add_project_path(project.clone(), cx));
    assert!(
        d.read(|s| {
            s.current_thread().is_some_and(|thread| {
                thread.title == "Recovered sidebar thread"
                    && thread.blocks.iter().any(|block| matches!(block, Block::User(message) if message.text == "This survives sidebar removal."))
            })
        }),
        "adding the folder after restart reloads its saved title and transcript rather than a new project"
    );
    assert_eq!(d.read(|s| s.current_project().name.clone()), "Pinned demo");
    assert_eq!(d.read(|s| s.current_project().folders.clone()), vec![extra]);
    assert!(
        d.read(|s| s.settings.removed_projects.is_empty()),
        "re-adding a project clears its archived sidebar metadata"
    );
    drop(d);
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn new_thread_does_not_reuse_a_blank_with_an_old_skill_policy(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let skill = project.join("SKILL.md");
    let mut d = boot(cx, &config);
    d.settle();

    let old = d.read(|s| s.current_thread().expect("boot creates a blank thread").id);
    d.act(|s, cx| {
        s.settings.set_skill_disabled(&project, &skill, true);
        s.start_thread(cx);
    });

    let expected = d.read(|s| s.settings.disabled_skills_for(&project));
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().disabled_skills.clone()),
        expected
    );
    assert_ne!(
        d.read(|s| s.current_thread().unwrap().id),
        old,
        "the old blank remains untouched"
    );
    assert!(
        d.read(|s| s
            .current_project()
            .threads
            .iter()
            .any(|thread| thread.id == old
                && thread.is_blank()
                && thread.disabled_skills.is_empty())),
        "the blank created before the policy change is retained with its original snapshot"
    );
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Preferences keeps one reversible pointer transition, but keyboard routes
/// remain immediate and always return focus to the composer on dismissal.
#[gpui::test]
fn preferences_pointer_lifecycle_preserves_focus_and_reopens_cleanly(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);

    let settings = d.cx.debug_bounds("open-prefs").expect("Settings is drawn");
    let sidebar =
        d.cx.debug_bounds("unified-sidebar")
            .expect("the sidebar is drawn");
    let footer =
        d.cx.debug_bounds("toggle-threads")
            .expect("the footer is drawn");
    d.cx.simulate_click(settings.center(), Modifiers::none());
    d.settle();
    assert!(
        d.read(|s| s.prefs_open && !s.prefs_exiting && s.prefs_motion == !crate::motion::reduced())
    );
    assert_eq!(
        d.cx.debug_bounds("unified-sidebar"),
        Some(sidebar),
        "the absolute modal host does not relayout the sidebar"
    );
    assert_eq!(
        d.cx.debug_bounds("toggle-threads"),
        Some(footer),
        "the absolute modal host does not relayout the footer"
    );

    d.keys("escape");
    assert!(
        d.read(|s| !s.prefs_open && !s.prefs_exiting),
        "Escape closes immediately even after a pointer-opened dialog"
    );
    let ws = d.ws.clone();
    let composer_focused = d.cx.update(|window, cx| {
        ws.read(cx)
            .composer
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    });
    assert!(
        composer_focused,
        "dismissal restores the composer focus immediately"
    );

    // A pointer open is animated, while the keyboard route stays immediate.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.open_prefs_from_click(true, window, cx)));
    d.settle();
    assert!(
        d.read(|s| s.prefs_open && !s.prefs_exiting && s.prefs_motion == !crate::motion::reduced())
    );

    let scrim =
        d.cx.debug_bounds("prefs-scrim")
            .expect("the modal scrim is drawn");
    d.cx.simulate_click(
        point(scrim.left() + px(4.), scrim.top() + px(4.)),
        Modifiers::none(),
    );
    d.settle();
    assert!(
        d.read(|s| !s.prefs_open && s.prefs_exiting == !crate::motion::reduced()),
        "pointer dismissal retains only the inert fade-out"
    );
    let ws = d.ws.clone();
    d.cx.update(|window, cx| ws.update(cx, |s, cx| s.open_prefs_from_click(true, window, cx)));
    d.settle();
    assert!(
        d.read(|s| s.prefs_open && !s.prefs_exiting),
        "a new open cancels the prior exit generation"
    );

    d.keys("escape");
    d.keys("cmd-,");
    assert!(
        d.read(|s| s.prefs_open && !s.prefs_exiting && !s.prefs_motion),
        "keyboard reopening is immediate and supersedes every prior exit"
    );
    let scrim =
        d.cx.debug_bounds("prefs-scrim")
            .expect("the immediate scrim is drawn");
    assert!(
        scrim.left() <= sidebar.left()
            && scrim.right() >= footer.right()
            && scrim.top() <= sidebar.top()
            && scrim.bottom() >= footer.bottom(),
        "the scrim covers the whole workspace"
    );
    let dialog =
        d.cx.debug_bounds("preferences-dialog")
            .expect("the immediate dialog is drawn");
    assert_eq!(
        dialog.size,
        gpui::size(px(930.), px(640.)),
        "the modal keeps its viewport-relative sizing outside the motion wrapper"
    );

    d.act(|s, cx| s.set_side_open(false, false, cx));
    d.act(|s, cx| s.set_side_open(true, false, cx));
    assert!(
        d.read(|s| s.side_open && s.side_motion.is_none()),
        "immediate panel activation opens without an entrance"
    );

    d.act(|s, cx| s.set_side_open(false, false, cx));
    d.act(|s, cx| s.set_side_open(true, true, cx));
    if !crate::motion::reduced() {
        let pointer_motion = d.read(|s| s.side_motion.expect("animated open records its action").id());
        d.act(|s, cx| s.set_side_open(true, true, cx));
        assert_eq!(
            d.read(|s| s
                .side_motion
                .expect("repeated open retains its action")
                .id()),
            pointer_motion,
            "reparenting or another open cannot replay a panel entrance"
        );
    }
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn drives_code_review_with_rust_analyzer(cx: &mut TestAppContext) {
    let env = crate::agent::shell_path();
    let Some(ra) = crate::lsp::which("rust-analyzer", env.as_deref()).filter(|p| !crate::lsp::proxy_missing(p)) else {
        eprintln!("rust-analyzer isn't installed; skipping");
        return;
    };
    eprintln!("using {}", ra.display());
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let main_rs = project.join("src/main.rs");
    let util_rs = project.join("src/util.rs");
    let main_src = LineSource::File(main_rs.clone());

    // ── Opening a file starts the server; the header follows it. ──────────────
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    let first = d.read(|s| s.lsp_badge(&main_rs).map(|b| b.text.to_string()));
    eprintln!("badge on open: {first:?}");
    assert!(first.as_deref().is_some_and(|b| b.starts_with("rust-analyzer")), "{first:?}");
    let mut seen = Vec::new();
    d.wait("rust-analyzer to be ready", 240, |d| {
        let badge = d.read(|s| s.lsp_badge(&main_rs).map(|b| (b.text.to_string(), b.warn)));
        if let Some((text, warn)) = &badge {
            assert!(!warn, "server trouble: {text}");
            if seen.last() != Some(text) {
                seen.push(text.clone());
            }
        }
        badge.is_some_and(|(t, _)| t == "rust-analyzer")
    });
    eprintln!("badge went through: {seen:?}");

    // ── Plain click picks a word; the text match shows at once. ───────────────
    // Row 3 is `\tlet total = util::twice(21);`, shown as four spaces.
    d.click(3, 8, Modifiers::none());
    assert_eq!(d.picked(), Some(("total".into(), 3)));
    // A click on a space lets it go.
    d.click(3, 2, Modifiers::none());
    assert_eq!(d.picked(), None);

    // The server's highlights replace the text match, once indexing allows.
    let mut marks = None;
    d.wait("highlights for `total`", 120, |d| {
        if d.picked().is_none() {
            d.click(3, 8, Modifiers::none());
        }
        marks = d.server_marks();
        if marks.is_none() {
            // Indexing may still be under way; pick again later.
            std::thread::sleep(Duration::from_millis(300));
            d.act(|s, _| s.symbol = None);
        }
        marks.is_some()
    });
    let marks = marks.unwrap();
    eprintln!("`total` highlights: {marks:?}");
    assert!(marks.iter().all(|(_, text, _)| text == "total"), "{marks:?}");
    let rows: Vec<usize> = marks.iter().map(|m| m.0).collect();
    for row in [3, 4, 5, 6] {
        assert!(rows.contains(&row), "no highlight on row {row}: {marks:?}");
    }

    // Tabs before it, two bytes in `é`: the ranges still land on `café`.
    d.click(4, 8, Modifiers::none());
    assert_eq!(d.picked(), Some(("café".into(), 4)));
    d.wait("highlights for `café`", 30, |d| d.server_marks().is_some());
    let marks = d.server_marks().unwrap();
    eprintln!("`café` highlights: {marks:?}");
    assert!(marks.iter().all(|(_, text, _)| text == "café"), "{marks:?}");
    assert!(marks.iter().any(|m| m.0 == 4) && marks.iter().any(|m| m.0 == 6), "{marks:?}");

    // Escape lets the pick go.
    d.keys("escape");
    assert_eq!(d.picked(), None);

    // ── ⌘ over a word makes it a link; letting go takes it away. ─────────────
    let twice = d.point(3, 22);
    d.cx.simulate_mouse_move(twice, None, cmd());
    d.settle();
    let link = d.read(|s| s.servers.link.clone());
    assert!(link.as_ref().is_some_and(|l| l.source == main_src && l.row == 3 && l.range == (22..27)), "link: {:?}", link.map(|l| l.range));
    d.cx.simulate_modifiers_change(Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.servers.link.is_none()));
    // Pressing ⌘ while resting on a word links it without moving.
    d.cx.simulate_mouse_move(twice, None, Modifiers::none());
    d.settle();
    d.cx.simulate_modifiers_change(cmd());
    d.settle();
    assert!(d.read(|s| s.servers.link.is_some()), "⌘ pressed in place didn't link");
    d.cx.simulate_modifiers_change(Modifiers::none());
    d.settle();

    // ── ⌘-click goes to the definition, in another file. ─────────────────────
    d.click(3, 22, cmd());
    d.wait("the jump to util.rs", 30, |d| d.active() == TabKind::File(util_rs.clone()));
    assert_eq!(d.picked(), Some(("twice".into(), 1)), "the symbol landed on is picked");
    assert_eq!(d.read(|s| s.servers.back.len()), 1);

    // ── Back and forward. ────────────────────────────────────────────────────
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(main_rs.clone()), "⌃- goes back");
    d.keys("ctrl-shift--");
    assert_eq!(d.active(), TabKind::File(util_rs.clone()), "⌃⇧- goes forward");
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(main_rs.clone()));

    // ── A library's source: a long path outside the project. ────────────────
    // In a narrow window its header path gives way to the labels beside it.
    d.cx.simulate_resize(gpui::size(px(1000.), px(700.)));
    d.settle();
    // `\tprintln!(…)` on row 6: `println` at character 4.
    d.click(6, 4, cmd());
    d.wait("a jump into the standard library", 60, |d| matches!(d.active(), TabKind::File(p) if !p.starts_with(&project)));
    let shown = d.read(|s| match &s.tabs[s.active].kind {
        TabKind::File(p) => s.relative(p),
        _ => String::new(),
    });
    eprintln!("library header: {shown}");
    assert!(shown.starts_with("~/") || !shown.starts_with("/Users/"), "shown from home: {shown}");
    let (path, trailing) = (d.cx.debug_bounds("pane-path").unwrap(), d.cx.debug_bounds("pane-trailing").unwrap());
    eprintln!("path {path:?} / labels {trailing:?}");
    assert!(path.right() <= trailing.left(), "the path runs under the labels");
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(main_rs.clone()));
    d.cx.simulate_resize(gpui::size(px(1600.), px(1000.)));
    d.settle();

    // ── F12 on the picked symbol. ────────────────────────────────────────────
    d.click(5, 22, Modifiers::none());
    assert_eq!(d.picked(), Some(("twice".into(), 5)));
    d.keys("f12");
    d.wait("F12 to util.rs", 30, |d| d.active() == TabKind::File(util_rs.clone()));

    // ── Hover shows the doc comment. ─────────────────────────────────────────
    // util.rs row 1: `pub fn twice(x: i32) -> i32 {`
    let at = d.point(1, 8);
    d.cx.simulate_mouse_move(at, None, Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.servers.hover.is_some()), "resting on a word starts a hover");
    d.cx.executor().advance_clock(lsp::HOVER_DELAY + Duration::from_millis(50));
    d.wait("the hover card", 30, |d| d.read(|s| s.servers.hover.as_ref().is_some_and(|h| h.text.is_some())));
    let text = d.read(|s| s.servers.hover.as_ref().and_then(|h| h.text.clone())).unwrap();
    eprintln!("hover: {text:?}");
    assert!(text.contains("Doubles a number") && text.contains("fn twice"), "{text}");
    // The pointer can go into the card, and it stays while it's there.
    let card = d.cx.debug_bounds("lsp-hover").expect("the card is drawn");
    d.cx.simulate_mouse_move(card.center(), None, Modifiers::none());
    d.settle();
    d.cx.executor().advance_clock(lsp::CARD_GRACE * 2);
    d.settle();
    assert!(d.read(|s| s.servers.in_card && s.servers.hover.is_some()), "the card stays with the pointer in it");
    // Moving off it, onto the space after `pub`, takes it away after a moment.
    let off = d.point(1, 3);
    d.cx.simulate_mouse_move(off, None, Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.servers.hover.is_some()), "the card waits for the pointer to come back");
    d.cx.executor().advance_clock(lsp::CARD_GRACE + Duration::from_millis(50));
    d.settle();
    assert!(d.read(|s| s.servers.hover.is_none()));

    // ── ⌘⇧-click lists references; Escape closes the list. ──────────────────
    d.click(1, 8, Modifiers::command_shift());
    d.wait("the references list", 30, |d| d.read(|s| s.popup.is_some()));
    d.keys("escape");
    assert!(d.read(|s| s.popup.is_none()), "Escape closes the list");
    // Each entry, picked by keyboard, goes to a use of `twice` and can be
    // gone back from. The order is the server's.
    let mut landed = Vec::new();
    for k in 1..=3 {
        d.act(|s, cx| s.open(TabKind::File(util_rs.clone()), cx));
        d.click(1, 8, Modifiers::command_shift());
        d.wait("the references list again", 30, |d| d.read(|s| s.popup.is_some()));
        d.act(|s, _| s.servers.at = None);
        d.keys(&format!("{}enter", "down ".repeat(k)));
        assert!(d.read(|s| s.popup.is_none()), "Enter picks and closes");
        d.wait("a jump from the list", 30, |d| d.read(|s| s.servers.at.is_some()));
        let tab = d.active();
        let (word, row) = d.picked().expect("the reference is picked");
        let src = match &tab {
            TabKind::File(p) => LineSource::File(p.clone()),
            other => panic!("landed on {other:?}"),
        };
        let line = d.read(|s| s.pane_line(&src, row)).unwrap();
        assert_eq!(word, "twice");
        assert!(line.contains("twice"), "{line}");
        landed.push((tab, row));
    }
    eprintln!("references landed on: {landed:?}");
    let mut places = landed.clone();
    places.sort_by_key(|(t, r)| (format!("{t:?}"), *r));
    places.dedup();
    assert_eq!(places.len(), 3, "three different places: {landed:?}");
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(util_rs.clone()), "back from a reference");

    // ── A Git diff: added lines go through the server, removed lines by name. ─
    d.act(|s, cx| s.open(TabKind::GitDiff(main_rs.clone(), false), cx));
    let diff = LineSource::GitDiff(main_rs.clone(), false);
    d.wait("the Git diff", 30, |d| d.read(|s| s.diff_sides(&diff).is_some()));
    let added = d.diff_row(&diff, LineKind::Add, "again");
    let removed = d.diff_row(&diff, LineKind::Del, "unused");
    // `\tlet again = util::twice(total);`: `twice` at 22, `total` at 28.
    d.click(added, 28, Modifiers::none());
    assert_eq!(d.picked(), Some(("total".into(), added)));
    d.wait("highlights in the diff", 30, |d| d.server_marks().is_some());
    let marks = d.server_marks().unwrap();
    eprintln!("diff highlights: {marks:?}");
    assert!(marks.iter().all(|(_, text, _)| text == "total"), "{marks:?}");
    assert!(marks.iter().any(|m| m.0 == added), "{marks:?}");
    let unmapped = d.read(|s| s.symbol.as_ref().and_then(|m| m.server.as_ref()).is_some_and(|m| m.unmapped.contains(&removed)));
    assert!(unmapped, "the removed row falls back to the text match");

    d.click(added, 22, cmd());
    d.wait("a jump from the diff's added line", 30, |d| d.active() == TabKind::File(util_rs.clone()));
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::GitDiff(main_rs.clone(), false), "back to the diff");
    // `\tlet unused = util::twice(1);` is gone from the file: found by name.
    // (`twice` is at 23 here: `unused` is a character longer than `total`.)
    d.click(removed, 23, cmd());
    d.wait("a jump from the diff's removed line", 30, |d| d.active() == TabKind::File(util_rs.clone()));
    assert_eq!(d.picked().map(|p| p.0), Some("twice".into()));

    // ── An edit on disk reaches the pane and the server. ─────────────────────
    std::fs::write(&util_rs, format!("// moved down a line\n{UTIL}")).unwrap();
    d.act(|s, cx| s.refresh_git(cx));
    let (shown, sent) = d.read(|s| {
        let shown = match s.files.get(&util_rs) {
            Some(Ok(f)) => f.lines.first().map(|l| l.to_string()),
            _ => None,
        };
        let sent = s.servers.all.values().find_map(|srv| srv.text(&util_rs).map(str::to_string));
        (shown, sent)
    });
    assert_eq!(shown.as_deref(), Some("// moved down a line"));
    assert!(sent.is_some_and(|t| t.starts_with("// moved down a line")));
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    d.click(3, 22, cmd());
    d.wait("a jump to the moved definition", 30, |d| d.active() == TabKind::File(util_rs.clone()) && d.picked() == Some(("twice".into(), 2)));

    // ── The bolt in the status bar: logs, memory, restart and stop. ─────────
    let ra = |s: &Workspace| s.servers.all.iter().find(|(_, srv)| srv.spec.name == "rust-analyzer").map(|(id, srv)| (*id, srv.status.clone()));
    let open_menu = |d: &mut Driver| {
        // A click on a trigger just after its menu closed counts as closing it;
        // a person's next click comes later than that.
        std::thread::sleep(Duration::from_millis(450));
        let bolt = d.cx.debug_bounds("servers-button").expect("the bolt shows once a server runs");
        d.cx.simulate_click(bolt.center(), Modifiers::none());
        d.settle();
        assert_eq!(d.read(|s| s.popup_anchor), Some(super::servers::SERVERS), "the bolt opens the servers menu");
    };
    // Memory is read as soon as the server runs.
    d.wait("a memory reading", 30, |d| d.read(|s| s.servers.all.values().any(|srv| srv.memory.is_some_and(|m| m > 1024 * 1024))));
    let ws = d.ws.clone();
    let line = d.cx.update(|_, cx| {
        let colors = crate::theme::palette(cx);
        ws.read(cx).servers.all.values().find(|srv| srv.spec.name == "rust-analyzer").map(|srv| super::servers::status_line(srv, colors).text)
    });
    eprintln!("status line: {line:?}");
    assert!(line.as_deref().is_some_and(|l| l.starts_with("Running — ") && l.ends_with(" MB")), "{line:?}");

    // Down to rust-analyzer, → into its submenu, Enter on View Logs.
    open_menu(&mut d);
    d.keys("down right enter");
    assert!(d.read(|s| s.popup.is_none()), "picking in the submenu closes the menu");
    assert_eq!(d.active(), TabKind::ServerLog("rust-analyzer".into(), project.clone()));
    let logged = d.read(|s| s.servers.logs.get(&("rust-analyzer".to_string(), project.clone())).map(|l| l.iter().map(|x| x.to_string()).collect::<Vec<_>>()).unwrap_or_default());
    assert!(logged.iter().any(|l| l.contains("started ")), "the start is logged");
    assert!(logged.iter().any(|l| l.contains("→ initialize #")), "requests are logged");
    assert!(logged.iter().any(|l| l.contains("← reply #")), "replies are logged");
    // It opens at the newest line.
    let last: &'static str = Box::leak(format!("log-line:{}", logged.len() - 1).into_boxed_str());
    assert!(d.cx.debug_bounds(last).is_some(), "the log tab opens at its last line");

    // ← backs out of a submenu without closing the menu; Escape then closes it.
    open_menu(&mut d);
    d.keys("down right left");
    assert!(d.read(|s| s.popup.is_some()), "← leaves the menu open");
    d.keys("escape");
    assert!(d.read(|s| s.popup.is_none()));

    // Restart Server: a fresh process, with the files the old one had.
    let (before, _) = d.read(ra).unwrap();
    open_menu(&mut d);
    d.keys("down right down enter");
    let (after, _) = d.read(ra).unwrap();
    assert_ne!(before, after, "restarted as a new server");
    assert!(d.read(|s| s.servers.all[&after].has(&main_rs)), "it has the open files");
    d.wait("the restarted server", 240, |d| d.read(|s| s.lsp_badge(&main_rs).is_some_and(|b| b.text == "rust-analyzer")));
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    d.click(3, 22, cmd());
    d.wait("a jump with the restarted server", 30, |d| d.active() == TabKind::File(util_rs.clone()));

    // Stop Server: it stays stopped, and says so, even as files open.
    open_menu(&mut d);
    d.keys("down right down down enter");
    assert_eq!(d.read(ra).map(|r| r.1), Some(crate::lsp::Status::Stopped));
    d.act(|s, cx| s.open(TabKind::File(main_rs.clone()), cx));
    assert_eq!(d.read(ra).map(|r| r.1), Some(crate::lsp::Status::Stopped), "opening a file doesn't start it again");
    assert_eq!(d.read(|s| s.servers.all.len()), 1);
    assert_eq!(d.read(|s| s.lsp_badge(&main_rs).map(|b| b.text.to_string())).as_deref(), Some("rust-analyzer stopped"));
    d.click(3, 22, cmd());
    assert_eq!(d.read(|s| s.servers.notice.as_ref().map(|n| n.0.to_string())).as_deref(), Some("rust-analyzer stopped"));

    // Restart All Servers, the last item that can be picked while all are stopped.
    open_menu(&mut d);
    d.keys("up enter");
    d.wait("everything restarted", 240, |d| d.read(|s| s.lsp_badge(&main_rs).is_some_and(|b| b.text == "rust-analyzer")));
    // Memory keeps being read while it runs: once loaded, it's well past what it started at.
    d.cx.executor().advance_clock(Duration::from_secs(3));
    d.wait("a later memory reading", 30, |d| d.read(|s| s.servers.all.values().any(|srv| srv.memory.is_some_and(|m| m > 20 * 1024 * 1024))));
    eprintln!("memory once loaded: {:?}", d.read(|s| s.servers.all.values().filter_map(|srv| srv.memory).map(super::servers::bytes).collect::<Vec<_>>()));

    // ── No server installed: the header says so, and so does ⌘-click. ───────
    let go = project.join("notes.go");
    d.act(|s, cx| s.open(TabKind::File(go.clone()), cx));
    let badge = d.read(|s| s.lsp_badge(&go).map(|b| (b.text.to_string(), b.warn, b.tooltip.map(|t| t.to_string()))));
    eprintln!("go badge: {badge:?}");
    if crate::lsp::which("gopls", env.as_deref()).is_none() {
        let (text, warn, tip) = badge.expect("a badge for Go");
        assert!(warn && text == "gopls not found", "{text}");
        assert!(tip.is_some_and(|t| t.contains("go install")));
        d.click(2, 6, cmd());
        let notice = d.read(|s| s.servers.notice.as_ref().map(|n| n.0.to_string()));
        assert_eq!(notice.as_deref(), Some("gopls not found"));
    }

    // ── Closing every tab lets the server go after a while. ─────────────────
    d.act(|s, cx| {
        while s.tabs.len() > 1 {
            let last = s.tabs.len() - 1;
            s.close(last, cx);
        }
    });
    assert!(d.read(|s| s.servers.all.values().all(|srv| srv.documents().next().is_none())));
    d.cx.executor().advance_clock(lsp::IDLE + Duration::from_secs(1));
    d.settle();
    assert!(d.read(|s| s.servers.all.is_empty()), "idle servers are stopped");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// TypeScript and JSON, installed on first use into a fresh settings folder,
/// then driven like the Rust test. Fetches from npm, so it runs on request:
/// `cargo test installs_and_drives -- --ignored --nocapture`.
#[gpui::test]
#[ignore = "installs language servers from npm"]
fn installs_and_drives_typescript_and_json(cx: &mut TestAppContext) {
    let env = crate::agent::shell_path();
    if crate::lsp::which("npm", env.as_deref()).is_none() {
        eprintln!("npm isn't installed; skipping");
        return;
    }
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let base = std::env::temp_dir().join(format!("chat-e2e-ts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let project = base.join("web");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let project = std::fs::canonicalize(&project).unwrap();
    let files = [
        ("package.json", "{\n  \"name\": \"web\",\n  \"version\": \"1.0.0\",\n  \"private\": true\n}\n"),
        ("tsconfig.json", "{\n  \"compilerOptions\": { \"strict\": true, \"target\": \"es2020\", \"module\": \"esnext\", \"moduleResolution\": \"bundler\" },\n  \"include\": [\"src\"]\n}\n"),
        ("src/util.ts", "/** Doubles a number. */\nexport function twice(x: number): number {\n\treturn x * 2;\n}\n"),
        ("src/main.ts", "import { twice } from \"./util\";\n\nconst café = twice(21);\nconsole.log(café, twice(café));\n"),
        ("styles.css", ":root { --accent: red; }\nbody { color: var(--accent); }\n"),
    ];
    for (name, text) in files {
        std::fs::write(project.join(name), text).unwrap();
    }
    let config = config_for(&base, &project);
    let mut d = boot(cx, &config);
    let main_ts = project.join("src/main.ts");
    let util_ts = project.join("src/util.ts");
    let badge = |d: &mut Driver, path: &Path| d.read(|s| s.lsp_badge(path).map(|b| b.text.to_string()));

    // ── First use installs it; the header says so, then it runs. ─────────────
    d.act(|s, cx| s.open(TabKind::File(main_ts.clone()), cx));
    let first = badge(&mut d, &main_ts);
    eprintln!("badge on open: {first:?}");
    let on_path = crate::lsp::which("typescript-language-server", env.as_deref()).is_some();
    eprintln!("typescript-language-server on PATH: {on_path}");
    // The project has no TypeScript of its own, so Chat installs one either way.
    assert_eq!(first.as_deref(), Some("typescript-language-server installing…"));
    let started = Instant::now();
    let mut seen = Vec::new();
    d.wait("typescript-language-server to install and start", 300, |d| {
        let b = badge(d, &main_ts);
        if let Some(b) = &b {
            assert!(!b.ends_with("crashed") && !b.ends_with("not found"), "{b}: {:?}", d.read(|s| s.servers.logs.values().flatten().map(|l| l.to_string()).collect::<Vec<_>>()));
            if seen.last() != Some(b) {
                seen.push(b.clone());
            }
        }
        b.as_deref() == Some("typescript-language-server")
    });
    eprintln!("badge went through {seen:?} in {:.1}s", started.elapsed().as_secs_f32());
    let bin = config.join("servers/typescript-language-server/node_modules/.bin/typescript-language-server");
    assert!(bin.exists(), "installed under Chat's settings folder");
    let key = ("typescript-language-server".to_string(), project.clone());
    let log = d.read(|s| s.servers.logs.get(&key).map(|l| l.iter().map(|x| x.to_string()).collect::<Vec<_>>()).unwrap_or_default());
    assert!(log.iter().any(|l| l.contains("installed ")), "the install is logged");

    // ── ⌘-click across files: tsserver may still be loading the project. ────
    // `const café = twice(21);`: `twice` at character 13.
    let start = Instant::now();
    loop {
        d.click(2, 13, cmd());
        let jumped = (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            d.settle();
            d.active() == TabKind::File(util_ts.clone())
        });
        if jumped {
            break;
        }
        assert!(start.elapsed().as_secs() < 90, "no jump to util.ts: {:?}", d.read(|s| s.servers.notice.as_ref().map(|n| n.0.to_string())));
    }
    assert_eq!(d.picked(), Some(("twice".into(), 1)), "lands on the definition");
    d.keys("ctrl--");
    assert_eq!(d.active(), TabKind::File(main_ts.clone()));

    // ── Highlights count in UTF-16 here: `é` must still land on `café`. ──────
    d.click(2, 6, Modifiers::none());
    assert_eq!(d.picked(), Some(("café".into(), 2)));
    d.wait("highlights for `café`", 60, |d| d.server_marks().is_some());
    let marks = d.server_marks().unwrap();
    eprintln!("`café` highlights: {marks:?}");
    assert!(marks.iter().all(|(_, text, _)| text == "café"), "{marks:?}");
    let rows: Vec<usize> = marks.iter().map(|m| m.0).collect();
    assert!(rows.contains(&2) && rows.contains(&3), "{marks:?}");
    // After `café` on row 3, `twice(café)` still lines up.
    assert_eq!(marks.iter().filter(|m| m.0 == 3).count(), 2, "{marks:?}");

    // ── Hover: the doc comment and the signature. ───────────────────────────
    d.act(|s, cx| s.open(TabKind::File(util_ts.clone()), cx));
    let at = d.point(1, 17);
    d.cx.simulate_mouse_move(at, None, Modifiers::none());
    d.settle();
    d.cx.executor().advance_clock(lsp::HOVER_DELAY + Duration::from_millis(50));
    d.wait("the hover card", 30, |d| d.read(|s| s.servers.hover.as_ref().is_some_and(|h| h.text.is_some())));
    let text = d.read(|s| s.servers.hover.as_ref().and_then(|h| h.text.clone())).unwrap();
    eprintln!("hover: {text:?}");
    assert!(text.contains("Doubles a number") && text.contains("function twice"), "{text}");
    let parts = super::lsp::hover_parts(&text);
    assert!(matches!(parts.first(), Some(super::lsp::HoverPart::Code { lang, .. }) if lang == "typescript"), "{parts:?}");

    // ── JSON installs its package; CSS shares it and starts at once. ─────────
    let package = project.join("package.json");
    d.act(|s, cx| s.open(TabKind::File(package.clone()), cx));
    assert_eq!(badge(&mut d, &package).as_deref(), Some("vscode-json-language-server installing…"));
    d.wait("the JSON server", 300, |d| badge(d, &package).as_deref() == Some("vscode-json-language-server"));
    let css = project.join("styles.css");
    d.act(|s, cx| s.open(TabKind::File(css.clone()), cx));
    d.wait("the CSS server", 60, |d| badge(d, &css).as_deref() == Some("vscode-css-language-server"));
    let css_log = d.read(|s| s.servers.logs.get(&("vscode-css-language-server".to_string(), project.clone())).map(|l| l.iter().map(|x| x.to_string()).collect::<Vec<_>>()).unwrap_or_default());
    eprintln!("css log: {:?}", css_log.iter().take(4).collect::<Vec<_>>());
    assert!(!css_log.iter().any(|l| l.contains("installing vscode-css-language-server into")), "CSS reuses the JSON install");
    // ⌘-click a CSS variable to where it's declared.
    // `body { color: var(--accent); }`: `accent` at character 22.
    let start = Instant::now();
    loop {
        d.click(1, 22, cmd());
        let landed = (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            d.settle();
            d.picked().is_some_and(|(_, row)| row == 0)
        });
        if landed {
            break;
        }
        assert!(start.elapsed().as_secs() < 30, "no jump to the declaration: {:?}", d.read(|s| s.servers.notice.as_ref().map(|n| n.0.to_string())));
    }

    // Chat's own install can be updated from the menu.
    let managed = d.read(|s| s.servers.all.values().filter(|srv| crate::lsp::install::managed(&srv.spec, env.as_deref())).map(|srv| srv.spec.name.clone()).collect::<Vec<_>>());
    eprintln!("managed by Chat: {managed:?}");
    assert!(managed.contains(&"typescript-language-server".to_string()));
    let _ = std::fs::remove_dir_all(&base);
}

/// The terminal's scrollbar, through its real mouse handlers: dragging the
/// thumb, pressing the track, and the wheel bringing it back.
#[gpui::test]
fn scrolls_the_terminal_with_its_bar(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    let cwd = project.clone();
    d.act(move |s, cx| s.open(TabKind::Terminal(cwd), cx));
    let term = d.read(|s| match s.terminals.values().next() {
        Some(Ok(t)) => t.clone(),
        _ => panic!("no terminal"),
    });
    let state = |d: &mut Driver| d.cx.update(|_, cx| term.read(cx).scroll_state());
    // Enough output to scroll back through.
    d.cx.update(|_, cx| term.update(cx, |t, cx| t.type_text("seq 1 500\n", cx)));
    d.wait("output with history", 30, |d| state(d).1 > 300);
    let (offset, history) = state(&mut d);
    assert_eq!(offset, 0, "it follows the output");
    let bar = d.cx.debug_bounds("terminal-bar").expect("a bar once there's history");
    eprintln!("bar {bar:?}, history {history}");

    // The thumb starts at the bottom; drag it to the top.
    let low = point(bar.center().x, bar.bottom() - px(4.));
    d.cx.simulate_mouse_move(low, None, Modifiers::none());
    d.cx.simulate_mouse_down(low, gpui::MouseButton::Left, Modifiers::none());
    let high = point(bar.center().x, bar.top() - px(200.));
    d.cx.simulate_mouse_move(high, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(high, gpui::MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(state(&mut d).0, history, "dragged to the top of the history");

    // Pressing the track's middle goes about halfway.
    d.cx.simulate_click(bar.center(), Modifiers::none());
    d.settle();
    let middle = state(&mut d).0 as f32 / history as f32;
    assert!((0.35..0.65).contains(&middle), "pressing the middle went to {middle}");

    // Presses on the bar aren't the start of a selection in the terminal.
    assert!(!d.cx.update(|_, cx| term.read(cx).has_selection()), "a press on the bar selected text");
    // The wheel still scrolls, down to the bottom.
    d.cx.simulate_event(gpui::ScrollWheelEvent {
        position: point(bar.left() - px(100.), bar.center().y),
        delta: gpui::ScrollDelta::Lines(point(0., -10_000.)),
        ..Default::default()
    });
    d.settle();
    assert_eq!(state(&mut d).0, 0, "the wheel goes back to the bottom");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Each folder of a project gets its own terminal tab, and closing one leaves
/// the other's shell running.
#[gpui::test]
fn keeps_a_terminal_per_folder(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let other = project.parent().unwrap().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let mut d = boot(cx, &config);
    let (a, b) = (project.clone(), other.clone());
    d.act(move |s, cx| {
        s.open(TabKind::Terminal(a.clone()), cx);
        s.open(TabKind::Terminal(b), cx);
        // Asking for the first folder again goes back to its tab.
        s.open(TabKind::Terminal(a), cx);
    });
    let terminals = |s: &Workspace| s.tabs.iter().filter(|t| matches!(t.kind, TabKind::Terminal(_))).count();
    assert_eq!(d.read(terminals), 2);
    assert_eq!(d.read(|s| s.terminals.len()), 2);
    let shown = project.clone();
    assert!(d.read(move |s| s.tabs[s.active].kind == TabKind::Terminal(shown)));
    d.act(|s, cx| s.close(s.active, cx));
    assert_eq!(d.read(terminals), 1);
    let kept = other.clone();
    assert!(d.read(
        move |s| s.terminals.contains_key(&TerminalKey::Folder(kept)) && s.terminals.len() == 1
    ));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Open with: the file header's button lists the editors, with their icons
/// and Reveal in Finder; a right-click in the Files page offers them in a
/// submenu, leaving out those that don't open folders when it's a folder.
#[gpui::test]
fn offers_other_editors(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    // Stand-ins for whatever this Mac has installed, put in once the real
    // lookup at startup is done.
    let fake = |name: &str, icon: bool, folders: bool| crate::editors::Editor {
        name: name.into(),
        app: PathBuf::from(format!("/nonexistent/{name}.app")),
        icon: icon.then(|| PathBuf::from("/nonexistent/icon.png")),
        folders,
    };
    let editors = crate::editors::Editors {
        list: vec![fake("Coder", true, true), fake("Jotter", false, false)],
        browsers: vec![fake("Arc", true, false), fake("Safari", false, false)],
        finder: None,
    };
    let file = project.join("src/main.rs");
    let opened = file.clone();
    d.act(move |s, cx| {
        s.editors = Rc::new(editors);
        s.side = super::Side::Files;
        s.open(TabKind::File(opened), cx);
    });
    let labels = |d: &mut Driver| {
        let ws = d.ws.clone();
        d.cx.update(|_, cx| ws.read(cx).popup.clone().map(|m| m.read(cx).labels(cx)))
    };

    // The header's button, right above the file.
    let button = d.cx.debug_bounds(super::panes::OPEN_WITH).expect("an Open with button in the file's header");
    d.cx.simulate_click(button.center(), Modifiers::none());
    d.settle();
    assert_eq!(d.read(|s| s.popup_anchor), Some(super::panes::OPEN_WITH));
    let (items, _) = labels(&mut d).expect("a list of editors");
    assert_eq!(items, ["Coder [img]", "Jotter", "Reveal in Finder"]);
    d.keys("escape");
    assert!(d.read(|s| s.popup.is_none()));

    // A right-click on a file: Open with ▸ its editors, Reveal in Finder, and
    // since the project is a Git repository, its links.
    let right_click = |d: &mut Driver, name: &str| {
        let key: &'static str = Box::leak(format!("file-row:{name}").into_boxed_str());
        let row = d.cx.debug_bounds(key).unwrap_or_else(|| panic!("{name} isn't in the Files page"));
        d.cx.simulate_mouse_down(row.center(), gpui::MouseButton::Right, Modifiers::none());
        d.cx.simulate_mouse_up(row.center(), gpui::MouseButton::Right, Modifiers::none());
        d.settle();
        row.center()
    };
    // The menu's top-left corner is where it was opened; its first row, Open
    // with, sits just inside. Hovering it opens its submenu.
    let hover_first = |d: &mut Driver, at: Point<Pixels>| {
        d.cx.simulate_mouse_move(at + point(px(40.), px(18.)), None, Modifiers::none());
        d.settle();
    };
    let at = right_click(&mut d, "notes.go");
    let (items, _) = labels(&mut d).expect("a menu on the file");
    assert_eq!(items, ["Open with", "Reveal in Finder", "Copy link", "Copy permalink"]);
    hover_first(&mut d, at);
    let (_, sub) = labels(&mut d).unwrap();
    assert_eq!(sub.expect("the submenu opens"), ["Coder [img]", "Jotter"]);
    // The Files page is at the window's right edge: the submenu opens to the
    // menu's left rather than over it.
    let (menu, sub) = (d.cx.debug_bounds("menu").unwrap(), d.cx.debug_bounds("submenu").unwrap());
    assert!(!menu.intersects(&sub), "the submenu covers its menu: {menu:?} {sub:?}");
    // A press elsewhere closes it.
    d.cx.simulate_click(point(px(1.), px(300.)), Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.popup.is_none()));

    // On a folder, only editors that open folders.
    let at = right_click(&mut d, "src");
    hover_first(&mut d, at);
    let (_, sub) = labels(&mut d).expect("a menu on the folder");
    assert_eq!(sub.expect("the submenu opens"), ["Coder [img]"]);
    d.cx.simulate_click(point(px(1.), px(300.)), Modifiers::none());
    d.settle();

    // On an `.html` file, Open with includes installed browsers ahead of editors.
    let html_file = project.join("preview.html");
    std::fs::write(&html_file, "<!doctype html><h1>Hello</h1>\n").unwrap();
    let opened_html = html_file.clone();
    d.act(move |s, cx| {
        s.open(TabKind::File(opened_html), cx);
    });
    let button = d
        .cx
        .debug_bounds(super::panes::OPEN_WITH)
        .expect("an Open with button in the HTML file's header");
    d.cx.simulate_click(button.center(), Modifiers::none());
    d.settle();
    let (html_items, _) = labels(&mut d).expect("a list of browsers and editors for HTML");
    assert_eq!(
        html_items,
        ["Arc [img]", "Safari", "Coder [img]", "Jotter", "Reveal in Finder"]
    );
    d.keys("escape");

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Typing on the chat with nothing focused starts the message in the composer;
/// shortcuts still go where they did.
#[gpui::test]
fn typing_fills_the_composer(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    assert_eq!(d.active(), TabKind::Chat);
    let ws = d.ws.clone();
    d.cx.update(|window, cx| ws.read(cx).focus.focus(window));
    d.settle();
    d.keys("h i");
    let (value, focused) = d.cx.update(|window, cx| {
        let c = ws.read(cx).composer.read(cx);
        (c.value().to_string(), gpui::Focusable::focus_handle(c, cx).is_focused(window))
    });
    assert_eq!(value, "hi");
    assert!(focused, "the composer takes the cursor");

    // Pasting does the same, adding to what's there.
    d.cx.update(|window, cx| ws.read(cx).focus.focus(window));
    d.cx.write_to_clipboard(gpui::ClipboardItem::new_string(" there".into()));
    d.keys("cmd-v");
    let value = d.cx.update(|_, cx| ws.read(cx).composer.read(cx).value().to_string());
    assert_eq!(value, "hi there");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The prompt rail survives a normally sized chat pane, leaves the messages it
/// navigates unobscured, and its dots stop receiving clicks below its minimum
/// width before returning when the pane grows again.
#[gpui::test]
fn prompt_rail_tracks_chat_width_without_covering_prompts(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.act(|s, _| {
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(Block::User(Message {
            text: "First prompt stays clear of its navigation dot".into(),
            at: None,
        }));
        for n in 0..80 {
            thread.blocks.push(Block::Text(format!("Reply line {n}")));
        }
        thread.blocks.push(Block::User(Message {
            text: "Newest prompt".into(),
            at: None,
        }));
    });

    // This is a typical laptop-sized application window, not a window-width
    // assumption: confirm the measured chat pane itself has room for the rail.
    d.cx.simulate_resize(gpui::size(px(1100.), px(800.)));
    d.settle();
    let roomy_width = d.read(|s| s.transcript.bounds().size.width);
    assert!(
        (px(520.)..px(816.)).contains(&roomy_width),
        "the laptop-sized window should measure a compact-but-usable chat pane, got {roomy_width:?}"
    );
    let rail =
        d.cx.debug_bounds("prompt-rail")
            .expect("the rail is drawn in a roomy chat pane");
    let dot =
        d.cx.debug_bounds("prompt-dot-0")
            .expect("the first prompt has a navigation dot");
    let text =
        d.cx.debug_bounds("prompt-text-80")
            .expect("the mounted assistant reply is drawn");
    assert!(rail.size.width > px(0.));
    assert!(
        dot.right() <= text.left(),
        "the prompt dot overlaps the transcript gutter: {dot:?} / {text:?}"
    );

    // `debug_bounds` keeps removed elements for a frame, so prove that a
    // narrow pane does not still have a live dot by clicking its former spot.
    // The dot handler alone lets go of transcript following.
    d.cx.simulate_resize(gpui::size(px(700.), px(800.)));
    d.settle();
    let narrow_width = d.read(|s| s.transcript.bounds().size.width);
    assert!(
        narrow_width < px(520.),
        "the narrow window should put the chat pane below the rail threshold, got {narrow_width:?}"
    );
    let was_following = d.read(|s| s.follow);
    d.cx.simulate_click(dot.center(), Modifiers::none());
    d.settle();
    assert!(
        was_following && d.read(|s| s.follow),
        "a hidden prompt dot still handled a click"
    );

    d.cx.simulate_resize(gpui::size(px(1100.), px(800.)));
    d.settle();
    d.settle();
    let returned =
        d.cx.debug_bounds("prompt-dot-0")
            .expect("the prompt dot returns after widening");
    d.cx.simulate_click(returned.center(), Modifiers::none());
    d.settle();
    assert!(
        !d.read(|s| s.follow),
        "the returned prompt dot handles its click"
    );
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Code in file and diff panes can be selected like text: a drag runs across
/// lines, a double click takes a word, and ⌘ C copies what's selected.
#[gpui::test]
fn selects_text_in_code_panes(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let util = project.join("src/util.rs");
    let opened = util.clone();
    d.act(move |s, cx| s.open(TabKind::File(opened), cx));
    d.wait("util.rs", 10, |d| d.read(|s| matches!(s.files.get(&util), Some(Ok(_)))));
    let selected = |d: &mut Driver| d.read(|s| s.code_text_selected());

    // From `fn` on row 1 to just before `* 2` on row 2.
    let (from, to) = (d.point(1, 4), d.point(2, 6));
    d.cx.simulate_mouse_move(from, None, Modifiers::none());
    d.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(selected(&mut d).as_deref(), Some("fn twice(x: i32) -> i32 {\n    x "));
    d.keys("cmd-c");
    assert_eq!(d.cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("fn twice(x: i32) -> i32 {\n    x "));

    // A double click takes the word.
    let at = d.point(1, 9);
    d.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    d.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    d.cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count: 2, first_mouse: false });
    d.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(selected(&mut d).as_deref(), Some("twice"));
    d.keys("escape");
    assert_eq!(selected(&mut d), None);

    // In a diff, only the drawn text is taken: no `+`, no hunk header.
    let main_rs = project.join("src/main.rs");
    d.act(|s, cx| s.open(TabKind::GitDiff(main_rs.clone(), false), cx));
    let diff = LineSource::GitDiff(main_rs.clone(), false);
    d.wait("the Git diff", 30, |d| d.read(|s| s.diff_sides(&diff).is_some()));
    assert_eq!(selected(&mut d), None, "a selection in another pane doesn't follow");
    let added = d.diff_row(&diff, LineKind::Add, "again");
    let at = d.point(added, 30);
    d.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    d.cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count: 3, first_mouse: false });
    d.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    d.settle();
    assert_eq!(selected(&mut d).as_deref(), Some("\tlet again = util::twice(total);"));
}

/// The agent's questions show as a card: a choice is picked, the "Other" box
/// takes typing, and Submit sends both back, after which the card shows them.
#[gpui::test]
fn answers_the_agents_questions(cx: &mut TestAppContext) {
    use crate::model::{AskOutcome, Block};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("ask me a question", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    let ask = |s: &Workspace| {
        s.current_thread()?.blocks.iter().find_map(|b| match b {
            Block::Ask(a) => Some((a.id, a.outcome.is_some())),
            _ => None,
        })
    };
    d.wait("the question", 30, |d| d.read(|s| ask(s).is_some()));
    let (id, _) = d.read(|s| ask(s).unwrap());
    // The card drew, and with it the input for the "Other" box.
    let other = d.read(|s| s.ask_inputs.iter().find(|((_, a, f), _)| *a == id && f == "question_0_custom").map(|(_, i)| i.clone()));
    let other = other.expect("the free-text answer gets an input");
    d.act(|s, cx| s.pick(id, "question_0".into(), "Redis".into(), cx));
    d.cx.update(|window, cx| other.update(cx, |i, cx| i.set_value("for caching", window, cx)));
    d.act(|s, cx| s.reply(id, false, cx));
    let shown = d.read(|s| {
        s.current_thread().unwrap().blocks.iter().find_map(|b| match b {
            Block::Ask(a) => match &a.outcome {
                Some(AskOutcome::Answered(answers)) => Some(answers.clone()),
                _ => None,
            },
            _ => None,
        })
    });
    assert_eq!(shown, Some(vec![("Database".into(), "Redis".into()), ("Other".into(), "for caching".into())]));
    assert!(d.read(|s| s.ask_inputs.is_empty()), "a settled card lets go of its inputs");
    let said = |s: &Workspace| s.current_thread().unwrap().blocks.iter().any(|b| matches!(b, Block::Text(t) if t.contains(r#""question_0": "Redis""#) && t.contains("for caching")));
    d.wait("the agent to read the answers", 30, |d| d.read(said));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The question card answers from the keyboard: it takes the keys when it
/// shows, arrows and Space choose, Tab moves into the "Other" box (where Space
/// types), and ⌘ Enter sends it all and hands the keys back to the composer.
#[gpui::test]
fn answers_the_agents_questions_from_the_keyboard(cx: &mut TestAppContext) {
    use crate::model::{AskOutcome, Block};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("ask me a question", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    d.wait("the question", 30, |d| d.read(|s| s.waiting_ask().is_some()));
    d.settle();
    let card_focused = |d: &mut Driver| d.cx.update(|window, cx| ws.read(cx).ask_focus.is_focused(window));
    assert!(card_focused(&mut d), "a question takes the keys when it shows");
    assert_eq!(d.read(|s| s.ask_position().map(|(_, _, q, c)| (q, c))), Some((0, 0)));

    d.keys("down");
    assert_eq!(d.read(|s| s.ask_position().map(|(_, _, q, c)| (q, c))), Some((0, 1)));
    d.keys("space");
    let picks = d.read(|s| s.waiting_ask().unwrap().1.picks.get("question_0").cloned());
    assert_eq!(picks, Some(vec!["Redis".to_string()]));

    d.keys("tab");
    d.keys("f o r space c a c h i n g");
    let typed = d.read(|s| s.ask_inputs.iter().find(|((_, _, f), _)| f == "question_0_custom").map(|(_, i)| i.clone()));
    let typed = d.cx.update(|_, cx| typed.unwrap().read(cx).value().to_string());
    assert_eq!(typed, "for caching");

    d.keys("cmd-enter");
    let shown = d.read(|s| {
        s.current_thread().unwrap().blocks.iter().find_map(|b| match b {
            Block::Ask(a) => match &a.outcome {
                Some(AskOutcome::Answered(answers)) => Some(answers.clone()),
                _ => None,
            },
            _ => None,
        })
    });
    assert_eq!(shown, Some(vec![("Database".into(), "Redis".into()), ("Other".into(), "for caching".into())]));
    let composer_focused = d.cx.update(|window, cx| gpui::Focusable::focus_handle(ws.read(cx).composer.read(cx), cx).is_focused(window));
    assert!(composer_focused, "the composer gets the keys back");

    // Escape skips, without also stopping the agent.
    d.wait("the first turn to end", 30, |d| d.read(|s| !s.current_thread().unwrap().state.busy()));
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("another question", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    d.wait("the second question", 30, |d| d.read(|s| s.waiting_ask().is_some()));
    d.settle();
    d.keys("escape");
    let said = |s: &Workspace| s.current_thread().unwrap().blocks.iter().any(|b| matches!(b, Block::Text(t) if t.contains("decline")));
    d.wait("the agent to hear it was skipped", 30, |d| d.read(said));
    let stopped = d.read(|s| s.current_thread().unwrap().blocks.iter().any(|b| matches!(b, Block::Notice(n) if n == "Stopped")));
    assert!(!stopped, "skipping isn't stopping");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘ F finds text in the thread showing, even from the composer: matches are
/// counted, ↵ and ⇧ ↵ step through them (wrapping), and esc puts the bar away.
#[gpui::test]
fn finds_text_in_the_thread(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.start_thread(cx);
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(Block::User(Message { text: "Where is the Needle?".into(), at: None }));
        for n in 0..40 {
            thread.blocks.push(Block::Text(format!("Paragraph {n} says nothing much.")));
        }
        thread.blocks.push(Block::Text("Found a needle, and **another needle**.".into()));
    });
    // A new thread shows its end; start from the top, where the first match is.
    d.act(|s, _| {
        s.follow = false;
        s.transcript.set_offset(point(px(0.), px(0.)));
    });
    let composer = d.read(|s| s.composer.clone());
    d.cx.update(|window, cx| composer.update(cx, |c, cx| c.focus(window, cx)));
    d.keys("cmd-f");
    assert!(d.read(|s| s.thread_find_open), "⌘ F opens the bar, over the composer too");
    d.keys("n e e d l e");
    let count = |d: &mut Driver| d.read(|s| s.thread_find_count());
    assert_eq!(count(&mut d), Some((Some(0), 3)), "the first match in view is current");
    d.keys("enter");
    assert_eq!(count(&mut d), Some((Some(1), 3)));
    // The match far down was scrolled to.
    let shown = d.read(|s| {
        let selection = s.selection.borrow();
        let current = selection.find.as_ref().and_then(|f| f.current).unwrap();
        let (at, _) = selection.position(current).unwrap();
        let view = s.transcript.bounds();
        at.y >= view.top() && at.y <= view.bottom()
    });
    assert!(shown, "the current match scrolls into view");
    d.keys("enter enter");
    assert_eq!(count(&mut d), Some((Some(0), 3)), "stepping wraps around");
    d.keys("shift-enter");
    assert_eq!(count(&mut d), Some((Some(2), 3)));
    d.keys("escape");
    assert!(d.read(|s| !s.thread_find_open && s.selection.borrow().find.is_none()));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// After a restart, only the thread on show has its blocks read in; another
/// is read when opened, and let go of again once put away and saved.
#[gpui::test]
fn threads_load_when_opened(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    {
        let mut d = boot(cx, &config);
        d.settle();
        for (n, at) in [("older", 1_000), ("newer", 2_000)] {
            d.act(|s, cx| {
                s.next_thread += 1;
                let mut t = crate::model::Thread::new(s.next_thread, 0);
                t.title = n.into();
                t.blocks.push(Block::User(Message { text: format!("the {n} one").into(), at: Some(at) }));
                t.mark_active(at);
                s.projects[s.project].threads.push(t);
                let _ = cx;
            });
        }
        d.act(|s, _| s.save_now());
    }
    let mut d = boot(cx, &config);
    d.settle();
    let loaded = |d: &mut Driver| d.read(|s| s.current_project().threads.iter().map(|t| (t.title.to_string(), !t.unloaded)).collect::<Vec<_>>());
    let state = loaded(&mut d);
    assert!(state.contains(&("newer".into(), true)) && state.contains(&("older".into(), false)), "only the one on show: {state:?}");
    let older = d.read(|s| s.current_project().threads.iter().position(|t| t.title.as_ref() == "older").unwrap());
    d.act(|s, cx| s.select_thread(older, cx));
    assert!(d.read(|s| matches!(s.current_thread().unwrap().blocks.first(), Some(Block::User(m)) if m.text.as_ref() == "the older one")));
    // Back to the other; the one put away has no agent running, so the next
    // save lets go of it.
    let newer = d.read(|s| s.current_project().threads.iter().position(|t| t.title.as_ref() == "newer").unwrap());
    d.act(|s, cx| {
        s.select_thread(newer, cx);
        for t in &mut s.projects[s.project].threads {
            t.session = None;
        }
        s.save_now();
    });
    assert!(loaded(&mut d).contains(&("older".into(), false)), "put away and saved: let go of");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A search result picked from the thread list opens its thread at the
/// paragraph it came from, scrolled into view and lit for a moment.
#[gpui::test]
fn search_results_open_at_their_paragraph(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let block = 31;
    d.act(|s, cx| {
        s.start_thread(cx);
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(Block::User(Message { text: "Tell me a story".into(), at: None }));
        for n in 0..30 {
            thread.blocks.push(Block::Text(format!("Paragraph {n} says nothing much.")));
        }
        thread.blocks.push(Block::Text("Once.\n\nThe lighthouse keeper woke.\n\nThe end.".into()));
        for n in 30..60 {
            thread.blocks.push(Block::Text(format!("Paragraph {n} says nothing much.")));
        }
    });
    let id = d.read(|s| s.current_thread().unwrap().id);
    // Looking at another thread when the result is picked.
    d.act(|s, cx| s.start_thread(cx));
    let search = d.read(|s| s.thread_search.clone());
    d.cx.update(|window, cx| search.update(cx, |i, cx| i.set_value("lighthouse", window, cx)));
    d.settle();
    let index = d.read(|s| s.current_project().threads.iter().position(|t| t.id == id).unwrap());
    d.act(|s, cx| s.reveal_hit(index, block, 0, cx));
    d.settle();
    let (lit, shown) = d.read(|s| {
        let selection = s.selection.borrow();
        let flash = selection.flash.as_ref().map(|f| f.key);
        let view = s.transcript.bounds();
        let shown = flash.and_then(|k| selection.bounds(k)).is_some_and(|b| b.top() >= view.top() && b.bottom() <= view.bottom());
        (flash, shown)
    });
    assert_eq!(d.read(|s| s.thread), index, "the result's thread opens");
    assert_eq!(lit.map(|k| k.0), Some(block), "the paragraph's block is lit");
    assert!(shown, "and scrolled into view");
    let text = d.read(|s| s.selection.borrow().flash.as_ref().map(|f| f.needle.clone()));
    assert_eq!(text.as_deref(), Some("lighthouse"));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘ ⇧ O finds files by name on the Files page: ↓ picks the next, ↵ opens
/// the pick, and esc goes back to the tree.
#[gpui::test]
fn finds_files_by_name(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.keys("cmd-shift-o");
    assert!(d.read(|s| s.file_find_open && s.side_open && s.side == super::Side::Files));
    d.keys("u t i l");
    d.wait("the file index", 10, |d| d.read(|s| !s.mention_indexing && s.mention_index.is_some()));
    let ws = d.ws.clone();
    let found = |d: &mut Driver| d.cx.update(|_, cx| ws.read(cx).found_files(cx).iter().map(|c| c.path.clone()).collect::<Vec<_>>());
    let names = found(&mut d);
    assert_eq!(names.first(), Some(&project.join("src/util.rs")), "the name match comes first: {names:?}");
    // Letters in order, not together: "smn" finds src/main.rs.
    let input = d.read(|s| s.file_find.clone());
    d.cx.update(|window, cx| input.update(cx, |i, cx| i.set_value("smn", window, cx)));
    d.settle();
    let names = found(&mut d);
    assert!(names.contains(&project.join("src/main.rs")), "{names:?}");
    d.keys("down up enter");
    assert_eq!(d.active(), TabKind::File(names[0].clone()));
    d.cx.update(|window, cx| input.update(cx, |i, cx| i.focus(window, cx)));
    d.keys("escape");
    assert!(d.read(|s| !s.file_find_open));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// ⌘ , opens settings with the search box taking the keys; typing filters
/// across sections, and esc closes the dialog even from the search box.
#[gpui::test]
fn searches_and_closes_settings(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.keys("cmd-,");
    assert!(d.read(|s| s.prefs_open));
    let search = d.read(|s| s.prefs_search.clone());
    let focused = d.cx.update(|window, cx| gpui::Focusable::focus_handle(search.read(cx), cx).is_focused(window));
    assert!(focused, "the search box takes the keys");
    // In one go: gpui keeps the bounds of rows drawn in earlier frames, so a
    // letter at a time would leave every row's behind.
    d.cx.update(|window, cx| search.update(cx, |i, cx| i.set_value("indent", window, cx)));
    d.settle();
    // The matching row drew, from another section; the others didn't.
    assert!(d.cx.debug_bounds("pref-row:Indent guides").is_some());
    assert!(d.cx.debug_bounds("pref-row:Tab width").is_none());
    d.keys("escape");
    assert!(d.read(|s| !s.prefs_open));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The Agents form rejects incomplete values, adds an ACP command once on
/// Enter, saves it, and resets all three fields for the next agent.
#[gpui::test]
fn adds_custom_agents_from_preferences_form(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.keys("cmd-,");

    let agents =
        d.cx.debug_bounds("prefs-section-Agents")
            .expect("Agents is available in Preferences");
    d.cx.simulate_click(agents.center(), Modifiers::none());
    d.settle();

    let (name, command, args, initial_agents) = d.read(|s| {
        (
            s.pref_agent_name.clone(),
            s.pref_agent_command.clone(),
            s.pref_agent_args.clone(),
            s.settings.agents.len(),
        )
    });

    // Enter ignores an incomplete form, then a name containing only whitespace
    // is no more valid than an empty name.
    d.cx.update(|window, cx| name.update(cx, |input, cx| input.focus(window, cx)));
    d.input("Name only");
    d.keys("enter");
    assert_eq!(
        d.read(|s| s.settings.agents.len()),
        initial_agents,
        "Enter does not add an agent without a command"
    );
    assert_eq!(
        d.cx.update(|_, cx| name.read(cx).value().to_string()),
        "Name only",
        "a rejected Enter keeps the unfinished name intact"
    );
    d.cx.update(|window, cx| {
        name.update(cx, |input, cx| {
            input.focus(window, cx);
            input.set_value("", window, cx);
        })
    });
    d.input(" ");
    d.cx.update(|window, cx| command.update(cx, |input, cx| input.focus(window, cx)));
    d.input("python3");
    d.keys("enter");
    assert_eq!(
        d.read(|s| s.settings.agents.len()),
        initial_agents,
        "Enter does not add a whitespace-only name"
    );
    assert_eq!(
        d.cx.update(|_, cx| {
            (
                name.read(cx).value().to_string(),
                command.read(cx).value().to_string(),
            )
        }),
        (" ".to_string(), "python3".to_string()),
        "a rejected Enter preserves the whitespace-only attempt without adding a newline"
    );

    // Clear that rejected attempt, then type into each actual form field and
    // submit with Enter from the optional arguments field.
    d.cx.update(|window, cx| {
        name.update(cx, |input, cx| {
            input.focus(window, cx);
            input.set_value("", window, cx);
        })
    });
    d.cx.update(|window, cx| {
        command.update(cx, |input, cx| {
            input.focus(window, cx);
            input.set_value("", window, cx);
        })
    });
    d.cx.update(|window, cx| name.update(cx, |input, cx| input.focus(window, cx)));
    d.input("Local Agent");
    d.cx.update(|window, cx| command.update(cx, |input, cx| input.focus(window, cx)));
    d.input("python3");
    d.cx.update(|window, cx| args.update(cx, |input, cx| input.focus(window, cx)));
    d.input("-m acp");
    d.keys("enter");

    let added = d.read(|s| {
        s.settings
            .agents
            .iter()
            .filter(|agent| agent.name == "Local Agent")
            .count()
    });
    assert_eq!(added, 1, "one Enter adds exactly one custom agent");
    assert_eq!(
        d.cx.update(|_, cx| {
            (
                name.read(cx).value().to_string(),
                command.read(cx).value().to_string(),
                args.read(cx).value().to_string(),
            )
        }),
        (String::new(), String::new(), String::new()),
        "a successful submission clears the form"
    );
    assert!(
        crate::settings::Settings::load()
            .agents
            .iter()
            .any(|agent| agent.name == "Local Agent"
                && agent.command == "python3"
                && agent.args == vec!["-m", "acp"]),
        "the entered agent persists to the isolated fixture settings"
    );

    // Real typing enables the visible button; clicking it adds a second,
    // argument-free agent rather than merely inspecting a derived state.
    d.cx.update(|window, cx| name.update(cx, |input, cx| input.focus(window, cx)));
    d.input("Click Agent");
    d.cx.update(|window, cx| command.update(cx, |input, cx| input.focus(window, cx)));
    d.input("node");
    let add =
        d.cx.debug_bounds("add-custom-agent")
            .expect("the enabled Add agent button is drawn");
    d.cx.simulate_click(add.center(), Modifiers::none());
    d.settle();
    assert_eq!(
        d.read(|s| {
            s.settings
                .agents
                .iter()
                .filter(|agent| agent.name == "Click Agent" && agent.command == "node")
                .count()
        }),
        1,
        "the enabled button submits the typed command once"
    );

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// The limit in the status bar opens the usage widget, with the week's bar and
/// the five-hour clock; a second click, Escape or a click away closes it.
#[gpui::test]
fn opens_the_usage_widget(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("explain it", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    // The mock agent reports its limits when a turn ends.
    d.wait("the agent's limits", 60, |d| d.cx.debug_bounds("rate-limit").is_some());
    let click = |d: &mut Driver| {
        // A click just after a click away closed it counts as that close.
        std::thread::sleep(Duration::from_millis(450));
        let item = d.cx.debug_bounds("rate-limit").unwrap();
        d.cx.simulate_click(item.center(), Modifiers::none());
        d.settle();
    };
    click(&mut d);
    assert!(d.read(|s| s.usage_open()), "a click opens the widget");
    let pop = d.cx.debug_bounds("usage-popover").expect("the widget is drawn");
    let item = d.cx.debug_bounds("rate-limit").unwrap();
    assert!(pop.bottom() <= item.top(), "it opens above the status bar");
    click(&mut d);
    assert!(!d.read(|s| s.usage_open()), "a second click closes it");
    click(&mut d);
    d.keys("escape");
    assert!(!d.read(|s| s.usage_open()), "Escape closes it");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Gemini seeds the closed footer, then refreshes on open or manual request.
#[gpui::test]
fn refreshes_antigravity_usage_on_open_and_manual_refresh(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    let base = project.parent().unwrap();
    let cli = base.join("agy");
    let calls = base.join(".antigravity-usage-calls");
    std::fs::write(base.join("mock-agent.py"), include_bytes!("../../scripts/mock-agent.py")).unwrap();
    let script = r#"#!/bin/sh
if [ "$1" = "acp" ]; then
  exec python3 "$(dirname "$0")/mock-agent.py"
fi
calls="$(dirname "$0")/.antigravity-usage-calls"
printf '%s\n' "$1" >> "$calls"
case "$1" in
  --version) printf '1.5.24\n' ;;
  usage)
    if [ -f "$(dirname "$0")/fail-usage" ]; then
      echo "Quota temporarily unavailable" >&2
      exit 1
    fi
    printf '%s\n' '{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Claude and GPT models","buckets":[]},{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.28,"reset_time":"WEEK_RESET"},{"id":"gemini-5h","window":"5h","remaining_fraction":0.97,"reset_time":"FIVE_RESET"}]}]}}}' ;;
  *) exit 1 ;;
esac
"#;
    let now = chrono::Utc::now();
    let script = script
        .replace("WEEK_RESET", &(now + chrono::Duration::days(3)).to_rfc3339())
        .replace("FIVE_RESET", &(now + chrono::Duration::hours(2)).to_rfc3339());
    std::fs::write(&cli, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&cli).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&cli, permissions).unwrap();
    }
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({
            "projects": [project],
            "agents": [{ "name": "Antigravity", "command": cli, "args": ["acp"] }],
        })
        .to_string(),
    )
    .unwrap();
    let mut d = boot(cx, &config);
    d.settle();
    assert!(
        d.cx.debug_bounds("rate-limit").is_some(),
        "Antigravity has a usage anchor before fetching"
    );
    d.wait("weekly quota in the closed footer", 10, |d| {
        d.read(|s| s.gemini_weekly_limit().is_some_and(|limit| limit.used == Some(72.)))
    });
    assert!(!d.read(|s| s.usage_open()));

    let open = |d: &mut Driver| {
        let item = d.cx.debug_bounds("rate-limit").unwrap();
        d.cx.simulate_click(item.center(), Modifiers::none());
        d.settle();
    };
    open(&mut d);
    assert!(d.read(|workspace| workspace.usage_open()));
    let finished = |d: &mut Driver, expected: usize| {
        d.read(|s| s.antigravity_usage.first().is_some_and(|usage| !usage.refreshing))
            && std::fs::read_to_string(&calls).is_ok_and(|log| log.lines().count() == expected)
    };
    d.wait("the opening quota refresh", 10, |d| finished(d, 4));
    let week = d.cx.debug_bounds("usage-week-chart").expect("Gemini weekly bar");
    let clock = d.cx.debug_bounds("usage-five-hour-clock").expect("Gemini five-hour clock");
    assert!(week.bottom() <= clock.top(), "the week appears above the clock");

    let initial = d.read(|s| {
        let usage = &s.antigravity_usage[0];
        let group = usage.group.as_ref().unwrap();
        assert_eq!(group.name, "Gemini Models");
        assert_eq!(group.buckets.len(), 2);
        usage.fetched_at.unwrap()
    });

    d.keys("escape");
    d.settle();
    assert!(!d.read(|workspace| workspace.usage_open()));
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "--version\nusage\n".repeat(2));

    open(&mut d);
    d.wait("the reopening quota refresh", 10, |d| finished(d, 6));
    let updated = d.read(|s| s.antigravity_usage[0].fetched_at.unwrap());
    assert!(updated > initial);

    std::fs::write(base.join("fail-usage"), "").unwrap();
    let refresh = d.cx.debug_bounds("usage-refresh").expect("a manual refresh button");
    d.cx.simulate_click(refresh.center(), Modifiers::none());
    d.wait("the manual quota refresh", 10, |d| finished(d, 8));
    d.read(|s| {
        let usage = &s.antigravity_usage[0];
        assert!(!usage.manual_refresh);
        assert!(usage.error.is_some());
        assert_eq!(usage.fetched_at, Some(updated));
        assert_eq!(usage.group.as_ref().unwrap().buckets.len(), 2);
    });

    d.act(|s, cx| {
        s.refresh_antigravity_usage(cx);
        s.refresh_antigravity_usage(cx);
    });
    d.wait("two overlapping requests share one report", 10, |d| finished(d, 10));
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "--version\nusage\n".repeat(5));

    // A background refresh never dims the popover; clicking refresh promotes it to manual.
    d.act(|s, cx| {
        let usage = &mut s.antigravity_usage[0];
        usage.refreshing = true;
        usage.manual_refresh = false;
        cx.notify();
    });
    d.settle();
    assert!(
        d.cx.debug_bounds("usage-refresh-overlay").is_none(),
        "background refresh does not dim the popover"
    );
    let refresh = d.cx.debug_bounds("usage-refresh").expect("refresh button stays clickable");
    d.cx.simulate_click(refresh.center(), Modifiers::none());
    d.settle();
    assert!(d.read(|s| s.antigravity_usage[0].manual_refresh));
    assert!(
        d.cx.debug_bounds("usage-refresh-overlay").is_some(),
        "manual refresh dims the popover"
    );
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "--version\nusage\n".repeat(5));
    d.act(|s, cx| {
        let usage = &mut s.antigravity_usage[0];
        usage.refreshing = false;
        usage.manual_refresh = false;
        cx.notify();
    });
    assert!(!d.read(|s| s.antigravity_usage[0].manual_refresh));

    d.act(|s, cx| {
        let buckets = &mut s.antigravity_usage[0].group.as_mut().unwrap().buckets;
        buckets[0].reset_time = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
        buckets[1].disabled = true;
        cx.notify();
    });
    assert!(d.cx.debug_bounds("gemini-quota-detail-0").is_some(), "expired weekly reading");
    assert!(d.cx.debug_bounds("gemini-quota-detail-1").is_some(), "disabled five-hour window");
    assert!(d.cx.debug_bounds("usage-refresh").is_some());

    let _ = std::fs::remove_dir_all(base);
}

/// A finished turn is counted: "Chat" in the title bar opens the dashboard
/// with its tokens, spend and tools, a range can be picked, and Escape closes it.
#[gpui::test]
fn counts_turns_on_the_dashboard(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| c.set_value("greet the user", window, cx));
            s.submit(&super::Submit, window, cx);
        })
    });
    // Allow the edit it asks about.
    d.wait("the permission request", 60, |d| d.read(|s| s.current_thread().is_some_and(|t| t.awaiting_user())));
    let id = d.read(|s| {
        s.current_thread().unwrap().blocks.iter().find_map(|b| match b {
            crate::model::Block::Permission(p) if p.chosen.is_none() => Some(p.id),
            _ => None,
        })
    });
    d.act(|s, cx| s.answer(id.unwrap(), Some(("yes".into(), "Allow".into())), cx));
    d.wait("the turn to finish", 60, |d| d.read(|s| s.current_thread().is_some_and(|t| t.turn_began.is_none() && !t.blocks.is_empty())));
    let chat = d.cx.debug_bounds("open-dashboard").expect("Chat is in the title bar");
    d.cx.simulate_click(chat.center(), Modifiers::none());
    d.wait("the dashboard's numbers", 30, |d| d.read(|s| s.dashboard.as_ref().is_some_and(|d| d.stats.is_some())));
    assert!(d.cx.debug_bounds("dashboard").is_some(), "it's drawn in place of the threads");
    let stats = d.read(|s| s.dashboard.as_ref().and_then(|d| d.stats.clone()).unwrap());
    assert_eq!(stats.turns, 1);
    assert_eq!(stats.tokens, 42_500, "the mock agent's turn, cache included");
    assert_eq!(stats.models, vec![("mock-large".to_string(), 900)]);
    assert!(stats.cost > 0., "the session's cost went up during the turn");
    assert!(stats.tools.iter().any(|(k, n, _)| k == "Run" && *n >= 1), "tools counted: {:?}", stats.tools);
    assert!(stats.weeks.last().is_some_and(|w| w.adds > 0), "lines changed counted");
    assert_eq!((stats.allowed, stats.denied), (1, 0));

    d.act(|s, cx| s.set_range(crate::stats::Range::Year, cx));
    assert_eq!(d.read(|s| s.dashboard.as_ref().map(|d| d.range)), Some(crate::stats::Range::Year));
    d.keys("escape");
    assert!(d.read(|s| !s.dashboard_open()), "Escape closes it");
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// While an edit permission holds the first turn open, Return preserves the
/// follow-up backlog and ⌘Return injects an explicit steer ahead of it. The
/// compact send menu reaches the same direct-steer path.
#[gpui::test]
fn macos_split_send_queues_by_default_and_steers_explicitly(cx: &mut TestAppContext) {
    use crate::model::Block;

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();

    d.input("first turn waits for edit permission");
    d.keys("enter");
    d.wait("the first edit permission", 30, |d| {
        d.read(|s| {
            s.current_thread()
                .is_some_and(|t| t.awaiting_user() && t.can_steer_now())
        })
    });

    d.input("queued first");
    d.keys("enter");
    d.input("queued second");
    d.keys("enter");
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().queued.len()),
        2,
        "Return queues every active follow-up"
    );

    d.input("urgent keyboard steer");
    d.keys("cmd-enter");
    d.wait("the keyboard steer", 10, |d| {
        d.read(|s| {
            let t = s.current_thread().unwrap();
            t.blocks.iter().any(|b| matches!(b, Block::Text(text) if text.contains("Steered: urgent keyboard steer")))
                && t.can_steer_now()
        })
    });
    assert_eq!(
        d.read(|s| s
            .current_thread()
            .unwrap()
            .queued
            .iter()
            .map(|m| m.shown.to_string())
            .collect::<Vec<_>>()),
        ["queued first", "queued second"],
        "steering does not reorder the queued backlog"
    );

    d.input("urgent menu steer");
    let trigger =
        d.cx.debug_bounds("send-actions")
            .expect("the active composer exposes split send actions");
    d.cx.simulate_click(trigger.center(), Modifiers::none());
    d.settle();
    assert!(
        d.cx.debug_bounds("menu").is_some(),
        "the split menu opens from its debug selector"
    );
    d.keys("down down enter");
    d.wait("the menu steer", 10, |d| {
        d.read(|s| {
            let t = s.current_thread().unwrap();
            t.blocks.iter().any(
                |b| matches!(b, Block::Text(text) if text.contains("Steered: urgent menu steer")),
            )
        })
    });
    assert_eq!(d.read(|s| s.current_thread().unwrap().queued.len()), 2);

    let permission = d.read(|s| {
        s.current_thread()
            .unwrap()
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Permission(p) if p.chosen.is_none() => Some(p.id),
                _ => None,
            })
    });
    d.act(|s, cx| {
        s.answer(
            permission.unwrap(),
            Some(("yes".into(), "Allow".into())),
            cx,
        )
    });
    d.wait("the queued first turn", 30, |d| {
        d.read(|s| {
            s.current_thread().is_some_and(|t| {
                t.blocks
                    .iter()
                    .any(|b| matches!(b, Block::User(m) if m.text.as_ref() == "queued first"))
            })
        })
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A PIN mission from the status bar: offered, accepted, hidden, asked for
/// after turns end, missed twice, and put away by clicking elsewhere.
#[gpui::test]
fn plays_a_pin_mission_from_the_status_bar(cx: &mut TestAppContext) {
    use crate::missions::Phase;
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    assert!(!d.read(|s| s.missions_on()), "missions are disabled by default");
    assert!(d.cx.debug_bounds("mission-button").is_none());
    d.act(|s, cx| s.set_missions(true, cx));
    d.settle();
    let mail = d.cx.debug_bounds("mission-button").expect("the mail icon is in the status bar");
    d.cx.simulate_click(mail.center(), Modifiers::none());
    d.settle();
    assert!(d.read(|s| !s.mission_ui.open), "with no mission it does nothing");

    d.act(|s, cx| {
        s.missions.offer(crate::model::now_ms());
        cx.notify();
    });
    d.settle();
    d.cx.simulate_click(mail.center(), Modifiers::none());
    d.settle();
    assert!(d.cx.debug_bounds("mission-card").is_some(), "the card opens above the icon");
    let accept = d.cx.debug_bounds("mission-accept").expect("an offer to accept");
    d.cx.simulate_click(accept.center(), Modifiers::none());
    d.settle();
    let (pin, waits) = d.read(|s| {
        let m = s.missions.active.as_ref().unwrap();
        assert!(matches!(m.phase, Phase::Showing { .. }));
        (m.pin.clone(), m.wait_turns)
    });

    // The test's clock moves timers only when told to; the mission reads the real one.
    d.wait("the PIN to hide", 30, |d| {
        d.cx.executor().advance_clock(Duration::from_millis(250));
        d.read(|s| s.missions.active.as_ref().is_some_and(|m| matches!(m.phase, Phase::Waiting { .. })))
    });
    assert!(d.read(|s| !s.mission_ui.open), "the card goes with the digits");
    for _ in 0..waits {
        d.act(|s, cx| s.mission_turn_ended(cx));
    }
    assert!(d.read(|s| matches!(s.missions.active.as_ref().unwrap().phase, Phase::Recall { tries: 0 })));

    // Two wrong answers, typed.
    d.cx.simulate_click(mail.center(), Modifiers::none());
    d.settle();
    let wrong: String = pin.chars().map(|c| if c == '0' { '1' } else { '0' }).collect();
    let typed = wrong.chars().map(String::from).collect::<Vec<_>>().join(" ");
    d.keys(&typed);
    assert!(d.read(|s| matches!(s.missions.active.as_ref().unwrap().phase, Phase::Recall { tries: 1 })));
    d.wait("the shake", 10, |d| {
        d.cx.executor().advance_clock(Duration::from_millis(100));
        d.read(|s| s.mission_ui.entry.is_empty())
    });
    d.keys(&typed);
    assert!(d.read(|s| matches!(s.missions.active.as_ref().unwrap().phase, Phase::Done { solved: false })));
    assert_eq!(d.read(|s| s.missions.streak), 0);
    assert!(d.cx.debug_bounds("mission-card").is_some(), "the PIN is shown, not put away");

    // A click elsewhere puts it away and empties the mailbox.
    let card = d.cx.debug_bounds("mission-card").unwrap();
    d.cx.simulate_click(card.origin - point(px(0.), px(40.)) + point(px(300.), px(0.)), Modifiers::none());
    d.settle();
    assert!(d.read(|s| !s.mission_ui.open && s.missions.active.is_none()));

    // Saved off the main thread: give it a moment, then read it back.
    let db = d.read(|s| s.store.as_ref().unwrap().path().to_path_buf());
    let start = Instant::now();
    let saved = loop {
        let conn = rusqlite::Connection::open(&db).unwrap();
        let row: Option<(String, Option<bool>)> = conn.query_row("SELECT phase, solved FROM missions", [], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        if row.as_ref().is_some_and(|r| r.0 == "done") || start.elapsed() > Duration::from_secs(5) {
            break row;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(saved, Some(("done".into(), Some(false))));

    // Turned off, the icon goes.
    d.act(|s, cx| s.set_missions(false, cx));
    let ws = d.ws.clone();
    assert!(d.cx.update(|_, cx| ws.update(cx, |s, cx| s.mission_button(cx).is_none())));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Reduced motion keeps an incorrect PIN visibly marked, but never makes the
/// next attempt wait for an animation that is not being shown.
#[gpui::test]
fn reduced_motion_retries_a_pin_immediately(cx: &mut TestAppContext) {
    use crate::missions::{Mission, Phase};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let previous = std::env::var_os("CHAT_REDUCE_MOTION");
    unsafe { std::env::set_var("CHAT_REDUCE_MOTION", "1") };

    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.act(|s, cx| {
        s.set_missions(true, cx);
        let mut mission = Mission::new(99, 7, crate::model::now_ms());
        mission.pin = "1234".into();
        mission.phase = Phase::Recall { tries: 0 };
        s.missions.active = Some(mission);
        cx.notify();
    });
    let mail =
        d.cx.debug_bounds("mission-button")
            .expect("the offered mission is visible");
    d.cx.simulate_click(mail.center(), Modifiers::none());
    d.settle();

    d.keys("0 0 0 0");
    assert!(d.read(|s| {
        matches!(
            s.missions.active.as_ref().map(|m| m.phase),
            Some(Phase::Recall { tries: 1 })
        ) && s.mission_ui.entry.is_empty()
    }));

    d.keys("1 2 3 4");
    assert!(d.read(|s| matches!(
        s.missions.active.as_ref().map(|m| m.phase),
        Some(Phase::Done { solved: true })
    )));

    match previous {
        Some(value) => unsafe { std::env::set_var("CHAT_REDUCE_MOTION", value) },
        None => unsafe { std::env::remove_var("CHAT_REDUCE_MOTION") },
    }
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A short conversation keeps its content at the top of the readable pane;
/// virtual-list sizing must not vertically center or collapse it.
#[gpui::test]
fn short_thread_starts_at_the_top_of_the_transcript(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.act(|s, _| {
        let thread = s.current_thread_mut().unwrap();
        thread.blocks.push(Block::User(Message {
            text: "A short question.".into(),
            at: Some(1_000),
        }));
        thread
            .blocks
            .push(Block::Text("A short **answer**.".into()));
    });
    let transcript = d.read(|s| s.transcript.bounds());
    let reply =
        d.cx.debug_bounds("prompt-text-1")
            .expect("the visible short reply is mounted");
    assert!(
        reply.top() <= transcript.top() + px(160.),
        "short conversation drifted from the top: {reply:?} / {transcript:?}"
    );
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// A reopened, variable-height transcript builds only rows near the viewport;
/// ordinary wheel scrolling changes that small window without reconstructing
/// every historical message.
#[gpui::test]
fn virtualizes_a_long_persisted_thread_while_wheeling(cx: &mut TestAppContext) {
    use crate::model::{Block, Message};

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let previous_motion = std::env::var_os("CHAT_REDUCE_MOTION");
    unsafe { std::env::set_var("CHAT_REDUCE_MOTION", "1") };
    let (project, config) = fixture();
    {
        let mut d = boot(cx, &config);
        d.act(|s, _| {
            let thread = s.current_thread_mut().unwrap();
            for turn in 0..240 {
                if turn % 12 == 0 {
                    thread.blocks.push(Block::User(Message {
                        text: format!("Question {turn}: explain the synthetic fixture.").into(),
                        at: Some(1_000 + turn as i64),
                    }));
                } else {
                    let text = match turn % 3 {
                        0 => format!("## Reply {turn}\n\nA variable-height paragraph with **markdown** and a [link](https://example.test/{turn})."),
                        1 => format!("```rust\nfn example_{turn}() -> usize {{\n    {turn}\n}}\n```"),
                        _ => format!("Reply {turn}\n\n- first detail\n- second detail\n- third detail"),
                    };
                    thread.blocks.push(Block::Text(text));
                }
            }
        });
        d.act(|s, _| s.save_now());
    }

    let mut d = boot(cx, &config);
    d.settle();
    let sample = |d: &mut Driver, label: &str| {
        let (offset, max) = d.read(|s| (s.transcript.offset().y, s.transcript.max_offset().height));
        let probe = d.read(|s| s.transcript_render_probe());
        eprintln!(
            "long-thread {label}: built_rows={:?} built_blocks={:?} total_rows={} logical_markdown_parses={} offset={offset:?} max={max:?}",
            probe.built_rows,
            probe.built_block_ids,
            probe.total_rows,
            probe.logical_markdown_parses,
        );
        probe
    };

    let bottom = sample(&mut d, "bottom");
    assert!(
        bottom.peak_rich_rows_built < bottom.total_rows / 4,
        "cold reopen built too many rich rows: {bottom:?}"
    );
    let transcript = d.read(|s| s.transcript.bounds());
    d.cx.simulate_event(gpui::ScrollWheelEvent {
        position: transcript.center(),
        delta: gpui::ScrollDelta::Lines(point(0., 10_000.)),
        ..Default::default()
    });
    d.settle();
    let top = sample(&mut d, "top");
    let distant_dot =
        d.cx.debug_bounds("prompt-dot-180")
            .expect("the rail retains a control for a distant prompt");
    d.cx.simulate_click(distant_dot.center(), Modifiers::none());
    d.settle();
    let distant = sample(&mut d, "distant prompt");
    assert!(
        distant.built_block_ids.contains(&180),
        "the distant prompt did not mount its target: {distant:?}"
    );
    let distant_text =
        d.cx.debug_bounds("prompt-text-181")
            .expect("the text following the distant prompt is mounted");
    assert!(
        distant_text.top() >= transcript.top() && distant_text.bottom() <= transcript.bottom(),
        "the distant prompt text is outside the viewport: {distant_text:?} / {transcript:?}"
    );
    d.cx.simulate_event(gpui::ScrollWheelEvent {
        position: transcript.center(),
        delta: gpui::ScrollDelta::Lines(point(0., 10_000.)),
        ..Default::default()
    });
    d.settle();
    let mut wheel_redraws = Vec::new();
    for _ in 0..24 {
        let started = Instant::now();
        d.cx.simulate_event(gpui::ScrollWheelEvent {
            position: transcript.center(),
            delta: gpui::ScrollDelta::Lines(point(0., -10.)),
            ..Default::default()
        });
        d.settle();
        wheel_redraws.push(started.elapsed());
    }
    let middle = sample(&mut d, "middle");
    wheel_redraws.sort();
    eprintln!(
        "long-thread p50 wheel+redraw={:?}",
        wheel_redraws[wheel_redraws.len() / 2]
    );
    for (label, probe) in [("bottom", &bottom), ("top", &top), ("middle", &middle)] {
        assert_eq!(
            probe.total_rows, 240,
            "{label} retains the whole history logically"
        );
        assert!(
            probe.built_rows.len() < probe.total_rows / 4,
            "{label} rebuilt too much history: {probe:?}"
        );
        assert_eq!(
            probe.logical_markdown_parses, 0,
            "{label} reparsed logical Markdown on a steady frame: {probe:?}"
        );
    }
    assert!(
        top.built_block_ids.iter().all(|&block| block < 30),
        "top painted a distant range: {top:?}"
    );
    assert!(
        middle
            .built_block_ids
            .iter()
            .all(|&block| (30..180).contains(&block)),
        "middle did not paint its own range: {middle:?}"
    );
    assert!(
        bottom.built_block_ids.iter().all(|&block| block >= 210),
        "bottom painted an earlier range: {bottom:?}"
    );

    let reading_anchor = d.read(|s| s.transcript.state().logical_scroll_top());
    d.cx.simulate_resize(gpui::size(px(900.), px(760.)));
    d.settle();
    // Include both the resize frame and the subsequent normal redraw.
    d.act(|_, cx| cx.notify());
    d.settle();
    let resized = d.read(|s| s.transcript_render_probe());
    assert!(
        resized.peak_rich_rows_built < resized.total_rows / 4,
        "resize rebuilt history: {resized:?}"
    );
    let resized_anchor = d.read(|s| s.transcript.state().logical_scroll_top());
    let resized_offset = d.read(|s| s.transcript.offset().y);
    assert!(
        resized_anchor.item_ix == reading_anchor.item_ix
            && (resized_anchor.offset_in_item - reading_anchor.offset_in_item).abs() <= px(2.),
        "resize moved a detached reader from {reading_anchor:?} to {resized_anchor:?}"
    );

    d.act(|s, _| {
        s.current_thread_mut()
            .unwrap()
            .blocks
            .push(Block::Text("A new reply while reading.".into()))
    });
    let appended = d.read(|s| s.transcript_render_probe());
    assert_eq!(
        appended.logical_markdown_parses, 1,
        "an appended block must parse only itself, not historic Markdown: {appended:?}"
    );
    let (after_reading, still_reading) = d.read(|s| (s.transcript.offset().y, !s.follow));
    assert!(
        (after_reading - resized_offset).abs() <= px(2.),
        "new output moved a reader from {resized_offset:?} to {after_reading:?}"
    );
    assert!(
        still_reading,
        "new output takes over only when already at the end"
    );

    let resized_transcript = d.read(|s| s.transcript.bounds());
    d.cx.simulate_event(gpui::ScrollWheelEvent {
        position: resized_transcript.center(),
        delta: gpui::ScrollDelta::Lines(point(0., -10_000.)),
        ..Default::default()
    });
    d.settle();
    d.act(|s, _| {
        s.current_thread_mut()
            .unwrap()
            .blocks
            .push(Block::Text("A new reply while following.".into()))
    });
    let (end_offset, end_max, following) = d.read(|s| {
        (
            s.transcript.offset().y,
            s.transcript.max_offset().height,
            s.follow,
        )
    });
    assert!(
        following && (end_offset + end_max).abs() <= px(2.),
        "following output must stay at bottom: {end_offset:?} / {end_max:?}"
    );
    match previous_motion {
        Some(value) => unsafe { std::env::set_var("CHAT_REDUCE_MOTION", value) },
        None => unsafe { std::env::remove_var("CHAT_REDUCE_MOTION") },
    }
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Scrolling up from the bottom of a persisted thread into tall work-done
/// activity runs must move smoothly by the wheel delta instead of teleporting
/// when unvisited rows expand from 64px stubs to their real height.
#[gpui::test]
fn scrolling_up_over_tall_work_done_blocks_does_not_jump(cx: &mut TestAppContext) {
    use crate::{
        agent::{Kind, Status},
        model::{Block, Message, ToolCall},
        settings::ActivityMode,
    };

    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    {
        let mut d = boot(cx, &config);
        d.act(|s, cx| {
            s.settings.activity = ActivityMode::Visible;
            let thread = s.current_thread_mut().unwrap();
            for turn in 0..8 {
                thread.blocks.push(Block::User(Message {
                    text: format!("Turn {turn}: run checks and inspect files.").into(),
                    at: Some(1_000 + turn as i64),
                }));
                for step in 0..16 {
                    thread.blocks.push(Block::Tool(ToolCall {
                        id: format!("t-{turn}-{step}"),
                        title: format!("Read src/module_{turn}/file_{step}.rs"),
                        kind: Kind::Read,
                        status: Status::Done,
                        output: String::new(),
                        diffs: Vec::new(),
                        locations: Vec::new(),
                    }));
                }
                thread.blocks.push(Block::Text(format!(
                    "Completed turn {turn} after inspecting all files."
                )));
            }
            cx.notify();
        });
        d.act(|s, _| s.save_now());
    }

    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(1000.), px(700.)));
    d.settle();
    d.act(|s, cx| {
        s.settings.activity = ActivityMode::Visible;
        cx.notify();
    });
    d.settle();

    let transcript = d.read(|s| s.transcript.bounds());
    let step_px = px(40.);
    for step in 0..40 {
        let before_row = d.read(|s| s.transcript.first_visible_row());
        let before_top = d.read(|s| s.transcript.state().bounds_for_item(before_row).map(|b| b.top()));
        d.cx.simulate_event(gpui::ScrollWheelEvent {
            position: transcript.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), step_px)),
            ..Default::default()
        });
        d.settle();
        let after_top = d.read(|s| s.transcript.state().bounds_for_item(before_row).map(|b| b.top()));
        if let (Some(before), Some(after)) = (before_top, after_top) {
            let moved = after - before;
            assert!(
                moved >= px(-1.) && moved <= step_px + px(8.),
                "scroll-up step {step} jumped instead of moving smoothly: before={before:?} after={after:?} moved={moved:?} (expected <= {step_px:?})"
            );
        }
    }
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn context_kill_switch_auto_hands_off_at_turn_end_and_on_submit(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(1000.), px(700.)));
    d.settle();

    assert!(d.read(|s| s.auto_handoff_on()));
    let old_id = d.read(|s| s.current_thread().unwrap().id);
    d.act(|s, cx| {
        let t = s.current_thread_mut().unwrap();
        t.pinned_at = Some(crate::model::now_ms());
        t.submit("first task", "first task".into(), false);
        t.blocks.push(crate::model::Block::Text("Completed first task.".into()));
        t.state = crate::model::ThreadState::Done;
        t.usage = Some((210_000, 1_000_000));
        s.maybe_auto_handoff(old_id, cx);
        assert_eq!(
            s.current_thread().unwrap().id,
            old_id,
            "21% of a 1.0M window (below 500K default cap) stays in the current thread"
        );
        assert!(
            s.current_thread().unwrap().is_pinned(),
            "pinned thread stays pinned below its context limit"
        );
        let t = s.current_thread_mut().unwrap();
        t.usage = Some((510_000, 1_000_000));
        s.maybe_auto_handoff(old_id, cx);
        cx.notify();
    });
    d.settle();

    let new_id = d.read(|s| s.current_thread().unwrap().id);
    assert_ne!(new_id, old_id, "turn-end auto-handoff switches to a fresh thread");
    let old_still_pinned = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .find(|t| t.id == old_id)
            .is_some_and(|t| t.is_pinned())
    });
    assert!(
        !old_still_pinned,
        "thread reaching its context limit is auto-removed from pinned threads"
    );
    let ws = d.ws.clone();
    let seeded = d.cx.update(|_, cx| ws.read(cx).composer.read(cx).value().to_string());
    assert!(
        seeded.trim().is_empty(),
        "fresh thread composer stays empty for the next task: {seeded:?}"
    );
    let has_pending_handoff = d.read(|s| {
        s.pending_handoff_seed
            .as_ref()
            .is_some_and(|(id, digest)| *id == new_id && digest.contains("Completed first task."))
    });
    assert!(
        has_pending_handoff,
        "fresh thread attaches the handoff digest as pending context"
    );
    let old_has_notice = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .find(|t| t.id == old_id)
            .is_some_and(|t| {
                t.blocks.iter().any(|b| {
                    matches!(b, crate::model::Block::Notice(text) if text.contains("Context limit reached"))
                })
            })
    });
    assert!(old_has_notice, "old thread records why it handed off");

    // Switching back to the over-limit thread and submitting triggers the kill switch.
    d.act(|s, cx| {
        let idx = s
            .current_project()
            .threads
            .iter()
            .position(|t| t.id == old_id)
            .unwrap();
        s.select_thread(idx, cx);
    });
    d.settle();
    d.input("follow up on bloated thread");
    d.cx.dispatch_action(super::Submit);
    d.settle();

    let after_submit_id = d.read(|s| s.current_thread().unwrap().id);
    assert_ne!(after_submit_id, old_id, "submit kill switch moves to a fresh thread");
    assert!(
        d.read(|s| {
            s.current_thread()
                .unwrap()
                .blocks
                .iter()
                .any(|b| matches!(b, crate::model::Block::User(m) if m.text == "follow up on bloated thread"))
        }),
        "fresh thread submits the user's message"
    );

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn skills_side_tab_keeps_summary_and_profiles_sticky_above_scroll_area(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    d.settle();

    d.act(|s, cx| {
        s.side = super::Side::Skills;
        s.set_side_open(true, false, cx);
    });
    d.settle();

    let profile_bounds = d
        .cx
        .debug_bounds("skill-profile-all")
        .expect("Skill Profiles card is visible");
    let scroll_bounds = d
        .cx
        .debug_bounds("side-page")
        .expect("Skills scroll container is visible");
    assert!(
        scroll_bounds.top() >= profile_bounds.bottom(),
        "Skills scroll area ({scroll_bounds:?}) must sit below sticky profile bar ({profile_bounds:?})"
    );

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn cmd_l_toggles_right_side_panel(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(1100.), px(700.)));
    d.settle();

    assert!(d.read(|s| s.side_open), "right side panel starts open");
    d.keys("cmd-l");
    assert!(!d.read(|s| s.side_open), "⌘L closes the right side panel");
    d.keys("cmd-l");
    assert!(d.read(|s| s.side_open), "⌘L reopens the right side panel");

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
