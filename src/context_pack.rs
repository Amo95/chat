//! Compact, cached project context pack generator for priming agent turns
//! without burning context tokens on repeated directory or manifest scans.
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

/// Maximum UTF-8 byte length of [`ContextPack::summary`].
/// At ~4 bytes per token, 3200 bytes stays at or below ~800 estimated tokens.
const MAX_SUMMARY_BYTES: usize = 3200;
const MAX_TOP_LEVEL_BYTES: usize = 1000;
const MAX_INDEX_EXCERPT_BYTES: usize = 600;
const MAX_CACHE_ENTRIES: usize = 128;
const IGNORED_TOP_LEVEL: &[&str] = &[".git", "target", "node_modules", "build", "dist"];

/// Compact summary of a project root for agent prompt priming.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextPack {
    pub project_root: PathBuf,
    pub head_sha: Option<String>,
    pub summary: String,
    pub est_tokens: u64,
}

type PackCacheKey = (PathBuf, Option<String>, Option<(u64, u32)>);

static PACK_CACHE: OnceLock<Mutex<HashMap<PackCacheKey, ContextPack>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<PackCacheKey, ContextPack>> {
    PACK_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clear cached [`ContextPack`] entries for `root`.
pub fn invalidate_cache(root: &Path) {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|(p, _, _), _| {
        p != root && fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()) != canon
    });
}

/// Build a fresh [`ContextPack`] for `root` by inspecting top-level manifests,
/// directory entries, and git `HEAD`.
pub fn build_context_pack(root: &Path) -> ContextPack {
    let head_sha = read_head_sha(root);
    build_context_pack_with_head(root, head_sha)
}

/// Return a cached [`ContextPack`] for `(root, head_sha, docs_mtime)`, building and storing
/// it on cache miss or whenever git `HEAD` or index doc mtimes change.
pub fn cached_context_pack(root: &Path) -> ContextPack {
    let head_sha = read_head_sha(root);
    let docs_mtime = crate::codebase_index::latest_docs_mtime_key(root);
    let key = (root.to_path_buf(), head_sha.clone(), docs_mtime);
    if let Some(hit) = cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned() {
        return hit;
    }

    let pack = build_context_pack_with_head(root, head_sha);
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_CACHE_ENTRIES {
        guard.clear();
    }
    guard.insert(key, pack.clone());
    pack
}

fn build_context_pack_with_head(root: &Path, head_sha: Option<String>) -> ContextPack {
    let cargo = parse_cargo_toml(root);
    let node = parse_package_json(root);
    let python = detect_python(root);
    let go = parse_go_mod(root);
    let swift = detect_swift(root);
    let make_targets = parse_makefile_targets(root);
    let just_recipes = parse_justfile_recipes(root);
    let scripts = list_scripts(root);
    let (dirs, files) = list_top_level(root);

    let project_name = cargo
        .as_ref()
        .and_then(|c| c.package_name.clone())
        .or_else(|| node.as_ref().and_then(|n| n.name.clone()))
        .or_else(|| python.as_ref().and_then(|p| p.name.clone()))
        .or_else(|| go.as_ref().and_then(|g| g.name.clone()))
        .or_else(|| swift.as_ref().and_then(|s| s.name.clone()))
        .or_else(|| root.file_name().map(|n| n.to_string_lossy().into_owned()))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "project".to_string());

    let mut stacks = Vec::new();
    if let Some(c) = &cargo {
        if c.has_gpui {
            stacks.push("Rust/Cargo (gpui)".to_string());
        } else if c.is_workspace && !c.has_package {
            stacks.push("Rust/Cargo workspace".to_string());
        } else {
            stacks.push("Rust/Cargo".to_string());
        }
    }
    if let Some(n) = &node {
        stacks.push(if n.is_typescript { "Node/TS" } else { "Node/JS" }.to_string());
    } else if root.join("tsconfig.json").is_file() {
        stacks.push("TypeScript".to_string());
    }
    if let Some(p) = &python {
        stacks.push(match p.runner.as_deref() {
            Some("uv") => "Python (uv)".to_string(),
            Some("poetry") => "Python (poetry)".to_string(),
            _ => "Python".to_string(),
        });
    }
    if swift.is_some() {
        stacks.push("Swift/Xcode".to_string());
    }
    if go.is_some() {
        stacks.push("Go".to_string());
    }
    if root.join("build.zig").is_file() {
        stacks.push("Zig".to_string());
    }
    if stacks.is_empty() {
        stacks.push("Unknown".to_string());
    }

    let mut commands = Vec::new();
    let mut seen_cmds = BTreeSet::new();
    let mut push_cmd = |cmd: String| {
        if seen_cmds.insert(cmd.clone()) {
            commands.push(cmd);
        }
    };

    if let Some(c) = &cargo {
        let flags = if c.has_gpui {
            " --features gpui/runtime_shaders"
        } else {
            ""
        };
        push_cmd(format!("cargo check{flags}"));
        push_cmd(format!("cargo build{flags}"));
        push_cmd(format!("cargo test{flags}"));
        push_cmd(format!("cargo clippy{flags}"));
        if c.has_gpui {
            push_cmd(
                "note: gpui dep detected; use --features gpui/runtime_shaders if Metal toolchain is unavailable"
                    .to_string(),
            );
        }
    }

    if let Some(n) = &node {
        for cmd in &n.commands {
            push_cmd(cmd.clone());
        }
    }

    if let Some(p) = &python {
        for cmd in &p.commands {
            push_cmd(cmd.clone());
        }
    }

    if let Some(s) = &swift {
        for cmd in &s.commands {
            push_cmd(cmd.clone());
        }
    }

    if go.is_some() {
        push_cmd("go build ./...".to_string());
        push_cmd("go test ./...".to_string());
        push_cmd("go vet ./...".to_string());
    }

    for target in make_targets {
        push_cmd(format!("make {target}"));
    }
    for recipe in just_recipes {
        push_cmd(format!("just {recipe}"));
    }
    for script in scripts {
        push_cmd(format!("./scripts/{script}"));
    }

    let mut out = String::new();
    out.push_str(&format!("Project: {project_name}\n"));
    out.push_str(&format!("Stack: {}\n", stacks.join(", ")));
    if let Some(sha) = &head_sha {
        let short = &sha[..sha.len().min(12)];
        out.push_str(&format!("HEAD: {short}\n"));
    }

    let top_section = format_top_level(&dirs, &files, MAX_TOP_LEVEL_BYTES);
    if !top_section.is_empty() {
        out.push_str(&top_section);
    }

    let docs_stale = crate::codebase_index::resolved_docs_dir_if_present(root).is_some()
        && matches!(
            crate::codebase_index::cached_evaluate_project_sync(root).verdict,
            crate::codebase_index::IndexVerdict::Stale { .. }
        );
    let index_excerpt = if docs_stale {
        None
    } else {
        crate::codebase_index::load_docs_excerpt(root, MAX_INDEX_EXCERPT_BYTES)
    };
    let commands_budget = MAX_SUMMARY_BYTES
        .saturating_sub(index_excerpt.as_ref().map_or(0, |s| s.len() + 1));

    if !commands.is_empty() {
        out.push_str("Commands:\n");
        let mut omitted = 0usize;
        for (idx, cmd) in commands.iter().enumerate() {
            let line = format!("- {cmd}\n");
            // Leave headroom for an omitted summary line if needed.
            if out.len() + line.len() + 32 > commands_budget {
                omitted = commands.len() - idx;
                break;
            }
            out.push_str(&line);
        }
        if omitted > 0 {
            let tail = format!("- ... (+{omitted} more)\n");
            if out.len() + tail.len() <= commands_budget {
                out.push_str(&tail);
            }
        }
    }

    if let Some(excerpt) = index_excerpt {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&excerpt);
    }

    let summary = clamp_summary(out, MAX_SUMMARY_BYTES);
    let est_tokens = (summary.len() as u64).div_ceil(4);

    ContextPack {
        project_root: root.to_path_buf(),
        head_sha,
        summary,
        est_tokens,
    }
}

/// Append verified project memories `(kind, key, value)` to `summary` without
/// exceeding `max_bytes` total length.
pub fn append_project_memories(
    summary: &mut String,
    memories: &[(String, String, String)],
    max_bytes: usize,
) {
    if memories.is_empty() || max_bytes == 0 || summary.len() >= max_bytes {
        return;
    }

    let needs_newline = !summary.is_empty() && !summary.ends_with('\n');
    let header = "Memory:\n";
    let prefix_len = usize::from(needs_newline) + header.len();
    if summary.len() + prefix_len >= max_bytes {
        return;
    }

    let mut section = String::new();
    if needs_newline {
        section.push('\n');
    }
    section.push_str(header);

    let mut added = 0usize;
    for (kind, key, value) in memories {
        let kind = kind.trim();
        let key = key.trim();
        let clean_value: String = value.split_whitespace().collect::<Vec<_>>().join(" ");
        if key.is_empty() || clean_value.is_empty() {
            continue;
        }
        let line = if kind.is_empty() {
            format!("- {key}: {clean_value}\n")
        } else {
            format!("- [{kind}] {key}: {clean_value}\n")
        };

        if summary.len() + section.len() + line.len() <= max_bytes {
            section.push_str(&line);
            added += 1;
        } else {
            let remaining = max_bytes.saturating_sub(summary.len() + section.len());
            if added == 0 && remaining >= 16 {
                let mut end = remaining.saturating_sub(4);
                while end > 0 && !line.is_char_boundary(end) {
                    end -= 1;
                }
                if end > 0 {
                    section.push_str(&line[..end]);
                    section.push_str("...\n");
                    added += 1;
                }
            }
            break;
        }
    }

    if added > 0 {
        summary.push_str(&section);
    }
}

/// Resolve git `HEAD` commit SHA directly from `.git` files without spawning `git`.
pub(crate) fn read_head_sha(root: &Path) -> Option<String> {
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let raw = fs::read_to_string(&dot_git).ok()?;
        let line = raw.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))?.trim();
        let candidate = PathBuf::from(line);
        if candidate.is_absolute() {
            candidate
        } else {
            root.join(candidate)
        }
    } else {
        return None;
    };

    let common_dir = fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|rel| {
            let p = PathBuf::from(rel);
            if p.is_absolute() { p } else { git_dir.join(p) }
        })
        .unwrap_or_else(|| git_dir.clone());

    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(ref_name) = head.strip_prefix("ref:") {
        let ref_name = ref_name.trim();
        if ref_name.is_empty() || ref_name.contains("..") {
            return None;
        }
        for dir in [&git_dir, &common_dir] {
            if let Ok(sha) = fs::read_to_string(dir.join(ref_name)) {
                let sha = sha.trim();
                if is_hex_sha(sha) {
                    return Some(sha.to_string());
                }
            }
        }
        for dir in [&git_dir, &common_dir] {
            if let Ok(packed) = fs::read_to_string(dir.join("packed-refs")) {
                for line in packed.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                        continue;
                    }
                    if let Some((sha, name)) = line.split_once(char::is_whitespace)
                        && name.trim() == ref_name
                        && is_hex_sha(sha)
                    {
                        return Some(sha.to_string());
                    }
                }
            }
        }
        None
    } else if is_hex_sha(head) {
        Some(head.to_string())
    } else {
        None
    }
}

fn is_hex_sha(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Default)]
struct CargoInfo {
    package_name: Option<String>,
    has_package: bool,
    is_workspace: bool,
    has_gpui: bool,
}

fn parse_cargo_toml(root: &Path) -> Option<CargoInfo> {
    let text = fs::read_to_string(root.join("Cargo.toml")).ok()?;
    let mut info = CargoInfo::default();
    let mut section = String::new();

    for raw_line in text.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            let trimmed = line.trim_matches(|c| c == '[' || c == ']').trim();
            section = trimmed.to_ascii_lowercase();
            match section.as_str() {
                "package" => info.has_package = true,
                "workspace" => info.is_workspace = true,
                "dependencies.gpui"
                | "dev-dependencies.gpui"
                | "build-dependencies.gpui"
                | "workspace.dependencies.gpui" => info.has_gpui = true,
                _ => {
                    if section.starts_with("target.") && section.ends_with(".gpui") {
                        info.has_gpui = true;
                    }
                }
            }
            continue;
        }

        if section == "package"
            && info.package_name.is_none()
            && let Some(name) = parse_toml_string_assignment(line, "name")
        {
            info.package_name = Some(name);
            continue;
        }

        if is_dependency_section(&section) && line_declares_gpui(line) {
            info.has_gpui = true;
        }
    }

    Some(info)
}

fn is_dependency_section(section: &str) -> bool {
    matches!(
        section,
        "dependencies" | "dev-dependencies" | "build-dependencies" | "workspace.dependencies"
    ) || (section.starts_with("target.")
        && (section.ends_with(".dependencies")
            || section.ends_with(".dev-dependencies")
            || section.ends_with(".build-dependencies")))
}

fn line_declares_gpui(line: &str) -> bool {
    if let Some((lhs, rhs)) = line.split_once('=') {
        let key = lhs.trim().trim_matches(|c| c == '"' || c == '\'');
        if key == "gpui" || key.starts_with("gpui.") {
            return true;
        }
        let rhs_compact = rhs.replace(' ', "");
        if rhs_compact.contains("package=\"gpui\"") || rhs_compact.contains("package='gpui'") {
            return true;
        }
    }
    false
}

fn parse_toml_string_assignment(line: &str, expected_key: &str) -> Option<String> {
    let (lhs, rhs) = line.split_once('=')?;
    if lhs.trim() != expected_key {
        return None;
    }
    let rhs = rhs.trim();
    if let Some(rest) = rhs.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(rest[..end].to_string());
    }
    if let Some(rest) = rhs.strip_prefix('\'') {
        let end = rest.find('\'')?;
        return Some(rest[..end].to_string());
    }
    None
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

struct NodeInfo {
    name: Option<String>,
    is_typescript: bool,
    commands: Vec<String>,
}

fn parse_package_json(root: &Path) -> Option<NodeInfo> {
    let text = fs::read_to_string(root.join("package.json")).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let has_ts_dep = ["dependencies", "devDependencies", "peerDependencies"]
        .iter()
        .any(|k| val.get(*k).and_then(Value::as_object).is_some_and(|m| m.contains_key("typescript")));
    let is_typescript = root.join("tsconfig.json").is_file() || has_ts_dep;

    let runner = detect_node_runner(root, val.get("packageManager").and_then(Value::as_str));
    let mut commands = Vec::new();
    if let Some(scripts) = val.get("scripts").and_then(Value::as_object) {
        let mut keys: Vec<&String> = scripts.keys().collect();
        keys.sort_by_key(|k| (script_priority(k), k.as_str()));
        for key in keys.into_iter().take(10) {
            let cmd = format_node_script(runner, key);
            if let Some(raw) = scripts.get(key).and_then(Value::as_str) {
                let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
                if !compact.is_empty() && compact.len() <= 44 {
                    commands.push(format!("{cmd} ({compact})"));
                    continue;
                }
            }
            commands.push(cmd);
        }
    }

    Some(NodeInfo {
        name,
        is_typescript,
        commands,
    })
}

fn detect_node_runner(root: &Path, package_manager: Option<&str>) -> &'static str {
    if root.join("pnpm-lock.yaml").is_file() {
        return "pnpm";
    }
    if root.join("yarn.lock").is_file() {
        return "yarn";
    }
    if root.join("bun.lockb").is_file() || root.join("bun.lock").is_file() {
        return "bun";
    }
    if root.join("package-lock.json").is_file() {
        return "npm";
    }
    if let Some(pm) = package_manager {
        if pm.starts_with("pnpm@") {
            return "pnpm";
        }
        if pm.starts_with("yarn@") {
            return "yarn";
        }
        if pm.starts_with("bun@") {
            return "bun";
        }
    }
    "npm"
}

fn format_node_script(runner: &str, script: &str) -> String {
    match runner {
        "yarn" => format!("yarn {script}"),
        "pnpm" => match script {
            "test" | "build" | "lint" | "dev" | "start" | "check" | "typecheck" | "format" => {
                format!("pnpm {script}")
            }
            _ => format!("pnpm run {script}"),
        },
        "bun" => format!("bun run {script}"),
        _ => match script {
            "test" | "start" => format!("npm {script}"),
            _ => format!("npm run {script}"),
        },
    }
}

fn script_priority(name: &str) -> u8 {
    match name {
        "test" => 0,
        "build" => 1,
        "lint" => 2,
        "typecheck" | "type-check" | "tsc" => 3,
        "check" => 4,
        "format" | "fmt" => 5,
        "dev" | "start" => 6,
        "ci" => 7,
        _ if name.starts_with("test:") => 8,
        _ if name.starts_with("build:") => 9,
        _ if name.starts_with("lint:") => 10,
        _ => 20,
    }
}

struct PythonInfo {
    name: Option<String>,
    runner: Option<String>,
    commands: Vec<String>,
}

fn detect_python(root: &Path) -> Option<PythonInfo> {
    let pyproject = fs::read_to_string(root.join("pyproject.toml")).ok();
    let has_marker = pyproject.is_some()
        || root.join("setup.py").is_file()
        || root.join("setup.cfg").is_file()
        || root.join("requirements.txt").is_file()
        || root.join("Pipfile").is_file()
        || root.join("uv.lock").is_file();
    if !has_marker {
        return None;
    }

    let mut name = None;
    if let Some(text) = &pyproject {
        let mut section = String::new();
        for raw_line in text.lines() {
            let line = strip_toml_comment(raw_line).trim();
            if line.starts_with('[') {
                section = line.trim_matches(|c| c == '[' || c == ']').trim().to_ascii_lowercase();
                continue;
            }
            if matches!(section.as_str(), "project" | "tool.poetry")
                && name.is_none()
                && let Some(n) = parse_toml_string_assignment(line, "name")
            {
                name = Some(n);
            }
        }
    }

    let runner = if root.join("uv.lock").is_file()
        || pyproject.as_deref().is_some_and(|t| t.contains("[tool.uv]"))
    {
        Some("uv".to_string())
    } else if root.join("poetry.lock").is_file()
        || pyproject.as_deref().is_some_and(|t| t.contains("[tool.poetry]"))
    {
        Some("poetry".to_string())
    } else {
        None
    };

    let prefix = match runner.as_deref() {
        Some("uv") => "uv run ",
        Some("poetry") => "poetry run ",
        _ => "",
    };

    let mut commands = Vec::new();
    let uses_pytest = root.join("pytest.ini").is_file()
        || root.join("tests").is_dir()
        || pyproject.as_deref().is_some_and(|t| t.contains("pytest"));
    if uses_pytest {
        commands.push(format!("{prefix}pytest"));
    } else if root.join("setup.py").is_file() {
        commands.push(format!("{prefix}python -m unittest"));
    }

    if root.join("ruff.toml").is_file()
        || root.join(".ruff.toml").is_file()
        || pyproject.as_deref().is_some_and(|t| t.contains("ruff"))
    {
        commands.push(format!("{prefix}ruff check ."));
    }
    if root.join("mypy.ini").is_file() || pyproject.as_deref().is_some_and(|t| t.contains("mypy")) {
        commands.push(format!("{prefix}mypy ."));
    }

    Some(PythonInfo {
        name,
        runner,
        commands,
    })
}

struct GoInfo {
    name: Option<String>,
}

fn parse_go_mod(root: &Path) -> Option<GoInfo> {
    let text = fs::read_to_string(root.join("go.mod")).ok()?;
    let module = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("module "))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let name = module
        .and_then(|m| m.rsplit('/').next())
        .map(str::to_string);
    Some(GoInfo { name })
}

struct SwiftInfo {
    name: Option<String>,
    commands: Vec<String>,
}

fn detect_swift(root: &Path) -> Option<SwiftInfo> {
    let has_spm = root.join("Package.swift").is_file();
    let mut xcworkspace = None;
    let mut xcodeproj = None;
    if let Ok(entries) = fs::read_dir(root) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        for n in names {
            if n.ends_with(".xcworkspace") && xcworkspace.is_none() {
                xcworkspace = Some(n);
            } else if n.ends_with(".xcodeproj") && xcodeproj.is_none() {
                xcodeproj = Some(n);
            }
        }
    }

    if !has_spm && xcworkspace.is_none() && xcodeproj.is_none() {
        return None;
    }

    let mut commands = Vec::new();
    let mut name = None;
    if has_spm {
        if let Ok(pkg) = fs::read_to_string(root.join("Package.swift")) {
            for line in pkg.lines() {
                if let Some(rest) = line.split("name:").nth(1) {
                    let rest = rest.trim();
                    if let Some(stripped) = rest.strip_prefix('"')
                        && let Some(end) = stripped.find('"')
                    {
                        name = Some(stripped[..end].to_string());
                        break;
                    }
                }
            }
        }
        commands.push("swift build".to_string());
        commands.push("swift test".to_string());
    }
    if let Some(ws) = xcworkspace {
        if name.is_none() {
            name = ws.strip_suffix(".xcworkspace").map(str::to_string);
        }
        commands.push(format!("xcodebuild -workspace {ws} test"));
    } else if let Some(proj) = xcodeproj {
        if name.is_none() {
            name = proj.strip_suffix(".xcodeproj").map(str::to_string);
        }
        commands.push(format!("xcodebuild -project {proj} test"));
    }

    Some(SwiftInfo { name, commands })
}

fn parse_makefile_targets(root: &Path) -> Vec<String> {
    let Some(text) = ["Makefile", "makefile", "GNUmakefile"]
        .iter()
        .find_map(|f| fs::read_to_string(root.join(f)).ok())
    else {
        return Vec::new();
    };

    let mut targets = Vec::new();
    let mut seen = BTreeSet::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with(['\t', ' ', '#', '.']) {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        if rhs.starts_with('=') {
            continue;
        }
        let target = lhs.trim();
        if target.is_empty()
            || target.contains([' ', '\t', '=', '$', '%', '(', ')'])
            || !target.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            continue;
        }
        if seen.insert(target.to_string()) {
            targets.push(target.to_string());
        }
    }
    targets.sort_by_key(|t| (script_priority(t), t.clone()));
    targets.truncate(8);
    targets
}

fn parse_justfile_recipes(root: &Path) -> Vec<String> {
    let Some(text) = ["justfile", "Justfile", ".justfile"]
        .iter()
        .find_map(|f| fs::read_to_string(root.join(f)).ok())
    else {
        return Vec::new();
    };

    let mut recipes = Vec::new();
    let mut seen = BTreeSet::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with([' ', '\t', '#', '[', '@']) {
            continue;
        }
        if line.starts_with("alias ")
            || line.starts_with("set ")
            || line.starts_with("export ")
            || line.starts_with("import ")
            || line.starts_with("mod ")
        {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        if rhs.starts_with('=') {
            continue;
        }
        let Some(name) = lhs.split_whitespace().next() else {
            continue;
        };
        if name.starts_with('_')
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            continue;
        }
        if seen.insert(name.to_string()) {
            recipes.push(name.to_string());
        }
    }
    recipes.sort_by_key(|r| (script_priority(r), r.clone()));
    recipes.truncate(8);
    recipes
}

fn list_scripts(root: &Path) -> Vec<String> {
    let dir = root.join("scripts");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut scripts = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let has_script_ext = matches!(
            Path::new(&name).extension().and_then(|e| e.to_str()),
            Some("sh" | "bash" | "zsh" | "py" | "js" | "ts" | "rb")
        );
        let is_exec = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::metadata(entry.path())
                    .ok()
                    .is_some_and(|m| m.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            {
                false
            }
        };
        if has_script_ext || is_exec {
            scripts.push(name);
        }
    }
    scripts.sort();
    scripts.truncate(8);
    scripts
}

fn list_top_level(root: &Path) -> (Vec<String>, Vec<String>) {
    let Ok(entries) = fs::read_dir(root) else {
        return (Vec::new(), Vec::new());
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if IGNORED_TOP_LEVEL.contains(&name.as_str()) {
            continue;
        }
        let is_dir = entry
            .file_type()
            .map(|ft| ft.is_dir())
            .unwrap_or_else(|_| entry.path().is_dir());
        if is_dir {
            dirs.push(format!("{name}/"));
        } else {
            files.push(name);
        }
    }
    let cmp_ci = |a: &String, b: &String| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()).then_with(|| a.cmp(b));
    dirs.sort_by(cmp_ci);
    files.sort_by(cmp_ci);
    (dirs, files)
}

fn format_top_level(dirs: &[String], files: &[String], max_bytes: usize) -> String {
    if dirs.is_empty() && files.is_empty() {
        return String::new();
    }
    let mut out = String::from("Top-level:\n");
    let half = max_bytes.saturating_sub(out.len()) / 2;
    if !dirs.is_empty() {
        out.push_str(&format_bounded_list("- dirs: ", dirs, half.max(120)));
    }
    if !files.is_empty() {
        let remaining = max_bytes.saturating_sub(out.len()).max(120);
        out.push_str(&format_bounded_list("- files: ", files, remaining));
    }
    out
}

fn format_bounded_list(prefix: &str, items: &[String], max_bytes: usize) -> String {
    let mut line = String::from(prefix);
    let mut count = 0usize;
    for (idx, item) in items.iter().enumerate() {
        let sep = if idx == 0 { "" } else { ", " };
        let reserve = if idx + 1 < items.len() { 18 } else { 1 };
        if line.len() + sep.len() + item.len() + reserve > max_bytes {
            break;
        }
        line.push_str(sep);
        line.push_str(item);
        count += 1;
    }
    let omitted = items.len().saturating_sub(count);
    if omitted > 0 {
        if count > 0 {
            line.push_str(&format!(", ... (+{omitted} more)"));
        } else {
            let avail = max_bytes.saturating_sub(prefix.len() + 20);
            let clipped = truncate_utf8(&items[0], avail);
            line.push_str(&format!("{clipped}... (+{} more)", items.len() - 1));
        }
    }
    line.push('\n');
    line
}

pub(crate) fn clamp_summary(mut text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let suffix = "\n... (truncated)";
    let target = max_bytes.saturating_sub(suffix.len());
    let cut = truncate_utf8(&text, target);
    let cut = cut.rfind('\n').map(|pos| &cut[..pos]).unwrap_or(cut);
    let trimmed = cut.trim_end().len();
    text.truncate(trimmed);
    text.push_str(suffix);
    if text.len() > max_bytes {
        let hard = truncate_utf8(&text, max_bytes).len();
        text.truncate(hard);
    }
    text
}

pub(crate) fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

const SURGICAL_PREFLIGHT_MAX_BYTES: usize = 7_200;
const SURGICAL_MAX_FILES: usize = 3;
const SURGICAL_MAX_LSP_LINES: usize = 5;
const SURGICAL_MAX_DIFF_BYTES: usize = 1_200;
const SURGICAL_SYMBOL_SLICE_MAX_LINES: usize = 80;
const SURGICAL_MAX_FILE_BYTES: u64 = 512 * 1024;
const SURGICAL_FILE_EXTS: &[&str] = &[
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".astro", ".css", ".sql",
];

fn clean_path_token(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim_matches(|c: char| {
            matches!(
                c,
                '`' | '\'' | '"' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
            )
        })
        .trim_start_matches('@')
        .trim_end_matches('.');
    if trimmed.is_empty() || trimmed.contains("://") {
        return None;
    }
    // Strip optional :line or :line:col suffix.
    let without_line = if let Some((head, tail)) = trimmed.rsplit_once(':') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            if let Some((head2, tail2)) = head.rsplit_once(':')
                && !tail2.is_empty()
                && tail2.chars().all(|c| c.is_ascii_digit())
            {
                head2
            } else {
                head
            }
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    let rel = without_line.strip_prefix("./").unwrap_or(without_line);
    if rel.is_empty() || rel.starts_with('/') {
        return None;
    }
    let has_slash = rel.contains('/');
    let has_ext = SURGICAL_FILE_EXTS.iter().any(|ext| rel.ends_with(ext));
    if !has_slash && !has_ext {
        return None;
    }
    let path = Path::new(rel);
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir))
    {
        return None;
    }
    Some(rel.to_string())
}

fn is_symbol_candidate(token: &str) -> bool {
    if token.len() < 4 {
        return false;
    }
    let has_upper = token.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = token.bytes().any(|b| b.is_ascii_lowercase());
    let is_snake = token.contains('_') && has_lower;
    let is_camel = has_upper && has_lower;
    is_snake || is_camel
}

fn extract_prompt_files(root: &Path, prompt: &str) -> Vec<String> {
    let mut files = Vec::new();
    for raw in prompt.split_whitespace() {
        if files.len() >= SURGICAL_MAX_FILES {
            break;
        }
        let Some(rel) = clean_path_token(raw) else {
            continue;
        };
        if files.contains(&rel) {
            continue;
        }
        if root.join(&rel).is_file() {
            files.push(rel);
        }
    }
    files
}

fn extract_prompt_symbols(prompt: &str) -> Vec<String> {
    let mut symbols = Vec::new();
    let mut current = String::new();
    for ch in prompt.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            if is_symbol_candidate(&current) && !symbols.contains(&current) {
                symbols.push(current.clone());
            }
            current.clear();
        }
    }
    symbols
}

fn collect_lsp_lines(
    root: &Path,
    matched_files: &[String],
    lsp_diags: &[(PathBuf, Vec<String>)],
) -> Vec<String> {
    let mut lines = Vec::new();
    if !matched_files.is_empty() {
        for (path, diags) in lsp_diags {
            let rel = path.strip_prefix(root).unwrap_or(path);
            let rel_str = rel.to_string_lossy();
            let matches_file = matched_files.iter().any(|m| {
                rel_str == m.as_str()
                    || rel_str.ends_with(&format!("/{m}"))
                    || m.ends_with(&format!("/{rel_str}"))
            });
            if matches_file {
                for diag in diags {
                    let trimmed = diag.trim();
                    if !trimmed.is_empty() {
                        lines.push(format!("{rel_str}: {trimmed}"));
                        if lines.len() >= SURGICAL_MAX_LSP_LINES {
                            return lines;
                        }
                    }
                }
            }
        }
    }
    if lines.is_empty() {
        for (path, diags) in lsp_diags {
            let rel = path.strip_prefix(root).unwrap_or(path);
            let rel_str = rel.to_string_lossy();
            for diag in diags {
                let trimmed = diag.trim();
                if !trimmed.is_empty() {
                    lines.push(format!("{rel_str}: {trimmed}"));
                    if lines.len() >= SURGICAL_MAX_LSP_LINES {
                        return lines;
                    }
                }
            }
        }
    }
    lines
}

/// Build a surgical, token-bounded preflight context block from files/symbols
/// mentioned in `prompt`, active LSP diagnostics, dev server crashes, and git diff.
/// Returns `None` if nothing relevant was matched.
pub fn surgical_preflight(
    root: &Path,
    prompt: &str,
    lsp_diags: &[(PathBuf, Vec<String>)],
    dev_crash: Option<&str>,
) -> Option<String> {
    let matched_files = extract_prompt_files(root, prompt);
    let symbols = extract_prompt_symbols(prompt);
    let mut sections = Vec::new();

    for rel in &matched_files {
        let abs = root.join(rel);
        let Ok(meta) = fs::metadata(&abs) else {
            continue;
        };
        if meta.len() > SURGICAL_MAX_FILE_BYTES {
            continue;
        }
        let Ok(code) = fs::read_to_string(&abs) else {
            continue;
        };

        let mut slices = Vec::new();
        for sym in &symbols {
            if let Some((start, end, numbered)) = crate::codebase_index::extract_symbol_slice(
                rel,
                &code,
                sym,
                SURGICAL_SYMBOL_SLICE_MAX_LINES,
            ) {
                slices.push(format!("{rel} (L{start}-L{end} {sym}):\n{numbered}"));
                if slices.len() >= 3 {
                    break;
                }
            }
        }

        if slices.is_empty() {
            let outline = crate::codebase_index::extract_numbered_outline(rel, &code);
            if !outline.trim().is_empty() {
                sections.push(outline);
            }
        } else {
            sections.push(slices.join("\n\n"));
        }
    }

    let lsp_lines = collect_lsp_lines(root, &matched_files, lsp_diags);
    if !lsp_lines.is_empty() {
        sections.push(format!("LSP diagnostics:\n{}", lsp_lines.join("\n")));
    }

    if let Some(crash) = dev_crash.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("Dev server crash:\n{crash}"));
    }

    if sections.is_empty() {
        return None;
    }

    if let Some(diff) = crate::codebase_index::summarize_git_diff(root, SURGICAL_MAX_DIFF_BYTES) {
        sections.push(format!("Git diff:\n{diff}"));
    }

    let out = format!("Surgical preflight:\n{}", sections.join("\n\n"));
    Some(clamp_summary(out, SURGICAL_PREFLIGHT_MAX_BYTES))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "chat-context-pack-{}-{}-{id}",
                label,
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn write(&self, rel: &str, contents: &str) {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(full, contents).unwrap();
        }

        fn mkdir(&self, rel: &str) {
            fs::create_dir_all(self.path.join(rel)).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn rust_project_detection_includes_gpui_hint_and_ignores_build_artifacts() {
        let dir = TempDir::new("rust-gpui");
        dir.write(
            "Cargo.toml",
            r#"
[package]
name = "demo-gpui-app"
edition = "2024"

[dependencies]
gpui = "=0.2.2"
serde = "1"
"#,
        );
        dir.write("src/main.rs", "fn main() {}\n");
        dir.write("scripts/build-app.sh", "#!/bin/sh\necho hi\n");
        dir.mkdir(".git/objects");
        dir.mkdir("target/debug");
        dir.mkdir("node_modules/pkg");
        dir.mkdir("build/out");
        dir.mkdir("dist/bundle");

        let pack = build_context_pack(dir.path());
        assert_eq!(pack.project_root, dir.path());
        assert!(pack.est_tokens <= 900);
        assert!(pack.summary.contains("Project: demo-gpui-app"));
        assert!(pack.summary.contains("Rust/Cargo (gpui)"));
        assert!(pack.summary.contains("gpui/runtime_shaders"));
        assert!(pack.summary.contains("cargo test --features gpui/runtime_shaders"));
        assert!(pack.summary.contains("./scripts/build-app.sh"));
        assert!(pack.summary.contains("src/"));
        assert!(!pack.summary.contains(".git/"));
        assert!(!pack.summary.contains("target/"));
        assert!(!pack.summary.contains("node_modules/"));
        assert!(!pack.summary.contains("build/"));
        assert!(!pack.summary.contains("dist/"));
    }

    #[test]
    fn rust_project_without_gpui_does_not_emit_runtime_shaders_flag() {
        let dir = TempDir::new("rust-plain");
        dir.write(
            "Cargo.toml",
            r#"
[package]
name = "plain-cli"
version = "0.1.0"

[dependencies]
anyhow = "1"
"#,
        );
        dir.write("src/lib.rs", "");

        let pack = build_context_pack(dir.path());
        assert!(pack.summary.contains("Project: plain-cli"));
        assert!(pack.summary.contains("Stack: Rust/Cargo"));
        assert!(pack.summary.contains("- cargo test\n"));
        assert!(!pack.summary.contains("gpui/runtime_shaders"));
    }

    #[test]
    fn node_ts_project_detection_extracts_runner_and_scripts() {
        let dir = TempDir::new("node-ts");
        dir.write(
            "package.json",
            r#"{
  "name": "web-studio",
  "scripts": {
    "build": "vite build",
    "test": "vitest run",
    "lint": "eslint .",
    "typecheck": "tsc --noEmit"
  },
  "devDependencies": {
    "typescript": "^5.0.0"
  }
}"#,
        );
        dir.write("tsconfig.json", "{}");
        dir.write("pnpm-lock.yaml", "lockfileVersion: '9.0'\n");
        dir.mkdir("src");
        dir.mkdir("node_modules/foo");
        dir.mkdir("dist");

        let pack = build_context_pack(dir.path());
        assert!(pack.est_tokens <= 900);
        assert!(pack.summary.contains("Project: web-studio"));
        assert!(pack.summary.contains("Node/TS"));
        assert!(pack.summary.contains("pnpm test"));
        assert!(pack.summary.contains("pnpm build"));
        assert!(pack.summary.contains("pnpm lint"));
        assert!(pack.summary.contains("pnpm typecheck"));
        assert!(pack.summary.contains("src/"));
        assert!(!pack.summary.contains("node_modules/"));
        assert!(!pack.summary.contains("dist/"));
    }

    #[test]
    fn makefile_justfile_python_go_and_swift_commands_are_discovered() {
        let dir = TempDir::new("polyglot");
        dir.write("go.mod", "module github.com/acme/service\n\ngo 1.23\n");
        dir.write("pyproject.toml", "[project]\nname = \"pytool\"\n[tool.ruff]\n");
        dir.write("uv.lock", "");
        dir.write("pytest.ini", "[pytest]\n");
        dir.write("Makefile", ".PHONY: test build\ntest:\n\techo test\nbuild:\n\techo build\n");
        dir.write("justfile", "lint:\n    echo lint\n");
        dir.write("Package.swift", "// swift-tools-version: 5.9\nlet package = Package(name: \"SwiftPkg\")\n");

        let pack = build_context_pack(dir.path());
        assert!(pack.est_tokens <= 900);
        assert!(pack.summary.contains("Python (uv)"));
        assert!(pack.summary.contains("Swift/Xcode"));
        assert!(pack.summary.contains("Go"));
        assert!(pack.summary.contains("uv run pytest"));
        assert!(pack.summary.contains("uv run ruff check ."));
        assert!(pack.summary.contains("go test ./..."));
        assert!(pack.summary.contains("swift test"));
        assert!(pack.summary.contains("make test"));
        assert!(pack.summary.contains("just lint"));
    }

    #[test]
    fn summary_strictly_respects_token_and_byte_bounds() {
        let dir = TempDir::new("huge");
        let mut scripts = String::new();
        for i in 0..80 {
            if i > 0 {
                scripts.push(',');
            }
            scripts.push_str(&format!("\"script-very-long-command-{i:03}\": \"echo running step {i}\""));
        }
        dir.write(
            "package.json",
            &format!(r#"{{"name": "huge-monorepo-project", "scripts": {{{scripts}}}}}"#),
        );
        for i in 0..160 {
            dir.write(&format!("file-é-{i:03}-with-a-very-long-name-to-pressure-budget.txt"), "");
            dir.mkdir(&format!("dir-ü-{i:03}-with-a-very-long-name-to-pressure-budget"));
        }

        let pack = build_context_pack(dir.path());
        assert!(pack.summary.len() <= MAX_SUMMARY_BYTES);
        assert!(pack.est_tokens <= 900);
        assert!(pack.summary.contains("Commands:"));
    }

    #[test]
    fn cached_context_pack_hits_and_refreshes_when_head_changes() {
        let dir = TempDir::new("cache-head");
        let sha1 = "1111111111111111111111111111111111111111";
        let sha2 = "2222222222222222222222222222222222222222";
        let sha3 = "3333333333333333333333333333333333333333";

        dir.write("Cargo.toml", "[package]\nname = \"cached-app\"\n");
        dir.write(".git/HEAD", "ref: refs/heads/main\n");
        dir.write(".git/refs/heads/main", &format!("{sha1}\n"));

        let first = cached_context_pack(dir.path());
        assert_eq!(first.head_sha.as_deref(), Some(sha1));
        assert!(!first.summary.contains("added_later.txt"));

        // Mutate workspace without moving HEAD: cache key stays identical, so cached entry returns.
        dir.write("added_later.txt", "hello");
        let hit = cached_context_pack(dir.path());
        assert_eq!(hit, first);

        // Advance ref SHA: cache key changes, triggering a rebuild that sees `added_later.txt`.
        dir.write(".git/refs/heads/main", &format!("{sha2}\n"));
        let refreshed = cached_context_pack(dir.path());
        assert_eq!(refreshed.head_sha.as_deref(), Some(sha2));
        assert!(refreshed.summary.contains("added_later.txt"));
        assert_ne!(refreshed.summary, first.summary);

        // Packed refs + detached HEAD resolution without spawning git.
        let _ = fs::remove_file(dir.path().join(".git/refs/heads/main"));
        dir.write(".git/HEAD", "ref: refs/heads/packed-branch\n");
        dir.write(".git/packed-refs", &format!("# pack-refs\n{sha3} refs/heads/packed-branch\n"));
        let packed = cached_context_pack(dir.path());
        assert_eq!(packed.head_sha.as_deref(), Some(sha3));

        dir.write(".git/HEAD", &format!("{sha1}\n"));
        let detached = cached_context_pack(dir.path());
        assert_eq!(detached.head_sha.as_deref(), Some(sha1));
    }

    #[test]
    fn append_project_memories_respects_byte_budget_and_formats_cleanly() {
        let mut summary = String::from("Project: chat\nStack: Rust/Cargo");
        let memories = vec![
            ("command".to_string(), "test".to_string(), "cargo test --lib".to_string()),
            ("fact".to_string(), "render".to_string(), "Uses GPUI\nwith runtime_shaders".to_string()),
            ("fact".to_string(), "extra".to_string(), "x".repeat(200)),
        ];

        append_project_memories(&mut summary, &memories, 140);
        assert!(summary.len() <= 140);
        assert!(summary.contains("\nMemory:\n"));
        assert!(summary.contains("- [command] test: cargo test --lib\n"));
        assert!(summary.contains("- [fact] render: Uses GPUI with runtime_shaders\n"));
        assert!(!summary.contains(&"x".repeat(50)));

        // Already at or above budget is a no-op.
        let before = summary.clone();
        append_project_memories(&mut summary, &memories, before.len());
        assert_eq!(summary, before);
    }

    #[test]
    fn context_pack_suppresses_stale_docs_and_refreshes_on_docs_mtime() {
        use std::time::{Duration, SystemTime};

        let dir = TempDir::new("stale-docs-suppression");
        let old_time = SystemTime::now() - Duration::from_secs(120);
        let doc_time = SystemTime::now() - Duration::from_secs(60);
        let newer_time = SystemTime::now() - Duration::from_secs(10);

        dir.write("Cargo.toml", "[package]\nname = \"stale-check\"\n");
        for i in 0..10 {
            let rel = format!("src/mod_{i}.rs");
            dir.write(&rel, "pub fn initial() {}\n");
            let file = fs::OpenOptions::new().write(true).open(dir.path().join(&rel)).unwrap();
            file.set_modified(old_time).unwrap();
        }
        dir.write(
            ".codebase-indexer/docs/architecture.md",
            "# Architecture\nInitial fresh docs marker.\n",
        );
        fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join(".codebase-indexer/docs/architecture.md"))
            .unwrap()
            .set_modified(doc_time)
            .unwrap();

        let fresh = cached_context_pack(dir.path());
        assert!(fresh.summary.contains("Initial fresh docs marker."));

        // Modify 5 source files so docs become Stale (>= 5 changed files), then invalidate cache.
        for i in 0..5 {
            let rel = format!("src/mod_{i}.rs");
            dir.write(&rel, "pub fn changed() {}\n");
            let file = fs::OpenOptions::new().write(true).open(dir.path().join(&rel)).unwrap();
            file.set_modified(newer_time).unwrap();
        }
        crate::codebase_index::invalidate_cache(dir.path());

        let stale = cached_context_pack(dir.path());
        assert!(
            !stale.summary.contains("Initial fresh docs marker."),
            "stale index docs should be suppressed from ContextPack: {}",
            stale.summary
        );
        assert!(!stale.summary.contains("Index docs ("));

        // Updating docs changes `docs_mtime`, so cached_context_pack misses and reloads fresh docs.
        dir.write(
            ".codebase-indexer/docs/architecture.md",
            "# Architecture\nRefreshed docs marker.\n",
        );
        let refreshed = cached_context_pack(dir.path());
        assert!(refreshed.summary.contains("Refreshed docs marker."));
    }

    #[test]
    fn surgical_preflight_matches_file_and_symbol_slice() {
        let dir = TempDir::new("surgical-symbol");
        dir.write(
            "src/sample.rs",
            "pub fn helper_one() {\n    let x = 1;\n}\n\npub fn target_fn(a: i32) -> i32 {\n    a + 42\n}\n",
        );
        let diags = vec![(
            dir.path().join("src/sample.rs"),
            vec!["error[E0308]: mismatched types at L6".to_string()],
        )];

        let out = surgical_preflight(
            dir.path(),
            "Please fix `target_fn` in src/sample.rs:6",
            &diags,
            Some("panic: thread 'main' panicked"),
        )
        .expect("should produce surgical preflight");

        assert!(out.contains("src/sample.rs (L5-L7 target_fn):"));
        assert!(out.contains("5: pub fn target_fn(a: i32) -> i32 {"));
        assert!(out.contains("6:     a + 42"));
        assert!(!out.contains("helper_one"));
        assert!(out.contains("LSP diagnostics:"));
        assert!(out.contains("mismatched types"));
        assert!(out.contains("Dev server crash:"));
        assert!(out.contains("thread 'main' panicked"));
    }

    #[test]
    fn surgical_preflight_respects_7200_byte_cap() {
        let dir = TempDir::new("surgical-cap");
        let mut big = String::from("pub fn huge_fn() {\n");
        for i in 0..400 {
            big.push_str(&format!("    let line_{i} = \"{}\";\n", "x".repeat(40)));
        }
        big.push_str("}\n");
        dir.write("src/big.rs", &big);

        let out = surgical_preflight(
            dir.path(),
            "Inspect huge_fn in src/big.rs",
            &[],
            Some(&"crash ".repeat(2000)),
        )
        .expect("should produce capped output");

        assert!(
            out.len() <= SURGICAL_PREFLIGHT_MAX_BYTES,
            "expected <= {SURGICAL_PREFLIGHT_MAX_BYTES} bytes, got {}",
            out.len()
        );
    }

    #[test]
    fn surgical_preflight_returns_none_on_empty_or_irrelevant_prompt() {
        let dir = TempDir::new("surgical-none");
        dir.write("src/real.rs", "pub fn real_fn() {}\n");

        assert!(surgical_preflight(dir.path(), "", &[], None).is_none());
        assert!(
            surgical_preflight(
                dir.path(),
                "hello there, what is the weather today? check missing/file.rs",
                &[],
                None,
            )
            .is_none()
        );
    }

    #[test]
    fn clean_path_token_strips_leading_at_and_matches_preflight() {
        assert_eq!(
            clean_path_token("@src/foo.rs").as_deref(),
            Some("src/foo.rs")
        );
        assert_eq!(
            clean_path_token("`@src/foo.rs:12`").as_deref(),
            Some("src/foo.rs")
        );
        assert_eq!(clean_path_token("@"), None);

        let dir = TempDir::new("surgical-at-path");
        dir.write("src/foo.rs", "pub fn at_target() -> i32 {\n    7\n}\n");
        let out = surgical_preflight(dir.path(), "Fix @src/foo.rs", &[], None)
            .expect("should match @-prefixed path");
        assert!(out.contains("src/foo.rs"));
        assert!(out.contains("at_target"));
    }
}
