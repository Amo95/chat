//! Companion repository broker: zero-token Rust L0/L1 lookups, lean session
//! pointer priming, headless background doc indexing, and isolated worker edits.

use futures::{
    StreamExt,
    future::{Either, select},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    pin::pin,
    sync::{Mutex, OnceLock},
    time::Duration,
};

pub const MAX_COMPANION_REPOS: usize = 3;
const MAX_STATUS_CACHE_ENTRIES: usize = 128;
const MAX_SIBLING_REPOS: usize = 24;
const DELEGATE_EDIT_TIMEOUT: Duration = Duration::from_secs(180);
const HEADLESS_INDEX_TIMEOUT: Duration = Duration::from_secs(180);
const MODEL_SWITCH_TIMEOUT: Duration = Duration::from_secs(3);

const OVERVIEW_TOOL: &str = "companion_repo_overview";
const QUERY_TOOL: &str = "query_companion_repo";
const READ_TOOL: &str = "read_companion_file";
const DELEGATE_TOOL: &str = "delegate_companion_edit";

const DEFAULT_READ_SPAN: usize = 120;
const MAX_READ_LINES: usize = 200;
const MAX_READ_BYTES: usize = 8192;
const MAX_DELEGATE_SUMMARY_BYTES: usize = 2400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompanionReadyState {
    Warming,
    IndexingDocs,
    L0Ready { files: usize },
    DocsFresh { docs_count: usize, drift_pct: u8 },
    DocsStale { docs_count: usize },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompanionRepoStatus {
    pub root: PathBuf,
    pub name: String,
    pub stack: String,
    pub state: CompanionReadyState,
}

type StatusKey = (PathBuf, Option<String>, Option<(u64, u32)>);

static STATUS_CACHE: OnceLock<Mutex<HashMap<StatusKey, CompanionRepoStatus>>> = OnceLock::new();
static INDEXING_DOCS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

fn status_cache() -> &'static Mutex<HashMap<StatusKey, CompanionRepoStatus>> {
    STATUS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn indexing_docs_set() -> &'static Mutex<HashSet<PathBuf>> {
    INDEXING_DOCS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn cache_root_key(root: &Path) -> PathBuf {
    fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

fn extract_stack_label(summary: &str) -> String {
    summary
        .lines()
        .find_map(|line| line.strip_prefix("Stack:"))
        .map(str::trim)
        .filter(|stack| !stack.is_empty() && *stack != "Unknown")
        .unwrap_or("")
        .to_string()
}

pub fn cached_status_nonblocking(root: &Path) -> Option<CompanionRepoStatus> {
    let key_root = cache_root_key(root);
    let head = crate::context_pack::read_head_sha(root);
    let docs_mtime = crate::codebase_index::latest_docs_mtime_key(root);
    let key = (key_root, head, docs_mtime);
    let cached = status_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned();

    if is_indexing_docs(root) {
        return Some(CompanionRepoStatus {
            root: root.to_path_buf(),
            name: crate::model::folder_name(root),
            stack: cached.map(|s| s.stack).unwrap_or_default(),
            state: CompanionReadyState::IndexingDocs,
        });
    }

    cached
}

pub fn warm_companion_sync(root: &Path) -> CompanionRepoStatus {
    let pack = crate::context_pack::cached_context_pack(root);
    let stack = extract_stack_label(&pack.summary);
    let files = crate::codebase_index::warm_l0_index(root);
    let report = crate::codebase_index::cached_evaluate_project_sync(root);
    let indexing = is_indexing_docs(root);

    let state = if indexing {
        CompanionReadyState::IndexingDocs
    } else {
        match report.verdict {
            crate::codebase_index::IndexVerdict::Fresh { docs_count } => {
                CompanionReadyState::DocsFresh {
                    docs_count,
                    drift_pct: report.drift_pct,
                }
            }
            crate::codebase_index::IndexVerdict::Stale { docs_count, .. } => {
                CompanionReadyState::DocsStale { docs_count }
            }
            crate::codebase_index::IndexVerdict::Eligible { .. }
            | crate::codebase_index::IndexVerdict::Skip => {
                CompanionReadyState::L0Ready { files }
            }
        }
    };

    let status = CompanionRepoStatus {
        root: root.to_path_buf(),
        name: crate::model::folder_name(root),
        stack,
        state,
    };

    if !indexing {
        let key = (
            cache_root_key(root),
            crate::context_pack::read_head_sha(root),
            crate::codebase_index::latest_docs_mtime_key(root),
        );
        let mut guard = status_cache().lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_STATUS_CACHE_ENTRIES && !guard.contains_key(&key) {
            guard.clear();
        }
        guard.insert(key, status.clone());
    }

    status
}

pub fn invalidate_companion(root: &Path) {
    let key_root = cache_root_key(root);
    {
        let mut guard = status_cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(p, _, _), _| p != &key_root && p != root);
    }
    crate::codebase_index::invalidate_cache(root);
    crate::context_pack::invalidate_cache(root);
}

pub fn set_indexing_docs(root: &Path, active: bool) {
    let key_root = cache_root_key(root);
    let mut guard = indexing_docs_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if active {
        guard.insert(key_root);
    } else {
        guard.remove(&key_root);
        guard.remove(root);
    }
}

pub fn is_indexing_docs(root: &Path) -> bool {
    let key_root = cache_root_key(root);
    let guard = indexing_docs_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.contains(&key_root) || guard.contains(root)
}

pub fn discover_sibling_repos(primary_root: &Path, existing_roots: &[PathBuf]) -> Vec<PathBuf> {
    let Some(parent) = primary_root.parent() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };

    let mut excluded: HashSet<PathBuf> = existing_roots.iter().map(|p| cache_root_key(p)).collect();
    excluded.insert(cache_root_key(primary_root));

    let mut seen = HashSet::new();
    let mut repos = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || !path.join(".git").exists() {
            continue;
        }
        let canon = cache_root_key(&path);
        if excluded.contains(&canon) || !seen.insert(canon) {
            continue;
        }
        repos.push(path);
    }

    repos.sort_by(|a, b| {
        crate::model::folder_name(a)
            .to_ascii_lowercase()
            .cmp(&crate::model::folder_name(b).to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });
    repos.truncate(MAX_SIBLING_REPOS);
    repos
}

pub fn session_priming_for_companions(companions: &[PathBuf]) -> Option<String> {
    if companions.is_empty() {
        return None;
    }

    let mut out = String::from(
        "Attached companion repositories (keep this thread's context lean — use `companion_repo_overview`, `query_companion_repo`, and `read_companion_file` on the `chat` MCP server for zero-token ranked L0/L1 lookups and bounded reads instead of broad greps/reads across companion repos, and use `delegate_companion_edit` to run multi-file companion edits or builds in an isolated worker context window):",
    );

    for repo in companions {
        let name = crate::model::folder_name(repo);
        let stack = cached_status_nonblocking(repo)
            .map(|s| s.stack)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                extract_stack_label(&crate::context_pack::cached_context_pack(repo).summary)
            });

        out.push_str(&format!("\n- {name} ({})", repo.display()));
        if !stack.is_empty() {
            out.push_str(&format!(" · {stack}"));
        }
        if let Some(docs_dir) = crate::codebase_index::resolved_docs_dir_if_present(repo) {
            let docs_label = if docs_dir == repo.join(".codebase-indexer").join("docs") {
                ".codebase-indexer/docs/".to_string()
            } else {
                crate::model::tilde(&docs_dir)
            };
            out.push_str(&format!(" · docs: {docs_label}"));
        }
    }

    Some(out)
}

pub fn describe_tools() -> [Value; 4] {
    [
        json!({
            "name": OVERVIEW_TOOL,
            "description": "Summarize one or all attached companion repositories (stack, manifest summary, index doc highlights, and git diff summary if dirty). Prefer this before reading files directly across companion repos.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {
                        "type": "string",
                        "description": "Optional companion repository folder name, relative path suffix, or exact path. Omit to summarize all attached companion repositories."
                    }
                }
            }
        }),
        json!({
            "name": QUERY_TOOL,
            "description": "Run a zero-token ranked L0/L1 source lookup inside an attached companion repository. Use this instead of broad greps or multi-file reads across companion repos.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {
                        "type": "string",
                        "description": "Attached companion repository folder name, relative path suffix, or exact path (optional when only one companion repository is attached)."
                    },
                    "query": {
                        "type": "string",
                        "description": "Search query, symbol names, or file topic to rank source files against."
                    },
                    "token_budget": {
                        "type": "integer",
                        "description": "Optional token budget for packed L0/L1 output (default 650, clamped to 150..=1800)."
                    },
                    "max_files": {
                        "type": "integer",
                        "description": "Optional maximum number of ranked files to include (default 6, clamped to 1..=12)."
                    }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": READ_TOOL,
            "description": "Read a bounded line range from a file inside an attached companion repository. Use after query_companion_repo to inspect specific lines without leaving the thread.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {
                        "type": "string",
                        "description": "Attached companion repository folder name, relative path suffix, or exact path (optional when only one companion repository is attached)."
                    },
                    "path": {
                        "type": "string",
                        "description": "Relative path to the file inside the companion repository."
                    },
                    "start_line": {
                        "type": "integer",
                        "description": "Optional 1-indexed start line (default 1)."
                    },
                    "end_line": {
                        "type": "integer",
                        "description": "Optional 1-indexed inclusive end line (default start_line + 120, clamped to max 200 lines)."
                    }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": DELEGATE_TOOL,
            "description": "Run a bounded edit, refactor, or verification command inside an attached companion repository using an isolated one-shot worker context window, returning a concise summary and diff.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {
                        "type": "string",
                        "description": "Attached companion repository folder name, relative path suffix, or exact path."
                    },
                    "task": {
                        "type": "string",
                        "description": "Self-contained instructions for the edit or build task to perform in the companion repository."
                    },
                    "verify_command": {
                        "type": "string",
                        "description": "Optional verification command for the worker to run after editing (for example `cargo test` or `npm test`)."
                    }
                },
                "required": ["repo", "task"]
            }
        }),
    ]
}

pub fn is_companion_tool(name: &str) -> bool {
    matches!(name, OVERVIEW_TOOL | QUERY_TOOL | READ_TOOL | DELEGATE_TOOL)
}

fn resolve_companion_repo<'a>(
    companions: &'a [PathBuf],
    raw: Option<&str>,
    allow_single_default: bool,
) -> Result<&'a PathBuf, String> {
    let available = || {
        companions
            .iter()
            .map(|c| format!("{} ({})", crate::model::folder_name(c), c.display()))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let needle = raw.map(str::trim).filter(|s| !s.is_empty());
    let Some(needle) = needle else {
        if allow_single_default && companions.len() == 1 {
            return Ok(&companions[0]);
        }
        return Err(format!(
            "`repo` is required. Attached companion repositories: {}.",
            available()
        ));
    };

    let needle_path = Path::new(needle);
    let has_separator = needle.contains('/') || needle.contains('\\');

    let mut matches: Vec<&PathBuf> = if has_separator {
        let canon_needle = needle_path
            .is_absolute()
            .then(|| cache_root_key(needle_path));
        companions
            .iter()
            .filter(|c| {
                c.as_path() == needle_path
                    || canon_needle
                        .as_ref()
                        .is_some_and(|cn| cache_root_key(c) == *cn)
                    || (!needle_path.is_absolute() && c.ends_with(needle_path))
            })
            .collect()
    } else {
        let exact: Vec<&PathBuf> = companions
            .iter()
            .filter(|c| crate::model::folder_name(c) == needle)
            .collect();
        if !exact.is_empty() {
            exact
        } else {
            companions
                .iter()
                .filter(|c| crate::model::folder_name(c).eq_ignore_ascii_case(needle))
                .collect()
        }
    };

    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => Err(format!(
            "Repository {needle:?} is not an attached companion repository. Attached companions: {}.",
            available()
        )),
        _ => {
            let list = matches
                .iter()
                .map(|c| c.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "Ambiguous companion repository {needle:?}; matches: {list}. Pass a full or more specific path."
            ))
        }
    }
}

fn format_companion_overview(repo: &Path) -> String {
    let pack = crate::context_pack::cached_context_pack(repo);
    let mut body = pack.summary;
    let docs_stale = crate::codebase_index::resolved_docs_dir_if_present(repo).is_some()
        && matches!(
            crate::codebase_index::cached_evaluate_project_sync(repo).verdict,
            crate::codebase_index::IndexVerdict::Stale { .. }
        );
    if !docs_stale
        && let Some(excerpt) = crate::codebase_index::load_docs_excerpt(repo, 900)
    {
        if let Some(idx) = body.find("\nIndex docs (") {
            body.truncate(idx);
        } else if body.starts_with("Index docs (") {
            body.clear();
        }
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str(&excerpt);
    }

    let mut out = format!(
        "=== {} ({}) ===\n{}",
        crate::model::folder_name(repo),
        repo.display(),
        body.trim_end()
    );
    if let Some(diff) = crate::codebase_index::summarize_git_diff(repo, 600) {
        out.push_str("\n\n");
        out.push_str(diff.trim_end());
    }
    out
}

fn read_companion_file_bounded(
    repo_root: &Path,
    raw_path: &str,
    start_line: usize,
    end_line: usize,
) -> Result<String, String> {
    if raw_path.starts_with('/') || raw_path.starts_with('\\') {
        return Err(format!(
            "`path` must be relative to the companion repository root, not {raw_path:?}."
        ));
    }

    let rel = Path::new(raw_path);
    if rel.is_absolute() {
        return Err(format!(
            "`path` must be relative to the companion repository root, not {raw_path:?}."
        ));
    }

    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(_) => has_normal = true,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(format!(
                    "Path {raw_path:?} escapes companion repository root."
                ));
            }
        }
    }
    if !has_normal {
        return Err("`path` must point to a file inside the companion repository.".to_string());
    }

    let canon_root = fs::canonicalize(repo_root).map_err(|e| {
        format!(
            "Failed to resolve companion root {}: {e}",
            repo_root.display()
        )
    })?;
    let candidate = canon_root.join(rel);
    let canon_target = fs::canonicalize(&candidate).map_err(|e| {
        format!(
            "Failed to resolve {raw_path:?} in {}: {e}",
            repo_root.display()
        )
    })?;
    if !canon_target.starts_with(&canon_root) {
        return Err(format!(
            "Path {raw_path:?} escapes companion repository root."
        ));
    }

    let meta = fs::metadata(&canon_target)
        .map_err(|e| format!("Failed to stat {raw_path:?}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{raw_path:?} is not a regular file."));
    }
    if meta.len() > 16 * 1024 * 1024 {
        return Err(format!("{raw_path:?} exceeds the 16 MiB read limit."));
    }

    let bytes =
        fs::read(&canon_target).map_err(|e| format!("Failed to read {raw_path:?}: {e}"))?;
    if bytes.contains(&0) {
        return Err(format!("File {raw_path:?} appears to be binary."));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("File {raw_path:?} is not valid UTF-8."))?;

    let rel_display = canon_target
        .strip_prefix(&canon_root)
        .unwrap_or(rel)
        .to_string_lossy()
        .replace('\\', "/");
    let repo_name = crate::model::folder_name(repo_root);

    let lines: Vec<&str> = text.lines().collect();
    let total_lines = lines.len();
    if total_lines == 0 {
        return Ok(format!(
            "Companion file: {repo_name}/{rel_display} (0 total lines)\n(empty file)"
        ));
    }

    let start_line = start_line.max(1);
    if start_line > total_lines {
        return Ok(format!(
            "Companion file: {repo_name}/{rel_display} ({total_lines} total lines)\n\
             Requested start_line {start_line} exceeds total line count."
        ));
    }

    let clamped_end = end_line
        .max(start_line)
        .min(start_line.saturating_add(MAX_READ_LINES - 1));
    let actual_end = clamped_end.min(total_lines);

    let mut out = format!(
        "Companion file: {repo_name}/{rel_display} (lines {start_line}..{actual_end} of {total_lines})\n"
    );
    let trunc_note = "\n... (truncated at 8192 bytes)";
    let mut truncated = false;
    let mut shown = 0usize;

    for idx in (start_line - 1)..actual_end {
        let line_num = idx + 1;
        let formatted = format!("{line_num:>4} | {}\n", lines[idx]);
        let reserve = if idx + 1 < actual_end {
            trunc_note.len()
        } else {
            0
        };
        if out.len() + formatted.len() + reserve > MAX_READ_BYTES {
            if shown == 0 {
                let avail = MAX_READ_BYTES.saturating_sub(out.len() + trunc_note.len());
                let clipped = crate::context_pack::truncate_utf8(&formatted, avail);
                out.push_str(clipped);
            }
            truncated = true;
            break;
        }
        out.push_str(&formatted);
        shown += 1;
    }

    if truncated {
        let trimmed_len = out.trim_end_matches('\n').len();
        out.truncate(trimmed_len);
        if out.len() + trunc_note.len() <= MAX_READ_BYTES {
            out.push_str(trunc_note);
        }
    }

    Ok(out)
}
pub fn handle_tool_call(
    name: &str,
    args: &Value,
    folders: &[PathBuf],
) -> Result<(String, Option<PathBuf>), String> {
    if folders.len() <= 1 {
        return Err("No companion repositories are attached to this thread.".into());
    }
    let companions = &folders[1..];

    match name {
        OVERVIEW_TOOL => {
            let repo_arg = args
                .get("repo")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let targets: Vec<&PathBuf> = match repo_arg {
                Some(raw) => vec![resolve_companion_repo(companions, Some(raw), false)?],
                None => companions.iter().collect(),
            };
            let sections: Vec<String> = targets
                .into_iter()
                .map(|repo| format_companion_overview(repo))
                .collect();
            Ok((sections.join("\n\n"), None))
        }
        QUERY_TOOL => {
            let repo_root =
                resolve_companion_repo(companions, args.get("repo").and_then(Value::as_str), true)?;
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "`query` is required.".to_string())?;
            let token_budget = args
                .get("token_budget")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(650)
                .clamp(150, 1800);
            let max_files = args
                .get("max_files")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(6)
                .clamp(1, 12);

            let packed = crate::codebase_index::pack_context(
                repo_root,
                query,
                token_budget,
                max_files,
            );
            if packed.trim().is_empty() {
                Ok((
                    format!(
                        "No ranked matches found in {} ({}) for {query:?}. Try broader symbol or file identifiers, or call `{OVERVIEW_TOOL}` first.",
                        crate::model::folder_name(repo_root),
                        repo_root.display()
                    ),
                    None,
                ))
            } else {
                Ok((
                    format!(
                        "Companion repo: {} ({})\n{}",
                        crate::model::folder_name(repo_root),
                        repo_root.display(),
                        packed
                    ),
                    None,
                ))
            }
        }
        READ_TOOL => {
            let repo_root =
                resolve_companion_repo(companions, args.get("repo").and_then(Value::as_str), true)?;
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "`path` is required.".to_string())?;
            let start_line = args
                .get("start_line")
                .and_then(Value::as_u64)
                .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
                .unwrap_or(1)
                .max(1);
            let end_line = args
                .get("end_line")
                .and_then(Value::as_u64)
                .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
                .unwrap_or_else(|| start_line.saturating_add(DEFAULT_READ_SPAN));

            let content = read_companion_file_bounded(repo_root, raw_path, start_line, end_line)?;
            Ok((content, None))
        }
        DELEGATE_TOOL => {
            let repo_root = resolve_companion_repo(
                companions,
                args.get("repo").and_then(Value::as_str),
                false,
            )?;
            let task = args
                .get("task")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "`task` is required.".to_string())?;
            let verify_command = args
                .get("verify_command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            delegate_companion_edit(repo_root, &folders[0], task, verify_command)
        }
        _ => Err(format!("Unknown companion tool {name}.")),
    }
}

fn select_worker_spec(settings: &crate::settings::Settings) -> crate::settings::AgentSpec {
    settings
        .agents
        .get(settings.agent)
        .filter(|s| !matches!(s.auth_status(), crate::agent::AuthStatus::SignedOut))
        .or_else(|| {
            settings
                .agents
                .iter()
                .find(|s| !matches!(s.auth_status(), crate::agent::AuthStatus::SignedOut))
        })
        .or_else(|| settings.agents.first())
        .cloned()
        .unwrap_or_else(|| {
            crate::agent::AgentSpec::defaults()
                .into_iter()
                .next()
                .expect("default agent spec")
        })
}

fn build_delegate_prompt(
    repo_root: &Path,
    primary_root: &Path,
    task: &str,
    verify_command: Option<&str>,
) -> String {
    let mut prompt = format!(
        "You are an isolated companion-repository worker rooted at `{}`.\n\
         Primary repository (read-only reference, do not edit): `{}`\n\
         Apply the requested change cleanly inside `{}`.\n\n\
         Task:\n{task}\n",
        repo_root.display(),
        primary_root.display(),
        repo_root.display(),
    );
    if let Some(cmd) = verify_command {
        prompt.push_str(&format!(
            "\nVerification command to run after editing:\n`{cmd}`\n"
        ));
    }
    prompt.push_str(
        "\nReply with a concise (<150 words) summary of the files changed and verification outcome.",
    );
    prompt
}

fn clamp_delegate_summary(summary: &str, repo_root: &Path) -> String {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        let fallback = format!(
            "Completed delegated edit in {} ({}).",
            crate::model::folder_name(repo_root),
            repo_root.display()
        );
        return crate::context_pack::truncate_utf8(&fallback, MAX_DELEGATE_SUMMARY_BYTES)
            .to_string();
    }
    if trimmed.len() <= MAX_DELEGATE_SUMMARY_BYTES {
        return trimmed.to_string();
    }
    let suffix = "... (truncated)";
    let budget = MAX_DELEGATE_SUMMARY_BYTES.saturating_sub(suffix.len());
    let clipped = crate::context_pack::truncate_utf8(trimmed, budget).trim_end();
    format!("{clipped}{suffix}")
}

fn delegate_companion_edit(
    repo_root: &Path,
    primary_root: &Path,
    task: &str,
    verify_command: Option<&str>,
) -> Result<(String, Option<PathBuf>), String> {
    let settings = crate::settings::Settings::load();
    let spec = select_worker_spec(&settings);
    let prompt = build_delegate_prompt(repo_root, primary_root, task, verify_command);

    let options = crate::agent::LaunchOptions {
        ztk_compression: settings.ztk_compression,
        codebase_indexer: settings.codebase_indexer_enabled(),
        ..Default::default()
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Failed to start worker runtime: {e}"))?;

    let summary = rt.block_on(async {
        tokio::time::timeout(
            DELEGATE_EDIT_TIMEOUT,
            run_headless_turn(
                spec,
                repo_root.to_path_buf(),
                Vec::new(),
                options,
                prompt,
                false,
            ),
        )
        .await
        .map_err(|_| {
            format!(
                "Delegated companion edit in {} timed out after {}s.",
                repo_root.display(),
                DELEGATE_EDIT_TIMEOUT.as_secs()
            )
        })?
    })?;

    invalidate_companion(repo_root);

    let mut out = clamp_delegate_summary(&summary, repo_root);
    if let Some(diff) = crate::codebase_index::summarize_git_diff(repo_root, 1400) {
        out.push_str("\n\n");
        out.push_str(diff.trim_end());
    }
    Ok((out, Some(repo_root.to_path_buf())))
}

fn format_failure(failure: crate::agent::Failure) -> String {
    match failure {
        crate::agent::Failure::SignedOut { agent, command } => match command {
            Some(cmd) => format!("{agent} is signed out. Sign in with `{cmd}`."),
            None => format!("{agent} is signed out."),
        },
        crate::agent::Failure::Other(msg) => msg,
    }
}

fn sleep_future(duration: Duration) -> impl std::future::Future<Output = ()> {
    let (done_tx, done_rx) = futures::channel::oneshot::channel::<()>();
    let (cancel_tx, cancel_rx) = std::sync::mpsc::sync_channel::<()>(1);
    struct CancelOnDrop(Option<std::sync::mpsc::SyncSender<()>>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.try_send(());
            }
        }
    }
    let _ = std::thread::Builder::new()
        .name("headless-timeout".into())
        .spawn(move || {
            if cancel_rx.recv_timeout(duration) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                let _ = done_tx.send(());
            }
        });
    let guard = CancelOnDrop(Some(cancel_tx));
    async move {
        let _guard = guard;
        let _ = done_rx.await;
    }
}

fn fast_model_rank(choice: &crate::agent::Choice) -> Option<u8> {
    let id = choice.id.to_ascii_lowercase();
    let name = choice.name.to_ascii_lowercase();
    let hay = format!("{id} {name}");
    let tokens: Vec<&str> = hay
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.windows(2).any(|w| w == ["flash", "lite"]) || tokens.contains(&"flashlite") {
        Some(0)
    } else if tokens.contains(&"haiku") {
        Some(1)
    } else if tokens.contains(&"nano") {
        Some(2)
    } else if tokens.contains(&"flash") {
        Some(3)
    } else if tokens.contains(&"mini") {
        Some(4)
    } else {
        None
    }
}

fn pick_fast_model_choice(settings: &[crate::agent::Setting]) -> Option<(String, String)> {
    let model_setting = settings
        .iter()
        .find(|s| s.role == crate::agent::Role::Model)
        .or_else(|| settings.iter().find(|s| s.id.eq_ignore_ascii_case("model")))?;

    if model_setting
        .choices
        .iter()
        .find(|c| c.id == model_setting.current)
        .and_then(fast_model_rank)
        .is_some()
    {
        return None;
    }

    let best = model_setting
        .choices
        .iter()
        .filter_map(|c| fast_model_rank(c).map(|rank| (rank, c)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, c)| c)?;

    (best.id != model_setting.current).then(|| (model_setting.id.clone(), best.id.clone()))
}

async fn run_headless_turn(
    spec: crate::settings::AgentSpec,
    cwd: PathBuf,
    extra: Vec<PathBuf>,
    options: crate::agent::LaunchOptions,
    prompt: String,
    prefer_fast_model: bool,
) -> Result<String, String> {
    let (commands, mut events, run) =
        crate::agent::connect(spec, cwd, extra, None, Vec::new(), None, options);

    let event_loop = async {
        let mut ready_seen = false;
        let mut prompt_sent = false;
        let mut pending_model_switch: Option<String> = None;
        let mut output = String::new();
        loop {
            let next_event = if pending_model_switch.is_some() {
                let timer = pin!(sleep_future(MODEL_SWITCH_TIMEOUT));
                let recv = pin!(events.next());
                match select(recv, timer).await {
                    Either::Left((ev, _)) => ev,
                    Either::Right(((), _)) => {
                        pending_model_switch = None;
                        if !prompt_sent {
                            prompt_sent = true;
                            commands
                                .unbounded_send(crate::agent::Command::Prompt(prompt.clone()))
                                .map_err(|_| "Failed to send prompt to headless agent.".to_string())?;
                        }
                        continue;
                    }
                }
            } else {
                events.next().await
            };

            let Some(event) = next_event else {
                break;
            };

            match event {
                crate::agent::Event::Ready { settings, .. } => {
                    if !ready_seen {
                        ready_seen = true;
                        if prefer_fast_model
                            && let Some((setting, choice)) = pick_fast_model_choice(&settings)
                        {
                            pending_model_switch = Some(setting.clone());
                            let _ = commands.unbounded_send(crate::agent::Command::Set {
                                setting,
                                choice,
                            });
                        } else if !prompt_sent {
                            prompt_sent = true;
                            commands
                                .unbounded_send(crate::agent::Command::Prompt(prompt.clone()))
                                .map_err(|_| "Failed to send prompt to headless agent.".to_string())?;
                        }
                    }
                }
                crate::agent::Event::Settings(settings) => {
                    if let Some(setting_id) = pending_model_switch.as_ref()
                        && settings.iter().any(|s| s.id == *setting_id)
                    {
                        pending_model_switch = None;
                        if !prompt_sent {
                            prompt_sent = true;
                            commands
                                .unbounded_send(crate::agent::Command::Prompt(prompt.clone()))
                                .map_err(|_| "Failed to send prompt to headless agent.".to_string())?;
                        }
                    }
                }
                crate::agent::Event::Text(chunk) => output.push_str(&chunk),
                crate::agent::Event::Permission { id, answers, .. } => {
                    let allow = answers.iter().find(|a| a.allow).map(|a| a.id.clone());
                    let _ = commands.unbounded_send(crate::agent::Command::Answer {
                        id,
                        answer: allow,
                    });
                }
                crate::agent::Event::Ask { id, .. } => {
                    let _ = commands.unbounded_send(crate::agent::Command::Reply {
                        id,
                        replies: None,
                    });
                }
                crate::agent::Event::TurnEnded(result) => {
                    return match result {
                        Ok(_) => Ok(output),
                        Err(failure) => Err(format_failure(failure)),
                    };
                }
                crate::agent::Event::Closed(why) => {
                    return match why {
                        Some(failure) => Err(format_failure(failure)),
                        None if prompt_sent => Ok(output),
                        None => Err("Headless agent connection closed before prompt ran.".into()),
                    };
                }
                _ => {}
            }
        }
        if prompt_sent {
            Ok(output)
        } else {
            Err("Headless agent event stream closed unexpectedly.".into())
        }
    };

    match select(pin!(run), pin!(event_loop)).await {
        Either::Left(((), remaining_events)) => remaining_events.await,
        Either::Right((result, _run_fut)) => result,
    }
}

fn build_headless_doc_index_prompt(
    root: &Path,
    report: &crate::codebase_index::IndexReport,
    target_docs_dir: &Path,
    update_only: bool,
) -> String {
    let base_prompt = if update_only {
        crate::codebase_index::update_prompt(root, report)
    } else {
        crate::codebase_index::index_prompt(root, report)
    };
    let local_docs_dir = root.join(".codebase-indexer").join("docs");
    if target_docs_dir == local_docs_dir {
        return base_prompt;
    }

    let target = target_docs_dir.display();
    let local = local_docs_dir.display();
    if update_only {
        format!(
            "{base_prompt}\n\n\
             OUTPUT PATH OVERRIDE:\n\
             Read and update the existing index docs in `{target}` instead of `{local}` so the repository working tree stays clean.\n\
             Follow the update guidelines above and only update docs impacted by recent changes.\n\
             Create `{target}` if it does not exist yet."
        )
    } else if matches!(
        report.verdict,
        crate::codebase_index::IndexVerdict::Eligible { supplement: true }
    ) || report.stats.has_comprehensive_claude_md
    {
        format!(
            "{base_prompt}\n\n\
             OUTPUT PATH OVERRIDE:\n\
             Write the gap index docs (`patterns.md`, `decisions.md`, `changelog.md`) \
             into `{target}` instead of `{local}` so the repository working tree stays clean.\n\
             Skip `architecture.md` and `implementation.md` (already covered by CLAUDE.md).\n\
             Create `{target}` if it does not exist yet."
        )
    } else {
        format!(
            "{base_prompt}\n\n\
             OUTPUT PATH OVERRIDE:\n\
             Write all index docs (`architecture.md`, `implementation.md`, `patterns.md`, `decisions.md`, `changelog.md`) \
             into `{target}` instead of `{local}` so the repository working tree stays clean.\n\
             Create `{target}` if it does not exist yet."
        )
    }
}

async fn run_headless_doc_index_inner(
    spec: crate::settings::AgentSpec,
    root: PathBuf,
    target_docs_dir: PathBuf,
    update_only: bool,
    warm_companion: bool,
) -> Result<String, String> {
    struct IndexingGuard(PathBuf);
    impl Drop for IndexingGuard {
        fn drop(&mut self) {
            set_indexing_docs(&self.0, false);
        }
    }

    set_indexing_docs(&root, true);
    let guard = IndexingGuard(root.clone());

    let report = crate::codebase_index::evaluate_project(&root);
    let prompt = build_headless_doc_index_prompt(&root, &report, &target_docs_dir, update_only);

    let options = crate::agent::LaunchOptions {
        codebase_indexer: false,
        ztk_compression: true,
        ..Default::default()
    };

    let turn = pin!(run_headless_turn(
        spec,
        root.clone(),
        Vec::new(),
        options,
        prompt,
        true,
    ));
    let timer = pin!(sleep_future(HEADLESS_INDEX_TIMEOUT));
    let result = match select(turn, timer).await {
        Either::Left((res, _)) => res,
        Either::Right(((), _)) => Err(format!(
            "Headless doc indexing in {} timed out after {}s.",
            root.display(),
            HEADLESS_INDEX_TIMEOUT.as_secs()
        )),
    };
    drop(guard);

    invalidate_companion(&root);
    let state_label = if warm_companion {
        format!("{:?}", warm_companion_sync(&root).state)
    } else {
        format!(
            "{:?}",
            crate::codebase_index::cached_evaluate_project_sync(&root).verdict
        )
    };

    match result {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(format!(
                    "Indexed {} into {} ({state_label}).",
                    crate::model::folder_name(&root),
                    target_docs_dir.display(),
                ))
            } else {
                Ok(trimmed.to_string())
            }
        }
        Err(err) => Err(err),
    }
}

pub async fn run_headless_doc_index(
    spec: crate::settings::AgentSpec,
    root: PathBuf,
    update_only: bool,
) -> Result<String, String> {
    let target_docs_dir = crate::codebase_index::external_docs_target_dir(&root);
    run_headless_doc_index_inner(spec, root, target_docs_dir, update_only, true).await
}

pub async fn run_headless_primary_doc_index(
    spec: crate::settings::AgentSpec,
    root: PathBuf,
    update_only: bool,
) -> Result<String, String> {
    let target_docs_dir = root.join(".codebase-indexer").join("docs");
    run_headless_doc_index_inner(spec, root, target_docs_dir, update_only, false).await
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
                "chat-companion-{label}-{}-{id}",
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
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn discovers_sibling_git_repos_excluding_primary_and_existing() {
        let ws = TempDir::new("siblings");
        let primary = ws.path().join("primary");
        let alpha = ws.path().join("alpha-api");
        let beta = ws.path().join("beta-ui");
        let already = ws.path().join("already-attached");
        let plain = ws.path().join("not-a-repo");

        for dir in [&primary, &alpha, &beta, &already] {
            fs::create_dir_all(dir.join(".git")).unwrap();
        }
        fs::create_dir_all(&plain).unwrap();

        let found = discover_sibling_repos(&primary, &[already.clone()]);
        assert_eq!(found, vec![alpha, beta]);
    }

    #[test]
    fn session_priming_formats_compact_companion_bullets() {
        assert!(session_priming_for_companions(&[]).is_none());

        let ws = TempDir::new("priming");
        let api = ws.path().join("payments-api");
        fs::create_dir_all(&api).unwrap();
        fs::write(api.join("Cargo.toml"), "[package]\nname = \"payments-api\"\n").unwrap();
        fs::create_dir_all(api.join(".codebase-indexer/docs")).unwrap();
        fs::write(
            api.join(".codebase-indexer/docs/architecture.md"),
            "# Architecture\nPayments service.\n",
        )
        .unwrap();

        let primed = session_priming_for_companions(std::slice::from_ref(&api))
            .expect("priming text should be present");
        assert!(primed.contains("companion_repo_overview"));
        assert!(primed.contains("query_companion_repo"));
        assert!(primed.contains("delegate_companion_edit"));
        assert!(primed.contains("payments-api"));
        assert!(primed.contains("Rust/Cargo"));
        assert!(primed.contains("docs: .codebase-indexer/docs/"));
    }

    #[test]
    fn indexing_docs_state_overrides_cached_status_and_resets() {
        let ws = TempDir::new("indexing-state");
        ws.write("Cargo.toml", "[package]\nname = \"svc\"\n");
        ws.write("src/lib.rs", "pub fn ok() -> bool { true }\n");

        let warmed = warm_companion_sync(ws.path());
        assert_eq!(warmed.stack, "Rust/Cargo");
        assert!(matches!(warmed.state, CompanionReadyState::L0Ready { files: 1 }));
        assert_eq!(cached_status_nonblocking(ws.path()), Some(warmed));

        set_indexing_docs(ws.path(), true);
        assert!(is_indexing_docs(ws.path()));
        let during = cached_status_nonblocking(ws.path()).unwrap();
        assert_eq!(during.state, CompanionReadyState::IndexingDocs);

        set_indexing_docs(ws.path(), false);
        assert!(!is_indexing_docs(ws.path()));
        invalidate_companion(ws.path());
        assert!(cached_status_nonblocking(ws.path()).is_none());
    }

    #[test]
    fn tool_calls_sandbox_to_companions_and_rank_queries() {
        let ws = TempDir::new("sandbox");
        let primary = ws.path().join("primary");
        let companion = ws.path().join("billing");
        let outside = ws.path().join("secret");

        fs::create_dir_all(primary.join("src")).unwrap();
        fs::create_dir_all(companion.join("src")).unwrap();
        fs::create_dir_all(outside.join("src")).unwrap();

        fs::write(primary.join("Cargo.toml"), "[package]\nname = \"primary\"\n").unwrap();
        fs::write(primary.join("src/main.rs"), "pub fn primary_only() {}\n").unwrap();
        fs::write(companion.join("Cargo.toml"), "[package]\nname = \"billing\"\n").unwrap();
        fs::write(
            companion.join("src/invoice.rs"),
            "pub struct InvoiceLedger {\n    pub total_cents: u64,\n}\npub fn settle_invoice() {}\n",
        )
        .unwrap();
        fs::write(
            outside.join("src/secret.rs"),
            "pub fn outside_secret() {}\n",
        )
        .unwrap();

        let folders = vec![primary.clone(), companion.clone()];

        // Reject primary repo and arbitrary outside paths.
        assert!(handle_tool_call(
            OVERVIEW_TOOL,
            &json!({"repo": primary.to_string_lossy()}),
            &folders,
        )
        .is_err());
        assert!(handle_tool_call(
            QUERY_TOOL,
            &json!({"repo": outside.to_string_lossy(), "query": "outside_secret"}),
            &folders,
        )
        .is_err());
        assert!(handle_tool_call(
            QUERY_TOOL,
            &json!({"repo": format!("/tmp/not-attached/{}", "billing"), "query": "invoice"}),
            &folders,
        )
        .is_err());

        // Overview returns stack + summary for the companion repo.
        let (overview, edited) = handle_tool_call(OVERVIEW_TOOL, &json!({}), &folders).unwrap();
        assert!(edited.is_none());
        assert!(overview.contains("billing"));
        assert!(overview.contains("Rust/Cargo"));

        // Query defaults to sole companion when omitted and returns ranked L0/L1 context.
        let (ranked, edited) =
            handle_tool_call(QUERY_TOOL, &json!({"query": "settle invoice ledger"}), &folders)
                .unwrap();
        assert!(edited.is_none());
        assert!(ranked.contains("src/invoice.rs"));
        assert!(ranked.contains("InvoiceLedger"));
        assert!(!ranked.contains("primary_only"));
    }

    fn test_index_report(
        root: &Path,
        verdict: crate::codebase_index::IndexVerdict,
        has_comprehensive_claude_md: bool,
    ) -> crate::codebase_index::IndexReport {
        crate::codebase_index::IndexReport {
            verdict,
            stats: crate::codebase_index::ProjectStats {
                source_files: 30,
                total_bytes: 180_000,
                max_depth: 4,
                has_comprehensive_claude_md,
            },
            docs_dir: root.join(".codebase-indexer").join("docs"),
            head_sha: Some("abcdef123456".into()),
            drift_pct: 0,
            changed_files: 0,
            reindex_threshold: 5,
            changed_sample: Vec::new(),
        }
    }

    #[test]
    fn output_path_override_respects_supplement_update_and_primary_target() {
        let ws = TempDir::new("prompt-override");
        let root = ws.path();
        let external = root.join("external-docs");

        let supplement_report = test_index_report(
            root,
            crate::codebase_index::IndexVerdict::Eligible { supplement: true },
            true,
        );
        let supplement_prompt =
            build_headless_doc_index_prompt(root, &supplement_report, &external, false);
        assert!(supplement_prompt.contains("OUTPUT PATH OVERRIDE:"));
        assert!(supplement_prompt.contains("Write the gap index docs (`patterns.md`, `decisions.md`, `changelog.md`)"));
        assert!(supplement_prompt.contains("Skip `architecture.md` and `implementation.md`"));
        assert!(!supplement_prompt.contains("Write all index docs"));

        let full_report = test_index_report(
            root,
            crate::codebase_index::IndexVerdict::Eligible { supplement: false },
            false,
        );
        let full_prompt = build_headless_doc_index_prompt(root, &full_report, &external, false);
        assert!(full_prompt.contains("OUTPUT PATH OVERRIDE:"));
        assert!(full_prompt.contains("Write all index docs (`architecture.md`, `implementation.md`, `patterns.md`, `decisions.md`, `changelog.md`)"));

        let stale_report = test_index_report(
            root,
            crate::codebase_index::IndexVerdict::Stale {
                docs_count: 3,
                changed_files: 6,
            },
            false,
        );
        let update_prompt =
            build_headless_doc_index_prompt(root, &stale_report, &external, true);
        assert!(update_prompt.contains("OUTPUT PATH OVERRIDE:"));
        assert!(update_prompt.contains("Read and update the existing index docs in"));
        assert!(!update_prompt.contains("Write all index docs"));

        let primary_target = root.join(".codebase-indexer").join("docs");
        let primary_prompt =
            build_headless_doc_index_prompt(root, &full_report, &primary_target, false);
        assert!(!primary_prompt.contains("OUTPUT PATH OVERRIDE:"));
    }

    #[test]
    fn pick_fast_model_choice_selects_lighter_tier_when_available() {
        use crate::agent::{Choice, Role, Setting};

        let settings = vec![Setting {
            id: "model".into(),
            name: "Model".into(),
            role: Role::Model,
            current: "claude-opus-4-6".into(),
            choices: vec![
                Choice {
                    id: "claude-opus-4-6".into(),
                    name: "Claude Opus 4.6".into(),
                    detail: None,
                },
                Choice {
                    id: "claude-sonnet-4-6".into(),
                    name: "Claude Sonnet 4.6".into(),
                    detail: None,
                },
                Choice {
                    id: "claude-haiku-4-5".into(),
                    name: "Claude Haiku 4.5".into(),
                    detail: None,
                },
            ],
        }];
        assert_eq!(
            pick_fast_model_choice(&settings),
            Some(("model".into(), "claude-haiku-4-5".into()))
        );

        let already_fast = vec![Setting {
            id: "model".into(),
            name: "Model".into(),
            role: Role::Model,
            current: "gemini-2.5-flash".into(),
            choices: vec![
                Choice {
                    id: "gemini-2.5-pro".into(),
                    name: "Gemini 2.5 Pro".into(),
                    detail: None,
                },
                Choice {
                    id: "gemini-2.5-flash".into(),
                    name: "Gemini 2.5 Flash".into(),
                    detail: None,
                },
            ],
        }];
        assert_eq!(pick_fast_model_choice(&already_fast), None);

        let no_fast = vec![Setting {
            id: "model".into(),
            name: "Model".into(),
            role: Role::Model,
            current: "claude-sonnet-4-6".into(),
            choices: vec![Choice {
                id: "claude-sonnet-4-6".into(),
                name: "Claude Sonnet 4.6".into(),
                detail: None,
            }],
        }];
        assert_eq!(pick_fast_model_choice(&no_fast), None);

        // "gemini" must NOT false-positive on "mini".
        let gemini_pro = vec![Setting {
            id: "model".into(),
            name: "Model".into(),
            role: Role::Model,
            current: "gemini-2.5-pro".into(),
            choices: vec![
                Choice {
                    id: "gemini-2.5-pro".into(),
                    name: "Gemini 2.5 Pro".into(),
                    detail: None,
                },
                Choice {
                    id: "gemini-2.5-flash".into(),
                    name: "Gemini 2.5 Flash".into(),
                    detail: None,
                },
                Choice {
                    id: "gemini-2.5-flash-lite".into(),
                    name: "Gemini 2.5 Flash Lite".into(),
                    detail: None,
                },
            ],
        }];
        assert_eq!(
            pick_fast_model_choice(&gemini_pro),
            Some(("model".into(), "gemini-2.5-flash-lite".into()))
        );
    }

    #[test]
    fn read_companion_file_sandboxes_paths_and_enforces_line_and_byte_limits() {
        let ws = TempDir::new("read-file");
        let primary = ws.path().join("primary");
        let companion = ws.path().join("billing");
        let outside = ws.path().join("outside");
        fs::create_dir_all(primary.join("src")).unwrap();
        fs::create_dir_all(companion.join("src")).unwrap();
        fs::create_dir_all(&outside).unwrap();

        fs::write(primary.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(outside.join("secret.txt"), "top secret\n").unwrap();

        let mut lines = String::new();
        for i in 1..=260 {
            lines.push_str(&format!("pub fn item_{i:03}() {{ /* line {i} */ }}\n"));
        }
        fs::write(companion.join("src/ledger.rs"), &lines).unwrap();

        let mut short_lines = String::new();
        for i in 1..=260 {
            short_lines.push_str(&format!("l{i:03}\n"));
        }
        fs::write(companion.join("src/short.rs"), &short_lines).unwrap();

        let folders = vec![primary, companion.clone()];

        // Default read starts at line 1 and spans up to 120 lines (lines 1..=121).
        let (excerpt, edited) = handle_tool_call(
            READ_TOOL,
            &json!({"path": "src/ledger.rs"}),
            &folders,
        )
        .unwrap();
        assert!(edited.is_none());
        assert!(excerpt.contains("of 260)"));
        assert!(excerpt.contains("   1 | pub fn item_001()"));
        assert!(excerpt.contains(" 121 | pub fn item_121()"));
        assert!(!excerpt.contains(" 122 | pub fn item_122()"));
        assert!(excerpt.len() <= MAX_READ_BYTES);

        // Requesting > 200 lines is clamped to 200 lines (lines 10..=209).
        let (clamped, _) = handle_tool_call(
            READ_TOOL,
            &json!({"repo": "billing", "path": "src/short.rs", "start_line": 10, "end_line": 500}),
            &folders,
        )
        .unwrap();
        assert!(clamped.contains("lines 10..209 of 260"));
        assert!(clamped.contains("  10 | l010"));
        assert!(clamped.contains(" 209 | l209"));
        assert!(!clamped.contains(" 210 | l210"));

        // Output stays <= 8192 bytes even on long lines.
        let long_lines = format!("{}\n", "x".repeat(500)).repeat(40);
        fs::write(companion.join("src/wide.txt"), &long_lines).unwrap();
        let (wide_out, _) = handle_tool_call(
            READ_TOOL,
            &json!({"path": "src/wide.txt", "start_line": 1, "end_line": 100}),
            &folders,
        )
        .unwrap();
        assert!(wide_out.len() <= MAX_READ_BYTES);
        assert!(wide_out.contains("truncated at 8192 bytes"));

        // Path traversal and absolute paths are rejected.
        assert!(
            handle_tool_call(
                READ_TOOL,
                &json!({"path": "../outside/secret.txt"}),
                &folders,
            )
            .is_err()
        );
        assert!(
            handle_tool_call(
                READ_TOOL,
                &json!({"path": outside.join("secret.txt").to_string_lossy()}),
                &folders,
            )
            .is_err()
        );

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                outside.join("secret.txt"),
                companion.join("src/escape_link.txt"),
            )
            .unwrap();
            assert!(
                handle_tool_call(
                    READ_TOOL,
                    &json!({"path": "src/escape_link.txt"}),
                    &folders,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn delegate_companion_edit_clamps_summary_and_avoids_mcp_priming_hint() {
        let ws = TempDir::new("delegate-clamp");
        let primary = ws.path().join("primary");
        let companion = ws.path().join("billing");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&companion).unwrap();

        let prompt = build_delegate_prompt(&companion, &primary, "Add helper", Some("cargo test"));
        assert!(prompt.contains(&primary.display().to_string()));
        assert!(prompt.contains("read-only reference"));
        assert!(!prompt.contains("companion_repo_overview"));

        // Multi-byte UTF-8 summary > 2400 bytes is safely truncated <= 2400 bytes.
        let long_summary = "é".repeat(2000); // 4000 bytes
        let clamped = clamp_delegate_summary(&long_summary, &companion);
        assert!(clamped.len() <= MAX_DELEGATE_SUMMARY_BYTES);
        assert!(clamped.ends_with("... (truncated)"));
        assert!(std::str::from_utf8(clamped.as_bytes()).is_ok());

        let empty_fallback = clamp_delegate_summary("   ", &companion);
        assert!(empty_fallback.contains("billing"));
        assert!(empty_fallback.len() <= MAX_DELEGATE_SUMMARY_BYTES);
    }

    #[test]
    fn status_cache_refreshes_when_docs_mtime_changes() {
        let ws = TempDir::new("status-docs-mtime");
        ws.write("Cargo.toml", "[package]\nname = \"svc\"\n");
        let old_src = std::time::SystemTime::now() - Duration::from_secs(120);
        ws.write("src/lib.rs", "pub fn ok() -> bool { true }\n");
        fs::OpenOptions::new()
            .write(true)
            .open(ws.path().join("src/lib.rs"))
            .unwrap()
            .set_modified(old_src)
            .unwrap();
        let old_doc = std::time::SystemTime::now() - Duration::from_secs(60);
        ws.write(".codebase-indexer/docs/architecture.md", "# Arch v1\n");
        fs::OpenOptions::new()
            .write(true)
            .open(ws.path().join(".codebase-indexer/docs/architecture.md"))
            .unwrap()
            .set_modified(old_doc)
            .unwrap();

        let first = warm_companion_sync(ws.path());
        assert_eq!(
            first.state,
            CompanionReadyState::DocsFresh {
                docs_count: 1,
                drift_pct: 0
            }
        );
        assert_eq!(cached_status_nonblocking(ws.path()), Some(first));

        // Adding/updating doc changes docs_mtime, so status cache misses instead of returning stale entry.
        ws.write(".codebase-indexer/docs/patterns.md", "# Patterns\n");
        assert!(cached_status_nonblocking(ws.path()).is_none());

        let second = warm_companion_sync(ws.path());
        assert_eq!(
            second.state,
            CompanionReadyState::DocsFresh {
                docs_count: 2,
                drift_pct: 0
            }
        );
    }
}
