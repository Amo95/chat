//! The Claude Code `UserPromptSubmit` hook behind `/chat`. Claude Code runs
//! `chat --claude-hook` on every prompt; only the exact prompt `/chat` does
//! anything: it opens a link that moves the session into Chat and blocks the
//! prompt. Every other prompt exits fast with no output.

use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

/// The flag that starts the binary as the hook instead of the app.
pub const FLAG: &str = "--claude-hook";
pub const BLOCK_REASON: &str = "Moved to Chat. Exit Claude Code here (Ctrl+D) to continue there.";
const OPEN_FAILED: &str = "Chat could not be opened. Is it installed in Applications?";

/// The handoff link when this prompt should move the session, else `None`.
/// `inside_chat` is true for Claude Code sessions that Chat itself runs.
pub fn decide(input: &str, inside_chat: bool) -> Option<String> {
    if inside_chat {
        return None;
    }
    let value: Value = serde_json::from_str(input).ok()?;
    if value.get("prompt")?.as_str()?.trim() != "/chat" {
        return None;
    }
    let session = value.get("session_id")?.as_str()?;
    let cwd = value.get("cwd")?.as_str()?;
    Some(crate::handoff::handoff_url(session, Path::new(cwd)))
}

fn block(reason: &str) {
    println!("{}", json!({ "decision": "block", "reason": reason }));
}

/// Reads the hook input from stdin and acts on it. Always exits 0.
pub fn run() {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    let Some(url) = decide(&input, std::env::var_os("CHAT_AGENT").is_some()) else {
        return;
    };
    match Command::new("open").arg(url).status() {
        Ok(status) if status.success() => block(BLOCK_REASON),
        _ => block(OPEN_FAILED),
    }
}

const MARKER: &str = "<!-- written by Chat.app -->";
const CHAT_MD: &str = "---\ndescription: Move this session to Chat\n---\n<!-- written by Chat.app -->\nType /chat on its own to move this session to Chat. If that does nothing, add the hook in Chat's Settings, under Agents.\n";
const EVENT: &str = "UserPromptSubmit";

#[derive(Debug, PartialEq)]
pub enum HookStatus {
    Missing,
    Installed,
    OutOfDate,
    /// A `chat.md` exists that Chat did not write.
    Conflict,
}

/// The command Claude Code runs: does nothing, and succeeds, when the app has moved.
pub fn hook_command(exe: &Path) -> String {
    let exe = exe.display();
    format!(r#"sh -c '[ -x "{exe}" ] && exec "{exe}" {FLAG}; exit 0'"#)
}

/// `hook_command` quotes the path for `sh` without escaping, so these would break it.
fn quotable(exe: &Path) -> bool {
    !exe.to_string_lossy().contains(['\'', '"', '$', '`', '\\', '\n'])
}

fn settings_path(home: &Path) -> PathBuf {
    home.join(".claude/settings.json")
}

fn chat_md_path(home: &Path) -> PathBuf {
    home.join(".claude/commands/chat.md")
}

/// `Some(true)` when Chat wrote `chat.md`, `Some(false)` when someone else did.
fn chat_md_ours(home: &Path) -> Option<bool> {
    let text = std::fs::read_to_string(chat_md_path(home)).ok()?;
    Some(text.lines().any(|line| line.trim() == MARKER))
}

fn is_chat_command(hook: &Value) -> bool {
    hook.get("command").and_then(Value::as_str).is_some_and(|c| c.contains(FLAG))
}

/// The settings file as an object; an empty one when the file is absent.
fn load_settings(home: &Path) -> Result<Value, String> {
    let path = settings_path(home);
    if !path.exists() {
        return Ok(json!({}));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("Could not read settings.json: {e}"))?;
    match serde_json::from_str::<Value>(&text) {
        Ok(value) if value.is_object() => Ok(value),
        _ => Err("~/.claude/settings.json is not valid JSON. Fix it first.".into()),
    }
}

/// Drops Chat's hooks from `UserPromptSubmit`, and entries left empty by that.
/// `Err` when the hooks have a shape we won't edit. True when something was removed.
fn strip_chat_hooks(settings: &mut Value) -> Result<bool, String> {
    let Some(hooks) = settings.get_mut("hooks") else { return Ok(false) };
    let Some(hooks) = hooks.as_object_mut() else {
        return Err("~/.claude/settings.json has an unexpected \"hooks\" value.".into());
    };
    let Some(entries) = hooks.get_mut(EVENT) else { return Ok(false) };
    let Some(entries) = entries.as_array_mut() else {
        return Err("~/.claude/settings.json has an unexpected \"UserPromptSubmit\" value.".into());
    };
    let mut changed = false;
    entries.retain_mut(|entry| {
        let Some(list) = entry.get_mut("hooks").and_then(Value::as_array_mut) else { return true };
        let len = list.len();
        list.retain(|hook| !is_chat_command(hook));
        changed |= list.len() != len;
        !(list.len() != len && list.is_empty())
    });
    if entries.is_empty() {
        hooks.remove(EVENT);
    }
    Ok(changed)
}

/// Chat's hook commands now in the settings file.
fn chat_commands(home: &Path) -> Vec<String> {
    let Ok(settings) = load_settings(home) else { return Vec::new() };
    settings["hooks"][EVENT]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("hooks")?.as_array())
        .flatten()
        .filter(|hook| is_chat_command(hook))
        .filter_map(|hook| hook["command"].as_str().map(String::from))
        .collect()
}

pub fn status(home: &Path, exe: &Path) -> HookStatus {
    let md = chat_md_ours(home);
    if md == Some(false) {
        return HookStatus::Conflict;
    }
    let commands = chat_commands(home);
    if commands.is_empty() && md.is_none() {
        return HookStatus::Missing;
    }
    if commands == [hook_command(exe)] && md == Some(true) {
        HookStatus::Installed
    } else if commands.is_empty() {
        HookStatus::Missing
    } else {
        HookStatus::OutOfDate
    }
}

/// Writes through a temp file and a rename, so a crash never leaves half a file.
/// A symlink stays a link (the real file is replaced) and the file mode is kept.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let tmp = target.with_extension("chat-tmp");
    let write = || -> std::io::Result<()> {
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&tmp, text)?;
        if let Ok(meta) = std::fs::metadata(&target) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, &target)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Could not write {}: {e}", path.display())
    })
}

fn write_settings(home: &Path, settings: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    write_atomic(&settings_path(home), &format!("{text}\n"))
}

/// Adds (or refreshes) Chat's hook and `/chat` command. Writes nothing when it refuses.
pub fn install(home: &Path, exe: &Path) -> Result<(), String> {
    // A broken hook command would block every prompt in Claude Code.
    if !quotable(exe) {
        return Err(format!(
            "Chat's path has a quote, $, backslash or backtick in it, so the hook can't run it: {}. \
             Move Chat to a folder without them, such as Applications.",
            exe.display()
        ));
    }
    if chat_md_ours(home) == Some(false) {
        return Err("A chat.md command that Chat didn't write is in ~/.claude/commands.".into());
    }
    let mut settings = load_settings(home)?;
    strip_chat_hooks(&mut settings)?;
    let hooks = settings
        .as_object_mut()
        .expect("checked in load_settings")
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("checked in strip_chat_hooks");
    let entries = hooks.entry(EVENT).or_insert_with(|| json!([]));
    entries
        .as_array_mut()
        .expect("checked in strip_chat_hooks")
        .push(json!({ "hooks": [{ "type": "command", "command": hook_command(exe) }] }));
    let (path, backup) = (settings_path(home), home.join(".claude/settings.json.chat-backup"));
    if path.exists() && !backup.exists() {
        std::fs::copy(&path, &backup).map_err(|e| format!("Could not back up settings.json: {e}"))?;
    }
    write_settings(home, &settings)?;
    write_atomic(&chat_md_path(home), CHAT_MD)
}

/// Removes only Chat's hook entries and a `chat.md` that Chat wrote.
pub fn remove(home: &Path) -> Result<(), String> {
    if settings_path(home).exists() {
        let mut settings = load_settings(home)?;
        if strip_chat_hooks(&mut settings)? {
            write_settings(home, &settings)?;
        }
    }
    if chat_md_ours(home) == Some(true) {
        std::fs::remove_file(chat_md_path(home)).map_err(|e| format!("Could not remove chat.md: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const INPUT: &str = r#"{"session_id":"7eb5d33a-8bd6-488f-88e3-37c8aae76432","cwd":"/Users/a/my project","prompt":" /chat ","hook_event_name":"UserPromptSubmit"}"#;

    #[test]
    fn hook_moves_only_the_chat_prompt() {
        let url = decide(INPUT, false).unwrap();
        assert_eq!(
            crate::handoff::parse_handoff_url(&url).unwrap().cwd,
            std::path::PathBuf::from("/Users/a/my project")
        );
        assert_eq!(decide(&INPUT.replace("/chat", "/chat now"), false), None);
        assert_eq!(decide(&INPUT.replace("/chat", "hello"), false), None);
    }

    #[test]
    fn hook_ignores_prompts_when_chat_agent_is_set() {
        assert_eq!(decide(INPUT, true), None);
    }

    #[test]
    fn hook_never_fails_on_bad_input() {
        assert_eq!(decide("", false), None);
        assert_eq!(decide("{not json", false), None);
        assert_eq!(decide(r#"{"prompt":"/chat"}"#, false), None);
        assert_eq!(decide(r#"{"session_id":1,"cwd":"/a","prompt":"/chat"}"#, false), None);
    }

    const EXE: &str = "/Applications/Chat.app/Contents/MacOS/chat";

    fn temp_home(name: &str) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!("chat-claude-hook-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        home
    }

    fn settings(home: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap()).unwrap()
    }

    fn write_settings(home: &Path, value: &Value) {
        std::fs::write(home.join(".claude/settings.json"), serde_json::to_string(value).unwrap()).unwrap();
    }

    fn chat_md(home: &Path) -> std::path::PathBuf {
        home.join(".claude/commands/chat.md")
    }

    #[test]
    fn hook_command_is_wrapped() {
        assert_eq!(
            hook_command(Path::new(EXE)),
            format!(r#"sh -c '[ -x "{EXE}" ] && exec "{EXE}" --claude-hook; exit 0'"#)
        );
    }

    #[test]
    fn install_into_empty_home() {
        let home = temp_home("empty");
        let exe = Path::new(EXE);
        assert_eq!(status(&home, exe), HookStatus::Missing);
        install(&home, exe).unwrap();
        assert_eq!(status(&home, exe), HookStatus::Installed);
        assert_eq!(
            settings(&home)["hooks"]["UserPromptSubmit"],
            json!([{ "hooks": [{ "type": "command", "command": hook_command(exe) }] }])
        );
        let md = std::fs::read_to_string(chat_md(&home)).unwrap();
        assert_eq!(
            md,
            "---\ndescription: Move this session to Chat\n---\n<!-- written by Chat.app -->\n\
             Type /chat on its own to move this session to Chat. If that does nothing, add the hook in Chat's Settings, under Agents.\n"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_refuses_exe_paths_the_hook_cannot_quote() {
        let home = temp_home("quote");
        for bad in ["/Apps/It's/chat", "/Apps/a\"b/chat", "/Apps/$HOME/chat", "/Apps/a`b`/chat", "/Apps/a\\b/chat"] {
            let error = install(&home, Path::new(bad)).unwrap_err();
            assert!(error.contains("Move Chat"), "{error}");
            assert!(!error.contains('\u{2014}') && !error.contains('\u{2013}'));
            assert_eq!(status(&home, Path::new(bad)), HookStatus::Missing);
        }
        assert!(!home.join(".claude/settings.json").exists());
        assert!(!chat_md(&home).exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_keeps_existing_hooks() {
        let home = temp_home("keeps");
        let before = json!({
            "model": "opus",
            "hooks": {
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo pre" }] }],
                "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "echo mine" }] }]
            }
        });
        write_settings(&home, &before);
        install(&home, Path::new(EXE)).unwrap();
        let after = settings(&home);
        assert_eq!(after["model"], before["model"]);
        assert_eq!(after["hooks"]["PreToolUse"], before["hooks"]["PreToolUse"]);
        let submit = after["hooks"]["UserPromptSubmit"].as_array().unwrap();
        assert_eq!(submit.len(), 2);
        assert_eq!(submit[0], before["hooks"]["UserPromptSubmit"][0]);
        assert!(home.join(".claude/settings.json.chat-backup").exists());
        let backup: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json.chat-backup")).unwrap()).unwrap();
        assert_eq!(backup, before);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_refuses_invalid_settings() {
        let home = temp_home("invalid");
        let path = home.join(".claude/settings.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(install(&home, Path::new(EXE)).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
        assert!(!home.join(".claude/settings.json.chat-backup").exists());
        assert!(!chat_md(&home).exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_keeps_symlinked_settings() {
        let home = temp_home("symlink");
        let real = home.join("dotfiles-settings.json");
        std::fs::write(&real, r#"{"model":"opus"}"#).unwrap();
        let link = home.join(".claude/settings.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        install(&home, Path::new(EXE)).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        let target: Value = serde_json::from_str(&std::fs::read_to_string(&real).unwrap()).unwrap();
        assert_eq!(target["model"], "opus");
        assert_eq!(target["hooks"]["UserPromptSubmit"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_keeps_file_mode() {
        use std::os::unix::fs::PermissionsExt;
        let home = temp_home("mode");
        let path = home.join(".claude/settings.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        install(&home, Path::new(EXE)).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_is_idempotent() {
        let home = temp_home("idem");
        install(&home, Path::new(EXE)).unwrap();
        install(&home, Path::new(EXE)).unwrap();
        assert_eq!(settings(&home)["hooks"]["UserPromptSubmit"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_refuses_foreign_chat_md() {
        let home = temp_home("foreign");
        std::fs::create_dir_all(home.join(".claude/commands")).unwrap();
        std::fs::write(chat_md(&home), "mine").unwrap();
        assert_eq!(status(&home, Path::new(EXE)), HookStatus::Conflict);
        assert!(install(&home, Path::new(EXE)).is_err());
        assert_eq!(std::fs::read_to_string(chat_md(&home)).unwrap(), "mine");
        assert!(!home.join(".claude/settings.json").exists());
        assert!(!home.join(".claude/settings.json.chat-backup").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn remove_takes_only_ours() {
        let home = temp_home("remove");
        let other = json!({ "hooks": [{ "type": "command", "command": "echo mine" }] });
        write_settings(&home, &json!({ "hooks": { "UserPromptSubmit": [other] } }));
        install(&home, Path::new(EXE)).unwrap();
        remove(&home).unwrap();
        assert_eq!(settings(&home)["hooks"]["UserPromptSubmit"], json!([other]));
        assert!(!chat_md(&home).exists());
        assert_eq!(status(&home, Path::new(EXE)), HookStatus::Missing);

        // Alone, our entry takes the empty UserPromptSubmit with it; a foreign chat.md stays.
        let home2 = temp_home("remove2");
        install(&home2, Path::new(EXE)).unwrap();
        remove(&home2).unwrap();
        assert!(settings(&home2)["hooks"].get("UserPromptSubmit").is_none());
        std::fs::create_dir_all(home2.join(".claude/commands")).unwrap();
        std::fs::write(chat_md(&home2), "mine").unwrap();
        remove(&home2).unwrap();
        assert_eq!(std::fs::read_to_string(chat_md(&home2)).unwrap(), "mine");
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&home2);
    }

    #[test]
    fn status_reports_out_of_date_for_moved_exe() {
        let home = temp_home("moved");
        install(&home, Path::new("/old/Chat.app/Contents/MacOS/chat")).unwrap();
        assert_eq!(status(&home, Path::new(EXE)), HookStatus::OutOfDate);
        install(&home, Path::new(EXE)).unwrap();
        assert_eq!(status(&home, Path::new(EXE)), HookStatus::Installed);
        assert_eq!(settings(&home)["hooks"]["UserPromptSubmit"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&home);
    }
}
