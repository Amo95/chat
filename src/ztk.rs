//! Integration with `ztk` (https://github.com/codejunkie99/ztk), a single-binary
//! Zig CLI proxy that compresses verbose shell output before it reaches an LLM.
//!
//! Responsibilities:
//! - Detect local `ztk` installation and version.
//! - Safely inspect, install, and remove `ztk` PreToolUse / BeforeTool hooks in
//!   Claude Code (`~/.claude/settings.json`) and Gemini CLI (`~/.gemini/settings.json`)
//!   without disturbing any other settings or existing hooks.
//! - Parse `~/.local/share/ztk/savings.log` directly for live thread & all-time
//!   compression telemetry in the Budget tab and exported Markdown audit reports.
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Command suggested when `ztk` isn't installed yet.
pub const INSTALL_COMMAND: &str = "brew install codejunkie99/ztk/ztk";

/// Concise instruction injected into Codex Chat sessions when `ztk` is enabled
/// (Codex does not currently have a native `ztk` PreToolUse rewrite hook).
pub const CODEX_GUIDANCE: &str = "Shell output compression (`ztk`) is installed. Prefix verbose read-only, git, \
search, test, or build shell commands with `ztk run` (for example `ztk run cargo test`, `ztk run git diff`, \
`ztk run rg ...`) to reduce context token usage. Keep test-runner output compact: for `npm test`, \
`npx vitest`, `npx playwright`, and `cargo test`, use quiet/summary flags or pipe through `ztk run` / tail \
failing assertions so passing test logs don't bloat context. Pass `ztk run --raw ...` when exact \
unformatted output is needed.";

/// Concise fallback note for Claude and Antigravity (Gemini) sessions when `ztk`
/// is enabled in Chat but the native hook is not active.
pub const FALLBACK_GUIDANCE: &str = "Shell output compression (`ztk`) is available. Prefix verbose git, search, \
listing, test, or build commands with `ztk run` to save context tokens (use `--raw` when exact output is needed). \
Keep test-runner output compact: for `npm test`, `npx vitest`, `npx playwright`, and `cargo test`, use \
quiet/summary flags or pipe through `ztk run` / tail failing assertions so passing test logs don't bloat context.";

/// Local `ztk` installation and hook status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZtkStatus {
    pub binary: Option<PathBuf>,
    pub version: Option<String>,
    pub claude_hook: bool,
    pub gemini_hook: bool,
}

impl ZtkStatus {
    pub fn installed(&self) -> bool {
        self.binary.is_some()
    }
}

/// Savings aggregated for one command prefix (e.g., `git`, `cargo`, `npm`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZtkCommandStat {
    pub command: String,
    pub runs: usize,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub saved_bytes: u64,
}

impl ZtkCommandStat {
    pub fn saved_tokens(&self) -> u64 {
        self.saved_bytes / 4
    }

    pub fn reduction_pct(&self) -> f64 {
        if self.input_bytes == 0 {
            0.
        } else {
            (self.saved_bytes as f64 / self.input_bytes as f64) * 100.
        }
    }
}

/// Aggregated token savings parsed from `savings.log`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZtkSavings {
    pub runs: usize,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub saved_bytes: u64,
    pub top_commands: Vec<ZtkCommandStat>,
}

impl ZtkSavings {
    pub fn saved_tokens(&self) -> u64 {
        self.saved_bytes / 4
    }

    pub fn reduction_pct(&self) -> f64 {
        if self.input_bytes == 0 {
            0.
        } else {
            (self.saved_bytes as f64 / self.input_bytes as f64) * 100.
        }
    }
}

/// Combined savings view: entries from the active thread window + all-time totals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZtkTelemetry {
    pub thread: ZtkSavings,
    pub all_time: ZtkSavings,
}

/// Whether a shell tool call title indicates it already ran through `ztk run`.
pub fn is_ztk_command(title: &str) -> bool {
    let trimmed = title.trim();
    trimmed.starts_with("ztk run ")
        || trimmed.contains("/ztk run ")
        || trimmed.contains("&& ztk run ")
        || trimmed.contains("; ztk run ")
}

/// Locate the `ztk` executable on `PATH` or in standard user/Homebrew bin dirs.
pub fn find_binary(path_env: Option<&str>) -> Option<PathBuf> {
    let is_exec = |p: &Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(p).ok().is_some_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        }
        #[cfg(not(unix))]
        {
            p.is_file()
        }
    };
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join("ztk");
            if is_exec(&candidate) {
                return Some(candidate);
            }
        }
    }
    let mut fallbacks = vec![PathBuf::from("/opt/homebrew/bin/ztk"), PathBuf::from("/usr/local/bin/ztk")];
    if let Some(home) = home_dir() {
        fallbacks.push(home.join(".local/bin/ztk"));
        fallbacks.push(home.join(".cargo/bin/ztk"));
    }
    fallbacks.into_iter().find(|p| is_exec(p))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Inspect local `ztk` installation, version, and Claude/Gemini hook status.
pub fn detect(path_env: Option<&str>) -> ZtkStatus {
    let binary = find_binary(path_env);
    let version = binary.as_ref().and_then(|bin| {
        let out = Command::new(bin).arg("version").output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let ver = text.strip_prefix("ztk ").unwrap_or(&text).trim().to_string();
        (!ver.is_empty()).then_some(ver)
    });
    let (claude_hook, gemini_hook) = match home_dir() {
        Some(home) => (has_claude_hook(&home), has_gemini_hook(&home)),
        None => (false, false),
    };
    ZtkStatus { binary, version, claude_hook, gemini_hook }
}

/// Where `ztk` writes its TSV savings log.
pub fn savings_log_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("ztk/savings.log"));
    }
    Some(home_dir()?.join(".local/share/ztk/savings.log"))
}

/// Read `~/.local/share/ztk/savings.log` and compute both all-time and per-thread savings.
pub fn load_telemetry(since_unix_secs: Option<i64>) -> ZtkTelemetry {
    let Some(path) = savings_log_path() else {
        return ZtkTelemetry::default();
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return ZtkTelemetry::default();
    };
    let all_time = parse_savings_log(&text, None);
    let thread = match since_unix_secs {
        Some(since) => parse_savings_log(&text, Some(since)),
        None => ZtkSavings::default(),
    };
    ZtkTelemetry { thread, all_time }
}

/// Parse `ztk`'s TSV `savings.log` format:
/// `<unix_secs>\t<cmd>\t<in_bytes>\t<out_bytes>\t<pct>%\texit=<code>`
pub fn parse_savings_log(text: &str, since_unix_secs: Option<i64>) -> ZtkSavings {
    let mut runs = 0usize;
    let mut input_bytes = 0u64;
    let mut output_bytes = 0u64;
    let mut saved_bytes = 0u64;
    let mut by_cmd: HashMap<String, ZtkCommandStat> = HashMap::new();

    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(ts_s), Some(cmd), Some(in_s), Some(out_s)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(ts) = ts_s.trim().parse::<i64>() else { continue };
        if let Some(since) = since_unix_secs
            && ts < since
        {
            continue;
        }
        let Ok(in_b) = in_s.trim().parse::<u64>() else { continue };
        let Ok(out_b) = out_s.trim().parse::<u64>() else { continue };
        let saved = in_b.saturating_sub(out_b);
        let name = cmd.trim();
        if name.is_empty() {
            continue;
        }
        runs += 1;
        input_bytes += in_b;
        output_bytes += out_b;
        saved_bytes += saved;

        let entry = by_cmd.entry(name.to_string()).or_insert_with(|| ZtkCommandStat {
            command: name.to_string(),
            ..Default::default()
        });
        entry.runs += 1;
        entry.input_bytes += in_b;
        entry.output_bytes += out_b;
        entry.saved_bytes += saved;
    }

    let mut top_commands: Vec<ZtkCommandStat> = by_cmd.into_values().collect();
    top_commands.sort_by(|a, b| {
        b.saved_bytes
            .cmp(&a.saved_bytes)
            .then_with(|| b.runs.cmp(&a.runs))
            .then_with(|| a.command.cmp(&b.command))
    });
    top_commands.truncate(6);

    ZtkSavings { runs, input_bytes, output_bytes, saved_bytes, top_commands }
}

fn is_ztk_hook_command(cmd: &str, subcmd: &str) -> bool {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    if parts.len() < 2 {
        return false;
    }
    let bin = parts[0].trim_matches(|c| c == '"' || c == '\'');
    let is_ztk_bin = Path::new(bin).file_name().and_then(|n| n.to_str()) == Some("ztk");
    is_ztk_bin && parts[1] == subcmd
}

fn entry_has_ztk_hook(entry: &Value, subcmd: &str) -> bool {
    entry
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|hooks| {
            hooks.iter().any(|h| {
                h.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|c| is_ztk_hook_command(c, subcmd))
            })
        })
}

fn read_json_object(path: &Path) -> Result<Map<String, Value>, String> {
    if !path.is_file() {
        return Ok(Map::new());
    }
    let text = fs::read_to_string(path).map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(&text).map_err(|e| format!("invalid JSON in {}: {e}", path.display()))? {
        Value::Object(map) => Ok(map),
        _ => Err(format!("{} is not a JSON object", path.display())),
    }
}

fn write_json_object(path: &Path, map: &Map<String, Value>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("couldn't create {}: {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(&Value::Object(map.clone()))
        .map_err(|e| format!("couldn't serialize {}: {e}", path.display()))?;
    let tmp = path.with_extension("json.ztk-tmp");
    fs::write(&tmp, format!("{body}\n")).map_err(|e| format!("couldn't write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    if let Ok(meta) = fs::metadata(path) {
        let _ = fs::set_permissions(&tmp, meta.permissions());
    }
    fs::rename(&tmp, path).map_err(|e| format!("couldn't update {}: {e}", path.display()))
}

fn has_hook_in_file(path: &Path, event: &str, subcmd: &str) -> bool {
    let Ok(map) = read_json_object(path) else { return false };
    map.get("hooks")
        .and_then(Value::as_object)
        .and_then(|h| h.get(event))
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|entry| entry_has_ztk_hook(entry, subcmd)))
}

fn set_hook_in_file(
    path: &Path,
    event: &str,
    matcher: &str,
    subcmd: &str,
    command: &str,
    enabled: bool,
) -> Result<bool, String> {
    if !enabled && !path.is_file() {
        return Ok(false);
    }
    let mut root = read_json_object(path)?;
    if enabled {
        let hooks = root
            .entry("hooks")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(|| format!("`hooks` in {} is not an object", path.display()))?;
        let entries = hooks
            .entry(event)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| format!("`hooks.{event}` in {} is not an array", path.display()))?;
        if entries.iter().any(|e| entry_has_ztk_hook(e, subcmd)) {
            return Ok(false);
        }
        entries.push(json!({
            "matcher": matcher,
            "hooks": [{
                "type": "command",
                "command": command,
            }]
        }));
        write_json_object(path, &root)?;
        Ok(true)
    } else {
        let mut changed = false;
        if let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut)
            && let Some(entries) = hooks.get_mut(event).and_then(Value::as_array_mut)
        {
            for entry in entries.iter_mut() {
                if let Some(list) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
                    let before = list.len();
                    list.retain(|h| {
                        !h.get("command")
                            .and_then(Value::as_str)
                            .is_some_and(|c| is_ztk_hook_command(c, subcmd))
                    });
                    if list.len() != before {
                        changed = true;
                    }
                }
            }
            // Drop matcher blocks that became empty because they only held ztk.
            let before = entries.len();
            entries.retain(|entry| {
                let is_matcher = entry.get("matcher").and_then(Value::as_str) == Some(matcher);
                let empty = entry.get("hooks").and_then(Value::as_array).is_some_and(Vec::is_empty);
                !(is_matcher && empty)
            });
            if entries.len() != before {
                changed = true;
            }
            if entries.is_empty() && changed {
                hooks.remove(event);
            }
        }
        if changed {
            write_json_object(path, &root)?;
        }
        Ok(changed)
    }
}

pub fn has_claude_hook(home: &Path) -> bool {
    has_hook_in_file(&home.join(".claude/settings.json"), "PreToolUse", "rewrite")
}

pub fn has_gemini_hook(home: &Path) -> bool {
    has_hook_in_file(&home.join(".gemini/settings.json"), "BeforeTool", "gemini-rewrite")
}

fn quote_bin(bin: &Path) -> String {
    let s = bin.to_string_lossy();
    if s.chars().any(|c| c.is_whitespace() || c == '\'' || c == '"') {
        format!("'{}'", s.replace('\'', "'\\''"))
    } else {
        s.into_owned()
    }
}

/// Safely install or remove the Claude Code `PreToolUse` ztk rewrite hook
/// (with `--skip-permissions` so rewritten commands don't trigger extra prompts).
pub fn set_claude_hook(home: &Path, ztk_bin: &Path, enabled: bool) -> Result<bool, String> {
    let claude_dir = home.join(".claude");
    if enabled && !claude_dir.is_dir() {
        return Ok(false);
    }
    let cmd = format!("{} rewrite --skip-permissions", quote_bin(ztk_bin));
    set_hook_in_file(&claude_dir.join("settings.json"), "PreToolUse", "Bash", "rewrite", &cmd, enabled)
}

/// Safely install or remove the Gemini CLI `BeforeTool` ztk rewrite hook.
pub fn set_gemini_hook(home: &Path, ztk_bin: &Path, enabled: bool) -> Result<bool, String> {
    let gemini_dir = home.join(".gemini");
    if enabled && !gemini_dir.is_dir() {
        return Ok(false);
    }
    let cmd = format!("{} gemini-rewrite", quote_bin(ztk_bin));
    set_hook_in_file(
        &gemini_dir.join("settings.json"),
        "BeforeTool",
        "run_shell_command",
        "gemini-rewrite",
        &cmd,
        enabled,
    )
}

/// Apply `enabled` across supported global agent hook files (Claude & Gemini).
pub fn sync_hooks(ztk_bin: &Path, enabled: bool) -> Result<(), String> {
    let Some(home) = home_dir() else {
        return Err("HOME is not set".into());
    };
    set_claude_hook(&home, ztk_bin, enabled)?;
    set_gemini_hook(&home, ztk_bin, enabled)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_savings_log_all_time_and_since_cutoff() {
        let log = "\
1700000100\tgit\t4000\t800\t80%\texit=0
1700000200\tcargo\t20000\t2000\t90%\texit=0
1700000300\tgit\t6000\t1200\t80%\texit=0
malformed line
";
        let all = parse_savings_log(log, None);
        assert_eq!(all.runs, 3);
        assert_eq!(all.input_bytes, 30_000);
        assert_eq!(all.output_bytes, 4_000);
        assert_eq!(all.saved_bytes, 26_000);
        assert_eq!(all.saved_tokens(), 6_500);
        assert_eq!(all.top_commands[0].command, "cargo");
        assert_eq!(all.top_commands[0].saved_bytes, 18_000);
        assert_eq!(all.top_commands[1].command, "git");
        assert_eq!(all.top_commands[1].runs, 2);

        let recent = parse_savings_log(log, Some(1700000250));
        assert_eq!(recent.runs, 1);
        assert_eq!(recent.saved_bytes, 4_800);
    }

    #[test]
    fn claude_and_gemini_hooks_install_and_remove_without_touching_other_hooks() {
        let dir = std::env::temp_dir().join(format!("chat-ztk-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".claude")).unwrap();
        fs::create_dir_all(dir.join(".gemini")).unwrap();

        let existing_claude = json!({
            "permissions": { "allow": ["Bash(*)"] },
            "hooks": {
                "PostToolUse": [{ "hooks": [{ "type": "command", "command": "/tmp/skill-tracker.sh" }] }],
                "PreToolUse": [{ "matcher": "Edit", "hooks": [{ "type": "command", "command": "/tmp/other.sh" }] }]
            }
        });
        fs::write(
            dir.join(".claude/settings.json"),
            serde_json::to_string_pretty(&existing_claude).unwrap(),
        )
        .unwrap();

        let ztk_bin = Path::new("/opt/homebrew/bin/ztk");
        assert!(!has_claude_hook(&dir));
        assert!(!has_gemini_hook(&dir));

        assert!(set_claude_hook(&dir, ztk_bin, true).unwrap());
        assert!(set_gemini_hook(&dir, ztk_bin, true).unwrap());
        assert!(has_claude_hook(&dir));
        assert!(has_gemini_hook(&dir));

        // Idempotent second enable.
        assert!(!set_claude_hook(&dir, ztk_bin, true).unwrap());

        // Existing hooks remain untouched.
        let claude_json = read_json_object(&dir.join(".claude/settings.json")).unwrap();
        let pre = claude_json["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0]["matcher"], "Edit");
        assert_eq!(pre[1]["matcher"], "Bash");
        assert_eq!(pre[1]["hooks"][0]["command"], "/opt/homebrew/bin/ztk rewrite --skip-permissions");
        assert!(claude_json["hooks"]["PostToolUse"].is_array());

        // Disabling removes only ztk while keeping the other PreToolUse & PostToolUse hooks.
        assert!(set_claude_hook(&dir, ztk_bin, false).unwrap());
        assert!(set_gemini_hook(&dir, ztk_bin, false).unwrap());
        assert!(!has_claude_hook(&dir));
        assert!(!has_gemini_hook(&dir));
        let after = read_json_object(&dir.join(".claude/settings.json")).unwrap();
        let pre_after = after["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre_after.len(), 1);
        assert_eq!(pre_after[0]["matcher"], "Edit");
        assert!(after["hooks"]["PostToolUse"].is_array());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_ztk_wrapped_commands() {
        assert!(is_ztk_command("ztk run cargo test"));
        assert!(is_ztk_command("/opt/homebrew/bin/ztk run git diff"));
        assert!(is_ztk_command("cd foo && ztk run ls -la"));
        assert!(!is_ztk_command("cargo test"));
    }

    #[test]
    fn guidance_includes_compact_test_runner_instructions() {
        for text in [CODEX_GUIDANCE, FALLBACK_GUIDANCE] {
            for term in ["npm test", "npx vitest", "npx playwright", "cargo test", "ztk run"] {
                assert!(text.contains(term), "guidance missing `{term}`: {text}");
            }
        }
    }
}
