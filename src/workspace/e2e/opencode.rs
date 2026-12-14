use super::{E2E, TabKind, boot, fixture};
use crate::{
    agent::{Answer, Event, Kind, Status, Stop},
    model::{Block, ThreadState, WorkMode},
    settings::{Settings, ThemePreset},
    theme,
    workspace::{
        Side,
        chat::TranscriptRow,
        chrome::{FocusArea, shortcut_hints},
    },
};
use gpui::{Focusable as _, Modifiers, px};
use std::path::Path;

/// Writes a minimal ACP mock agent script for deterministic OpenCode E2E tests.
/// - Echoes received prompt text back in `agent_message_chunk` (capped safely).
/// - When `edit_files` is true and prompt contains `"edit"`, modifies `src/main.rs`
///   and creates `created_by_agent.txt` inside the session `cwd`.
fn write_opencode_mock_agent(base: &Path, edit_files: bool) -> std::path::PathBuf {
    let script = base.join("opencode-mock.py");
    let edit_flag = if edit_files { "True" } else { "False" };
    let body = format!(
        r#"#!/usr/bin/env python3
import json
import os
import sys

EDIT_FILES = {edit_flag}
cwds = {{}}

def send(msg):
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", **msg}}) + "\n")
    sys.stdout.flush()

def update(session, body):
    send({{"method": "session/update", "params": {{"sessionId": session, "update": body}}}})

for line in sys.stdin:
    try:
        msg = json.loads(line)
    except ValueError:
        continue
    method, rid, params = msg.get("method"), msg.get("id"), msg.get("params") or {{}}
    if method == "initialize":
        send({{"id": rid, "result": {{
            "protocolVersion": 1,
            "agentCapabilities": {{"loadSession": True}},
            "authMethods": [],
            "_meta": {{"steering": {{"supported": True}}}},
            "agentInfo": {{"name": "opencode-mock", "title": "OpenCode Mock", "version": "0.1.0"}}
        }}}})
    elif method == "session/new":
        sid = f"oc-{{len(cwds) + 1}}"
        cwds[sid] = params.get("cwd", ".")
        send({{"id": rid, "result": {{"sessionId": sid, "configOptions": []}}}})
        update(sid, {{"sessionUpdate": "available_commands_update", "availableCommands": [
            {{"name": "review", "description": "Review changes"}}
        ]}})
    elif method == "session/prompt":
        sid = params["sessionId"]
        cwd = cwds.get(sid, ".")
        prompt = "".join(b.get("text", "") for b in params.get("prompt", []))
        if EDIT_FILES and "edit" in prompt.lower():
            main_path = os.path.join(cwd, "src", "main.rs")
            with open(main_path, "r", encoding="utf-8") as f:
                old_text = f.read()
            new_text = old_text + "// edited by opencode mock\n"
            with open(main_path, "w", encoding="utf-8") as f:
                f.write(new_text)
            created_path = os.path.join(cwd, "created_by_agent.txt")
            with open(created_path, "w", encoding="utf-8") as f:
                f.write("created during turn\n")
            update(sid, {{
                "sessionUpdate": "tool_call",
                "toolCallId": "oc-edit-1",
                "title": "Edit src/main.rs",
                "kind": "edit",
                "status": "completed",
                "content": [{{"type": "diff", "path": main_path, "oldText": old_text, "newText": new_text}}]
            }})
        update(sid, {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "ECHO:" + prompt}}}})
        send({{"id": rid, "result": {{"stopReason": "end_turn"}}}})
    elif method == "session/set_config_option":
        send({{"id": rid, "result": {{"configOptions": []}}}})
    elif rid is not None:
        send({{"id": rid, "error": {{"code": -32601, "message": f"Method not found: {{method}}"}}}})
"#
    );
    std::fs::write(&script, body).unwrap();
    script
}

fn configure_mock_agent(config: &Path, project: &Path, script: &Path) {
    let settings = serde_json::json!({
        "projects": [project],
        "agents": [{ "name": "OpenCodeMock", "command": "python3", "args": [script] }],
    });
    std::fs::write(config.join("settings.json"), settings.to_string()).unwrap();
}

/// AC1: Default ThemePreset remains DraculaSoft; switching to OpenCode applies
/// 0x101010 / 0xf1ece4 and 4px corners, and toggling pref-monospace-ui updates
/// theme::is_monospace_ui() and theme::ui_font().
#[gpui::test]
fn theme_and_flush_layout(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(ThemePreset::default(), ThemePreset::DraculaSoft);
    assert!(!Settings::default().monospace_ui);

    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(1000.), px(700.)));
    d.settle();

    // Ensure clean baseline before switching.
    d.act(|s, cx| s.set_monospace_ui(false, cx));
    d.cx.update(|window, cx| {
        let palette = theme::palette(cx);
        assert_eq!(palette.flat_radius, None);
        assert_eq!(gpui_component::Theme::global(cx).radius, px(8.));
        assert!(!theme::is_monospace_ui());
        assert!(!d.ws.read(cx).settings.is_opencode_theme(true));
        let _ = window;
    });

    // Switch to OpenCode dark preset and verify tokens + 4px corner radius.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.set_theme_preset(ThemePreset::OpenCode, true, window, cx);
        });
    });
    d.settle();

    d.cx.update(|_, cx| {
        let palette = theme::palette(cx);
        assert_eq!(palette.background, 0x101010);
        assert_eq!(palette.text, 0xf1ece4);
        assert_eq!(palette.flat_radius, Some(4.0));
        assert!(palette.is_opencode());
        assert_eq!(gpui_component::Theme::global(cx).radius, px(4.));
        assert_eq!(gpui_component::Theme::global(cx).radius_lg, px(4.));
        assert!(ws.read(cx).settings.is_opencode_theme(true));
    });

    // Open Preferences, filter to monospace UI, and click the pref-monospace-ui switch.
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.open_prefs(&super::super::OpenPreferences, window, cx);
            s.prefs_search
                .update(cx, |i, cx| i.set_value("monospace", window, cx));
        });
    });
    d.settle();

    let toggle = d
        .cx
        .debug_bounds("pref-monospace-ui")
        .expect("pref-monospace-ui switch should render in Preferences");
    d.cx.simulate_click(toggle.center(), Modifiers::none());
    d.settle();

    assert!(d.read(|s| s.settings.monospace_ui));
    assert!(theme::is_monospace_ui());
    assert_eq!(theme::ui_font(), theme::mono());
    d.cx.update(|_, cx| {
        assert_eq!(gpui_component::Theme::global(cx).font_family, theme::mono());
    });

    // Reset thread-local monospace state so subsequent tests start cleanly.
    let toggle_back = d.cx.debug_bounds("pref-monospace-ui").unwrap();
    d.cx.simulate_click(toggle_back.center(), Modifiers::none());
    d.settle();
    assert!(!theme::is_monospace_ui());

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// AC2: Tab in focused composer toggles Build <-> Plan while keeping focus and
/// yielding to active `/` and `@` pickers; Plan mode blocks Edit/Execute even when
/// allow_all_permissions == true while permitting Read.
#[gpui::test]
fn tab_toggles_work_mode_and_plan_blocks_edits(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.wait("mock slash commands and ready session", 15, |d| {
        d.read(|s| {
            s.current_thread()
                .is_some_and(|t| t.ready && t.commands.iter().any(|(n, _)| n == "review"))
        })
    });

    let composer_focused = |d: &mut super::Driver<'_>| {
        let ws = d.ws.clone();
        d.cx.update(|window, cx| {
            ws.read(cx)
                .composer
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        })
    };

    assert_eq!(
        d.read(|s| s.current_thread().unwrap().work_mode),
        WorkMode::Build
    );
    assert!(d.cx.debug_bounds("composer-work-mode-badge").is_some());

    // Pressing Tab toggles Build -> Plan -> Build while keeping composer focused.
    d.keys("tab");
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().work_mode),
        WorkMode::Plan
    );
    assert!(composer_focused(&mut d), "Tab must keep composer focused");

    d.keys("tab");
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().work_mode),
        WorkMode::Build
    );
    assert!(composer_focused(&mut d), "Tab must keep composer focused");

    // Tab yields to active `/` command picker.
    d.input("/rev");
    d.keys("tab");
    let after_cmd = d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).value().to_string());
    assert_eq!(after_cmd, "/review ");
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().work_mode),
        WorkMode::Build,
        "Tab must accept command instead of toggling work mode"
    );

    // Clear and test Tab yielding to active `@` mention picker.
    d.keys("cmd-a");
    d.keys("backspace");
    d.input("@main");
    d.wait("file mention index", 10, |d| {
        d.read(|s| !s.mention_indexing && s.mention_index.is_some())
    });
    d.keys("tab");
    assert_eq!(d.read(|s| s.file_mentions.borrow().len()), 1);
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().work_mode),
        WorkMode::Build,
        "Tab must accept mention instead of toggling work mode"
    );
    d.keys("cmd-a");
    d.keys("backspace");

    // Toggle to Plan mode and verify read-only permission enforcement.
    d.keys("tab");
    assert_eq!(
        d.read(|s| s.current_thread().unwrap().work_mode),
        WorkMode::Plan
    );

    let (tid, session_gen) = d.read(|s| {
        let t = s.current_thread().unwrap();
        (t.id, t.session.as_ref().map_or(0, |sess| sess.generation))
    });
    let answers = || {
        vec![
            Answer {
                id: "allow".into(),
                name: "Allow".into(),
                allow: true,
            },
            Answer {
                id: "deny".into(),
                name: "Deny".into(),
                allow: false,
            },
        ]
    };

    d.act(|s, cx| {
        let t = s.current_thread_mut().unwrap();
        t.state = ThreadState::Running;
        t.allow_all_permissions = true;

        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 101,
                tool: "edit-101".into(),
                title: "Edit src/main.rs".into(),
                kind: Some(Kind::Edit),
                answers: answers(),
            },
            cx,
        );
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 102,
                tool: "bash-102".into(),
                title: "Run rm -rf".into(),
                kind: Some(Kind::Execute),
                answers: answers(),
            },
            cx,
        );
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 103,
                tool: "read-103".into(),
                title: "Read Cargo.toml".into(),
                kind: Some(Kind::Read),
                answers: answers(),
            },
            cx,
        );
    });

    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.awaiting_user(), "Plan mode must resolve permissions without stalling");
        let p_edit = t.blocks.iter().find_map(|b| match b {
            Block::Permission(p) if p.id == 101 => Some(p),
            _ => None,
        }).unwrap();
        assert_eq!(p_edit.allowed(), Some(false));

        let p_exec = t.blocks.iter().find_map(|b| match b {
            Block::Permission(p) if p.id == 102 => Some(p),
            _ => None,
        }).unwrap();
        assert_eq!(p_exec.allowed(), Some(false));

        let p_read = t.blocks.iter().find_map(|b| match b {
            Block::Permission(p) if p.id == 103 => Some(p),
            _ => None,
        }).unwrap();
        assert_eq!(p_read.allowed(), Some(true));

        assert!(
            t.blocks.iter().any(|b| matches!(b, Block::Notice(n) if n.contains("Plan mode"))),
            "Plan mode should explain why mutating tools were blocked"
        );
    });

    // Calling allow_all_for_thread while in Plan mode must block mutating pending
    // permissions rather than enabling allow-all or approving edits.
    d.act(|s, cx| {
        let t = s.current_thread_mut().unwrap();
        t.allow_all_permissions = false;
        s.on_event(
            tid,
            session_gen,
            Event::Tool {
                id: "edit-104".into(),
                patch: crate::agent::ToolPatch {
                    kind: Some(Kind::Edit),
                    title: Some("Edit lib.rs".into()),
                    status: Some(Status::Pending),
                    ..Default::default()
                },
            },
            cx,
        );
        s.on_event(
            tid,
            session_gen,
            Event::Tool {
                id: "read-105".into(),
                patch: crate::agent::ToolPatch {
                    kind: Some(Kind::Read),
                    title: Some("Read lib.rs".into()),
                    status: Some(Status::Pending),
                    ..Default::default()
                },
            },
            cx,
        );
        let t = s.current_thread_mut().unwrap();
        t.blocks.push(Block::Permission(crate::model::Permission {
            id: 104,
            title: "Edit lib.rs".into(),
            answers: answers(),
            chosen: None,
            tool: "edit-104".into(),
        }));
        t.blocks.push(Block::Permission(crate::model::Permission {
            id: 105,
            title: "Read lib.rs".into(),
            answers: answers(),
            chosen: None,
            tool: "read-105".into(),
        }));
        s.allow_all_for_thread(cx);
    });
    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.allow_all_permissions, "Plan mode must not enable allow_all_permissions");
        assert!(!t.awaiting_user());
        let p_edit = t.blocks.iter().find_map(|b| match b {
            Block::Permission(p) if p.id == 104 => Some(p),
            _ => None,
        }).unwrap();
        assert_eq!(p_edit.allowed(), Some(false));
        let p_read = t.blocks.iter().find_map(|b| match b {
            Block::Permission(p) if p.id == 105 => Some(p),
            _ => None,
        }).unwrap();
        assert_eq!(p_read.allowed(), Some(true));
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// AC3: Typing `!echo opencode_ok` enters shell mode (`composer-shell-badge`),
/// suppresses `/` & `@` menus, runs the command into `Block::Shell`, and attaches
/// `<shell_output ...>` to the next outgoing prompt while keeping `Block::User.text` clean.
#[gpui::test]
fn inline_shell_runs_and_attaches_output(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let script = write_opencode_mock_agent(project.parent().unwrap(), false);
    configure_mock_agent(&config, &project, &script);
    let mut d = boot(cx, &config);
    d.wait("mock agent ready", 15, |d| {
        d.read(|s| s.current_thread().is_some_and(|t| t.ready))
    });

    d.input("!echo /rev @main");
    assert!(
        d.cx.debug_bounds("composer-shell-badge").is_some(),
        "shell badge must appear when composer starts with !"
    );
    d.cx.update(|window, cx| {
        let s = d.ws.read(cx);
        assert!(
            !s.is_command_menu_open(window, cx),
            "slash menu must stay suppressed in shell mode"
        );
        assert!(
            !s.is_mention_menu_open(window, cx),
            "mention menu must stay suppressed in shell mode"
        );
    });

    // ShellComposer Escape clears the `!ls` draft in an idle composer.
    d.keys("cmd-a");
    d.keys("backspace");
    d.input("!ls");
    assert_eq!(
        d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).value().to_string()),
        "!ls"
    );
    d.keys("escape");
    assert_eq!(
        d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).value().to_string()),
        "",
        "Escape in idle ShellComposer must clear the ! shell draft"
    );

    d.input("!echo opencode_ok");
    d.keys("enter");

    d.wait("inline shell command completion", 15, |d| {
        d.read(|s| {
            s.current_thread().unwrap().blocks.iter().any(|b| {
                matches!(
                    b,
                    Block::Shell(exec)
                        if !exec.running
                            && exec.exit_code == Some(0)
                            && exec.output.contains("opencode_ok")
                )
            })
        })
    });
    assert!(d.cx.debug_bounds("shell-block-0").is_some());

    d.input("explain shell result");
    d.keys("enter");
    d.wait("agent reply echoing attached shell output", 15, |d| {
        d.read(|s| s.current_thread().is_some_and(|t| t.state == ThreadState::Done))
    });

    d.read(|s| {
        let t = s.current_thread().unwrap();
        let shell = t
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Shell(exec) => Some(exec),
                _ => None,
            })
            .unwrap();
        assert!(shell.consumed, "shell output must be marked consumed after next prompt");

        let user = t
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::User(m) => Some(m),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            user.text.as_ref(),
            "explain shell result",
            "visible user block must not duplicate raw shell output"
        );

        let reply = t
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert!(
            reply.contains("<shell_output command=\"echo opencode_ok\" exit_code=\"0\">"),
            "outgoing prompt must include shell_output wrapper, got: {reply}"
        );
        assert!(reply.contains("opencode_ok"));
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// AC4: Forking from a completed turn creates an independent thread with `[0..=turn]`
/// while leaving parent untouched; reverting rolls back blocks, restores prompt to
/// composer, restores tracked files, and removes post-turn created files.
#[gpui::test]
fn revert_and_fork_turn(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let before_main = std::fs::read_to_string(project.join("src/main.rs")).unwrap();
    let script = write_opencode_mock_agent(project.parent().unwrap(), true);
    configure_mock_agent(&config, &project, &script);
    let mut d = boot(cx, &config);
    d.wait("mock agent ready", 15, |d| {
        d.read(|s| s.current_thread().is_some_and(|t| t.ready))
    });

    d.input("please edit main");
    d.keys("enter");
    d.wait("edit turn and diff summary", 15, |d| {
        d.read(|s| {
            s.current_thread()
                .is_some_and(|t| t.state == ThreadState::Done && !t.turn_diffs.is_empty())
        })
    });

    let edited_main = std::fs::read_to_string(project.join("src/main.rs")).unwrap();
    assert!(edited_main.contains("// edited by opencode mock"));
    assert!(project.join("created_by_agent.txt").exists());
    assert!(d.cx.debug_bounds("turn-fork-0").is_some());
    assert!(d.cx.debug_bounds("turn-revert-0").is_some());

    let parent_id = d.read(|s| s.current_thread().unwrap().id);
    let parent_blocks_before_fork = d.read(|s| s.current_thread().unwrap().blocks.len());

    // Fork from turn 0.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| s.fork_from_turn(0, window, cx));
    });
    d.settle();

    d.read(|s| {
        let threads = &s.current_project().threads;
        assert_eq!(threads.len(), 2);
        let forked = s.current_thread().unwrap();
        assert_ne!(forked.id, parent_id);
        assert_eq!(forked.blocks.len(), parent_blocks_before_fork);
        assert!(forked.pending_fork_context.is_some());
        let parent = threads.iter().find(|t| t.id == parent_id).unwrap();
        assert_eq!(parent.blocks.len(), parent_blocks_before_fork);
    });

    // Switch back to parent thread and revert turn 0.
    let parent_idx = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .position(|t| t.id == parent_id)
            .unwrap()
    });
    d.act(|s, cx| s.select_thread(parent_idx, cx));
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| s.revert_to_turn(0, window, cx));
    });
    d.wait("working tree revert to restore file and remove created file", 15, |_| {
        !project.join("created_by_agent.txt").exists()
            && std::fs::read_to_string(project.join("src/main.rs")).ok().as_deref()
                == Some(before_main.as_str())
    });

    d.cx.update(|_, cx| {
        let s = ws.read(cx);
        let parent = s.current_thread().unwrap();
        assert!(parent.blocks.is_empty());
        assert!(parent.turn_diffs.is_empty());
        assert_eq!(s.composer.read(cx).value(), "please edit main");
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// AC5: Completed turn editing tracked files computes TurnDiffSummary, renders
/// `turn-diff-chip-{turn_block}`, and clicking opens Side::Changes + file diff tab.
#[gpui::test]
fn turn_diff_chip_opens_git_diff(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let script = write_opencode_mock_agent(project.parent().unwrap(), true);
    configure_mock_agent(&config, &project, &script);
    let mut d = boot(cx, &config);
    d.wait("mock agent ready", 15, |d| {
        d.read(|s| s.current_thread().is_some_and(|t| t.ready))
    });

    d.input("edit src/main.rs");
    d.keys("enter");
    d.wait("turn diff summary and chip", 15, |d| {
        d.read(|s| {
            s.current_thread()
                .is_some_and(|t| t.state == ThreadState::Done && t.diff_summary_for_turn(0).is_some())
        }) && d.cx.debug_bounds("turn-diff-chip-0").is_some()
    });

    d.read(|s| {
        let summary = s.current_thread().unwrap().diff_summary_for_turn(0).unwrap();
        assert!(
            summary.files.iter().any(|f| f.path == std::path::Path::new("src/main.rs") && f.adds > 0),
            "expected src/main.rs diff stat in summary: {:?}",
            summary.files
        );
    });

    let chip = d.cx.debug_bounds("turn-diff-chip-0").unwrap();
    d.cx.simulate_click(chip.center(), Modifiers::none());
    d.settle();

    assert!(d.read(|s| s.side_open && s.side == Side::Changes));
    let expected_main = project.join("src/main.rs");
    assert!(
        matches!(
            d.active(),
            TabKind::GitDiff(path, false) | TabKind::Diff(path) if path == expected_main || path == project.join("created_by_agent.txt")
        ),
        "unexpected active tab after clicking diff chip: {:?}",
        d.active()
    );

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// AC6: OpenCode task-execution flow replaces legacy "Worked" cards and stacked
/// "Allow" pill rows: active tools and pending permissions render inline with
/// `allow-all-{id}`, Escape cancels cleanly, and settled allowed permissions do not stack.
#[gpui::test]
fn opencode_task_flow_replaces_legacy_cards(cx: &mut gpui::TestAppContext) {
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
            Answer {
                id: "allow".into(),
                name: "Allow".into(),
                allow: true,
            },
            Answer {
                id: "deny".into(),
                name: "Deny".into(),
                allow: false,
            },
        ]
    };

    // Inject an active turn with a running tool and a pending permission prompt.
    d.act(|s, cx| {
        let t = s.current_thread_mut().unwrap();
        t.state = ThreadState::Running;
        t.blocks.push(Block::User(crate::model::Message::now("run checks")));
        s.on_event(
            tid,
            session_gen,
            Event::Tool {
                id: "t-run".into(),
                patch: crate::agent::ToolPatch {
                    kind: Some(Kind::Execute),
                    title: Some("cargo test".into()),
                    status: Some(Status::Running),
                    ..Default::default()
                },
            },
            cx,
        );
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 77,
                tool: "t-run".into(),
                title: "Run cargo test".into(),
                kind: Some(Kind::Execute),
                answers: answers(),
            },
            cx,
        );
    });

    assert!(
        d.cx.debug_bounds("allow-all-77").is_some(),
        "pending permission must render inline prompt with allow-all-77"
    );
    d.read(|s| {
        assert!(s.transcript_row_for_block(2).is_some());
        assert_eq!(s.transcript_bound_rows.borrow().as_ref().unwrap().len(), 3);
    });

    // Approve via Enter (empty composer approves pending permission) and verify
    // settled allowed permission is removed from TranscriptPlan and bound rows.
    d.keys("enter");
    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.awaiting_user());
        assert!(t.blocks.iter().any(|b| matches!(b, Block::Permission(p) if p.id == 77 && p.allowed() == Some(true))));
        assert!(
            s.transcript_row_for_block(2).is_none(),
            "settled allowed permission must be suppressed from transcript rows"
        );
        assert_eq!(s.transcript_bound_rows.borrow().as_ref().unwrap().len(), 2);
    });

    // Denied permission resolves cleanly and keeps a quiet settled row without waiting.
    d.act(|s, cx| {
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 78,
                tool: "t-del".into(),
                title: "rm temp".into(),
                kind: Some(Kind::Execute),
                answers: answers(),
            },
            cx,
        );
    });
    assert!(d.cx.debug_bounds("allow-all-78").is_some());
    let ws_focus = d.read(|s| s.focus.clone());
    d.cx.update(|window, _| ws_focus.focus(window));
    d.settle();
    d.keys("n");
    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.awaiting_user());
        assert!(t.blocks.iter().any(|b| matches!(b, Block::Permission(p) if p.id == 78 && p.allowed() == Some(false))));
        assert!(s.transcript_row_for_block(3).is_some());
    });

    // Test real Escape interruption against live mock-agent.py (without manual TurnEnded injection).
    // 1. Running turn with no pending permission: Escape sends session/cancel -> Stop::Cancelled
    //    and clears the live active status row.
    d.keys("cmd-n");
    d.wait("fresh thread ready for running turn", 15, |d| {
        d.read(|s| s.current_thread().is_some_and(|t| t.ready))
    });
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| {
                c.focus(window, cx);
                c.set_value("greet the user", window, cx);
            });
            s.submit(&super::super::Submit, window, cx);
        });
    });
    d.wait("running turn before permission request", 15, |d| {
        d.read(|s| {
            s.current_thread().is_some_and(|t| {
                t.state.busy()
                    && !t.awaiting_user()
                    && !t.plan.is_empty()
                    && t.blocks
                        .iter()
                        .any(|b| matches!(b, Block::Thought(_) | Block::Text(_)))
            })
        })
    });
    assert!(d.cx.debug_bounds("chat-plan-toggle").is_some());
    d.read(|s| {
        assert!(
            s.transcript_bound_rows.borrow().as_ref().is_some_and(|rows| {
                rows.iter()
                    .any(|r| matches!(r, TranscriptRow::Working | TranscriptRow::Activity { live: true, .. }))
            }),
            "active inline status/activity row must render while turn is running"
        );
    });
    d.keys("escape");
    d.wait("real session/cancel to finish running turn", 15, |d| {
        d.read(|s| {
            s.current_thread().is_some_and(|t| {
                !t.state.busy()
                    && !t.awaiting_user()
                    && t.blocks.iter().any(|b| matches!(b, Block::TurnEnded { .. }))
            })
        })
    });
    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(
            !s.transcript_bound_rows.borrow().as_ref().is_some_and(|rows| {
                rows.iter()
                    .any(|r| matches!(r, TranscriptRow::Working | TranscriptRow::Activity { live: true, .. }))
            }),
            "active inline status/activity row must clear once Stop::Cancelled completes"
        );
        assert!(
            !t.ending_summary().contains("Worked"),
            "legacy Worked summary must not appear"
        );
    });

    // 2. Running turn with pending permission + active plan (`chat-plan-toggle`):
    //    Escape invokes stop(cx) -> session/cancel, settles/dismisses pending permission, and stops turn.
    d.keys("cmd-n");
    d.wait("fresh thread ready for permission cancel turn", 15, |d| {
        d.read(|s| s.current_thread().is_some_and(|t| t.ready))
    });
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.composer.update(cx, |c, cx| {
                c.focus(window, cx);
                c.set_value("greet the user", window, cx);
            });
            s.submit(&super::super::Submit, window, cx);
        });
    });
    d.wait("pending permission and chat-plan-toggle", 30, |d| {
        d.read(|s| {
            s.current_thread()
                .is_some_and(|t| t.state.busy() && t.awaiting_user() && !t.plan.is_empty())
        }) && d.cx.debug_bounds("chat-plan-toggle").is_some()
    });
    let perm_id = d.read(|s| s.current_thread().unwrap().first_pending_permission().unwrap().id);
    let allow_all_sel: &'static str =
        Box::leak(format!("allow-all-{perm_id}").into_boxed_str());
    assert!(d.cx.debug_bounds(allow_all_sel).is_some());
    d.keys("escape");
    d.wait("real session/cancel to dismiss permission and finish turn", 15, |d| {
        d.read(|s| {
            s.current_thread()
                .is_some_and(|t| !t.state.busy() && !t.awaiting_user())
        })
    });
    d.read(|s| {
        let t = s.current_thread().unwrap();
        assert!(!t.state.busy());
        assert!(!t.awaiting_user());
        assert!(t.blocks.iter().any(|b| matches!(
            b,
            Block::Permission(p) if p.id == perm_id && p.chosen.as_deref() == Some("Dismissed")
        )));
        assert!(
            !s.transcript_bound_rows
                .borrow()
                .as_ref()
                .is_some_and(|rows| rows.iter().any(|r| matches!(r, TranscriptRow::Working | TranscriptRow::Activity { live: true, .. }))),
            "no live status or live activity row may remain after Stop::Cancelled"
        );
        assert!(
            !t.ending_summary().contains("Worked"),
            "legacy Worked summary must not appear"
        );
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// AC7: active_focus_area, shortcut_hints, and status-keybind-hints update across
/// Composer, ShellComposer, PermissionPrompt, Sidebar, and GitPanel while
/// install-update remains rightmost in status().
#[gpui::test]
fn footer_hints_track_focus_area(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    let mut d = boot(cx, &config);
    d.cx.simulate_resize(gpui::size(px(1000.), px(700.)));
    d.settle();

    d.act(|s, cx| {
        s.own_repo = Some(project.clone());
        cx.notify();
    });

    // 1. Composer focus
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        let s = ws.read(cx);
        assert_eq!(s.active_focus_area(window, cx), FocusArea::Composer);
        let hint = shortcut_hints(FocusArea::Composer, WorkMode::Build, false, false);
        assert!(hint.contains("! Shell"));
    });
    let hints_bounds = d
        .cx
        .debug_bounds("status-keybind-hints")
        .expect("status-keybind-hints must render");
    let install_bounds = d
        .cx
        .debug_bounds("install-update")
        .expect("install-update must render");
    assert!(
        install_bounds.left() >= hints_bounds.right(),
        "install-update must stay to the right of status-keybind-hints"
    );
    assert!(
        (install_bounds.right() - px(988.)).abs() <= px(1.),
        "install-update must remain rightmost in status()"
    );

    // 2. ShellComposer focus
    d.input("!ls");
    d.cx.update(|window, cx| {
        let s = ws.read(cx);
        assert_eq!(s.active_focus_area(window, cx), FocusArea::ShellComposer);
        assert!(shortcut_hints(FocusArea::ShellComposer, WorkMode::Build, false, false).contains("Run command"));
    });
    d.keys("cmd-a");
    d.keys("backspace");

    // 3. PermissionPrompt focus
    let (tid, session_gen) = d.read(|s| {
        let t = s.current_thread().unwrap();
        (t.id, t.session.as_ref().map_or(0, |sess| sess.generation))
    });
    d.act(|s, cx| {
        s.current_thread_mut().unwrap().state = ThreadState::Running;
        s.on_event(
            tid,
            session_gen,
            Event::Permission {
                id: 91,
                tool: "bash-91".into(),
                title: "Run script".into(),
                kind: Some(Kind::Execute),
                answers: vec![
                    Answer { id: "allow".into(), name: "Allow".into(), allow: true },
                    Answer { id: "deny".into(), name: "Deny".into(), allow: false },
                ],
            },
            cx,
        );
    });
    d.cx.update(|window, cx| {
        let s = ws.read(cx);
        assert_eq!(s.active_focus_area(window, cx), FocusArea::PermissionPrompt);
        assert!(shortcut_hints(FocusArea::PermissionPrompt, WorkMode::Build, true, false).contains("Allow all"));
    });
    d.act(|s, cx| {
        s.answer(91, Some(("deny".into(), "Deny".into())), cx);
        s.on_event(tid, session_gen, Event::TurnEnded(Ok(Stop::Finished)), cx);
    });

    // 4. Sidebar focus
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.set_threads_open(true, true, cx);
            s.thread_search.update(cx, |i, cx| i.focus(window, cx));
        });
    });
    d.settle();
    d.cx.update(|window, cx| {
        let s = ws.read(cx);
        assert_eq!(s.active_focus_area(window, cx), FocusArea::Sidebar);
        assert!(shortcut_hints(FocusArea::Sidebar, WorkMode::Build, false, false).contains("New thread"));
    });

    // 5. GitPanel focus
    d.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            s.side = Side::Changes;
            s.set_side_open(true, true, cx);
            s.commit_message.update(cx, |i, cx| i.focus(window, cx));
        });
    });
    d.settle();
    d.cx.update(|window, cx| {
        let s = ws.read(cx);
        assert_eq!(s.active_focus_area(window, cx), FocusArea::GitPanel);
        assert!(shortcut_hints(FocusArea::GitPanel, WorkMode::Build, false, false).contains("Stage"));
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
