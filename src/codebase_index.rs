//! Native zero-token project eligibility gate, signal-first L0/L1/L2 extractor,
//! query-ranked context packer, and unified diff summarizer.

use crate::context_pack::{cached_context_pack, clamp_summary, read_head_sha, truncate_utf8};
use ignore::WalkBuilder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

/// Concise instruction injected into sessions when `.codebase-indexer/docs/` exists.
pub const SESSION_GUIDANCE: &str = concat!(
    "Codebase index docs exist in `.codebase-indexer/docs/`. ",
    "Read relevant doc files (`architecture.md`, `implementation.md`, `patterns.md`, `decisions.md`, `changelog.md`) ",
    "first before running broad globs or greps. Never generate HTML or savings reports."
);

const SOURCE_EXTS: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "rs", "java", "kt", "swift", "c", "cc",
    "cpp", "h", "hpp", "cs", "php",
];

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "build",
    "dist",
    ".codebase-indexer",
    ".claude",
    "__pycache__",
    ".next",
    ".venv",
    "venv",
];

const DOC_FILES: &[&str] = &[
    "architecture.md",
    "implementation.md",
    "patterns.md",
    "decisions.md",
    "changelog.md",
];

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "in", "is", "it", "of",
    "on", "or", "that", "the", "to", "was", "what", "when", "where", "which", "who", "why", "with",
];

const STALE_CHANGED_THRESHOLD: usize = 5;
const MAX_CACHE_ENTRIES: usize = 128;
const MAX_L0_CACHE_ENTRIES: usize = 8_192;
const MAX_CACHED_CODE_BYTES: u64 = 256 * 1024;
const MAX_SOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PROMPT_BYTES: usize = 3200;
const MAX_INDEX_PROMPT_BYTES: usize = 4200;
const MAX_INDEX_MANIFEST_BYTES: usize = 1000;
const MAX_L0_SKELETON_BYTES: usize = 2400;
const MAX_SESSION_NOTES: usize = 5;
const MAX_NOTES_BYTES: usize = 900;

#[derive(Clone, Debug, Deserialize)]
struct TacticalNote {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    scope: String,
    text: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    commit_sha: Option<String>,
}

fn indexer_home_from_env() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("CODEBASE_INDEXER_HOME") {
        let s = custom.to_string_lossy();
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codebase-indexer"))
}

fn repo_slug(root: &Path) -> String {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let raw_name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".to_string());
    let clean: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = clean.trim_matches('-');
    let name = if name.is_empty() { "repo" } else { name };
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("{name}-{}", &digest[..8])
}

fn resolve_store_base_with_home(root: &Path, indexer_home: Option<&Path>) -> PathBuf {
    let local = root.join(".codebase-indexer");
    if local.join("docs").is_dir() || local.join("notes.jsonl").is_file() {
        return local;
    }
    if let Some(home) = indexer_home {
        let ext = home.join("repos").join(repo_slug(root));
        if ext.join("docs").is_dir() || ext.join("notes.jsonl").is_file() {
            return ext;
        }
    }
    local
}

fn resolve_store_base(root: &Path) -> PathBuf {
    let home = indexer_home_from_env();
    resolve_store_base_with_home(root, home.as_deref())
}

fn resolve_docs_dir(root: &Path) -> PathBuf {
    resolve_store_base(root).join("docs")
}

/// Return the resolved docs directory for `root` if it exists and contains at least one index doc.
pub fn resolved_docs_dir_if_present(root: &Path) -> Option<PathBuf> {
    let dir = resolve_docs_dir(root);
    (!existing_doc_paths(&dir).is_empty()).then_some(dir)
}

fn external_docs_target_dir_with_home(root: &Path, indexer_home: Option<&Path>) -> PathBuf {
    let local = root.join(".codebase-indexer").join("docs");
    if local.is_dir() {
        return local;
    }
    if let Some(home) = indexer_home {
        return home.join("repos").join(repo_slug(root)).join("docs");
    }
    local
}

/// Return `.codebase-indexer/docs` if it already exists on disk, otherwise the external
/// `~/.codebase-indexer/repos/<slug>/docs` target so clean companion repos are not dirtied.
pub fn external_docs_target_dir(root: &Path) -> PathBuf {
    let home = indexer_home_from_env();
    external_docs_target_dir_with_home(root, home.as_deref())
}

fn read_notes_file(path: &Path) -> Vec<TacticalNote> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            serde_json::from_str::<TacticalNote>(trimmed).ok()
        })
        .filter(|n| !n.text.trim().is_empty())
        .collect()
}

fn changed_files_for_note_sha(root: &Path, since_sha: Option<&str>) -> HashSet<String> {
    let mut changed = HashSet::new();
    if let Some(sha) = since_sha.filter(|s| !s.is_empty())
        && let Ok(out) = Command::new("git")
            .args(["-C", &root.to_string_lossy(), "diff", "--name-only", &format!("{sha}..HEAD")])
            .stdin(Stdio::null())
            .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let p = line.trim();
            if !p.is_empty() {
                changed.insert(p.to_string());
            }
        }
    }
    if let Ok(out) = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "status", "--porcelain"])
        .stdin(Stdio::null())
        .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if line.len() > 3 {
                let mut path = line[3..].trim();
                if let Some((_, rhs)) = path.split_once(" -> ") {
                    path = rhs.trim();
                }
                if !path.is_empty() {
                    changed.insert(path.to_string());
                }
            }
        }
    }
    changed
}

fn active_notes_section(root: &Path) -> Option<String> {
    let repo_notes = read_notes_file(&resolve_store_base(root).join("notes.jsonl"));
    let global_notes = indexer_home_from_env()
        .map(|h| read_notes_file(&h.join("global-notes.jsonl")))
        .unwrap_or_default();
    if repo_notes.is_empty() && global_notes.is_empty() {
        return None;
    }

    let mut diff_cache: HashMap<String, HashSet<String>> = HashMap::new();
    let mut lines = Vec::new();
    for note in repo_notes.into_iter().chain(global_notes.into_iter()).rev() {
        let is_global = note.scope == "global";
        if !is_global && !note.files.is_empty() {
            let sha_key = note.commit_sha.clone().unwrap_or_default();
            let changed = diff_cache
                .entry(sha_key.clone())
                .or_insert_with(|| changed_files_for_note_sha(root, note.commit_sha.as_deref()));
            if note.files.iter().any(|f| changed.contains(f)) {
                continue;
            }
        }
        let kind = if note.kind.trim().is_empty() { "note" } else { note.kind.trim() };
        let scope_tag = if is_global { "global/" } else { "" };
        lines.push(format!("- [{scope_tag}{kind}] {}", note.text.trim()));
        if lines.len() >= MAX_SESSION_NOTES {
            break;
        }
    }
    if lines.is_empty() {
        return None;
    }
    let body = format!(
        "Tactical notes (verified against current tree):\n{}",
        lines.join("\n")
    );
    Some(truncate_utf8(&body, MAX_NOTES_BYTES).to_string())
}

/// Zero-token source scan metrics for a project root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectStats {
    pub source_files: usize,
    pub total_bytes: u64,
    /// Maximum path component depth relative to root across discovered source files.
    pub max_depth: usize,
    pub has_comprehensive_claude_md: bool,
}

/// Indexing eligibility and freshness state for a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexVerdict {
    Skip,
    Eligible { supplement: bool },
    Fresh { docs_count: usize },
    Stale { docs_count: usize, changed_files: usize },
}

/// Complete eligibility and freshness evaluation result for a project root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexReport {
    pub verdict: IndexVerdict,
    pub stats: ProjectStats,
    pub docs_dir: PathBuf,
    pub head_sha: Option<String>,
    /// Percentage of the re-index drift budget consumed (`0..=100`). `100` means re-index needed.
    pub drift_pct: u8,
    /// Number of source files modified, added, or deleted since `.codebase-indexer/docs/` was updated.
    pub changed_files: usize,
    /// Adaptive changed-file budget scaled to repo size (`(source_files / 12).clamp(5, 20)`).
    pub reindex_threshold: usize,
    /// Up to 8 sorted changed relative paths, injected as a drift guard so agents verify modified files on disk.
    pub changed_sample: Vec<String>,
}

struct WalkedFile {
    abs_path: PathBuf,
    rel_path: String,
    bytes: u64,
    depth: usize,
    mtime: Option<SystemTime>,
}

type CacheKey = (PathBuf, Option<String>, Option<u64>);

#[derive(Clone)]
struct CachedFileL0 {
    mtime_secs: u64,
    mtime_nanos: u32,
    bytes: u64,
    raw_tokens: usize,
    l0: Arc<str>,
    code: Option<Arc<str>>,
}

static REPORT_CACHE: OnceLock<Mutex<HashMap<CacheKey, IndexReport>>> = OnceLock::new();
static IN_FLIGHT: OnceLock<Mutex<HashSet<CacheKey>>> = OnceLock::new();
static L0_FILE_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedFileL0>>> = OnceLock::new();

fn report_cache() -> &'static Mutex<HashMap<CacheKey, IndexReport>> {
    REPORT_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn in_flight() -> &'static Mutex<HashSet<CacheKey>> {
    IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

fn l0_file_cache() -> &'static Mutex<HashMap<PathBuf, CachedFileL0>> {
    L0_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clear cached index evaluations for `root` (called when git watcher detects working-tree changes).
pub fn invalidate_cache(root: &Path) {
    {
        let mut guard = report_cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(p, _, _), _| p != root);
    }
    crate::context_pack::invalidate_cache(root);
}

fn latest_docs_mtime(root: &Path) -> Option<SystemTime> {
    let docs_dir = resolve_docs_dir(root);
    existing_doc_paths(&docs_dir)
        .iter()
        .filter_map(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
        .max()
}

pub(crate) fn latest_docs_mtime_key(root: &Path) -> Option<(u64, u32)> {
    latest_docs_mtime(root)
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
}

fn latest_docs_mtime_secs(root: &Path) -> Option<u64> {
    latest_docs_mtime_key(root).map(|(secs, _)| secs)
}

/// Adaptive changed-file budget before an index reaches 100% drift and needs re-indexing.
pub fn reindex_threshold_for(source_files: usize) -> usize {
    (source_files / 12).clamp(STALE_CHANGED_THRESHOLD, 20)
}

/// Build anti-hallucination session guidance for `root`:
/// - `0%` drift: standard `SESSION_GUIDANCE` (fast traversal, zero extra tokens).
/// - `1%..99%` drift: `SESSION_GUIDANCE` + explicit list of changed files to verify directly on disk.
/// - `100%` drift (`Stale`) or unindexed: `None` (suspends stale docs so the agent never hallucinates).
pub fn session_guidance_for_project(root: &Path) -> Option<String> {
    let report = cached_evaluate_project_sync(root);
    match report.verdict {
        IndexVerdict::Fresh { .. } => {
            let mut out = if report.changed_files == 0 {
                SESSION_GUIDANCE.to_string()
            } else {
                let sample = report.changed_sample.join(", ");
                let more = report.changed_files.saturating_sub(report.changed_sample.len());
                let suffix = if more > 0 {
                    format!(" (+{more} more)")
                } else {
                    String::new()
                };
                format!(
                    "{SESSION_GUIDANCE}\nIndex drift is {}% ({} source file{} changed since indexing: {sample}{suffix}). Always read those changed files directly from disk instead of trusting cached index descriptions for them.",
                    report.drift_pct,
                    report.changed_files,
                    if report.changed_files == 1 { "" } else { "s" },
                )
            };
            if let Some(notes) = active_notes_section(root) {
                out.push('\n');
                out.push_str(&notes);
            }
            Some(out)
        }
        // At 100% drift (`Stale`), pause index guidance until re-indexed to prevent stale-doc hallucinations.
        IndexVerdict::Stale { .. } | IndexVerdict::Eligible { .. } | IndexVerdict::Skip => None,
    }
}

/// Evaluate project eligibility and `.codebase-indexer/docs/` freshness with zero LLM tokens.
pub fn evaluate_project(root: &Path) -> IndexReport {
    let head_sha = read_head_sha(root);
    evaluate_project_with_head(root, head_sha)
}

/// Non-blocking cache lookup for [`evaluate_project`].
///
/// Returns `Some(report)` on a cache hit for `(root, head_sha, latest_doc_mtime_secs)`.
/// On a cache miss, schedules a deduplicated background evaluation and returns `None`
/// immediately so UI callers never block on directory walks or git subprocesses.
pub(crate) fn cached_report_nonblocking(root: &Path) -> Option<IndexReport> {
    let head_sha = read_head_sha(root);
    let doc_mtime = latest_docs_mtime_secs(root);
    let key = (root.to_path_buf(), head_sha.clone(), doc_mtime);
    let hit = {
        report_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    };
    if let Some(report) = hit {
        return Some(report);
    }

    let should_spawn = {
        let mut guard = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(key.clone())
    };
    if should_spawn {
        let root_owned = root.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("codebase-index-eval".into())
            .spawn(move || {
                struct InFlightGuard(CacheKey);
                impl Drop for InFlightGuard {
                    fn drop(&mut self) {
                        in_flight()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&self.0);
                    }
                }
                let _guard = InFlightGuard(key.clone());
                let report = evaluate_project_with_head(&root_owned, head_sha);
                let mut guard = report_cache().lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() >= MAX_CACHE_ENTRIES {
                    guard.clear();
                }
                guard.insert(key, report);
            });
    }
    None
}

/// Non-blocking cached variant of [`evaluate_project`], keyed by
/// `(root, head_sha, latest_doc_mtime_secs)`.
///
/// Never blocks the UI thread: on a cache miss it kicks off a deduplicated
/// background refresh and returns any stale cached report for `root` or a
/// lightweight default report.
pub fn cached_evaluate_project(root: &Path) -> IndexReport {
    if let Some(report) = cached_report_nonblocking(root) {
        return report;
    }
    if let Some(stale) = report_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|((p, _, _), _)| p == root)
        .map(|(_, r)| r.clone())
    {
        return stale;
    }
    IndexReport {
        verdict: IndexVerdict::Skip,
        stats: ProjectStats {
            source_files: 0,
            total_bytes: 0,
            max_depth: 0,
            has_comprehensive_claude_md: false,
        },
        docs_dir: resolve_docs_dir(root),
        head_sha: read_head_sha(root),
        drift_pct: 0,
        changed_files: 0,
        reindex_threshold: STALE_CHANGED_THRESHOLD,
        changed_sample: Vec::new(),
    }
}

/// Synchronous cached variant of [`evaluate_project`] for background callers and tests.
pub(crate) fn cached_evaluate_project_sync(root: &Path) -> IndexReport {
    let head_sha = read_head_sha(root);
    let doc_mtime = latest_docs_mtime_secs(root);
    let key = (root.to_path_buf(), head_sha.clone(), doc_mtime);
    let hit = {
        report_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    };
    if let Some(report) = hit {
        return report;
    }

    let report = evaluate_project_with_head(root, head_sha);
    let mut guard = report_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_CACHE_ENTRIES {
        guard.clear();
    }
    guard.insert(key, report.clone());
    report
}

fn evaluate_project_with_head(root: &Path, head_sha: Option<String>) -> IndexReport {
    let walked = walk_source_files(root);
    let source_files = walked.len();
    let total_bytes = walked.iter().map(|f| f.bytes).sum();
    let max_depth = walked.iter().map(|f| f.depth).max().unwrap_or(0);
    let has_comprehensive_claude_md = detect_comprehensive_claude_md(root);

    let stats = ProjectStats {
        source_files,
        total_bytes,
        max_depth,
        has_comprehensive_claude_md,
    };
    let docs_dir = resolve_docs_dir(root);
    let existing = existing_doc_paths(&docs_dir);
    let docs_count = existing.len();
    let reindex_threshold = reindex_threshold_for(source_files);

    let (verdict, drift_pct, changed_files, changed_sample) = if docs_count > 0 {
        let (changed_paths, structural_changes) = collect_changed_since_docs(root, &existing, &walked);
        let changed_files = changed_paths.len();
        let weighted = changed_files + (structural_changes / 2);
        let raw_pct = if weighted >= reindex_threshold {
            100u8
        } else if changed_files == 0 {
            0u8
        } else {
            (((weighted as f64 / reindex_threshold as f64) * 100.0)
                .round()
                .clamp(1.0, 99.0)) as u8
        };
        let mut sample = changed_paths;
        sample.truncate(8);
        if raw_pct >= 100 {
            (
                IndexVerdict::Stale {
                    docs_count,
                    changed_files,
                },
                100,
                changed_files,
                sample,
            )
        } else {
            (
                IndexVerdict::Fresh { docs_count },
                raw_pct,
                changed_files,
                sample,
            )
        }
    } else if is_eligible(&stats) {
        (
            IndexVerdict::Eligible {
                supplement: stats.has_comprehensive_claude_md,
            },
            0,
            0,
            Vec::new(),
        )
    } else {
        (IndexVerdict::Skip, 0, 0, Vec::new())
    };

    IndexReport {
        verdict,
        stats,
        docs_dir,
        head_sha,
        drift_pct,
        changed_files,
        reindex_threshold,
        changed_sample,
    }
}

fn is_eligible(stats: &ProjectStats) -> bool {
    stats.source_files >= 25
        || stats.total_bytes >= 150_000
        || (stats.source_files >= 12 && stats.max_depth >= 3)
}

/// Build a lean, bounded prompt to generate initial `.codebase-indexer/docs/` files.
pub fn index_prompt(root: &Path, report: &IndexReport) -> String {
    let supplement = matches!(
        report.verdict,
        IndexVerdict::Eligible { supplement: true }
    ) || report.stats.has_comprehensive_claude_md;

    let mut out = String::new();
    if supplement {
        out.push_str(
            "Generate gap index docs in `.codebase-indexer/docs/` (`patterns.md`, `decisions.md`, `changelog.md`).\n",
        );
        out.push_str(
            "CLAUDE.md already covers architecture and implementation; skip `architecture.md` and `implementation.md` to avoid drift.\n",
        );
    } else {
        out.push_str(
            "Generate lean index docs in `.codebase-indexer/docs/`: `architecture.md`, `implementation.md`, `patterns.md`, `decisions.md`, `changelog.md`.\n",
        );
    }

    out.push_str(&format!(
        "Project root: {} ({} source files, {} bytes, max depth {})\n",
        root.display(),
        report.stats.source_files,
        report.stats.total_bytes,
        report.stats.max_depth
    ));
    if let Some(sha) = &report.head_sha {
        let short = &sha[..sha.len().min(12)];
        out.push_str(&format!("HEAD: {short}\n"));
    }
    out.push_str(&format!("Target directory: {}\n", report.docs_dir.display()));
    out.push_str(concat!(
        "Guidelines:\n",
        "- Inspect structure, manifests, and entry points first; avoid raw-reading every file.\n",
        "- Skip ignored/generated dirs (`.git`, `target`, `node_modules`, `build`, `dist`, `.codebase-indexer`).\n",
        "- Record only verified facts from source and git history; mark unknowns explicitly.\n",
        "- Keep each doc concise and do not generate HTML or savings reports."
    ));

    let remaining = MAX_INDEX_PROMPT_BYTES.saturating_sub(out.len());
    if remaining >= 120 {
        let pack = cached_context_pack(root);
        let summary = pack.summary.trim();
        if !summary.is_empty() {
            let header = "\n\nProject context:\n";
            let budget = remaining.min(MAX_INDEX_MANIFEST_BYTES);
            if let Some(body_budget) = budget.checked_sub(header.len())
                && body_budget >= 40
            {
                let clipped = clamp_summary(summary.to_string(), body_budget);
                if !clipped.is_empty() {
                    out.push_str(header);
                    out.push_str(&clipped);
                }
            }
        }
    }

    let remaining = MAX_INDEX_PROMPT_BYTES.saturating_sub(out.len());
    if remaining >= 120
        && let Some(skeleton) =
            build_l0_skeleton(root, remaining.saturating_sub(2).min(MAX_L0_SKELETON_BYTES))
    {
        out.push_str("\n\n");
        out.push_str(&skeleton);
    }

    clamp_summary(out, MAX_INDEX_PROMPT_BYTES)
}

fn is_entry_file_name(rel_path: &str) -> bool {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    matches!(
        file_name,
        "main.rs"
            | "lib.rs"
            | "mod.rs"
            | "index.ts"
            | "index.tsx"
            | "index.js"
            | "index.jsx"
            | "main.py"
            | "__init__.py"
            | "main.go"
            | "app.rs"
            | "app.ts"
            | "app.tsx"
    )
}

/// Build a bounded zero-token L0 symbol/directory skeleton for `index_prompt`.
fn build_l0_skeleton(root: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes < 80 {
        return None;
    }
    let walked = walk_source_files(root);
    if walked.is_empty() {
        return None;
    }

    let mut by_dir: BTreeMap<&str, Vec<&WalkedFile>> = BTreeMap::new();
    for wf in &walked {
        let dir = wf.rel_path.rsplit_once('/').map(|(d, _)| d).unwrap_or(".");
        by_dir.entry(dir).or_default().push(wf);
    }

    let mut dirs_sorted: Vec<(&str, Vec<&WalkedFile>)> = by_dir.into_iter().collect();
    dirs_sorted.sort_by(|(da, _), (db, _)| {
        let depth_a = if *da == "." { 0 } else { da.matches('/').count() + 1 };
        let depth_b = if *db == "." { 0 } else { db.matches('/').count() + 1 };
        depth_a.cmp(&depth_b).then_with(|| da.cmp(db))
    });

    for (_, files) in &mut dirs_sorted {
        files.sort_by(|a, b| {
            is_entry_file_name(&b.rel_path)
                .cmp(&is_entry_file_name(&a.rel_path))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
    }

    let mut out = format!("Codebase L0 skeleton ({} source files):\n", walked.len());

    let mut dirs_line = String::from("Dirs: ");
    let mut dirs_omitted = 0usize;
    for (idx, (dir, files)) in dirs_sorted.iter().enumerate() {
        let label = if *dir == "." {
            format!(". ({})", files.len())
        } else {
            format!("{dir}/ ({})", files.len())
        };
        let sep = if idx == 0 { "" } else { ", " };
        if dirs_line.len() + sep.len() + label.len() + 24 > max_bytes.min(280) {
            dirs_omitted = dirs_sorted.len() - idx;
            break;
        }
        dirs_line.push_str(sep);
        dirs_line.push_str(&label);
    }
    if dirs_omitted > 0 {
        dirs_line.push_str(&format!(", +{dirs_omitted} more"));
    }
    dirs_line.push('\n');
    if out.len() + dirs_line.len() <= max_bytes {
        out.push_str(&dirs_line);
    }

    let max_per_dir = dirs_sorted.iter().map(|(_, f)| f.len()).max().unwrap_or(0);
    let mut included = 0usize;
    let total_files = walked.len();
    'outer: for round in 0..max_per_dir {
        for (_, files) in &dirs_sorted {
            let Some(wf) = files.get(round) else {
                continue;
            };
            let decls: Vec<String> = load_or_cache_source(wf, false)
                .map(|(_, l0, _)| {
                    l0.lines()
                        .skip(1)
                        .filter(|line| !line.starts_with("USE:["))
                        .take(6)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            let line = if decls.is_empty() {
                format!("- {}\n", wf.rel_path)
            } else {
                let joined = decls.join(", ");
                let clipped = if joined.len() > 140 {
                    format!("{}...", truncate_utf8(&joined, 137))
                } else {
                    joined
                };
                format!("- {}: {clipped}\n", wf.rel_path)
            };

            let reserve = if included + 1 < total_files { 28 } else { 0 };
            if out.len() + line.len() + reserve > max_bytes {
                break 'outer;
            }
            out.push_str(&line);
            included += 1;
        }
    }

    let omitted = total_files.saturating_sub(included);
    if omitted > 0 {
        let tail = format!("- ... (+{omitted} more files)\n");
        if out.len() + tail.len() <= max_bytes {
            out.push_str(&tail);
        }
    }

    Some(clamp_summary(out, max_bytes))
}

/// Build a lean, bounded prompt to incrementally update `.codebase-indexer/docs/`.
pub fn update_prompt(root: &Path, report: &IndexReport) -> String {
    let mut out = String::new();
    out.push_str("Update existing index docs in `.codebase-indexer/docs/` for recent changes.\n");
    out.push_str(&format!("Project root: {}\n", root.display()));
    if let IndexVerdict::Stale {
        docs_count,
        changed_files,
    } = report.verdict
    {
        out.push_str(&format!(
            "Index status: {docs_count} docs present, {changed_files} source files changed since last update.\n"
        ));
    }
    if let Some(sha) = &report.head_sha {
        let short = &sha[..sha.len().min(12)];
        out.push_str(&format!("HEAD: {short}\n"));
    }
    if !report.changed_sample.is_empty() {
        let more = report.changed_files.saturating_sub(report.changed_sample.len());
        let suffix = if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        };
        out.push_str(&format!(
            "Changed files: {}{suffix}\n",
            report.changed_sample.join(", ")
        ));
    }
    out.push_str(concat!(
        "Guidelines:\n",
        "- Read existing files in `.codebase-indexer/docs/` first.\n",
        "- Edit only sections impacted by changed files and direct dependents.\n",
        "- Skip `decisions.md` unless an architectural choice changed; append a dated entry to `changelog.md` and cap `changelog.md` to the latest 10 entries.\n",
        "- Do not re-scan the full codebase or generate HTML/savings reports.\n"
    ));

    let remaining = MAX_PROMPT_BYTES.saturating_sub(out.len());
    if remaining >= 200 {
        if let Some(diff_summary) = summarize_git_diff(root, remaining.min(1400)) {
            out.push('\n');
            out.push_str(&diff_summary);
        } else if let Some(commit_summary) =
            summarize_committed_changes_since_docs(root, remaining.min(900))
        {
            out.push('\n');
            out.push_str(&commit_summary);
        }
    }

    clamp_summary(out, MAX_PROMPT_BYTES)
}

fn summarize_committed_changes_since_docs(root: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 || !root.ancestors().any(|a| a.join(".git").exists()) {
        return None;
    }
    let latest_doc_mtime = latest_docs_mtime(root)?;
    let since_arg = chrono::DateTime::<chrono::Utc>::from(latest_doc_mtime).to_rfc3339();
    let out = git_cmd(root)
        .args([
            "log",
            &format!("--since={since_arg}"),
            "--stat",
            "--oneline",
            "--no-color",
            "-n",
            "15",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let summary = format!("Committed changes since last index:\n{trimmed}");
    Some(clamp_summary(summary, max_bytes))
}

/// Extract L0 structure (imports + declarations) for a single source file.
pub fn extract_l0(rel_path: &str, code: &str) -> String {
    let mut imports = Vec::new();
    let mut decls = Vec::new();

    for raw_line in code.lines() {
        let line = raw_line.trim();
        if line.is_empty() || is_comment_line(line) {
            continue;
        }
        if is_import_line(line) {
            if imports.len() < 8 {
                imports.push(collapse_whitespace(line));
            }
            continue;
        }
        if decls.len() < 24
            && let Some(decl) = parse_decl(line)
        {
            decls.push(decl);
        }
    }

    let mut body = Vec::new();
    if !imports.is_empty() {
        body.push(format!("USE:[{}]", imports.join(", ")));
    }
    body.extend(decls);

    if body.is_empty() {
        rel_path.to_string()
    } else {
        format!("{rel_path}\n{}", body.join("\n"))
    }
}

/// Extract L1 compressed behavior (L0 + deduplicated control-flow signals) for a source file.
pub fn extract_l1(rel_path: &str, code: &str) -> String {
    extract_l1_impl(rel_path, code, false)
}

/// Extract L1 compressed behavior with 1-based line numbers (`L<line>: ...`) so agents
/// and surgical preflight can jump straight to exact line ranges.
pub fn extract_numbered_outline(rel_path: &str, code: &str) -> String {
    extract_l1_impl(rel_path, code, true)
}

fn extract_l1_impl(rel_path: &str, code: &str, include_line_numbers: bool) -> String {
    let mut lines = Vec::new();
    let mut seen = HashSet::new();

    lines.push(rel_path.to_string());

    let push_unique = |lines: &mut Vec<String>,
                       seen: &mut HashSet<String>,
                       line_no: usize,
                       item: String| {
        if lines.len() < 140 && seen.insert(item.clone()) {
            if include_line_numbers {
                lines.push(format!("L{line_no}: {item}"));
            } else {
                lines.push(item);
            }
        }
    };

    for (idx, raw_line) in code.lines().enumerate() {
        if lines.len() >= 140 {
            break;
        }
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || is_comment_line(line) {
            continue;
        }
        if is_import_line(line) {
            let clipped = truncate_utf8(&collapse_whitespace(line), 120).to_string();
            push_unique(&mut lines, &mut seen, line_no, format!("USE:{clipped}"));
            continue;
        }
        if let Some(decl) = parse_decl(line) {
            push_unique(&mut lines, &mut seen, line_no, format!("OUT {decl}"));
            continue;
        }
        if let Some(tag) = first_control_tag(line) {
            let compact = collapse_whitespace(line);
            let clipped = truncate_utf8(&compact, 100);
            push_unique(&mut lines, &mut seen, line_no, format!("{tag}:{clipped}"));
        }
    }

    lines.join("\n")
}

/// Find `symbol` (fn/struct/enum/impl/class/interface/const/def/function/export) in `code`
/// using brace-or-indent scope tracking and return `(start_line_1based, end_line_1based, numbered_slice)`.
pub fn extract_symbol_slice(
    rel_path: &str,
    code: &str,
    symbol: &str,
    max_lines: usize,
) -> Option<(usize, usize, String)> {
    let target = symbol.trim();
    if target.is_empty() || max_lines == 0 {
        return None;
    }
    let lines: Vec<&str> = code.lines().collect();
    if lines.is_empty() {
        return None;
    }

    let start_idx = lines.iter().position(|raw| {
        let trimmed = raw.trim();
        !trimmed.is_empty() && !is_comment_line(trimmed) && decl_matches_symbol(trimmed, target)
    })?;

    let use_indent_scope = is_python_path(rel_path) && !lines[start_idx].contains('{');
    let end_idx = if use_indent_scope {
        scan_indent_scope(&lines, start_idx, max_lines)
    } else {
        scan_brace_scope(&lines, start_idx, max_lines)
    };

    let numbered = (start_idx..=end_idx)
        .map(|i| format!("{}: {}", i + 1, lines[i]))
        .collect::<Vec<_>>()
        .join("\n");
    Some((start_idx + 1, end_idx + 1, numbered))
}

fn is_python_path(rel_path: &str) -> bool {
    Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("py") || ext.eq_ignore_ascii_case("pyi"))
}

fn decl_matches_symbol(trimmed: &str, symbol: &str) -> bool {
    if let Some(decl) = parse_decl(trimmed)
        && let Some((kind, name)) = decl.split_once(':')
    {
        if name == symbol {
            return true;
        }
        if kind == "IMPL"
            && let Some((trait_part, type_part)) = name.split_once(" for ")
            && (type_part.trim() == symbol || trait_part.trim() == symbol)
        {
            return true;
        }
    }

    // Also match Rust `const`/`static` and non-exported JS/TS `const`/`let`/`var`.
    let mut rest = trimmed;
    loop {
        let before = rest;
        if let Some(after) = strip_pub_prefix(rest) {
            rest = after;
            continue;
        }
        if let Some(after) = strip_word(rest, "export") {
            rest = strip_word(after, "default").unwrap_or(after);
            continue;
        }
        if let Some(after) = strip_word(rest, "declare") {
            rest = after;
            continue;
        }
        if rest == before {
            break;
        }
    }
    for kw in ["const", "static", "let", "var"] {
        if let Some(after) = strip_word(rest, kw)
            && extract_ident(after) == Some(symbol)
        {
            return true;
        }
    }
    false
}

fn scan_brace_scope(lines: &[&str], start_idx: usize, max_lines: usize) -> usize {
    let limit_idx = (start_idx + max_lines - 1).min(lines.len() - 1);
    let mut depth = 0i32;
    let mut saw_open = false;
    let mut paren_bracket_depth = 0i32;

    for (idx, line) in lines.iter().enumerate().take(limit_idx + 1).skip(start_idx) {
        let (delta, opened, closed_stmt, next_pb_depth) =
            scan_line_braces(line, depth, saw_open, paren_bracket_depth);
        depth += delta;
        paren_bracket_depth = next_pb_depth;
        if opened {
            saw_open = true;
        }
        if (saw_open && depth <= 0) || (!saw_open && closed_stmt && depth == 0) {
            return idx;
        }
    }
    limit_idx
}

fn scan_line_braces(
    line: &str,
    initial_depth: i32,
    initial_saw_open: bool,
    initial_paren_bracket_depth: i32,
) -> (i32, bool, bool, i32) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut delta = 0i32;
    let mut saw_open = initial_saw_open;
    let mut closed_stmt = false;
    let mut paren_bracket_depth = initial_paren_bracket_depth;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        match b {
            b'"' | b'`' => quote = Some(b),
            b'\'' => {
                // Only treat `'` as a char literal when a matching closing `'` appears within 2–4 bytes
                // (e.g. `'x'`, `'α'`, `'\n'`), so Rust lifetimes like `'a` are not treated as quotes.
                if let Some(ch) = line[i + 1..].chars().next() {
                    if ch == '\\' {
                        if bytes.get(i + 3) == Some(&b'\'') {
                            i += 4;
                            continue;
                        }
                        if bytes.get(i + 5) == Some(&b'\'') {
                            i += 6;
                            continue;
                        }
                    } else if ch != '\'' {
                        let close_idx = i + 1 + ch.len_utf8();
                        if bytes.get(close_idx) == Some(&b'\'') {
                            i = close_idx + 1;
                            continue;
                        }
                    }
                }
            }
            b'(' | b'[' => paren_bracket_depth += 1,
            b')' | b']' => paren_bracket_depth = (paren_bracket_depth - 1).max(0),
            b'{' => {
                delta += 1;
                saw_open = true;
            }
            b'}' => delta -= 1,
            b';' if !saw_open && initial_depth + delta == 0 && paren_bracket_depth == 0 => {
                closed_stmt = true;
            }
            _ => {}
        }
        i += 1;
    }
    (delta, saw_open, closed_stmt, paren_bracket_depth)
}

fn scan_indent_scope(lines: &[&str], start_idx: usize, max_lines: usize) -> usize {
    let limit_idx = (start_idx + max_lines - 1).min(lines.len() - 1);
    let base_indent = lines[start_idx].chars().take_while(|c| c.is_whitespace()).count();
    let mut last_content = start_idx;

    for (idx, line) in lines.iter().enumerate().take(limit_idx + 1).skip(start_idx + 1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = line.chars().take_while(|c| c.is_whitespace()).count();
        if indent <= base_indent {
            return last_content;
        }
        last_content = idx;
    }
    last_content
}

fn load_or_cache_source(wf: &WalkedFile, require_valid_utf8: bool) -> Option<(Arc<str>, Arc<str>, usize)> {
    if wf.bytes > MAX_SOURCE_FILE_BYTES {
        return None;
    }
    let meta = fs::metadata(&wf.abs_path).ok()?;
    let bytes_len = meta.len();
    if bytes_len > MAX_SOURCE_FILE_BYTES {
        return None;
    }
    let mtime_key = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()));

    if let Some((mtime_secs, mtime_nanos)) = mtime_key {
        let hit = {
            let guard = l0_file_cache().lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&wf.abs_path).and_then(|entry| {
                (entry.mtime_secs == mtime_secs
                    && entry.mtime_nanos == mtime_nanos
                    && entry.bytes == bytes_len
                    && entry.l0.lines().next() == Some(wf.rel_path.as_str()))
                .then(|| entry.clone())
            })
        };
        if let Some(entry) = hit {
            if let Some(code) = entry.code {
                return Some((code, entry.l0, entry.raw_tokens));
            }
            let bytes = fs::read(&wf.abs_path).ok()?;
            if bytes.contains(&0) {
                return None;
            }
            if require_valid_utf8 && std::str::from_utf8(&bytes).is_err() {
                return None;
            }
            let code_cow = String::from_utf8_lossy(&bytes);
            let code: Arc<str> = Arc::from(code_cow.as_ref());
            return Some((code, entry.l0, entry.raw_tokens));
        }
    }

    let bytes = fs::read(&wf.abs_path).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    if require_valid_utf8 && std::str::from_utf8(&bytes).is_err() {
        return None;
    }
    let code_cow = String::from_utf8_lossy(&bytes);
    let raw_tokens = estimate_tokens(&code_cow);
    let l0: Arc<str> = Arc::from(extract_l0(&wf.rel_path, &code_cow));
    let code: Arc<str> = Arc::from(code_cow.as_ref());

    if let Some((mtime_secs, mtime_nanos)) = mtime_key {
        let cached_code = (bytes_len <= MAX_CACHED_CODE_BYTES).then(|| Arc::clone(&code));
        let mut guard = l0_file_cache().lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_L0_CACHE_ENTRIES && !guard.contains_key(&wf.abs_path) {
            guard.clear();
        }
        guard.insert(
            wf.abs_path.clone(),
            CachedFileL0 {
                mtime_secs,
                mtime_nanos,
                bytes: bytes_len,
                raw_tokens,
                l0: Arc::clone(&l0),
                code: cached_code,
            },
        );
    }

    Some((code, l0, raw_tokens))
}

/// Walk `root` and warm the in-memory per-file L0 cache for every valid UTF-8/non-binary
/// source file up to `MAX_SOURCE_FILE_BYTES`, returning the count of indexed source files.
pub fn warm_l0_index(root: &Path) -> usize {
    let walked = walk_source_files(root);
    let mut indexed = 0usize;
    for wf in walked {
        if load_or_cache_source(&wf, true).is_some() {
            indexed += 1;
        }
    }
    indexed
}

/// Lexically rank gitignored source files against `query` and pack top entries within `token_budget`.
pub fn pack_context(root: &Path, query: &str, token_budget: usize, max_files: usize) -> String {
    if token_budget == 0 || max_files == 0 || query.trim().is_empty() {
        return String::new();
    }

    let terms = tokenize_query(query);
    let q_lower = query.trim().to_ascii_lowercase();
    if terms.is_empty() && q_lower.len() < 2 {
        return String::new();
    }

    struct ScoredCandidate {
        rel_path: String,
        code: Arc<str>,
        l0: Arc<str>,
        score: f64,
        raw_tokens: usize,
    }

    let walked = walk_source_files(root);
    let mut scored = Vec::new();

    for wf in walked {
        let Some((code, l0, raw_tokens)) = load_or_cache_source(&wf, false) else {
            continue;
        };
        let Some(score) = lexical_score(&q_lower, &terms, &wf.rel_path, &l0, &code, raw_tokens)
        else {
            continue;
        };
        scored.push(ScoredCandidate {
            rel_path: wf.rel_path,
            code,
            l0,
            score,
            raw_tokens,
        });
    }

    if scored.is_empty() {
        return String::new();
    }

    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.raw_tokens.cmp(&b.raw_tokens))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    scored.truncate(max_files);

    struct PackedEntry {
        rel_path: String,
        code: Arc<str>,
        layer: &'static str,
        text: String,
    }

    let mut entries: Vec<PackedEntry> = Vec::new();
    for cand in scored {
        let mut attempt: Vec<PackedEntry> = entries
            .iter()
            .map(|e| PackedEntry {
                rel_path: e.rel_path.clone(),
                code: Arc::clone(&e.code),
                layer: e.layer,
                text: e.text.clone(),
            })
            .collect();
        attempt.push(PackedEntry {
            rel_path: cand.rel_path.clone(),
            code: Arc::clone(&cand.code),
            layer: "L0",
            text: cand.l0.to_string(),
        });

        let rendered = render_packed_entries(
            &attempt
                .iter()
                .map(|e| (e.layer, e.rel_path.as_str(), e.text.as_str()))
                .collect::<Vec<_>>(),
        );
        if estimate_tokens(&rendered) <= token_budget {
            entries.push(PackedEntry {
                rel_path: cand.rel_path,
                code: cand.code,
                layer: "L0",
                text: cand.l0.to_string(),
            });
        } else if entries.is_empty() {
            // Even the top-ranked file's L0 exceeded token_budget: clip lines until it fits.
            let lines: Vec<&str> = cand.l0.lines().collect();
            for take in (1..=lines.len()).rev() {
                let clipped = lines[..take].join("\n");
                let candidate_out = render_packed_entries(&[("L0", &cand.rel_path, &clipped)]);
                if estimate_tokens(&candidate_out) <= token_budget {
                    entries.push(PackedEntry {
                        rel_path: cand.rel_path,
                        code: cand.code,
                        layer: "L0",
                        text: clipped,
                    });
                    break;
                }
            }
            break;
        }
    }

    if entries.is_empty() {
        return String::new();
    }

    // Upgrade highest-ranked entries from L0 to L1 whenever remaining budget allows.
    for idx in 0..entries.len() {
        let l1 = extract_l1(&entries[idx].rel_path, &entries[idx].code);
        let candidate_views: Vec<(&'static str, &str, &str)> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                if i == idx {
                    ("L1", e.rel_path.as_str(), l1.as_str())
                } else {
                    (e.layer, e.rel_path.as_str(), e.text.as_str())
                }
            })
            .collect();
        let candidate_out = render_packed_entries(&candidate_views);
        if estimate_tokens(&candidate_out) <= token_budget {
            entries[idx].layer = "L1";
            entries[idx].text = l1;
        }
    }

    let final_views: Vec<(&'static str, &str, &str)> = entries
        .iter()
        .map(|e| (e.layer, e.rel_path.as_str(), e.text.as_str()))
        .collect();
    render_packed_entries(&final_views)
}

fn render_packed_entries(entries: &[(&'static str, &str, &str)]) -> String {
    let mut out = format!("Ranked context ({} files):\n", entries.len());
    for (idx, (layer, path, body)) in entries.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&format!("--- [{layer}] {path} ---\n{body}\n"));
    }
    out
}

/// Summarize a unified diff into bounded L2 hunk/control-flow context.
pub fn summarize_unified_diff(diff_text: &str, max_bytes: usize) -> String {
    if max_bytes == 0 || diff_text.trim().is_empty() {
        return String::new();
    }

    struct HunkSummary {
        start_line: usize,
        end_line: usize,
        changed: Vec<String>,
        control_signals: Vec<&'static str>,
        function_scope: Option<String>,
    }

    struct FileSummary {
        file: String,
        hunks: Vec<HunkSummary>,
    }

    let mut files: Vec<FileSummary> = Vec::new();
    let mut file_indices: HashMap<String, usize> = HashMap::new();
    let mut pending_old_file: Option<String> = None;
    let mut current_file_idx: Option<usize> = None;

    for raw in diff_text.lines() {
        if let Some(old) = raw.strip_prefix("--- a/") {
            pending_old_file = Some(old.to_string());
            continue;
        }
        if raw.starts_with("--- /dev/null") {
            pending_old_file = None;
            continue;
        }
        if let Some(new_path) = raw.strip_prefix("+++ b/") {
            let idx = *file_indices.entry(new_path.to_string()).or_insert_with(|| {
                files.push(FileSummary {
                    file: new_path.to_string(),
                    hunks: Vec::new(),
                });
                files.len() - 1
            });
            current_file_idx = Some(idx);
            pending_old_file = None;
            continue;
        }
        if raw.starts_with("+++ /dev/null") {
            if let Some(old_path) = pending_old_file.take() {
                let idx = *file_indices.entry(old_path.clone()).or_insert_with(|| {
                    files.push(FileSummary {
                        file: old_path,
                        hunks: Vec::new(),
                    });
                    files.len() - 1
                });
                current_file_idx = Some(idx);
            } else {
                current_file_idx = None;
            }
            continue;
        }

        if let Some((start_line, end_line, header_ctx)) = parse_hunk_header(raw) {
            if let Some(fidx) = current_file_idx {
                let function_scope = header_ctx.and_then(extract_scope_hint);
                files[fidx].hunks.push(HunkSummary {
                    start_line,
                    end_line,
                    changed: Vec::new(),
                    control_signals: Vec::new(),
                    function_scope,
                });
            }
            continue;
        }

        let Some(fidx) = current_file_idx else {
            continue;
        };
        let Some(hunk) = files[fidx].hunks.last_mut() else {
            continue;
        };

        if (raw.starts_with('+') || raw.starts_with('-'))
            && !raw.starts_with("+++")
            && !raw.starts_with("---")
        {
            let sign = &raw[..1];
            let trimmed = raw[1..].trim();
            if trimmed.is_empty() {
                continue;
            }
            if hunk.changed.len() < 12 {
                let compact = collapse_whitespace(trimmed);
                let clipped = truncate_utf8(&compact, 160);
                hunk.changed.push(format!("{sign}{clipped}"));
            }
            for tag in all_control_tags(trimmed) {
                if !hunk.control_signals.contains(&tag) {
                    hunk.control_signals.push(tag);
                }
            }
            if hunk.function_scope.is_none() {
                hunk.function_scope = extract_scope_hint(trimmed);
            }
        } else if let Some(ctx) = raw.strip_prefix(' ')
            && hunk.function_scope.is_none()
        {
            hunk.function_scope = extract_scope_hint(ctx.trim());
        }
    }

    files.retain(|f| !f.hunks.is_empty());
    if files.is_empty() {
        return String::new();
    }

    let mut out = format!(
        "Diff summary ({} {}):\n",
        files.len(),
        if files.len() == 1 { "file" } else { "files" }
    );

    for f in &files {
        out.push_str(&format!("file: {}\n", f.file));
        for h in &f.hunks {
            out.push_str("  @@ +");
            out.push_str(&h.start_line.to_string());
            if h.end_line > h.start_line {
                out.push_str(&format!("..{}", h.end_line));
            }
            if let Some(scope) = &h.function_scope {
                out.push_str(&format!(" ({scope})"));
            }
            if !h.control_signals.is_empty() {
                out.push_str(&format!(" [{}]", h.control_signals.join(", ")));
            }
            out.push('\n');
            for line in &h.changed {
                out.push_str(&format!("    {line}\n"));
            }
        }
    }

    clamp_summary(out, max_bytes)
}

/// Run `git diff` in `root` and return a bounded L2 diff summary when changes exist.
pub fn summarize_git_diff(root: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }

    let diff_text = run_git_diff(root)?;
    let summary = summarize_unified_diff(&diff_text, max_bytes);
    if summary.is_empty() {
        None
    } else {
        Some(summary)
    }
}

fn format_docs_dir_label(root: &Path, docs_dir: &Path) -> String {
    if docs_dir == root.join(".codebase-indexer").join("docs") {
        return ".codebase-indexer/docs/".to_string();
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Ok(rel) = docs_dir.strip_prefix(&home)
    {
        let rel_str = rel.to_string_lossy();
        let trimmed = rel_str.trim_matches('/');
        return if trimmed.is_empty() {
            "~/".to_string()
        } else {
            format!("~/{trimmed}/")
        };
    }
    let raw = docs_dir.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    format!("{trimmed}/")
}

/// Load a compact pointer and key architecture/patterns lines from resolved index docs.
pub fn load_docs_excerpt(root: &Path, max_bytes: usize) -> Option<String> {
    let home = indexer_home_from_env();
    load_docs_excerpt_with_home(root, max_bytes, home.as_deref())
}

fn load_docs_excerpt_with_home(
    root: &Path,
    max_bytes: usize,
    indexer_home: Option<&Path>,
) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }
    let docs_dir = resolve_store_base_with_home(root, indexer_home).join("docs");
    if !docs_dir.is_dir() {
        return None;
    }

    let present: Vec<&str> = DOC_FILES
        .iter()
        .copied()
        .filter(|name| docs_dir.join(name).is_file())
        .collect();
    if present.is_empty() {
        return None;
    }

    let label = format_docs_dir_label(root, &docs_dir);
    let mut out = format!("Index docs ({label}): {}\n", present.join(", "));
    let pointer_tip = format!("Note: read `{label}` before broad repo scans.\n");
    if out.len() + pointer_tip.len() <= max_bytes {
        out.push_str(&pointer_tip);
    }

    let priority = [
        ("architecture.md", 6usize),
        ("patterns.md", 4usize),
        ("implementation.md", 4usize),
        ("decisions.md", 3usize),
        ("changelog.md", 3usize),
    ];

    let mut snippets = Vec::new();
    for (filename, limit) in priority {
        let path = docs_dir.join(filename);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut taken = 0usize;
        for line in extract_doc_highlights(&text) {
            if taken >= limit {
                break;
            }
            let clipped = truncate_utf8(&line, 110);
            snippets.push(format!("- [{filename}] {clipped}"));
            taken += 1;
            if snippets.len() >= 10 {
                break;
            }
        }
        if snippets.len() >= 10 {
            break;
        }
    }

    for snippet in snippets {
        let line_len = snippet.len() + 1;
        if out.len() + line_len > max_bytes {
            break;
        }
        out.push_str(&snippet);
        out.push('\n');
    }

    let clamped = clamp_summary(out, max_bytes);
    if clamped.is_empty() {
        None
    } else {
        Some(clamped)
    }
}

/// Deterministic code-aware BPE-calibrated token estimator.
/// Groups consecutive punctuation runs and blends structural token count with byte-length (~4 bytes/token).
pub fn estimate_tokens(text: &str) -> usize {
    if text.trim().is_empty() {
        return 0;
    }

    let mut structural = 0usize;
    let mut in_word = false;
    let mut punct_run = 0usize;

    let flush_punct = |run: &mut usize, count: &mut usize| {
        if *run > 0 {
            *count += (*run).div_ceil(3);
            *run = 0;
        }
    };

    for ch in text.chars() {
        if ch.is_whitespace() {
            if in_word {
                structural += 1;
                in_word = false;
            }
            flush_punct(&mut punct_run, &mut structural);
        } else if is_split_punct(ch) {
            if in_word {
                structural += 1;
                in_word = false;
            }
            punct_run += 1;
        } else {
            flush_punct(&mut punct_run, &mut structural);
            in_word = true;
        }
    }
    if in_word {
        structural += 1;
    }
    flush_punct(&mut punct_run, &mut structural);

    let byte_est = text.len().div_ceil(4);
    structural.saturating_add(byte_est).div_ceil(2).max(1)
}

fn is_split_punct(ch: char) -> bool {
    matches!(
        ch,
        '{' | '}'
            | '('
            | ')'
            | '['
            | ']'
            | ';'
            | ','
            | '.'
            | ':'
            | '='
            | '<'
            | '>'
            | '!'
            | '&'
            | '|'
            | '?'
            | '+'
            | '-'
            | '*'
            | '/'
            | '^'
            | '~'
            | '@'
            | '#'
            | '$'
            | '%'
            | '\\'
    )
}

fn walk_source_files(root: &Path) -> Vec<WalkedFile> {
    if !root.is_dir() {
        return Vec::new();
    }
    let has_git_ancestor = root.ancestors().any(|a| a.join(".git").exists());
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(has_git_ancestor)
        .parents(has_git_ancestor)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let is_dir = entry
                .file_type()
                .map(|ft| ft.is_dir())
                .unwrap_or_else(|| entry.path().is_dir());
            if is_dir {
                let name = entry.file_name().to_string_lossy();
                return !IGNORED_DIRS.contains(&name.as_ref());
            }
            true
        });

    let mut files = Vec::new();
    for entry in builder.build().flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let abs_path = entry.into_path();
        if !is_source_path(&abs_path) {
            continue;
        }
        let rel = abs_path
            .strip_prefix(root)
            .unwrap_or(&abs_path)
            .to_string_lossy()
            .replace('\\', "/");
        let meta = fs::metadata(&abs_path).ok();
        let bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let mtime = meta.as_ref().and_then(|m| m.modified().ok());
        let depth = rel.split('/').filter(|p| !p.is_empty()).count();
        files.push(WalkedFile {
            abs_path,
            rel_path: rel,
            bytes,
            depth,
            mtime,
        });
    }
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    files
}

fn is_source_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            SOURCE_EXTS.contains(&lower.as_str())
        })
}

fn is_valid_source_rel_path(rel: &str) -> bool {
    let p = Path::new(rel);
    if !is_source_path(p) {
        return false;
    }
    !p.components().any(|comp| {
        let s = comp.as_os_str().to_string_lossy();
        IGNORED_DIRS.contains(&s.as_ref())
    })
}

fn detect_comprehensive_claude_md(root: &Path) -> bool {
    let Ok(text) = fs::read_to_string(root.join("CLAUDE.md")) else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    let bytes = text.len();
    if bytes < 600 {
        return false;
    }

    let mut headings = 0usize;
    let mut in_fence = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence && line.starts_with('#') && line.trim_start_matches('#').starts_with(' ') {
            // Skip boilerplate Codebase Index auto-update heading.
            if !line.to_ascii_lowercase().contains("codebase index") {
                headings += 1;
            }
        }
    }

    let topic_groups = [
        &[
            "architecture",
            "overview",
            "data flow",
            "entry point",
            "subsystem",
        ][..],
        &[
            "directory",
            "folder",
            "structure",
            "layout",
            "module",
        ][..],
        &[
            "abstraction",
            "implementation",
            "component",
            "state",
            "routing",
            "pipeline",
        ][..],
        &[
            "convention",
            "pattern",
            "testing",
            "verification",
            "command",
            "style",
        ][..],
    ];
    let matched_groups = topic_groups
        .iter()
        .filter(|keywords| keywords.iter().any(|kw| lower.contains(kw)))
        .count();

    (bytes >= 600 && headings >= 3 && matched_groups >= 3)
        || (bytes >= 900 && headings >= 2 && matched_groups >= 2)
}

fn existing_doc_paths(docs_dir: &Path) -> Vec<PathBuf> {
    if !docs_dir.is_dir() {
        return Vec::new();
    }
    DOC_FILES
        .iter()
        .map(|name| docs_dir.join(name))
        .filter(|path| path.is_file())
        .collect()
}

fn collect_changed_since_docs(
    root: &Path,
    existing_docs: &[PathBuf],
    walked: &[WalkedFile],
) -> (Vec<String>, usize) {
    let Some(latest_doc_mtime) = existing_docs
        .iter()
        .filter_map(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
        .max()
    else {
        return (Vec::new(), 0);
    };

    let mut changed = HashSet::new();
    let mut structural = HashSet::new();
    let in_git = root.ancestors().any(|a| a.join(".git").exists());

    if in_git {
        collect_git_status_changed(root, latest_doc_mtime, &mut changed, &mut structural);
        collect_git_log_changed(root, latest_doc_mtime, &mut changed);
    } else {
        for wf in walked {
            if wf.mtime.is_some_and(|m| m > latest_doc_mtime) {
                changed.insert(wf.rel_path.clone());
            }
        }
    }

    let mut list: Vec<String> = changed.into_iter().collect();
    list.sort();
    (list, structural.len())
}

fn git_cmd(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .arg("-c")
        .arg("core.quotepath=false")
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

fn collect_git_status_changed(
    root: &Path,
    latest_doc_mtime: SystemTime,
    out: &mut HashSet<String>,
    structural: &mut HashSet<String>,
) {
    let Ok(output) = git_cmd(root)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }

    let mut records = output.stdout.split(|b| *b == 0).filter(|r| !r.is_empty());
    while let Some(rec) = records.next() {
        if rec.len() < 4 {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let path_bytes = &rec[3..];
        let rel = String::from_utf8_lossy(path_bytes).replace('\\', "/");
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = records.next();
        }
        if !is_valid_source_rel_path(&rel) {
            continue;
        }
        let full = root.join(&rel);
        let changed = match fs::metadata(&full).and_then(|m| m.modified()) {
            Ok(mtime) => mtime > latest_doc_mtime,
            Err(_) => !full.exists(),
        };
        if changed {
            if matches!(x, b'A' | b'D' | b'R' | b'?') || matches!(y, b'A' | b'D' | b'R' | b'?') {
                structural.insert(rel.clone());
            }
            out.insert(rel);
        }
    }
}

fn collect_git_log_changed(
    root: &Path,
    latest_doc_mtime: SystemTime,
    out: &mut HashSet<String>,
) {
    let Ok(doc_dur) = latest_doc_mtime.duration_since(UNIX_EPOCH) else {
        return;
    };
    let doc_secs = doc_dur.as_secs();
    let since_arg = chrono::DateTime::<chrono::Utc>::from(latest_doc_mtime).to_rfc3339();

    let Ok(output) = git_cmd(root)
        .args([
            "log",
            &format!("--since={since_arg}"),
            "-n",
            "200",
            "--format=__COMMIT__%ct",
            "--name-only",
        ])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut commit_after_docs = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(ts_str) = line.strip_prefix("__COMMIT__") {
            let commit_secs = ts_str.trim().parse::<u64>().unwrap_or(0);
            commit_after_docs = commit_secs > doc_secs;
            continue;
        }
        if commit_after_docs {
            let rel = line.replace('\\', "/");
            if is_valid_source_rel_path(&rel) {
                out.insert(rel);
            }
        }
    }
}

fn run_git_diff(root: &Path) -> Option<String> {
    let out = git_cmd(root)
        .args(["diff", "HEAD", "--no-ext-diff", "--no-color"])
        .output()
        .ok()?;
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if !text.trim().is_empty() {
            return Some(text);
        }
        return None;
    }

    // Fallback when HEAD is unborn: inspect working tree + cached diffs.
    let mut combined = String::new();
    for args in [
        &["diff", "--cached", "--no-ext-diff", "--no-color"][..],
        &["diff", "--no-ext-diff", "--no-color"][..],
    ] {
        if let Ok(part) = git_cmd(root).args(args).output()
            && part.status.success()
        {
            combined.push_str(&String::from_utf8_lossy(&part.stdout));
        }
    }
    if combined.trim().is_empty() {
        None
    } else {
        Some(combined)
    }
}

fn tokenize_query(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut seen = HashSet::new();
    let mut current = String::new();

    for ch in query.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            current.push(ch.to_ascii_lowercase());
        } else if !current.is_empty() {
            push_query_term(&mut current, &mut seen, &mut terms);
        }
    }
    if !current.is_empty() {
        push_query_term(&mut current, &mut seen, &mut terms);
    }
    terms
}

fn push_query_term(current: &mut String, seen: &mut HashSet<String>, terms: &mut Vec<String>) {
    let valid_start = current
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if valid_start
        && current.len() >= 2
        && !STOPWORDS.contains(&current.as_str())
        && seen.insert(current.clone())
    {
        terms.push(std::mem::take(current));
    } else {
        current.clear();
    }
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn lexical_score(
    q_lower: &str,
    terms: &[String],
    rel_path: &str,
    l0: &str,
    code: &str,
    raw_tokens: usize,
) -> Option<f64> {
    let mut score = 0.0_f64;
    let mut strong_hit = false;
    let mut code_term_hits = 0usize;

    for term in terms {
        if contains_ascii_ci(rel_path, term) {
            score += 4.0;
            strong_hit = true;
        }
        if contains_ascii_ci(l0, term) {
            score += 2.5;
            strong_hit = true;
        }
        if contains_ascii_ci(code, term) {
            score += 1.0;
            code_term_hits += 1;
        }
    }

    if !q_lower.is_empty() {
        if contains_ascii_ci(code, q_lower) {
            score += 6.0;
            if terms.is_empty() {
                strong_hit = true;
            }
        }
        if contains_ascii_ci(rel_path, q_lower) {
            score += 8.0;
            strong_hit = true;
        }
    }

    score -= (raw_tokens as f64 / 20_000.0).min(1.5);
    if (!strong_hit && code_term_hits < 2) || score <= 0.0 {
        return None;
    }
    Some(score)
}

fn is_comment_line(trimmed: &str) -> bool {
    trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || (trimmed.starts_with('#')
            && !trimmed.starts_with("#include ")
            && !trimmed.starts_with("#import "))
}

fn is_import_line(trimmed: &str) -> bool {
    let rest = if let Some(after) = strip_pub_prefix(trimmed) {
        after
    } else {
        trimmed
    };
    rest.starts_with("import ")
        || rest.starts_with("import\"")
        || rest.starts_with("import(")
        || (rest.starts_with("from ") && rest.contains(" import "))
        || rest.starts_with("use ")
        || rest.starts_with("#include ")
        || rest.starts_with("#import ")
        || rest.starts_with("using ")
}

fn strip_pub_prefix(s: &str) -> Option<&str> {
    if let Some(rest) = s.strip_prefix("pub(")
        && let Some(close) = rest.find(')')
    {
        return Some(rest[close + 1..].trim_start());
    }
    strip_word(s, "pub")
}

fn strip_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let after = s.strip_prefix(word)?;
    let next = after.chars().next()?;
    if next.is_ascii_whitespace() {
        Some(after.trim_start())
    } else {
        None
    }
}

fn parse_decl(trimmed: &str) -> Option<String> {
    if trimmed.starts_with('#') || trimmed.starts_with('@') {
        return None;
    }

    let mut rest = trimmed;
    let mut saw_export = false;

    loop {
        let before = rest;
        if let Some(after_pub) = strip_pub_prefix(rest) {
            rest = after_pub;
            continue;
        }
        if let Some(after) = strip_word(rest, "export") {
            saw_export = true;
            rest = strip_word(after, "default").unwrap_or(after);
            continue;
        }
        if let Some(after) = strip_word(rest, "extern") {
            rest = after
                .strip_prefix("\"C\"")
                .map(str::trim_start)
                .unwrap_or(after);
            continue;
        }

        for kw in [
            "declare",
            "public",
            "private",
            "protected",
            "internal",
            "open",
            "fileprivate",
            "async",
            "unsafe",
            "static",
            "final",
            "abstract",
            "override",
            "suspend",
            "mutating",
            "nonmutating",
        ] {
            if let Some(after) = strip_word(rest, kw) {
                rest = after;
                break;
            }
        }
        if rest != before {
            continue;
        }

        // Strip Rust `const fn` / `const unsafe fn` while preserving TS `export const`.
        if !saw_export
            && let Some(after) = strip_word(rest, "const")
            && (strip_word(after, "fn").is_some() || strip_word(after, "unsafe").is_some())
        {
            rest = after;
            continue;
        }

        break;
    }

    if let Some(after) = strip_word(rest, "fn")
        .or_else(|| strip_word(rest, "def"))
        .or_else(|| strip_word(rest, "fun"))
    {
        return extract_ident(after).map(|name| format!("FN:{name}"));
    }

    if let Some(after) = strip_word(rest, "function") {
        let after = after.strip_prefix('*').map(str::trim_start).unwrap_or(after);
        return extract_ident(after).map(|name| format!("FN:{name}"));
    }

    if let Some(after) = strip_word(rest, "func") {
        let target = if after.starts_with('(') {
            skip_balanced_parens(after).map(str::trim_start)?
        } else {
            after
        };
        return extract_ident(target).map(|name| format!("FN:{name}"));
    }

    for (kw, tag) in [
        ("class", "CLASS"),
        ("actor", "CLASS"),
        ("struct", "STRUCT"),
        ("enum", "ENUM"),
        ("trait", "TRAIT"),
        ("interface", "INTERFACE"),
        ("protocol", "PROTOCOL"),
        ("type", "TYPE"),
    ] {
        if let Some(after) = strip_word(rest, kw) {
            return extract_ident(after).map(|name| format!("{tag}:{name}"));
        }
    }

    if rest.starts_with("impl")
        && rest[4..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_whitespace() || c == '<')
    {
        return parse_impl_decl(&rest[4..]);
    }

    if saw_export
        && let Some(after) = strip_word(rest, "const").or_else(|| strip_word(rest, "let"))
    {
        return extract_ident(after).map(|name| format!("CONST:{name}"));
    }

    None
}

fn parse_impl_decl(after_impl: &str) -> Option<String> {
    let mut s = after_impl.trim_start();
    if s.starts_with('<') {
        s = skip_balanced_angles(s)?.trim_start();
    }
    let header = s.split('{').next().unwrap_or(s);
    let header = header.split(" where ").next().unwrap_or(header).trim();
    if header.is_empty() {
        return None;
    }

    if let Some((trait_part, type_part)) = header.split_once(" for ") {
        let trait_name = clean_type_name(trait_part)?;
        let type_name = clean_type_name(type_part)?;
        Some(format!("IMPL:{trait_name} for {type_name}"))
    } else {
        clean_type_name(header).map(|type_name| format!("IMPL:{type_name}"))
    }
}

fn clean_type_name(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut depth = 0usize;
    for ch in raw.trim().chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let cleaned = out.trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

fn extract_ident(s: &str) -> Option<&str> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return None;
    }
    let mut end = first.len_utf8();
    for (idx, ch) in chars {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    Some(&s[..end])
}

fn skip_balanced_parens(s: &str) -> Option<&str> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&s[idx + 1..]);
                }
            }
            _ => {}
        }
    }
    None
}

fn skip_balanced_angles(s: &str) -> Option<&str> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&s[idx + 1..]);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_scope_hint(line: &str) -> Option<String> {
    if let Some(decl) = parse_decl(line) {
        return Some(
            decl.split_once(':')
                .map(|(_, name)| name.to_string())
                .unwrap_or(decl),
        );
    }
    for kw in [
        "function",
        "def",
        "class",
        "interface",
        "type",
        "enum",
        "fn",
        "func",
        "struct",
        "trait",
        "protocol",
    ] {
        if let Some(pos) = find_word(line, kw) {
            let after = line[pos + kw.len()..].trim_start();
            let after = if kw == "func" && after.starts_with('(') {
                skip_balanced_parens(after).map(str::trim_start).unwrap_or(after)
            } else {
                after
            };
            if let Some(ident) = extract_ident(after) {
                return Some(ident.to_string());
            }
        }
    }
    None
}

fn first_control_tag(line: &str) -> Option<&'static str> {
    all_control_tags(line).into_iter().next()
}

fn all_control_tags(line: &str) -> Vec<&'static str> {
    let mut tags = Vec::new();
    if contains_word(line, "if") {
        tags.push("IF");
    }
    if contains_word(line, "switch") || contains_word(line, "match") {
        tags.push("SWITCH");
    }
    if contains_word(line, "for") || contains_word(line, "while") || contains_word(line, "loop") {
        tags.push("LOOP");
    }
    if contains_word(line, "return") {
        tags.push("RET");
    }
    if contains_word(line, "throw")
        || contains_word(line, "raise")
        || contains_panic_macro(line)
    {
        tags.push("THROW");
    }
    if contains_word(line, "try") || contains_word(line, "catch") || contains_word(line, "except") {
        tags.push("TRY");
    }
    tags
}

fn contains_word(haystack: &str, word: &str) -> bool {
    find_word(haystack, word).is_some()
}

fn find_word(haystack: &str, word: &str) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(rel) = haystack[offset..].find(word) {
        let idx = offset + rel;
        let end = idx + word.len();
        let before_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if before_ok && after_ok {
            return Some(idx);
        }
        offset = idx + word.len();
    }
    None
}

fn contains_panic_macro(haystack: &str) -> bool {
    let needle = "panic!";
    let mut offset = 0usize;
    while let Some(rel) = haystack[offset..].find(needle) {
        let idx = offset + rel;
        let before_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if before_ok {
            return true;
        }
        offset = idx + needle.len();
    }
    false
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize, Option<&str>)> {
    let rest = line.strip_prefix("@@ ")?;
    let second_at = rest.find(" @@")?;
    let range_part = &rest[..second_at];
    let trailing = rest[second_at + 3..].trim();
    let plus_part = range_part.split_whitespace().find_map(|p| p.strip_prefix('+'))?;
    let (start_str, len_str) = plus_part
        .split_once(',')
        .map(|(s, l)| (s, Some(l)))
        .unwrap_or((plus_part, None));
    let start: usize = start_str.parse().ok()?;
    let len: usize = len_str.and_then(|l| l.parse().ok()).unwrap_or(1);
    let end = start + len.saturating_sub(1);
    let ctx = (!trailing.is_empty()).then_some(trailing);
    Some((start, end, ctx))
}

fn extract_doc_highlights(text: &str) -> Vec<String> {
    let mut highlights = Vec::new();
    let mut in_fence = false;

    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence
            || line.is_empty()
            || line == "---"
            || line.starts_with('>')
            || line.starts_with("<!--")
            || line.starts_with("# ")
        {
            continue;
        }
        // Skip Markdown table separator rows like `|---|---|`.
        if line.starts_with('|')
            && line
                .chars()
                .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
        {
            continue;
        }
        highlights.push(collapse_whitespace(line));
    }

    highlights
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "chat-codebase-index-{}-{}-{id}",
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

        fn set_mtime(&self, rel: &str, time: SystemTime) {
            let full = self.path.join(rel);
            let file = fs::OpenOptions::new().write(true).open(full).unwrap();
            file.set_modified(time).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn run_git(root: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_git(root: &Path) {
        run_git(root, &["init", "-b", "main"]);
        run_git(root, &["config", "user.email", "test@example.com"]);
        run_git(root, &["config", "user.name", "Test User"]);
        run_git(root, &["config", "commit.gpgsign", "false"]);
    }

    #[test]
    fn eligibility_gate_skips_small_and_ignores_build_dirs() {
        let dir = TempDir::new("skip-small");
        for i in 0..10 {
            dir.write(&format!("src/mod_{i}.rs"), "pub fn f() {}\n");
        }
        // Ignored dirs must not count toward source_files or total_bytes.
        for i in 0..30 {
            dir.write(&format!("target/gen_{i}.rs"), &"x".repeat(6000));
            dir.write(&format!("node_modules/pkg_{i}/index.js"), "export const x = 1;\n");
            dir.write(&format!("dist/bundle_{i}.js"), "export const y = 2;\n");
            dir.write(&format!(".claude/cache_{i}.ts"), "export const z = 3;\n");
        }

        let report = evaluate_project(dir.path());
        assert_eq!(report.stats.source_files, 10);
        assert!(!report.stats.has_comprehensive_claude_md);
        assert_eq!(report.verdict, IndexVerdict::Skip);
    }

    #[test]
    fn eligibility_gate_respects_gitignore() {
        let dir = TempDir::new("gitignore");
        dir.write(".gitignore", "generated/\n*.generated.rs\n");
        for i in 0..5 {
            dir.write(&format!("src/file_{i}.rs"), "pub fn keep() {}\n");
        }
        for i in 0..30 {
            dir.write(&format!("generated/gen_{i}.rs"), "pub fn skip() {}\n");
            dir.write(&format!("src/mod_{i}.generated.rs"), "pub fn skip2() {}\n");
        }

        let report = evaluate_project(dir.path());
        assert_eq!(report.stats.source_files, 5);
        assert_eq!(report.verdict, IndexVerdict::Skip);
    }

    #[test]
    fn eligibility_gate_triggers_on_file_count_bytes_depth_and_supplement() {
        // 1) >= 25 files
        let dir_count = TempDir::new("eligible-count");
        for i in 0..25 {
            dir_count.write(&format!("src/f{i}.rs"), "fn f() {}\n");
        }
        let r1 = evaluate_project(dir_count.path());
        assert_eq!(r1.stats.source_files, 25);
        assert_eq!(r1.verdict, IndexVerdict::Eligible { supplement: false });
        assert!(index_prompt(dir_count.path(), &r1).contains("architecture.md"));

        // 2) >= 150KB total bytes
        let dir_bytes = TempDir::new("eligible-bytes");
        dir_bytes.write("src/big.rs", &"a".repeat(150_500));
        let r2 = evaluate_project(dir_bytes.path());
        assert_eq!(r2.stats.source_files, 1);
        assert!(r2.stats.total_bytes >= 150_000);
        assert_eq!(r2.verdict, IndexVerdict::Eligible { supplement: false });

        // 3) >= 12 files && max_depth >= 3 + comprehensive CLAUDE.md => supplement: true
        let dir_depth = TempDir::new("eligible-depth-supplement");
        for i in 0..11 {
            dir_depth.write(&format!("src/f{i}.rs"), "fn f() {}\n");
        }
        dir_depth.write("src/nested/deep.rs", "pub fn deep() {}\n");
        dir_depth.write(
            "CLAUDE.md",
            concat!(
                "# Project Guide\n\n",
                "## Architecture\n",
                "This service uses an event-driven pipeline with isolated worker actors and typed message passing across layers.\n\n",
                "## Directory Structure\n",
                "- `src/core/` holds state machines and core domain types.\n",
                "- `src/nested/` contains storage adapters and transport codecs.\n",
                "- `tests/` contains integration harnesses and fixtures.\n\n",
                "## Key Abstractions\n",
                "The central pipeline coordinates ingestion, validation, state transitions, and persistence through clean trait boundaries.\n",
                "Each module exposes a single entrypoint and avoids shared mutable globals.\n\n",
                "## Conventions and Commands\n",
                "Run `cargo test` before pushing. Keep functions focused, preserve existing error context, and avoid broad refactors.\n",
                "All public APIs carry concise doc comments explaining invariants and threading expectations.\n"
            ),
        );
        let r3 = evaluate_project(dir_depth.path());
        assert_eq!(r3.stats.source_files, 12);
        assert!(r3.stats.max_depth >= 3);
        assert!(r3.stats.has_comprehensive_claude_md);
        assert_eq!(r3.verdict, IndexVerdict::Eligible { supplement: true });
        let prompt = index_prompt(dir_depth.path(), &r3);
        assert!(prompt.contains("patterns.md"));
        assert!(prompt.contains("skip `architecture.md`"));
    }

    #[test]
    fn freshness_detection_distinguishes_fresh_and_stale_with_git_and_cache() {
        let dir = TempDir::new("fresh-stale");
        init_git(dir.path());

        let old_time = SystemTime::now() - Duration::from_secs(120);
        let old_rfc3339 = chrono::DateTime::<chrono::Utc>::from(old_time).to_rfc3339();
        for i in 0..25 {
            let rel = format!("src/mod_{i}.rs");
            dir.write(&rel, "pub fn initial() {}\n");
            dir.set_mtime(&rel, old_time);
        }
        run_git(dir.path(), &["add", "."]);
        let init_commit = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["commit", "-m", "initial"])
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_DATE", &old_rfc3339)
            .env("GIT_COMMITTER_DATE", &old_rfc3339)
            .output()
            .unwrap();
        assert!(
            init_commit.status.success(),
            "initial git commit failed: {}",
            String::from_utf8_lossy(&init_commit.stderr)
        );

        let doc_time = SystemTime::now() - Duration::from_secs(60);
        dir.write(".codebase-indexer/docs/architecture.md", "# Architecture\nClean\n");
        dir.write(".codebase-indexer/docs/patterns.md", "# Patterns\nIdiomatic\n");
        dir.set_mtime(".codebase-indexer/docs/architecture.md", doc_time);
        dir.set_mtime(".codebase-indexer/docs/patterns.md", doc_time);

        let fresh = cached_evaluate_project_sync(dir.path());
        assert_eq!(fresh.verdict, IndexVerdict::Fresh { docs_count: 2 });
        assert!(fresh.head_sha.is_some());

        // Modify 4 source files (< 5): still Fresh.
        let newer_time = SystemTime::now() - Duration::from_secs(10);
        for i in 0..4 {
            let rel = format!("src/mod_{i}.rs");
            dir.write(&rel, "pub fn updated() {}\n");
            dir.set_mtime(&rel, newer_time);
        }
        let still_fresh = evaluate_project(dir.path());
        assert_eq!(
            still_fresh.verdict,
            IndexVerdict::Fresh { docs_count: 2 }
        );

        // Cached variant still returns earlier entry until HEAD moves.
        let cached_before_commit = cached_evaluate_project_sync(dir.path());
        assert_eq!(cached_before_commit, fresh);

        // Modify 5th source file (>= 5) and commit so HEAD changes.
        dir.write("src/mod_4.rs", "pub fn updated_fifth() {}\n");
        dir.set_mtime("src/mod_4.rs", newer_time);
        run_git(dir.path(), &["add", "src/"]);
        run_git(dir.path(), &["commit", "-m", "update 5 files"]);

        let stale = cached_evaluate_project_sync(dir.path());
        assert_eq!(
            stale.verdict,
            IndexVerdict::Stale {
                docs_count: 2,
                changed_files: 5
            }
        );
        let upd = update_prompt(dir.path(), &stale);
        assert!(upd.contains("5 source files changed"));
        assert!(!upd.contains("savings_report"));
    }

    #[test]
    fn extract_l0_captures_rust_and_polyglot_declarations() {
        let rust_code = r#"
use std::path::Path;
pub use crate::agent::Step;

pub struct IndexReport {
    pub count: usize,
}

pub(crate) enum IndexMode {
    Full,
    Supplement,
}

pub trait Summarizer {
    fn summarize(&self) -> String;
}

impl<T: Clone> Summarizer for Wrapper<T> {
    pub async fn run_async(&self) {}
}

pub fn top_level() {}
pub(crate) fn crate_visible() {}
pub(super) fn super_visible() {}
async fn local_async() {}
pub type BoxResult<T> = Result<T, String>;
"#;
        let l0 = extract_l0("src/demo.rs", rust_code);
        assert!(l0.contains("USE:[use std::path::Path;, pub use crate::agent::Step;]"));
        assert!(l0.contains("STRUCT:IndexReport"));
        assert!(l0.contains("ENUM:IndexMode"));
        assert!(l0.contains("TRAIT:Summarizer"));
        assert!(l0.contains("FN:summarize"));
        assert!(l0.contains("IMPL:Summarizer for Wrapper"));
        assert!(l0.contains("FN:run_async"));
        assert!(l0.contains("FN:top_level"));
        assert!(l0.contains("FN:crate_visible"));
        assert!(l0.contains("FN:super_visible"));
        assert!(l0.contains("FN:local_async"));
        assert!(l0.contains("TYPE:BoxResult"));

        let ts_code = r#"
import { useState } from "react";
export const API_URL = "https://example.com";
export async function fetchSession() {}
export class SessionClient {}
export interface SessionData {}
export type SessionId = string;
export enum SessionState { Ready }
"#;
        let l0_ts = extract_l0("web/session.ts", ts_code);
        assert!(l0_ts.contains("CONST:API_URL"));
        assert!(l0_ts.contains("FN:fetchSession"));
        assert!(l0_ts.contains("CLASS:SessionClient"));
        assert!(l0_ts.contains("INTERFACE:SessionData"));
        assert!(l0_ts.contains("TYPE:SessionId"));
        assert!(l0_ts.contains("ENUM:SessionState"));

        let poly = r#"
def handle_event():
    pass
class Worker:
    pass
func (s *Server) Serve() {}
type Config struct {}
public func connect() {}
protocol Transport {}
"#;
        let l0_poly = extract_l0("mixed.txt", poly);
        assert!(l0_poly.contains("FN:handle_event"));
        assert!(l0_poly.contains("CLASS:Worker"));
        assert!(l0_poly.contains("FN:Serve"));
        assert!(l0_poly.contains("TYPE:Config"));
        assert!(l0_poly.contains("FN:connect"));
        assert!(l0_poly.contains("PROTOCOL:Transport"));
    }

    #[test]
    fn pack_context_ranks_matches_and_enforces_token_budget() {
        let dir = TempDir::new("pack-context");
        dir.write(".gitignore", "ignored_dir/\n");
        dir.write(
            "ignored_dir/rate_limiter.rs",
            "pub fn rate_limiter_secret() {}\n",
        );
        dir.write(
            "src/rate_limiter.rs",
            concat!(
                "use std::time::Instant;\n",
                "pub struct TokenBucket {\n",
                "    tokens: usize,\n",
                "}\n",
                "impl TokenBucket {\n",
                "    pub fn allow_request(&mut self) -> bool {\n",
                "        if self.tokens > 0 {\n",
                "            self.tokens -= 1;\n",
                "            return true;\n",
                "        }\n",
                "        false\n",
                "    }\n",
                "}\n"
            ),
        );
        dir.write(
            "src/auth.rs",
            concat!(
                "pub fn verify_token(token: &str) -> bool {\n",
                "    !token.is_empty()\n",
                "}\n"
            ),
        );
        for i in 0..10 {
            dir.write(
                &format!("src/noise_{i}.rs"),
                &format!("pub fn helper_{i}() {{\n    let _rate = {i};\n}}\n"),
            );
        }

        let packed = pack_context(dir.path(), "how does the rate limiter token bucket work?", 90, 5);
        assert!(!packed.is_empty());
        assert!(packed.contains("src/rate_limiter.rs"));
        assert!(!packed.contains("ignored_dir/rate_limiter.rs"));
        assert!(estimate_tokens(&packed) <= 90);
    }

    #[test]
    fn summarize_unified_diff_extracts_hunks_scopes_and_control_signals() {
        let diff = concat!(
            "diff --git a/src/auth.rs b/src/auth.rs\n",
            "index 1111111..2222222 100644\n",
            "--- a/src/auth.rs\n",
            "+++ b/src/auth.rs\n",
            "@@ -10,4 +10,7 @@ pub fn validate_token(token: &str) -> bool {\n",
            "-    !token.is_empty()\n",
            "+    if token.len() < 8 {\n",
            "+        return false;\n",
            "+    }\n",
            "+    true\n",
        );

        let summary = summarize_unified_diff(diff, 600);
        assert!(summary.contains("file: src/auth.rs"));
        assert!(summary.contains("+10..16"));
        assert!(summary.contains("validate_token"));
        assert!(summary.contains("IF"));
        assert!(summary.contains("RET"));
        assert!(summary.len() <= 600);

        let tiny = summarize_unified_diff(diff, 45);
        assert!(tiny.len() <= 45);
    }

    #[test]
    fn extract_l1_captures_control_flow_and_deduplicates() {
        let code = r#"
use std::fs;
pub fn process(items: &[i32]) -> i32 {
    for item in items {
        if *item < 0 {
            return -1;
        }
    }
    match items.len() {
        0 => panic!("empty"),
        _ => 1,
    }
}
"#;
        let l1 = extract_l1("src/proc.rs", code);
        assert!(l1.contains("USE:use std::fs;"));
        assert!(l1.contains("OUT FN:process"));
        assert!(l1.contains("LOOP:for item in items {"));
        assert!(l1.contains("IF:if *item < 0 {"));
        assert!(l1.contains("RET:return -1;"));
        assert!(l1.contains("SWITCH:match items.len() {"));
        assert!(l1.contains("THROW:0 => panic!(\"empty\"),"));
    }

    #[test]
    fn context_pack_appends_bounded_index_excerpt_when_docs_exist() {
        let dir = TempDir::new("ctx-pack-excerpt");
        dir.write("Cargo.toml", "[package]\nname = \"indexed-app\"\n");
        dir.write("src/main.rs", "fn main() {}\n");
        dir.write(
            ".codebase-indexer/docs/architecture.md",
            concat!(
                "# Architecture\n\n",
                "## Project Type\n",
                "Rust desktop app with native GPUI workspace.\n\n",
                "## Module Overview\n",
                "| Module | Purpose |\n",
                "|---|---|\n",
                "| `src/codebase_index.rs` | Eligibility gate and L0/L1/L2 packer |\n"
            ),
        );
        dir.write(
            ".codebase-indexer/docs/patterns.md",
            concat!(
                "# Patterns\n\n",
                "## Conventions\n",
                "- Keep prompt priming bounded under 3200 bytes.\n"
            ),
        );

        let pack = crate::context_pack::build_context_pack(dir.path());
        assert!(pack.summary.len() <= 3200);
        assert!(pack.est_tokens <= 800);
        assert!(pack.summary.contains("Index docs (.codebase-indexer/docs/):"));
        assert!(pack.summary.contains("architecture.md"));
        assert!(pack.summary.contains("patterns.md"));
        assert!(pack.summary.contains("Rust desktop app"));

        // Even with huge top-level entries + many commands, MAX_SUMMARY_BYTES holds strictly.
        let big = TempDir::new("ctx-pack-bounded");
        let mut scripts = String::new();
        for i in 0..80 {
            if i > 0 {
                scripts.push(',');
            }
            scripts.push_str(&format!(
                "\"long-script-{i:03}\": \"echo running long command step {i}\""
            ));
        }
        big.write(
            "package.json",
            &format!(r#"{{"name": "big-indexed", "scripts": {{{scripts}}}}}"#),
        );
        for i in 0..120 {
            big.write(&format!("module-file-{i:03}-with-very-long-name.ts"), "");
        }
        big.write(
            ".codebase-indexer/docs/architecture.md",
            &format!("# Architecture\n{}\n", "Module summary line.\n".repeat(40)),
        );

        let big_pack = crate::context_pack::build_context_pack(big.path());
        assert!(big_pack.summary.len() <= 3200);
        assert!(big_pack.summary.contains("Index docs (.codebase-indexer/docs/):"));
    }

    #[test]
    fn pstack_prompt_for_project_attaches_ranked_and_diff_context() {
        let dir = TempDir::new("pstack-proj");
        init_git(dir.path());
        dir.write(
            "src/search.rs",
            "pub fn rank_candidates(query: &str) -> usize {\n    if query.is_empty() { return 0; }\n    1\n}\n",
        );
        run_git(dir.path(), &["add", "."]);
        run_git(dir.path(), &["commit", "-m", "initial"]);

        let plan = crate::pstack::PStackPhase::Plan.prompt_for_project(
            Some(dir.path()),
            Some("Project: demo"),
            Some("rank candidates search"),
        );
        assert!(plan.contains("Ranked codebase context:"));
        assert!(plan.contains("src/search.rs"));

        dir.write(
            "src/search.rs",
            "pub fn rank_candidates(query: &str) -> usize {\n    if query.trim().is_empty() { return 0; }\n    2\n}\n",
        );
        let polish = crate::pstack::PStackPhase::Polish.prompt_for_project(
            Some(dir.path()),
            None,
            None,
        );
        assert!(polish.contains("Diff summary:"));
        assert!(polish.contains("src/search.rs"));
    }

    #[test]
    fn cached_report_nonblocking_returns_immediately_and_populates_cache() {
        let dir = TempDir::new("nonblocking-cache");
        for i in 0..25 {
            dir.write(&format!("src/m_{i}.rs"), "pub fn m() {}\n");
        }
        dir.write(".codebase-indexer/docs/architecture.md", "# Arch\n");
        invalidate_cache(dir.path());

        let start = std::time::Instant::now();
        let first = cached_report_nonblocking(dir.path());
        let elapsed = start.elapsed();
        assert!(first.is_none(), "cold cache miss should return None immediately");
        assert!(
            elapsed < Duration::from_millis(50),
            "cached_report_nonblocking blocked for {elapsed:?}"
        );

        let fallback = cached_evaluate_project(dir.path());
        assert_eq!(fallback.verdict, IndexVerdict::Skip);

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut populated = None;
        while std::time::Instant::now() < deadline {
            if let Some(report) = cached_report_nonblocking(dir.path()) {
                populated = Some(report);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let report = populated.expect("background refresh should populate cache");
        assert_eq!(report.verdict, IndexVerdict::Fresh { docs_count: 1 });
        assert_eq!(
            cached_evaluate_project(dir.path()).verdict,
            IndexVerdict::Fresh { docs_count: 1 }
        );
    }

    #[test]
    fn active_notes_filters_stale_notes_and_resolves_repo_slug() {
        let dir = TempDir::new("notes-and-ext");
        for i in 0..25 {
            dir.write(&format!("src/m_{i}.rs"), "pub fn m() {}\n");
        }
        let root_str = dir.path().to_string_lossy().to_string();
        let _ = Command::new("git").args(["-C", &root_str, "init", "-q"]).status();
        let _ = Command::new("git").args(["-C", &root_str, "add", "src"]).status();
        let _ = Command::new("git")
            .args([
                "-C", &root_str,
                "-c", "user.name=test",
                "-c", "user.email=test@example.com",
                "-c", "commit.gpgsign=false",
                "-c", "core.hooksPath=/dev/null",
                "commit", "--no-verify", "-qm", "init",
            ])
            .status();
        let sha = read_head_sha(dir.path()).unwrap_or_default();

        dir.write(".codebase-indexer/docs/architecture.md", "# Arch\n");
        dir.write(
            ".codebase-indexer/notes.jsonl",
            &format!(
                "{{\"kind\":\"gotcha\",\"scope\":\"repo\",\"text\":\"Fresh note about m_1\",\"files\":[\"src/m_1.rs\"],\"commit_sha\":\"{sha}\"}}\n\
                 {{\"kind\":\"quirk\",\"scope\":\"repo\",\"text\":\"Stale note about modified m_0\",\"files\":[\"src/m_0.rs\"],\"commit_sha\":\"{sha}\"}}\n"
            ),
        );
        dir.write("src/m_0.rs", "pub fn m() { let _changed = 1; }\n");

        let section = active_notes_section(dir.path()).expect("fresh note should remain");
        assert!(section.contains("Fresh note about m_1"));
        assert!(!section.contains("Stale note about modified m_0"));
        assert!(!repo_slug(dir.path()).is_empty());
    }

    #[test]
    fn l0_cache_warms_hits_preserves_across_invalidate_and_self_invalidates_on_mtime() {
        let dir = TempDir::new("l0-cache");
        let old_time = SystemTime::now() - Duration::from_secs(30);
        dir.write("src/alpha.rs", "pub fn alpha_token() -> usize { 1 }\n");
        dir.set_mtime("src/alpha.rs", old_time);

        // Large (> 256 KiB) file caches L0 + raw_tokens without retaining source `code`.
        let mut large_code = String::from("pub fn large_bucket() {}\n");
        large_code.push_str(&"// padding line for large file test\n".repeat(7_600));
        assert!(large_code.len() > MAX_CACHED_CODE_BYTES as usize);
        dir.write("src/large.rs", &large_code);
        dir.set_mtime("src/large.rs", old_time);

        // Binary file with NUL byte is excluded from L0 index.
        let bin_path = dir.path().join("src/bin_blob.rs");
        fs::write(&bin_path, b"pub fn nope() {}\0\x01\x02").unwrap();

        let count = warm_l0_index(dir.path());
        assert_eq!(count, 2);

        let alpha_abs = dir.path().join("src/alpha.rs");
        let large_abs = dir.path().join("src/large.rs");
        {
            let guard = l0_file_cache().lock().unwrap();
            let alpha_entry = guard.get(&alpha_abs).expect("alpha should be cached");
            assert!(alpha_entry.code.is_some());
            assert!(alpha_entry.l0.contains("FN:alpha_token"));

            let large_entry = guard.get(&large_abs).expect("large should be cached");
            assert!(large_entry.code.is_none());
            assert!(large_entry.l0.contains("FN:large_bucket"));
        }

        let packed_before = pack_context(dir.path(), "alpha_token", 200, 3);
        assert!(packed_before.contains("src/alpha.rs"));
        assert!(packed_before.contains("alpha_token"));

        let packed_large = pack_context(dir.path(), "large_bucket", 200, 3);
        assert!(packed_large.contains("src/large.rs"));

        // `invalidate_cache` must NOT clear the self-invalidating mtime-keyed L0 cache.
        invalidate_cache(dir.path());
        {
            let guard = l0_file_cache().lock().unwrap();
            assert!(guard.contains_key(&alpha_abs));
        }

        // Updating content + mtime invalidates the entry on next pack_context.
        dir.write(
            "src/alpha.rs",
            "pub fn beta_renamed_symbol() -> usize { 42 }\n",
        );
        dir.set_mtime("src/alpha.rs", SystemTime::now());
        let packed_after = pack_context(dir.path(), "beta_renamed_symbol", 200, 3);
        assert!(packed_after.contains("src/alpha.rs"));
        assert!(packed_after.contains("beta_renamed_symbol"));
    }

    #[test]
    fn external_docs_dir_resolution_and_excerpt_header() {
        let dir = TempDir::new("ext-docs-repo");
        let ext_home = TempDir::new("ext-docs-home");
        dir.write("src/lib.rs", "pub fn demo() {}\n");

        let target = external_docs_target_dir_with_home(dir.path(), Some(ext_home.path()));
        let expected_ext = ext_home
            .path()
            .join("repos")
            .join(repo_slug(dir.path()))
            .join("docs");
        assert_eq!(target, expected_ext);

        fs::create_dir_all(&target).unwrap();
        fs::write(
            target.join("architecture.md"),
            "# Architecture\nExternal non-polluting companion index.\n",
        )
        .unwrap();

        let excerpt = load_docs_excerpt_with_home(dir.path(), 600, Some(ext_home.path()))
            .expect("external docs excerpt should load");
        assert!(excerpt.contains("External non-polluting companion index."));
        assert!(!excerpt.contains("Index docs (.codebase-indexer/docs/):"));
        assert!(excerpt.contains(&format!("{}/", target.display())));

        // Once local `.codebase-indexer/docs/` exists, it takes precedence.
        dir.write(
            ".codebase-indexer/docs/architecture.md",
            "# Architecture\nLocal repo docs.\n",
        );
        assert_eq!(
            external_docs_target_dir_with_home(dir.path(), Some(ext_home.path())),
            dir.path().join(".codebase-indexer").join("docs")
        );
        let local_excerpt = load_docs_excerpt_with_home(dir.path(), 600, Some(ext_home.path()))
            .expect("local docs excerpt should load");
        assert!(local_excerpt.contains("Index docs (.codebase-indexer/docs/):"));
        assert!(local_excerpt.contains("Local repo docs."));
    }

    #[test]
    fn index_prompt_prepacks_manifest_and_bounded_l0_skeleton() {
        let dir = TempDir::new("index-prepack");
        dir.write("Cargo.toml", "[package]\nname = \"demo-index\"\n");
        dir.write(
            "src/lib.rs",
            "pub struct Engine {}\npub fn start_engine() {}\n",
        );
        for d in 0..8 {
            for i in 0..10 {
                dir.write(
                    &format!("src/mod_{d}/file_{i}.rs"),
                    &format!("pub struct Item_{d}_{i} {{}}\npub fn run_{d}_{i}() {{}}\n"),
                );
            }
        }

        let report = evaluate_project(dir.path());
        assert_eq!(report.verdict, IndexVerdict::Eligible { supplement: false });

        let skeleton = build_l0_skeleton(dir.path(), MAX_L0_SKELETON_BYTES)
            .expect("skeleton should be generated");
        assert!(skeleton.len() <= MAX_L0_SKELETON_BYTES);
        assert!(skeleton.contains("Dirs:"));
        assert!(skeleton.contains("src/lib.rs"));
        assert!(skeleton.contains("STRUCT:Engine"));

        let prompt = index_prompt(dir.path(), &report);
        assert!(prompt.len() <= MAX_INDEX_PROMPT_BYTES);
        assert!(prompt.contains("Project context:"));
        assert!(prompt.contains("Project: demo-index"));
        assert!(prompt.contains("Stack: Rust/Cargo"));
        assert!(prompt.contains("Codebase L0 skeleton"));
        assert!(prompt.contains("STRUCT:Engine"));
        assert!(prompt.contains("FN:start_engine"));
    }

    #[test]
    fn update_prompt_includes_changed_sample_and_committed_changes_when_working_tree_clean() {
        let dir = TempDir::new("update-committed");
        init_git(dir.path());

        let old_time = SystemTime::now() - Duration::from_secs(120);
        let old_rfc3339 = chrono::DateTime::<chrono::Utc>::from(old_time).to_rfc3339();
        for i in 0..25 {
            let rel = format!("src/mod_{i}.rs");
            dir.write(&rel, "pub fn initial() {}\n");
            dir.set_mtime(&rel, old_time);
        }
        run_git(dir.path(), &["add", "."]);
        let init_commit = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["commit", "-m", "initial import"])
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_DATE", &old_rfc3339)
            .env("GIT_COMMITTER_DATE", &old_rfc3339)
            .output()
            .unwrap();
        assert!(init_commit.status.success());

        let doc_time = SystemTime::now() - Duration::from_secs(60);
        dir.write(".codebase-indexer/docs/architecture.md", "# Arch\n");
        dir.set_mtime(".codebase-indexer/docs/architecture.md", doc_time);

        // Commit 5 changed files so working tree is completely clean.
        for i in 0..5 {
            dir.write(&format!("src/mod_{i}.rs"), "pub fn committed_change() {}\n");
        }
        run_git(dir.path(), &["add", "src/"]);
        run_git(dir.path(), &["commit", "-m", "refactor five modules"]);

        assert!(summarize_git_diff(dir.path(), 1400).is_none());

        let report = evaluate_project(dir.path());
        assert_eq!(
            report.verdict,
            IndexVerdict::Stale {
                docs_count: 1,
                changed_files: 5
            }
        );

        let prompt = update_prompt(dir.path(), &report);
        assert!(prompt.len() <= MAX_PROMPT_BYTES);
        assert!(prompt.contains("Changed files: src/mod_0.rs, src/mod_1.rs, src/mod_2.rs, src/mod_3.rs, src/mod_4.rs"));
        assert!(prompt.contains("Committed changes since last index:"));
        assert!(prompt.contains("refactor five modules"));
    }

    #[test]
    fn estimate_tokens_stays_close_to_bpe_on_punctuation_heavy_code() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("   \n\t "), 0);

        let rust_sig = "pub fn foo(a: &str, b: usize) -> Result<(), Error> { Ok(()) }";
        let est = estimate_tokens(rust_sig);
        // 59 bytes (~15 BPE tokens); old per-punct splitter gave 27 tokens.
        assert!((12..=21).contains(&est), "unexpected token estimate {est} for `{rust_sig}`");

        let nested_punct = "foo({[()]}); bar::baz::<Vec<(u8, u16)>>()?;";
        let nested_est = estimate_tokens(nested_punct);
        // 42 bytes (~12-16 BPE tokens); old splitter gave 27 tokens.
        assert!(
            (10..=18).contains(&nested_est),
            "unexpected token estimate {nested_est} for `{nested_punct}`"
        );
    }

    #[test]
    fn contains_ascii_ci_matches_case_insensitively_without_allocating() {
        assert!(contains_ascii_ci("PubFnTokenBucket", ""));
        assert!(contains_ascii_ci("PubFnTokenBucket", "tokenbucket"));
        assert!(contains_ascii_ci("src/Rate_Limiter.rs", "rate_limiter"));
        assert!(contains_ascii_ci("café_Handler", "café_handler"));
        assert!(!contains_ascii_ci("café_Handler", "CAFÉ_handler"));
        assert!(!contains_ascii_ci("abc", "abcd"));
        assert!(!contains_ascii_ci("TokenBucket", "auth"));

        let score = lexical_score(
            "tokenbucket",
            &["tokenbucket".to_string()],
            "src/Bucket.rs",
            "STRUCT:TokenBucket",
            "pub struct TokenBucket {}",
            10,
        );
        assert!(score.is_some());
    }

    #[test]
    fn extract_symbol_slice_finds_rust_symbols_and_respects_max_lines() {
        let code = "\
use std::fmt;

pub const MAX_RETRIES: usize = 3;

pub struct Worker {
    id: usize,
}

impl Worker {
    pub fn run(&self) -> usize {
        let brace_str = \"}\";
        let _ = brace_str;
        if self.id > 0 {
            return self.id;
        }
        0
    }
}
";
        let (start, end, slice) =
            extract_symbol_slice("src/worker.rs", code, "MAX_RETRIES", 20).unwrap();
        assert_eq!((start, end), (3, 3));
        assert_eq!(slice, "3: pub const MAX_RETRIES: usize = 3;");

        let (start, end, slice) =
            extract_symbol_slice("src/worker.rs", code, "Worker", 20).unwrap();
        assert_eq!((start, end), (5, 7));
        assert!(slice.contains("5: pub struct Worker {"));
        assert!(slice.contains("7: }"));

        let (start, end, slice) = extract_symbol_slice("src/worker.rs", code, "run", 20).unwrap();
        assert_eq!((start, end), (10, 17));
        assert!(slice.contains("11:         let brace_str = \"}\";"));
        assert!(slice.ends_with("17:     }"));

        // Truncates cleanly when max_lines is smaller than the symbol body.
        let (start, end, slice) = extract_symbol_slice("src/worker.rs", code, "run", 3).unwrap();
        assert_eq!((start, end), (10, 12));
        assert_eq!(slice.lines().count(), 3);

        assert!(extract_symbol_slice("src/worker.rs", code, "missing_sym", 20).is_none());
    }

    #[test]
    fn extract_symbol_slice_finds_typescript_and_js_symbols() {
        let code = "\
export interface ApiConfig {
    baseUrl: string;
    timeoutMs: number;
}

export class Client {
    constructor(private cfg: ApiConfig) {}
}

export async function fetchItem(id: string): Promise<string> {
    if (!id) {
        throw new Error('missing');
    }
    return id;
}

export const DEFAULT_TIMEOUT = 5000;
";
        let (start, end, slice) =
            extract_symbol_slice("src/api.ts", code, "ApiConfig", 20).unwrap();
        assert_eq!((start, end), (1, 4));
        assert!(slice.starts_with("1: export interface ApiConfig {"));

        let (start, end, _) = extract_symbol_slice("src/api.ts", code, "Client", 20).unwrap();
        assert_eq!((start, end), (6, 8));

        let (start, end, slice) =
            extract_symbol_slice("src/api.ts", code, "fetchItem", 20).unwrap();
        assert_eq!((start, end), (10, 15));
        assert!(slice.contains("15: }"));

        let (start, end, slice) =
            extract_symbol_slice("src/api.ts", code, "DEFAULT_TIMEOUT", 20).unwrap();
        assert_eq!((start, end), (17, 17));
        assert_eq!(slice, "17: export const DEFAULT_TIMEOUT = 5000;");
    }

    #[test]
    fn extract_numbered_outline_adds_exact_line_numbers() {
        let code = "\
use std::io;

pub fn greet(name: &str) {
    if name.is_empty() {
        return;
    }
}
";
        let outline = extract_numbered_outline("src/lib.rs", code);
        assert!(outline.starts_with("src/lib.rs\n"));
        assert!(outline.contains("L1: USE:use std::io;"));
        assert!(outline.contains("L3: OUT FN:greet"));
        assert!(outline.contains("L4: IF:if name.is_empty() {"));
        assert!(outline.contains("L5: RET:return;"));
    }

    #[test]
    fn extract_symbol_slice_handles_rust_lifetimes_and_array_types() {
        let code = "\
pub fn foo<'a>(s: &'a str) -> [u8; 4] {
    let _ = s;
    [b'a', b'\\n', 0, 1]
}

pub fn bar<'a, 'b>(
    s: &'a str,
    arr: [u8; 4],
) -> [u8; 4]
{
    let _ = s;
    arr
}
";
        let (start, end, slice) = extract_symbol_slice("src/lib.rs", code, "foo", 20).unwrap();
        assert_eq!((start, end), (1, 4));
        assert!(slice.contains("1: pub fn foo<'a>(s: &'a str) -> [u8; 4] {"));
        assert!(slice.contains("4: }"));

        let (start, end, slice) = extract_symbol_slice("src/lib.rs", code, "bar", 20).unwrap();
        assert_eq!((start, end), (6, 13));
        assert!(slice.contains("6: pub fn bar<'a, 'b>("));
        assert!(slice.contains("13: }"));
    }
}
