//! Local Git operations. Paths come from NUL-delimited status, never shell text.
//! Workflow reference: Zed's git_ui/{git_panel,staged_diff,unstaged_diff}.rs.
use std::{
    ffi::{OsStr, OsString},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

/// Keep enough of a failing push's final output to explain it while still
/// draining both pipes forever; progress redraws must not become unbounded RAM.
const PUSH_OUTPUT_TAIL: usize = 64 * 1024;

mod history;
pub use history::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub original: Option<PathBuf>,
    pub index: u8,
    pub worktree: u8,
    /// Lines added and removed in the index (HEAD → index) and in the working
    /// tree (index → working tree); `None` for binaries or no change on that side.
    pub staged_stat: Option<(u32, u32)>,
    pub unstaged_stat: Option<(u32, u32)>,
}
impl Entry {
    pub fn conflict(&self) -> bool {
        self.index == b'U'
            || self.worktree == b'U'
            || matches!((self.index, self.worktree), (b'A', b'A') | (b'D', b'D'))
    }
    pub fn untracked(&self) -> bool {
        self.index == b'?'
    }
    /// The file's change on one side: the index's letter, or the working tree's.
    pub fn status(&self, staged: bool) -> u8 {
        if self.conflict() {
            b'U'
        } else if self.untracked() {
            b'?'
        } else if staged {
            self.index
        } else {
            self.worktree
        }
    }
    pub fn stat(&self, staged: bool) -> Option<(u32, u32)> {
        if staged { self.staged_stat } else { self.unstaged_stat }
    }
    pub fn staged(&self) -> bool {
        !self.conflict() && !matches!(self.index, b' ' | b'?')
    }
    pub fn unstaged(&self) -> bool {
        self.conflict() || self.worktree != b' '
    }
    /// A rename already recorded in the index has no old path left to add.
    pub fn stage_paths(&self) -> Vec<PathBuf> {
        if matches!(self.worktree, b'R' | b'C') {
            self.paths()
        } else {
            vec![self.path.clone()]
        }
    }
    pub fn paths(&self) -> Vec<PathBuf> {
        self.original
            .iter()
            .cloned()
            .chain(std::iter::once(self.path.clone()))
            .collect()
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub root: PathBuf,
    /// Where the repository keeps its index and refs: `.git`, or elsewhere for a worktree.
    pub git_dir: PathBuf,
    pub branch: String,
    pub entries: Vec<Entry>,
    /// The branch's upstream, if it tracks one, and how many commits it is ahead/behind.
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    /// The commit `HEAD` points at; `None` before the first commit.
    pub last_commit: Option<LastCommit>,
    /// Every checkout of the repository, the main one first.
    pub worktrees: Vec<Worktree>,
    /// Changes put aside with `git stash`, newest first.
    pub stashes: Vec<Stash>,
    /// Local branches, most recently committed to first.
    pub local_branches: Vec<String>,
    /// Remote-tracking branches (`origin/main`), by name.
    pub remote_branches: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stash {
    /// Its place in the stash list: `stash@{index}`.
    pub index: usize,
    /// What it was saved as: the message given, or the commit it was made on.
    pub message: String,
    /// The branch it was made on, when Git recorded one.
    pub branch: Option<String>,
    /// How long ago, as Git says it: "2 hours ago".
    pub when: String,
}
/// `stash list` records: ref, reflog subject and age, separated by unit separators.
fn parse_stashes(bytes: &[u8]) -> Vec<Stash> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\x1f');
            let (spec, subject, when) = (parts.next()?, parts.next()?, parts.next().unwrap_or(""));
            let index = spec.strip_prefix("stash@{")?.strip_suffix('}')?.parse().ok()?;
            // "WIP on main: 1a2b3c4 subject" for a plain stash, "On main: message" for a named one.
            let (head, rest) = subject.split_once(": ").unwrap_or(("", subject));
            let branch = head.strip_prefix("WIP on ").or_else(|| head.strip_prefix("On ")).map(str::to_owned);
            let message = if head.starts_with("WIP on ") {
                // Drop the abbreviated hash in front of the commit's subject.
                rest.split_once(' ').map_or(rest, |(_, s)| s).to_owned()
            } else {
                rest.to_owned()
            };
            Some(Stash { index, message, branch, when: when.to_owned() })
        })
        .collect()
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// The branch checked out, or `None` when detached.
    pub branch: Option<String>,
}
/// `worktree list --porcelain`: a record per checkout, separated by blank lines.
fn parse_worktrees(bytes: &[u8]) -> Vec<Worktree> {
    let text = String::from_utf8_lossy(bytes);
    let mut out: Vec<Worktree> = Vec::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            out.push(Worktree { path: PathBuf::from(p), branch: None });
        } else if let (Some(b), Some(last)) = (line.strip_prefix("branch "), out.last_mut()) {
            last.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
        } else if line == "bare" {
            // A bare repository has nothing checked out to show.
            out.pop();
        }
    }
    out
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastCommit {
    /// The whole message, to put back in the commit box when the commit is undone.
    pub message: String,
    /// Whether it has a parent; undoing a root commit empties the branch instead.
    pub has_parent: bool,
}
impl LastCommit {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
}
impl Snapshot {
    /// Whether the last commit is already on the upstream, where undoing it
    /// would rewrite history others may have.
    pub fn pushed(&self) -> bool {
        self.upstream.is_some() && self.ahead == 0
    }
    /// Whether there is anything to push: commits ahead of the upstream, or a
    /// branch with commits that has no upstream yet.
    pub fn can_push(&self) -> bool {
        self.last_commit.is_some() && (self.upstream.is_none() || self.ahead > 0)
    }
    /// Whether the current branch tracks an upstream we can pull from.
    pub fn can_pull(&self) -> bool {
        self.upstream.is_some()
    }
}
#[derive(Clone, Debug)]
pub enum Diff {
    /// Both sides in full, for the view to diff and colour: an absent side is empty.
    Text { old: String, new: String },
    /// A picture GPUI can draw, each side as it was: `None` where the file
    /// didn't exist.
    Image { old: Option<std::sync::Arc<gpui::Image>>, new: Option<std::sync::Arc<gpui::Image>> },
    Binary,
    /// Too large to show.
    Large,
}
#[derive(Clone)]
pub enum Operation {
    Stage(Vec<PathBuf>),
    Unstage(Vec<PathBuf>),
    Commit(String),
    /// Push the branch, setting its upstream on the first remote if it has none.
    Push,
    /// Pull from the tracked upstream (merge or rebase).
    Pull { rebase: bool },
    /// Undo the last commit, keeping its changes staged.
    UndoCommit,
    /// Put changes aside: everything, untracked files included, or only what is staged.
    Stash { staged_only: bool },
    /// Bring a stash's changes back and remove it from the list.
    StashPop(usize),
    /// Bring a stash's changes back and keep it.
    StashApply(usize),
    /// Throw a stash away.
    StashDrop(usize),
    /// Check out a local branch; uncommitted changes come along when they can.
    Switch(String),
    /// Check out a remote-tracking branch (`origin/feat`) as a new local
    /// branch that tracks it.
    SwitchRemote(String),
    /// Start a new branch at `HEAD` and check it out.
    CreateBranch(String),
    /// Add a linked worktree at `path`, optionally creating `branch`.
    CreateWorktree {
        path: PathBuf,
        branch: String,
        new_branch: bool,
    },
    /// Remove a linked worktree at `path`.
    RemoveWorktree {
        path: PathBuf,
        force: bool,
    },
    /// Merge `branch` into the current worktree's `HEAD`.
    MergeWorktree {
        branch: String,
    },
}

/// A single, user-visible phase reported by `git push --progress`.
///
/// Git rewrites these messages in place with carriage returns, so this is a
/// snapshot rather than a log line. Counts and percentages are optional: Git
/// does not report either while it waits for the remote to finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushProgress {
    pub phase: String,
    pub completed: Option<usize>,
    pub total: Option<usize>,
    pub percent: Option<u8>,
}

impl PushProgress {
    pub fn waiting() -> Self {
        Self { phase: "Waiting for Git…".into(), completed: None, total: None, percent: None }
    }

    pub fn text(&self) -> String {
        match (self.completed, self.total, self.percent) {
            (Some(done), Some(total), Some(percent)) => format!("{} {done}/{total} ({percent}%)", self.phase),
            (Some(done), Some(total), None) => format!("{} {done}/{total}", self.phase),
            (_, _, Some(percent)) => format!("{} {percent}%", self.phase),
            _ => self.phase.clone(),
        }
    }
}

pub(super) fn command(root: &Path) -> Command {
    let mut cmd = stash_command(root);
    cmd.arg("--literal-pathspecs");
    cmd
}
/// `git stash` takes no paths here, and with `--literal-pathspecs` it leaves
/// untracked files behind, so it runs without.
fn stash_command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .env("GIT_OPTIONAL_LOCKS", "0");
    // Hooks (husky's pre-commit, pre-push) run tools like pnpm that live on the
    // shell's PATH, not the bare one an app from the Dock starts with.
    if let Some(path) = crate::agent::shell_path() {
        cmd.env("PATH", path);
    }
    cmd
}
pub(super) fn checked(output: std::io::Result<Output>) -> Result<Vec<u8>, String> {
    let output = output.map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}
fn run(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    checked(command(root).args(args).output())
}
#[cfg(unix)]
fn path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(OsStr::from_bytes(bytes))
}
#[cfg(not(unix))]
fn path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).as_ref())
}
/// `status --porcelain=v2 --branch -z`: the branch headers, then one record per
/// changed file (a rename's record is followed by its old path).
struct Status {
    branch: String,
    entries: Vec<Entry>,
    upstream: Option<String>,
    ahead: usize,
    behind: usize,
}
fn parse_status(bytes: &[u8]) -> Status {
    let mut records = bytes.split(|b| *b == 0).filter(|r| !r.is_empty());
    let (mut head, mut oid, mut upstream, mut ahead, mut behind) = (None, None, None, 0, 0);
    let mut entries = Vec::new();
    while let Some(record) = records.next() {
        // Fields before the path: ordinary 8, renamed or copied 9, unmerged 10.
        let fields = match record[0] {
            b'#' => {
                let text = String::from_utf8_lossy(record);
                if let Some(name) = text.strip_prefix("# branch.head ") {
                    head = Some(name.to_owned());
                } else if let Some(sha) = text.strip_prefix("# branch.oid ") {
                    oid = Some(sha.to_owned());
                } else if let Some(name) = text.strip_prefix("# branch.upstream ") {
                    upstream = Some(name.to_owned());
                } else if let Some(ab) = text.strip_prefix("# branch.ab +") {
                    let mut parts = ab.split(' ');
                    ahead = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                    behind = parts
                        .next()
                        .and_then(|s| s.strip_prefix('-'))
                        .and_then(|n| n.parse().ok())
                        .unwrap_or(0);
                }
                continue;
            }
            b'?' => {
                entries.push(Entry {
                    path: path(&record[2.min(record.len())..]),
                    original: None,
                    index: b'?',
                    worktree: b'?',
                    staged_stat: None,
                    unstaged_stat: None,
                });
                continue;
            }
            b'1' => 8,
            b'2' => 9,
            b'u' => 10,
            _ => continue,
        };
        let mut parts = record.splitn(fields + 1, |b| *b == b' ');
        let xy = parts.nth(1).unwrap_or_default();
        let Some(name) = parts.nth(fields - 2) else { continue };
        if xy.len() != 2 {
            continue;
        }
        // v2 marks an unchanged side with '.', v1 (and the rest of the app) with ' '.
        let letter = |b: u8| if b == b'.' { b' ' } else { b };
        entries.push(Entry {
            path: path(name),
            original: if record[0] == b'2' { records.next().map(path) } else { None },
            index: letter(xy[0]),
            worktree: letter(xy[1]),
            staged_stat: None,
            unstaged_stat: None,
        });
    }
    // Detached: the commit, shortened as `rev-parse --short` would.
    let branch = match head.as_deref() {
        Some("(detached)") | None => oid.map(|o| o.chars().take(7).collect()).unwrap_or_default(),
        Some(name) => name.to_owned(),
    };
    Status { branch, entries, upstream, ahead, behind }
}
pub fn snapshot(folder: &Path) -> Result<Snapshot, String> {
    let dirs = run(folder, &["rev-parse", "--show-toplevel", "--absolute-git-dir"])?;
    let mut dirs = dirs.split(|b| *b == b'\n');
    let (Some(root), Some(git_dir)) = (dirs.next().map(path), dirs.next().map(path)) else {
        return Err("Not a working tree.".into());
    };
    let Status { branch, mut entries, upstream, ahead, behind } = parse_status(&run(
        &root,
        &["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"],
    )?);
    let numstat = |cached: bool| {
        let mut args = vec!["diff", "--numstat", "-z", "--no-ext-diff", "--no-textconv"];
        if cached {
            args.push("--cached");
        }
        run(&root, &args).map(|out| parse_numstat(&out)).unwrap_or_default()
    };
    let (staged, unstaged) = (numstat(true), numstat(false));
    let find = |stats: &[(PathBuf, Option<(u32, u32)>)], path: &Path| {
        stats.iter().find(|(p, _)| p == path).and_then(|(_, stat)| *stat)
    };
    for entry in &mut entries {
        if entry.untracked() {
            entry.unstaged_stat = line_count(&root.join(&entry.path)).map(|n| (n, 0));
        } else {
            entry.staged_stat = find(&staged, &entry.path);
            entry.unstaged_stat = find(&unstaged, &entry.path);
        }
    }
    // Parents, then the message; fails before the first commit.
    let last_commit = run(&root, &["log", "-1", "--format=%P%x00%B"]).ok().and_then(|out| {
        let out = String::from_utf8_lossy(&out);
        let (parents, message) = out.split_once('\0')?;
        Some(LastCommit { message: message.trim_end().to_owned(), has_parent: !parents.trim().is_empty() })
    });
    let worktrees = run(&root, &["worktree", "list", "--porcelain"]).map(|out| parse_worktrees(&out)).unwrap_or_default();
    let stashes = run(&root, &["stash", "list", "--format=%gd%x1f%gs%x1f%cr"]).map(|out| parse_stashes(&out)).unwrap_or_default();
    let (local_branches, remote_branches) = branch_lists(&root);
    Ok(Snapshot { root, git_dir, branch, entries, upstream, ahead, behind, last_commit, worktrees, stashes, local_branches, remote_branches })
}

/// Local branches, most recently committed to first, then remote-tracking ones by name.
fn branch_lists(root: &Path) -> (Vec<String>, Vec<String>) {
    let refs = |args: &[&str], prefix: &str| -> Vec<String> {
        run(root, args)
            .map(|out| {
                String::from_utf8_lossy(&out)
                    .lines()
                    .filter(|reference| !reference.ends_with("/HEAD"))
                    .filter_map(|reference| reference.strip_prefix(prefix))
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    };
    (
        refs(&["for-each-ref", "--sort=-committerdate", "--format=%(refname)", "refs/heads"], "refs/heads/"),
        refs(&["for-each-ref", "--format=%(refname)", "refs/remotes"], "refs/remotes/"),
    )
}

/// Whether `name` would make a valid new branch name, by `git check-ref-format`'s rules.
pub fn valid_branch_name(name: &str) -> bool {
    !name.is_empty()
        && name != "@"
        && !name.starts_with('-')
        && !name.ends_with('.')
        && !name.ends_with(".lock")
        && !name.contains("..")
        && !name.contains("@{")
        && !name.chars().any(|character| character.is_control() || character.is_whitespace() || "~^:?*[\\".contains(character))
        && name.split('/').all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}
/// `--numstat -z` records: counts and a path, or counts, nothing, and two paths for a rename.
pub(super) fn parse_numstat(bytes: &[u8]) -> Vec<(PathBuf, Option<(u32, u32)>)> {
    let mut fields = bytes.split(|b| *b == 0);
    let mut out = Vec::new();
    while let Some(record) = fields.next() {
        let mut parts = record.splitn(3, |b| *b == b'\t');
        let (Some(adds), Some(dels), Some(name)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let number = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<u32>().ok();
        let stat = number(adds).zip(number(dels));
        let name = if name.is_empty() {
            // A rename: the old path, then the new one.
            let _ = fields.next();
            match fields.next() {
                Some(new) => new,
                None => break,
            }
        } else {
            name
        };
        out.push((path(name), stat));
    }
    out
}

/// Lines in an untracked file, when it is small enough and text.
fn line_count(file: &Path) -> Option<u32> {
    if std::fs::metadata(file).ok()?.len() > 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(file).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let lines = bytes.iter().filter(|b| **b == b'\n').count() + usize::from(bytes.last().is_some_and(|b| *b != b'\n'));
    Some(lines as u32)
}

/// One side of a file's change: HEAD → index when `staged`, index → working tree otherwise.
/// Files past this size aren't diffed in the view.
const MAX_DIFF: usize = 2 * 1024 * 1024;

/// Images past this size aren't shown side by side.
const MAX_IMAGE: usize = 32 * 1024 * 1024;

/// The format of an image file GPUI can draw, by its extension. SVGs stay
/// text, so their change reads as a diff of the markup.
fn image_format(path: &Path) -> Option<gpui::ImageFormat> {
    use gpui::ImageFormat::*;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => Png,
        "jpg" | "jpeg" => Jpeg,
        "gif" => Gif,
        "webp" => Webp,
        "bmp" => Bmp,
        "tif" | "tiff" => Tiff,
        _ => return None,
    })
}

/// A blob from the object store, as `git show` prints it: `HEAD:path` or `:path`.
fn blob(root: &Path, spec: &Path, staged_side: &str) -> Option<Vec<u8>> {
    let mut arg = OsString::from(staged_side);
    arg.push(spec.as_os_str());
    command(root).arg("show").arg(arg).output().ok().filter(|o| o.status.success()).map(|o| o.stdout)
}

/// One side of a file's change: HEAD → index when `staged`, index → working tree
/// otherwise, as the two texts.
pub fn diff(root: &Path, entry: &Entry, staged: bool) -> Result<Diff, String> {
    // A rename's old side lives at its old path.
    let before_path = entry.original.as_deref().unwrap_or(&entry.path);
    let (old, new) = if staged {
        (blob(root, before_path, "HEAD:"), blob(root, &entry.path, ":"))
    } else if entry.untracked() {
        (None, std::fs::read(root.join(&entry.path)).ok())
    } else {
        let index = if matches!(entry.index, b'R' | b'C') { &entry.path } else { before_path };
        (blob(root, index, ":"), std::fs::read(root.join(&entry.path)).ok())
    };
    if let Some(format) = image_format(&entry.path) {
        let side = |bytes: Option<Vec<u8>>| bytes.filter(|b| !b.is_empty()).map(|b| std::sync::Arc::new(gpui::Image::from_bytes(format, b)));
        let (old, new) = (side(old), side(new));
        if old.iter().chain(&new).any(|i| i.bytes.len() > MAX_IMAGE) {
            return Ok(Diff::Large);
        }
        return Ok(Diff::Image { old, new });
    }
    let (old, new) = (old.unwrap_or_default(), new.unwrap_or_default());
    if old.len() > MAX_DIFF || new.len() > MAX_DIFF {
        return Ok(Diff::Large);
    }
    let text = |bytes: Vec<u8>| (!bytes.contains(&0)).then(|| String::from_utf8(bytes).ok()).flatten();
    Ok(match (text(old), text(new)) {
        (Some(old), Some(new)) => Diff::Text { old, new },
        _ => Diff::Binary,
    })
}
/// How a line of the working file differs from HEAD, for the file view's gutter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Added,
    Modified,
    /// Lines were removed just above this one.
    RemovedAbove,
    /// Lines were removed just below this one (the file's end).
    RemovedBelow,
}

/// The commit a run of lines last changed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    /// Empty for lines not committed yet.
    pub sha: String,
    pub author: String,
    /// Seconds since the epoch.
    pub time: i64,
    pub summary: String,
}
impl Commit {
    pub fn committed(&self) -> bool {
        !self.sha.is_empty()
    }
}

/// What Git knows about an open file: each line's change since HEAD and the
/// commit that last touched it, by line.
#[derive(Clone, Debug, Default)]
pub struct FileInfo {
    pub marks: Vec<Option<Mark>>,
    pub commits: Vec<Commit>,
    /// Each line's commit, as an index into `commits`.
    pub blame: Vec<Option<usize>>,
}

/// Per-line marks for `new` against `old`, as an editor gutter shows them.
pub fn line_marks(old: &str, new: &str) -> Vec<Option<Mark>> {
    use similar::DiffOp;
    let count = new.lines().count();
    let mut marks = vec![None; count];
    for op in similar::TextDiff::from_lines(old, new).ops() {
        match *op {
            DiffOp::Equal { .. } => {}
            DiffOp::Insert { new_index, new_len, .. } => {
                marks[new_index..(new_index + new_len).min(count)].fill(Some(Mark::Added));
            }
            DiffOp::Replace { new_index, new_len, .. } => {
                marks[new_index..(new_index + new_len).min(count)].fill(Some(Mark::Modified));
            }
            DiffOp::Delete { new_index, .. } => {
                if new_index < count {
                    marks[new_index].get_or_insert(Mark::RemovedAbove);
                } else if let Some(last) = marks.last_mut() {
                    last.get_or_insert(Mark::RemovedBelow);
                }
            }
        }
    }
    marks
}

/// `blame --porcelain`: a header per line, commit details the first time a
/// commit appears, then the line itself after a tab.
fn parse_blame(bytes: &[u8]) -> (Vec<Commit>, Vec<Option<usize>>) {
    let text = String::from_utf8_lossy(bytes);
    let mut commits: Vec<Commit> = Vec::new();
    let mut blame = Vec::new();
    let mut current: Option<usize> = None;
    for line in text.lines() {
        if line.starts_with('\t') {
            blame.push(current);
            continue;
        }
        let mut words = line.splitn(2, ' ');
        let (key, value) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
        if key.len() == 40 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            let sha = if key.bytes().all(|b| b == b'0') { String::new() } else { key.to_owned() };
            current = Some(commits.iter().position(|c| c.sha == sha).unwrap_or_else(|| {
                commits.push(Commit { sha, author: String::new(), time: 0, summary: String::new() });
                commits.len() - 1
            }));
            continue;
        }
        let Some(commit) = current.map(|i| &mut commits[i]) else { continue };
        match key {
            "author" => commit.author = value.to_owned(),
            "author-time" => commit.time = value.parse().unwrap_or(0),
            "summary" => commit.summary = value.to_owned(),
            _ => {}
        }
    }
    (commits, blame)
}

/// Gutter marks and blame for a file in a working tree; `None` outside one or
/// for an ignored file.
pub fn file_info(file: &Path) -> Option<FileInfo> {
    // Git reports the top level with symlinks resolved.
    let file = &std::fs::canonicalize(file).ok()?;
    let folder = file.parent()?;
    let top = run(folder, &["rev-parse", "--show-toplevel"]).ok()?;
    let root = path(top.trim_ascii_end());
    let relative = file.strip_prefix(&root).ok()?;
    let text = std::fs::read(file).ok().filter(|b| b.len() <= MAX_DIFF && !b.contains(&0))?;
    let text = String::from_utf8(text).ok()?;
    let head = blob(&root, relative, "HEAD:").and_then(|b| String::from_utf8(b).ok());
    if head.is_none() && checked(command(&root).args(["check-ignore", "-q", "--"]).arg(relative).output()).is_ok() {
        return None;
    }
    let marks = line_marks(head.as_deref().unwrap_or(""), &text);
    let (commits, blame) = head
        .is_some()
        .then(|| checked(command(&root).args(["blame", "--porcelain", "--"]).arg(relative).output()).ok())
        .flatten()
        .map(|out| parse_blame(&out))
        .unwrap_or_default();
    Some(FileInfo { marks, commits, blame })
}

/// Blame for `text` as if it were `file`'s contents, which may differ from
/// what's on disk: a diff's old or new side. Lines HEAD doesn't have are
/// uncommitted. `None` outside a repository or for a file HEAD doesn't have.
pub fn blame_text(file: &Path, text: &str) -> Option<FileInfo> {
    use std::io::Write;
    // The file may be gone, as one a diff deletes, but its folder usually isn't.
    let folder = std::fs::canonicalize(file.parent()?).ok()?;
    let top = run(&folder, &["rev-parse", "--show-toplevel"]).ok()?;
    let root = path(top.trim_ascii_end());
    let relative = folder.join(file.file_name()?);
    let relative = relative.strip_prefix(&root).ok()?;
    let mut child = command(&root)
        .args(["blame", "--porcelain", "--contents", "-", "--"])
        .arg(relative)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let text = text.to_owned();
    // Written alongside the read, so a large file can't fill both pipes.
    let writer = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    let out = checked(child.wait_with_output()).ok()?;
    let _ = writer.join();
    let (commits, blame) = parse_blame(&out);
    Some(FileInfo { marks: Vec::new(), commits, blame })
}

pub fn operate(root: &Path, operation: Operation) -> Result<(), String> {
    match operation {
        Operation::Stage(paths) | Operation::Unstage(paths) if paths.is_empty() => return Ok(()),
        Operation::Stage(paths) => {
            checked(command(root).args(["add", "-A", "--"]).args(paths).output())?;
        }
        Operation::Unstage(paths) => {
            let has_head = run(root, &["rev-parse", "--verify", "HEAD"]).is_ok();
            let mut cmd = command(root);
            if has_head {
                cmd.args(["reset", "-q", "HEAD", "--"]);
            } else {
                cmd.args(["rm", "--cached", "-f", "-q", "--"]);
            }
            checked(cmd.args(paths).output())?;
        }
        Operation::Commit(message) if message.trim().is_empty() => {
            return Err("Enter a commit message.".into());
        }
        Operation::Commit(message) => {
            checked(command(root).arg("commit").arg("-m").arg(OsString::from(message)).output())?;
        }
        Operation::Push => {
            push(root, |_| {})?;
        }
        Operation::Pull { rebase } => {
            let mut cmd = command(root);
            cmd.env("GIT_TERMINAL_PROMPT", "0");
            cmd.arg("pull");
            if rebase {
                cmd.arg("--rebase");
            } else {
                cmd.arg("--no-rebase");
            }
            checked(cmd.output())?;
        }
        Operation::Stash { staged_only } => {
            let mode = if staged_only { "--staged" } else { "--include-untracked" };
            checked(stash_command(root).args(["stash", "push", "-q", mode]).output())?;
        }
        // `--index` puts back what was staged as staged, as it was when stashed.
        Operation::StashPop(index) => {
            checked(stash_command(root).args(["stash", "pop", "-q", "--index"]).arg(format!("stash@{{{index}}}")).output())?;
        }
        Operation::StashApply(index) => {
            checked(stash_command(root).args(["stash", "apply", "-q", "--index"]).arg(format!("stash@{{{index}}}")).output())?;
        }
        Operation::StashDrop(index) => {
            checked(stash_command(root).args(["stash", "drop", "-q"]).arg(format!("stash@{{{index}}}")).output())?;
        }
        // `--end-of-options`, so a name cannot be read as a flag.
        Operation::Switch(branch) => {
            run(root, &["switch", "-q", "--end-of-options", &branch])?;
        }
        Operation::SwitchRemote(remote) => {
            run(root, &["switch", "-q", "--track", "--end-of-options", &remote])?;
        }
        Operation::CreateBranch(name) => {
            let name = name.trim();
            if !valid_branch_name(name) {
                return Err(format!("\"{name}\" isn't a valid branch name."));
            }
            run(root, &["switch", "-q", "-c", name])?;
        }
        Operation::UndoCommit => {
            if run(root, &["rev-parse", "--verify", "-q", "HEAD~1"]).is_ok() {
                run(root, &["reset", "--soft", "-q", "HEAD~1"])?;
            } else {
                // The first commit: the branch goes back to having none, the index stays.
                run(root, &["update-ref", "-d", "HEAD"])?;
            }
        }
        Operation::CreateWorktree { path, branch, new_branch } => {
            let branch = branch.trim();
            if !valid_branch_name(branch) {
                return Err(format!("\"{branch}\" isn't a valid branch name."));
            }
            let mut cmd = command(root);
            cmd.args(["worktree", "add"]);
            if new_branch {
                cmd.args(["-b", branch]);
            }
            cmd.arg("--").arg(&path);
            if !new_branch {
                cmd.arg(branch);
            }
            checked(cmd.output())?;
        }
        Operation::RemoveWorktree { path, force } => {
            let mut cmd = command(root);
            cmd.args(["worktree", "remove"]);
            if force {
                cmd.arg("--force");
            }
            cmd.arg("--").arg(&path);
            checked(cmd.output())?;
        }
        Operation::MergeWorktree { branch } => {
            let branch = branch.trim();
            if !valid_branch_name(branch) {
                return Err(format!("\"{branch}\" isn't a valid branch name."));
            }
            run(root, &["merge", "--no-edit", "--end-of-options", branch])?;
        }
    }
    Ok(())
}

/// Capture the working tree and index into a Git tree object without
/// modifying `HEAD`, the real index, or the stash.
pub fn create_tree_checkpoint(root: &Path) -> Result<String, String> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let temp_index = std::env::temp_dir().join(format!(
        "chat-checkpoint-{}-{}.idx",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    struct TempIndexGuard(PathBuf);
    impl Drop for TempIndexGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _guard = TempIndexGuard(temp_index.clone());

    checked(
        command(root)
            .env("GIT_INDEX_FILE", &temp_index)
            .args(["add", "-A"])
            .output(),
    )?;
    let out = checked(
        command(root)
            .env("GIT_INDEX_FILE", &temp_index)
            .arg("write-tree")
            .output(),
    )?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

/// Restore the index and working tree to a previously captured tree SHA
/// without modifying `HEAD`.
pub fn restore_tree_checkpoint(root: &Path, tree_sha: &str) -> Result<(), String> {
    let sha = validate_tree_sha(tree_sha)?;
    run(root, &["read-tree", "--reset", "-u", sha])?;
    Ok(())
}

fn validate_tree_sha(tree_sha: &str) -> Result<&str, String> {
    let sha = tree_sha.trim();
    if sha.is_empty() || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("\"{sha}\" isn't a valid tree SHA."));
    }
    Ok(sha)
}

/// Compute per-file `(path, adds, dels)` stats between two Git tree SHAs without
/// modifying `HEAD`, the real index, or the working tree.
pub fn diff_tree_numstat(
    root: &Path,
    pre_sha: &str,
    post_sha: &str,
) -> Result<Vec<(PathBuf, u64, u64)>, String> {
    let pre = validate_tree_sha(pre_sha)?;
    let post = validate_tree_sha(post_sha)?;
    if pre == post {
        return Ok(Vec::new());
    }
    let out = run(root, &["diff-tree", "-r", "--numstat", "-z", pre, post])?;
    Ok(parse_numstat(&out)
        .into_iter()
        .map(|(p, stat)| {
            let (adds, dels) = stat.map_or((0, 0), |(a, d)| (a as u64, d as u64));
            (p, adds, dels)
        })
        .collect())
}

/// Read a file's contents from a Git tree SHA without touching the working tree.
/// Returns `Ok(None)` if the path did not exist in that tree, or `Err` on an
/// invalid repository, tree SHA, or path.
pub fn read_tree_file(
    root: &Path,
    tree_sha: &str,
    rel_path: &Path,
) -> Result<Option<String>, String> {
    let sha = validate_tree_sha(tree_sha)?;
    if rel_path.is_absolute()
        || rel_path.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(format!("Invalid relative tree path: {}", rel_path.display()));
    }
    run(root, &["cat-file", "-e", &format!("{sha}^{{tree}}")])?;
    let rel_str = rel_path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            std::path::Component::CurDir => None,
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if rel_str.is_empty() {
        return Ok(None);
    }
    let spec = format!("{sha}:{rel_str}");
    let output = command(root)
        .args(["show", &spec])
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
    } else {
        Ok(None)
    }
}

/// Restore the working tree to `pre_sha` using a temporary `GIT_INDEX_FILE`
/// so neither `HEAD` nor the real `.git/index` is modified, and remove any
/// newly added files or empty parent directories created after `pre_sha`.
pub fn restore_tree_checkpoint_clean(root: &Path, pre_sha: &str) -> Result<(), String> {
    let pre = validate_tree_sha(pre_sha)?;
    run(root, &["cat-file", "-e", &format!("{pre}^{{tree}}")])?;

    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let temp_index = std::env::temp_dir().join(format!(
        "chat-restore-{}-{}.idx",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    struct TempIndexGuard(PathBuf);
    impl Drop for TempIndexGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _guard = TempIndexGuard(temp_index.clone());

    checked(
        command(root)
            .env("GIT_INDEX_FILE", &temp_index)
            .args(["add", "-A"])
            .output(),
    )?;
    let post_out = checked(
        command(root)
            .env("GIT_INDEX_FILE", &temp_index)
            .arg("write-tree")
            .output(),
    )?;
    let post_sha = String::from_utf8_lossy(&post_out).trim().to_owned();
    if pre == post_sha {
        return Ok(());
    }

    checked(
        command(root)
            .env("GIT_INDEX_FILE", &temp_index)
            .args(["read-tree", "--reset", "-u", pre])
            .output(),
    )?;

    let added = run(
        root,
        &["diff-tree", "-r", "--name-only", "--diff-filter=A", "-z", pre, &post_sha],
    )?;
    for bytes in added.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let rel = path(bytes);
        if rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                ) || c.as_os_str() == ".git"
            })
        {
            continue;
        }
        let abs = root.join(&rel);
        if let Ok(meta) = abs.symlink_metadata() {
            if meta.file_type().is_dir() {
                let _ = std::fs::remove_dir(&abs);
            } else {
                let _ = std::fs::remove_file(&abs);
            }
        }
        let mut dir = abs.parent();
        while let Some(parent) = dir {
            if parent == root || !parent.starts_with(root) {
                break;
            }
            if std::fs::remove_dir(parent).is_err() {
                break;
            }
            dir = parent.parent();
        }
    }
    Ok(())
}

fn apply_patch(root: &Path, args: &[&str], patch: &str) -> Result<(), String> {
    use std::io::Write;
    let mut child = command(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(patch.as_bytes()).map_err(|e| e.to_string())?;
    }
    checked(child.wait_with_output())?;
    Ok(())
}

/// Stage a single unified-diff hunk into the index.
pub fn stage_hunk(root: &Path, patch: &str) -> Result<(), String> {
    apply_patch(root, &["apply", "--cached", "--unidiff-zero", "-"], patch)
}

/// Discard a single unified-diff hunk from the working tree.
pub fn discard_hunk(root: &Path, patch: &str) -> Result<(), String> {
    apply_patch(root, &["apply", "-R", "--unidiff-zero", "-"], patch)
}

/// Return the diff of the current branch against the merge-base with `base`.
pub fn branch_diff(root: &Path, base: &str) -> Result<String, String> {
    let base = base.trim();
    if base.is_empty() || base.starts_with('-') {
        return Err(format!("\"{base}\" isn't a valid base ref."));
    }
    let merge_base_out = run(root, &["merge-base", "HEAD", base])?;
    let merge_base = String::from_utf8_lossy(&merge_base_out).trim().to_owned();
    let diff_out = run(root, &["diff", &merge_base])?;
    Ok(String::from_utf8_lossy(&diff_out).into_owned())
}

/// Push while reporting Git's machine-readable-in-practice progress messages.
/// Both pipes are consumed concurrently: hooks and remotes are allowed to
/// write enough output to fill either pipe, so waiting for one before reading
/// the other can deadlock a push.
pub fn push(root: &Path, report: impl FnMut(PushProgress) + Send + 'static) -> Result<(), String> {
    let mut command = command(root);
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        // Progress text is parsed below; keep this subprocess' phase names stable.
        .env("LC_ALL", "C")
        .args(["push", "--progress"]);
    if run(root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).is_err() {
        let remotes = run(root, &["remote"])?;
        let remotes = String::from_utf8_lossy(&remotes);
        let remote = if remotes.lines().any(|r| r == "origin") {
            "origin"
        } else {
            remotes.lines().next().ok_or("No remote to push to.")?
        };
        command.args(["-u", remote, "HEAD"]);
    }

    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|error| error.to_string())?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let stdout_reader = std::thread::spawn(move || read_all(stdout));
    let stderr_reader = std::thread::spawn(move || read_progress(stderr, report));
    let status = child.wait().map_err(|error| error.to_string())?;
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_else(|_| "Git push progress reader stopped unexpectedly.".into());
    if status.success() {
        Ok(())
    } else {
        let message = [stderr.trim(), stdout.trim()].into_iter().find(|text| !text.is_empty()).map(str::to_owned);
        Err(message.unwrap_or_else(|| format!("Git push failed ({status}).")))
    }
}

fn read_all(mut reader: impl Read) -> String {
    let mut bytes = [0; 4096];
    let mut output = Vec::new();
    loop {
        match reader.read(&mut bytes) {
            Ok(0) | Err(_) => break,
            Ok(read) => append_push_tail(&mut output, &bytes[..read]),
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn read_progress(mut reader: impl Read, mut report: impl FnMut(PushProgress)) -> String {
    let mut bytes = [0; 4096];
    let mut line = Vec::new();
    let mut output = Vec::new();
    loop {
        let read = match reader.read(&mut bytes) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        for byte in &bytes[..read] {
            if matches!(byte, b'\r' | b'\n') {
                if !line.is_empty() {
                    let completed_line = String::from_utf8_lossy(&line).into_owned();
                    append_push_tail(&mut output, completed_line.as_bytes());
                    append_push_tail(&mut output, b"\n");
                    if let Some(progress) = parse_push_progress(&completed_line) {
                        let done = progress.percent == Some(100)
                            && matches!(progress.phase.as_str(), "Writing objects" | "Resolving deltas");
                        report(progress);
                        if done {
                            report(PushProgress {
                                phase: "Waiting for remote…".into(),
                                completed: None,
                                total: None,
                                percent: None,
                            });
                        }
                    }
                    line.clear();
                }
            } else {
                // A broken remote or hook can omit line terminators. Keep the
                // parseable start, but never let one record grow without bound.
                if line.len() < PUSH_OUTPUT_TAIL {
                    line.push(*byte);
                }
            }
        }
    }
    if !line.is_empty() {
        let line = String::from_utf8_lossy(&line).into_owned();
        append_push_tail(&mut output, line.as_bytes());
        if let Some(progress) = parse_push_progress(&line) {
            let done = progress.percent == Some(100)
                && matches!(progress.phase.as_str(), "Writing objects" | "Resolving deltas");
            report(progress);
            if done {
                report(PushProgress {
                    phase: "Waiting for remote…".into(),
                    completed: None,
                    total: None,
                    percent: None,
                });
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn append_push_tail(output: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.len() >= PUSH_OUTPUT_TAIL {
        output.clear();
        output.extend_from_slice(&bytes[bytes.len() - PUSH_OUTPUT_TAIL..]);
        return;
    }
    let overflow = output.len().saturating_add(bytes.len()).saturating_sub(PUSH_OUTPUT_TAIL);
    if overflow > 0 {
        output.drain(..overflow);
    }
    output.extend_from_slice(bytes);
}

fn parse_push_progress(line: &str) -> Option<PushProgress> {
    let line = strip_ansi(line);
    let remote = line.trim_start().starts_with("remote:");
    let line = line.trim().trim_start_matches("remote: ").trim();
    if line.eq_ignore_ascii_case("everything up-to-date") {
        return Some(PushProgress { phase: "Everything up to date".into(), completed: None, total: None, percent: None });
    }
    let Some((phase, detail)) = line.split_once(':') else {
        return remote.then(|| PushProgress {
            phase: "Finalizing on remote…".into(),
            completed: None,
            total: None,
            percent: None,
        });
    };
    let phase = phase.trim();
    if !matches!(phase, "Counting objects" | "Compressing objects" | "Writing objects" | "Receiving objects" | "Resolving deltas") {
        return remote.then(|| PushProgress {
            phase: "Finalizing on remote…".into(),
            completed: None,
            total: None,
            percent: None,
        });
    }
    let detail = detail.trim();
    let percent = detail.split('%').next().and_then(|before| {
        before.rsplit(|ch: char| !ch.is_ascii_digit()).next()?.parse().ok()
    });
    let (completed, total) = detail.split_once('(').and_then(|(_, after)| after.split_once(')')).and_then(|(fraction, _)| {
        let (done, total) = fraction.split_once('/')?;
        Some((done.trim().parse().ok()?, total.trim().parse().ok()?))
    }).map_or((None, None), |(done, total)| (Some(done), Some(total)));
    Some(PushProgress { phase: phase.into(), completed, total, percent })
}

fn strip_ansi(text: &str) -> String {
    let mut clean = String::new();
    let mut chars = text.chars();
    while let Some(character) = chars.next() {
        if character == '\x1b' && chars.next() == Some('[') {
            for character in chars.by_ref() {
                if character.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            clean.push(character);
        }
    }
    clean
}

// ── Links to the remote ─────────────────────────────────────────────────────

/// A repository's web home, from a remote URL in any of git's spellings:
/// `git@host:owner/repo.git`, `ssh://git@host:22/owner/repo`, `https://user@host/owner/repo.git`.
fn web_base(remote: &str) -> Option<String> {
    let remote = remote.trim();
    let (host, path) = if let Some((_, rest)) = remote.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        // An ssh port isn't the web one.
        let host = if remote.starts_with("http") { host } else { host.split(':').next()? };
        (host, path)
    } else {
        // scp-like: [user@]host:path
        let (authority, path) = remote.split_once(':')?;
        (authority.rsplit_once('@').map_or(authority, |(_, h)| h), path)
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() {
        return None;
    }
    // GitHub's ssh-over-https host serves the same repositories.
    let host = if host == "ssh.github.com" { "github.com" } else { host };
    Some(format!("https://{host}/{path}"))
}

/// Percent-encodes what can't sit in a URL path as is, keeping `/`.
fn encode_path(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The page showing `path` at `reference`, its lines (1-based) marked as each
/// host spells them.
fn web_url(base: &str, reference: &str, commit: bool, path: &str, lines: Option<(usize, usize)>) -> String {
    let host = base.trim_start_matches("https://").split('/').next().unwrap_or_default();
    let (reference, path) = (encode_path(reference), encode_path(path));
    let range = |first: usize, last: usize, sep: &str, again: &str| {
        if first == last { format!("{first}") } else { format!("{first}{sep}{again}{last}") }
    };
    if host.contains("gitlab") {
        let hash = lines.map(|(a, b)| format!("#L{}", range(a, b, "-", ""))).unwrap_or_default();
        format!("{base}/-/blob/{reference}/{path}{hash}")
    } else if host.contains("bitbucket") {
        let hash = lines.map(|(a, b)| format!("#lines-{}", range(a, b, ":", ""))).unwrap_or_default();
        format!("{base}/src/{reference}/{path}{hash}")
    } else if host.contains("codeberg") || host.contains("gitea") || host.contains("forgejo") {
        let kind = if commit { "commit" } else { "branch" };
        let hash = lines.map(|(a, b)| format!("#L{}", range(a, b, "-", "L"))).unwrap_or_default();
        format!("{base}/src/{kind}/{reference}/{path}{hash}")
    } else {
        // GitHub, and the many hosts that copy its layout.
        let hash = lines.map(|(a, b)| format!("#L{}", range(a, b, "-", "L"))).unwrap_or_default();
        format!("{base}/blob/{reference}/{path}{hash}")
    }
}

/// A link to `file` (and `lines`, 1-based) on its repository's remote. It
/// names the branch the remote tracks for HEAD, or — as a `permalink`, or when
/// the branch isn't on the remote — the commit HEAD is at.
pub fn remote_link(file: &Path, lines: Option<(usize, usize)>, permalink: bool) -> Result<String, String> {
    let dir = if file.is_dir() { file } else { file.parent().ok_or("No folder.")? };
    let text = |root: &Path, args: &[&str]| run(root, args).map(|out| String::from_utf8_lossy(&out).trim().to_owned());
    let root = PathBuf::from(text(dir, &["rev-parse", "--show-toplevel"]).map_err(|_| "Not in a Git repository.")?);
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let relative = canonical(file)
        .strip_prefix(canonical(&root))
        .map_err(|_| "Outside the repository.")?
        .to_string_lossy()
        .into_owned();
    // `origin/feature/x`: the remote, then its name for the branch.
    let upstream = text(&root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]).ok().filter(|u| !u.is_empty());
    let remotes = text(&root, &["remote"]).unwrap_or_default();
    let remotes: Vec<&str> = remotes.lines().collect();
    let tracked = upstream.as_deref().and_then(|u| {
        let remote = remotes.iter().filter(|r| u.starts_with(&format!("{r}/"))).max_by_key(|r| r.len())?;
        Some((remote.to_string(), u[remote.len() + 1..].to_string()))
    });
    let remote = match &tracked {
        Some((remote, _)) => remote.clone(),
        None if remotes.contains(&"origin") => "origin".into(),
        None => remotes.first().ok_or("This repository has no remote.")?.to_string(),
    };
    let url = text(&root, &["remote", "get-url", &remote])?;
    let base = web_base(&url).ok_or_else(|| format!("Can't make a web link from {url}"))?;
    let (reference, commit) = match tracked {
        Some((_, branch)) if !permalink => (branch, false),
        _ => (text(&root, &["rev-parse", "HEAD"]).map_err(|_| "Nothing has been committed yet.")?, true),
    };
    Ok(web_url(&base, &reference, commit, &relative, lines))
}

#[cfg(test)]
mod tests {
    #[test]
    fn web_links_from_remote_urls() {
        for url in [
            "git@github.com:blackmann/chat.git",
            "ssh://git@ssh.github.com:443/blackmann/chat.git",
            "https://token@github.com/blackmann/chat",
            "https://github.com/blackmann/chat.git/",
        ] {
            assert_eq!(web_base(url).as_deref(), Some("https://github.com/blackmann/chat"), "{url}");
        }
        assert_eq!(web_base("https://gitlab.example.com:8443/group/sub/repo.git").as_deref(), Some("https://gitlab.example.com:8443/group/sub/repo"));
        assert_eq!(web_base("/local/path"), None);
        let gh = "https://github.com/o/r";
        assert_eq!(web_url(gh, "main", false, "src/a b.rs", Some((3, 7))), "https://github.com/o/r/blob/main/src/a%20b.rs#L3-L7");
        assert_eq!(web_url(gh, "feat/x", false, "a.rs", Some((3, 3))), "https://github.com/o/r/blob/feat/x/a.rs#L3");
        assert_eq!(web_url("https://gitlab.com/o/r", "main", false, "a.rs", Some((3, 7))), "https://gitlab.com/o/r/-/blob/main/a.rs#L3-7");
        assert_eq!(web_url("https://bitbucket.org/o/r", "abc", true, "a.rs", Some((3, 7))), "https://bitbucket.org/o/r/src/abc/a.rs#lines-3:7");
        assert_eq!(web_url("https://codeberg.org/o/r", "abc", true, "a.rs", None), "https://codeberg.org/o/r/src/commit/abc/a.rs");
    }

    use super::*;
    struct Repo(PathBuf);
    impl Repo {
        fn new() -> Self {
            // The clock is too coarse to tell tests started together apart.
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "chat-git-{}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&root).unwrap();
            run(&root, &["init", "-q"]).unwrap();
            run(&root, &["config", "user.name", "Test"]).unwrap();
            run(&root, &["config", "user.email", "test@example.com"]).unwrap();
            run(&root, &["config", "commit.gpgsign", "false"]).unwrap();
            Self(root)
        }
        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.0.join(name), text).unwrap();
        }
        fn stage(&self, name: &str) {
            operate(&self.0, Operation::Stage(vec![name.into()])).unwrap();
        }
        fn commit(&self) {
            operate(&self.0, Operation::Commit("test".into())).unwrap();
        }
    }
    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn branch_names() {
        for valid in ["main", "feat/x", "fix-1.2", "a@b"] {
            assert!(valid_branch_name(valid), "{valid}");
        }
        for invalid in [
            "", "@", "-x", "a b", "a..b", "a~1", "a:b", "x.lock", "a/.b", "a//b", "a/", "/a", "a.",
            "a@{1}",
        ] {
            assert!(!valid_branch_name(invalid), "{invalid}");
        }
    }

    #[test]
    fn switches_and_creates_branches() {
        let repository = Repo::new();
        repository.write("a", "one\n");
        repository.stage("a");
        repository.commit();

        let first = snapshot(&repository.0).unwrap().branch;
        operate(&repository.0, Operation::CreateBranch("feat/new".into())).unwrap();
        let branch_snapshot = snapshot(&repository.0).unwrap();
        assert_eq!(branch_snapshot.branch, "feat/new");
        assert!(branch_snapshot.local_branches.contains(&first));
        assert!(branch_snapshot.local_branches.contains(&"feat/new".to_string()));
        assert!(operate(&repository.0, Operation::CreateBranch("feat/new".into())).is_err());
        assert!(operate(&repository.0, Operation::CreateBranch("bad name".into())).is_err());

        // Uncommitted changes come along only when Git can safely carry them.
        repository.write("a", "two\n");
        operate(&repository.0, Operation::Switch(first.clone())).unwrap();
        let updated = snapshot(&repository.0).unwrap();
        assert_eq!(updated.branch, first);
        assert_eq!(updated.entries.len(), 1);
        assert!(operate(&repository.0, Operation::Switch("--orphan".into())).is_err());
    }

    #[test]
    fn parses_push_progress_across_carriage_returns_and_reads_remote_states() {
        let mut updates = Vec::new();
        read_progress(
            std::io::Cursor::new(
                b"Counting objects:  12% (3/25)\rCompressing objects: 100% (25/25), done.\nWriting objects: 100% (16/16), 1.2 MiB | 1.2 MiB/s\rremote: processing updates\n"
                    .as_slice(),
            ),
            |update| updates.push(update),
        );
        assert!(updates.iter().any(|update| update.text() == "Counting objects 3/25 (12%)"));
        assert!(updates.iter().any(|update| update.text() == "Compressing objects 25/25 (100%)"));
        assert!(updates.iter().any(|update| update.text() == "Waiting for remote…"));
        assert!(updates.iter().any(|update| update.text() == "Writing objects 16/16 (100%)"));
        assert!(updates.iter().any(|update| update.text() == "Finalizing on remote…"));
        assert_eq!(parse_push_progress("Everything up-to-date").unwrap().text(), "Everything up to date");
    }
    #[test]
    fn push_output_keeps_a_bounded_tail() {
        let mut tail = b"first\n".to_vec();
        let mut repeated = vec![b'x'; PUSH_OUTPUT_TAIL + 32];
        repeated.extend_from_slice(b"final failure");
        append_push_tail(&mut tail, &repeated);
        assert_eq!(tail.len(), PUSH_OUTPUT_TAIL);
        assert!(String::from_utf8_lossy(&tail).ends_with("final failure"));
    }
    #[test]
    fn unterminated_push_output_is_bounded() {
        let output = read_progress(std::io::Cursor::new(vec![b'x'; PUSH_OUTPUT_TAIL + 1]), |_| {});
        assert_eq!(output.len(), PUSH_OUTPUT_TAIL);
    }
    #[test]
    fn push_streams_local_bare_remote_success_noop_and_rejection() {
        let r = Repo::new();
        let remote = r.0.join("remote.git");
        checked(Command::new("git").args(["init", "--bare", "-q"]).arg(&remote).output()).unwrap();
        run(&r.0, &["remote", "add", "origin", remote.to_str().unwrap()]).unwrap();
        r.write("a", "one\n");
        r.stage("a");
        r.commit();

        let updates = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = updates.clone();
        push(&r.0, move |update| seen.lock().unwrap().push(update)).unwrap();
        assert!(run(&r.0, &["rev-parse", "--abbrev-ref", "@{u}"]).is_ok(), "first push sets the upstream");

        let seen = updates.clone();
        push(&r.0, move |update| seen.lock().unwrap().push(update)).unwrap();
        assert!(updates.lock().unwrap().iter().any(|update| update.phase == "Everything up to date"));

        let other = r.0.join("other");
        checked(Command::new("git").args(["clone", "-q"]).arg(&remote).arg(&other).output()).unwrap();
        run(&other, &["config", "user.name", "Test"]).unwrap();
        run(&other, &["config", "user.email", "test@example.com"]).unwrap();
        std::fs::write(other.join("from-other"), "two\n").unwrap();
        run(&other, &["add", "from-other"]).unwrap();
        run(&other, &["commit", "-qm", "other"]).unwrap();
        run(&other, &["push", "-q"]).unwrap();

        r.write("from-first", "three\n");
        r.stage("from-first");
        r.commit();
        let error = push(&r.0, |_| {}).unwrap_err();
        assert!(error.contains("rejected") || error.contains("fetch first"), "{error}");
    }
    #[test]
    fn partial_staging_and_commit_preserve_worktree() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        r.write("a", "index\n");
        r.stage("a");
        r.write("a", "worktree\n");
        let s = snapshot(&r.0).unwrap();
        let e = &s.entries[0];
        assert!(e.staged() && e.unstaged());
        assert_eq!((e.staged_stat, e.unstaged_stat), (Some((1, 1)), Some((1, 1))));
        let sides = |staged| match diff(&r.0, e, staged).unwrap() {
            Diff::Text { old, new } => (old, new),
            _ => panic!("expected text"),
        };
        assert_eq!(sides(true), ("base\n".into(), "index\n".into()));
        assert_eq!(sides(false), ("index\n".into(), "worktree\n".into()));
        r.commit();
        assert_eq!(
            std::fs::read_to_string(r.0.join("a")).unwrap(),
            "worktree\n"
        );
        assert!(!snapshot(&r.0).unwrap().entries[0].staged());
    }
    #[test]
    fn image_changes_keep_both_pictures() {
        let r = Repo::new();
        // The bytes only need to be told apart: the view decodes them later.
        std::fs::write(r.0.join("logo.png"), b"\x89PNG\0before").unwrap();
        r.stage("logo.png");
        r.commit();
        std::fs::write(r.0.join("logo.png"), b"\x89PNG\0after").unwrap();
        std::fs::write(r.0.join("new.webp"), b"RIFF\0new").unwrap();
        let s = snapshot(&r.0).unwrap();
        let sides = |name: &str| {
            let e = s.entries.iter().find(|e| e.path == Path::new(name)).unwrap();
            match diff(&r.0, e, false).unwrap() {
                Diff::Image { old, new } => (old.map(|i| i.bytes.clone()), new.map(|i| (i.format, i.bytes.clone()))),
                other => panic!("expected an image, got {other:?}"),
            }
        };
        assert_eq!(sides("logo.png"), (Some(b"\x89PNG\0before".to_vec()), Some((gpui::ImageFormat::Png, b"\x89PNG\0after".to_vec()))));
        assert_eq!(sides("new.webp"), (None, Some((gpui::ImageFormat::Webp, b"RIFF\0new".to_vec()))));
    }
    #[test]
    fn unborn_unstage_literal_paths_and_rename() {
        let r = Repo::new();
        let name = ":(glob)* space\nfile";
        r.write(name, "hello\n");
        r.write("other", "untouched\n");
        r.stage(name);
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.entries.iter().filter(|e| e.staged()).count(), 1);
        r.write(name, "edited after staging\n");
        operate(&r.0, Operation::Unstage(vec![name.into()])).unwrap();
        assert_eq!(
            std::fs::read_to_string(r.0.join(name)).unwrap(),
            "edited after staging\n"
        );
        assert!(snapshot(&r.0).unwrap().entries.iter().all(|e| !e.staged()));
        r.stage(name);
        r.commit();
        std::fs::rename(r.0.join(name), r.0.join("renamed")).unwrap();
        operate(&r.0, Operation::Stage(vec![name.into(), "renamed".into()])).unwrap();
        let s = snapshot(&r.0).unwrap();
        let e = s
            .entries
            .iter()
            .find(|e| e.path == Path::new("renamed"))
            .unwrap();
        assert_eq!(e.original.as_deref(), Some(Path::new(name)));
        r.write("renamed", "further edits\n");
        operate(&r.0, Operation::Stage(e.stage_paths())).unwrap();
        assert_eq!(
            std::fs::read_to_string(r.0.join("renamed")).unwrap(),
            "further edits\n"
        );
        operate(&r.0, Operation::Unstage(e.paths())).unwrap();
        assert!(snapshot(&r.0).unwrap().entries.iter().all(|e| !e.staged()));
    }
    #[test]
    fn deleted_and_binary_diffs() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        std::fs::remove_file(r.0.join("a")).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!(matches!(diff(&r.0, &s.entries[0], false).unwrap(), Diff::Text { old, new } if old == "base\n" && new.is_empty()));
        std::fs::write(r.0.join("binary"), [0, 1, 2]).unwrap();
        let s = snapshot(&r.0).unwrap();
        let e = s
            .entries
            .iter()
            .find(|e| e.path == Path::new("binary"))
            .unwrap();
        assert!(matches!(diff(&r.0, e, false).unwrap(), Diff::Binary));
        assert_eq!(e.unstaged_stat, None);
    }
    #[test]
    fn stats_before_the_first_commit_and_for_untracked_files() {
        let r = Repo::new();
        r.write("staged", "one\ntwo\n");
        r.stage("staged");
        r.write("loose", "a\nb\nc");
        let s = snapshot(&r.0).unwrap();
        let entry = |name: &str| s.entries.iter().find(|e| e.path == Path::new(name)).unwrap();
        assert_eq!(entry("staged").staged_stat, Some((2, 0)));
        assert_eq!(entry("loose").unstaged_stat, Some((3, 0)));
    }
    #[test]
    fn branch_unborn_named_and_detached() {
        let r = Repo::new();
        run(&r.0, &["checkout", "-q", "-b", "topic"]).unwrap();
        assert_eq!(snapshot(&r.0).unwrap().branch, "topic");
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        assert_eq!(snapshot(&r.0).unwrap().branch, "topic");
        run(&r.0, &["checkout", "-q", "--detach"]).unwrap();
        let short = run(&r.0, &["rev-parse", "--short=7", "HEAD"]).unwrap();
        assert_eq!(snapshot(&r.0).unwrap().branch.as_bytes(), short.trim_ascii());
        let s = snapshot(&r.0).unwrap();
        assert!(s.git_dir.ends_with(".git"));
    }
    #[test]
    fn undo_commit_keeps_changes_staged() {
        let r = Repo::new();
        r.write("a", "one\n");
        r.stage("a");
        r.commit();
        assert_eq!(snapshot(&r.0).unwrap().last_commit.unwrap().has_parent, false);
        r.write("a", "two\n");
        r.stage("a");
        operate(&r.0, Operation::Commit("second\n\nbody".into())).unwrap();
        let last = snapshot(&r.0).unwrap().last_commit.unwrap();
        assert_eq!((last.subject(), last.has_parent), ("second", true));
        assert!(last.message.ends_with("body"));

        operate(&r.0, Operation::UndoCommit).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.last_commit.unwrap().subject(), "test");
        assert!(s.entries[0].staged());

        // Undoing the first commit leaves the branch empty and its file staged.
        operate(&r.0, Operation::UndoCommit).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!(s.last_commit.is_none());
        assert!(s.entries[0].staged());
    }
    #[test]
    fn lists_worktrees_main_first() {
        let list = parse_worktrees(b"worktree /r\nHEAD abc\nbranch refs/heads/main\n\nworktree /r-side\nHEAD def\ndetached\n\n");
        assert_eq!(list, [Worktree { path: "/r".into(), branch: Some("main".into()) }, Worktree { path: "/r-side".into(), branch: None }]);
        let r = Repo::new();
        r.write("a", "x\n");
        r.stage("a");
        r.commit();
        run(&r.0, &["worktree", "add", "-q", "-b", "side", "side-tree"]).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.worktrees.len(), 2);
        assert_eq!(s.worktrees[1].branch.as_deref(), Some("side"));
    }
    #[test]
    fn marks_added_modified_and_removed_lines() {
        let marks = line_marks("a\nb\nc\nd\n", "a\nB\nc\nnew\n");
        assert_eq!(marks, [None, Some(Mark::Modified), None, Some(Mark::Modified)]);
        assert_eq!(line_marks("a\nb\nc\n", "a\nc\n"), [None, Some(Mark::RemovedAbove)]);
        assert_eq!(line_marks("a\nb\n", "a\n"), [Some(Mark::RemovedBelow)]);
        assert_eq!(line_marks("a\n", "a\nb\n"), [None, Some(Mark::Added)]);
    }
    #[test]
    fn file_info_blames_committed_and_uncommitted_lines() {
        let r = Repo::new();
        r.write("a", "one\ntwo\n");
        r.stage("a");
        r.commit();
        r.write("a", "one\nTWO\nthree\n");
        let info = file_info(&r.0.join("a")).unwrap();
        assert_eq!(info.marks, [None, Some(Mark::Modified), Some(Mark::Modified)]);
        let commit = |n: usize| &info.commits[info.blame[n].unwrap()];
        assert!(commit(0).committed());
        assert_eq!((commit(0).author.as_str(), commit(0).summary.as_str()), ("Test", "test"));
        assert!(!commit(1).committed() && !commit(2).committed());

        r.write("new", "x\n");
        let info = file_info(&r.0.join("new")).unwrap();
        assert_eq!(info.marks, [Some(Mark::Added)]);
        assert!(info.blame.is_empty());
    }
    #[test]
    fn blame_text_blames_given_contents() {
        let r = Repo::new();
        r.write("a", "one\ntwo\n");
        r.stage("a");
        r.commit();
        // Neither the file on disk nor HEAD: a diff's side, with a line of its own.
        r.write("a", "something else\n");
        let info = blame_text(&r.0.join("a"), "one\nnew\ntwo\n").unwrap();
        let commit = |n: usize| &info.commits[info.blame[n].unwrap()];
        assert_eq!(info.blame.len(), 3);
        assert!(commit(0).committed() && commit(2).committed());
        assert!(!commit(1).committed());
        // A deleted file's old side still blames, from its folder.
        std::fs::remove_file(r.0.join("a")).unwrap();
        assert!(blame_text(&r.0.join("a"), "one\ntwo\n").unwrap().commits[0].committed());
    }
    #[test]
    fn status_reads_upstream_and_ahead() {
        let status = parse_status(b"# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -0\0");
        assert_eq!((status.upstream.as_deref(), status.ahead), (Some("origin/main"), 2));
    }
    #[test]
    fn parses_stash_list() {
        let out = b"stash@{0}\x1fOn main: half done\x1f2 minutes ago\nstash@{1}\x1fWIP on feature/x: 1a2b3c4 Fix it\x1f3 days ago\n";
        let stashes = parse_stashes(out);
        assert_eq!(stashes.len(), 2);
        assert_eq!((stashes[0].index, stashes[0].message.as_str(), stashes[0].branch.as_deref()), (0, "half done", Some("main")));
        assert_eq!((stashes[1].index, stashes[1].message.as_str(), stashes[1].branch.as_deref()), (1, "Fix it", Some("feature/x")));
        assert_eq!(stashes[1].when, "3 days ago");
    }
    #[test]
    fn stash_pop_apply_and_drop() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        r.write("a", "staged\n");
        r.stage("a");
        r.write("new", "untracked\n");
        operate(&r.0, Operation::Stash { staged_only: false }).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!(s.entries.is_empty(), "everything, untracked files too, is put aside");
        assert_eq!(s.stashes.len(), 1);
        operate(&r.0, Operation::StashApply(0)).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.stashes.len(), 1, "apply keeps the stash");
        assert!(s.entries.iter().any(|e| e.path == Path::new("a") && e.staged()), "staged changes come back staged");
        assert!(s.entries.iter().any(|e| e.untracked()));
        // A different change, or Git, within the same second, makes the same stash commit and adds no entry.
        r.write("a", "second\n");
        operate(&r.0, Operation::Stash { staged_only: false }).unwrap();
        assert_eq!(snapshot(&r.0).unwrap().stashes.len(), 2);
        operate(&r.0, Operation::StashDrop(1)).unwrap();
        operate(&r.0, Operation::StashPop(0)).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert!(s.stashes.is_empty() && !s.entries.is_empty());
    }
    #[test]
    fn stash_staged_only_leaves_the_rest() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.write("b", "base\n");
        r.stage("a");
        r.stage("b");
        r.commit();
        r.write("a", "staged\n");
        r.stage("a");
        r.write("b", "unstaged\n");
        operate(&r.0, Operation::Stash { staged_only: true }).unwrap();
        let s = snapshot(&r.0).unwrap();
        assert_eq!(s.entries.len(), 1);
        assert_eq!(s.entries[0].path, Path::new("b"));
        assert_eq!(std::fs::read_to_string(r.0.join("a")).unwrap(), "base\n");
    }

    #[test]
    fn tree_checkpoint_captures_and_restores_working_tree_without_touching_head() {
        let r = Repo::new();
        r.write("a", "one\n");
        r.stage("a");
        r.commit();
        let head_before = String::from_utf8_lossy(&run(&r.0, &["rev-parse", "HEAD"]).unwrap())
            .trim()
            .to_owned();

        r.write("a", "two\n");
        r.write("b", "untracked\n");
        let tree = create_tree_checkpoint(&r.0).unwrap();
        assert!(!tree.is_empty());
        // Working tree + real index + HEAD must remain untouched by checkpoint creation.
        assert_eq!(
            String::from_utf8_lossy(&run(&r.0, &["rev-parse", "HEAD"]).unwrap()).trim(),
            head_before
        );
        assert!(snapshot(&r.0).unwrap().entries.iter().any(|e| e.untracked() && e.path == Path::new("b")));

        // Mutate working tree after checkpoint, then restore.
        r.write("a", "three\n");
        std::fs::remove_file(r.0.join("b")).unwrap();
        restore_tree_checkpoint(&r.0, &tree).unwrap();
        assert_eq!(std::fs::read_to_string(r.0.join("a")).unwrap(), "two\n");
        assert_eq!(std::fs::read_to_string(r.0.join("b")).unwrap(), "untracked\n");
        assert_eq!(
            String::from_utf8_lossy(&run(&r.0, &["rev-parse", "HEAD"]).unwrap()).trim(),
            head_before
        );
    }

    #[test]
    fn stage_and_discard_hunk_apply_patches() {
        let r = Repo::new();
        r.write("a", "line1\nline2\nline3\nline4\nline5\n");
        r.stage("a");
        r.commit();

        r.write("a", "line1-mod\nline2\nline3\nline4\nline5-mod\n");
        let patch1 = "\
--- a/a
+++ b/a
@@ -1 +1 @@
-line1
+line1-mod
";
        stage_hunk(&r.0, patch1).unwrap();
        let diff_staged = String::from_utf8_lossy(&run(&r.0, &["diff", "--cached"]).unwrap()).into_owned();
        assert!(diff_staged.contains("+line1-mod"));
        assert!(!diff_staged.contains("+line5-mod"));

        let patch2 = "\
--- a/a
+++ b/a
@@ -5 +5 @@
-line5
+line5-mod
";
        discard_hunk(&r.0, patch2).unwrap();
        assert_eq!(
            std::fs::read_to_string(r.0.join("a")).unwrap(),
            "line1-mod\nline2\nline3\nline4\nline5\n"
        );
    }

    #[test]
    fn worktree_create_merge_and_remove_and_branch_diff() {
        let r = Repo::new();
        r.write("a", "base\n");
        r.stage("a");
        r.commit();
        let main_branch = snapshot(&r.0).unwrap().branch;

        let wt_dir = r.0.parent().unwrap().join(format!(
            "chat-wt-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        operate(
            &r.0,
            Operation::CreateWorktree {
                path: wt_dir.clone(),
                branch: "feat/wt".into(),
                new_branch: true,
            },
        )
        .unwrap();
        assert!(wt_dir.join("a").exists());

        std::fs::write(wt_dir.join("b"), "from worktree\n").unwrap();
        operate(&wt_dir, Operation::Stage(vec!["b".into()])).unwrap();
        operate(&wt_dir, Operation::Commit("wt commit".into())).unwrap();

        let bdiff = branch_diff(&wt_dir, &main_branch).unwrap();
        assert!(bdiff.contains("from worktree"));

        operate(&r.0, Operation::MergeWorktree { branch: "feat/wt".into() }).unwrap();
        assert_eq!(std::fs::read_to_string(r.0.join("b")).unwrap(), "from worktree\n");

        operate(
            &r.0,
            Operation::RemoveWorktree {
                path: wt_dir.clone(),
                force: false,
            },
        )
        .unwrap();
        assert!(!wt_dir.exists());
    }

    #[test]
    fn diff_tree_numstat_read_tree_file_and_clean_restore() {
        let r = Repo::new();
        r.write("a.txt", "one\ntwo\n");
        std::fs::create_dir_all(r.0.join("sub")).unwrap();
        r.write("sub/keep.txt", "keep\n");
        r.stage("a.txt");
        r.stage("sub/keep.txt");
        r.commit();
        let head_before = String::from_utf8_lossy(&run(&r.0, &["rev-parse", "HEAD"]).unwrap())
            .trim()
            .to_owned();

        let pre = create_tree_checkpoint(&r.0).unwrap();
        assert_eq!(diff_tree_numstat(&r.0, &pre, &pre).unwrap(), Vec::new());

        // Simulate agent turn: modify tracked file, add new nested file and binary file.
        r.write("a.txt", "one\nTWO\nthree\n");
        std::fs::create_dir_all(r.0.join("new_dir/nested")).unwrap();
        r.write("new_dir/nested/created.rs", "fn hi() {}\nfn bye() {}\n");
        std::fs::write(r.0.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
        let post = create_tree_checkpoint(&r.0).unwrap();

        let stats = diff_tree_numstat(&r.0, &pre, &post).unwrap();
        assert_eq!(stats.len(), 3);
        assert!(stats.contains(&(PathBuf::from("a.txt"), 2, 1)));
        assert!(stats.contains(&(PathBuf::from("new_dir/nested/created.rs"), 2, 0)));
        assert!(stats.contains(&(PathBuf::from("blob.bin"), 0, 0)));

        assert_eq!(read_tree_file(&r.0, &pre, Path::new("a.txt")).unwrap().as_deref(), Some("one\ntwo\n"));
        assert_eq!(read_tree_file(&r.0, &pre, Path::new("new_dir/nested/created.rs")).unwrap(), None);
        assert_eq!(
            read_tree_file(&r.0, &post, Path::new("new_dir/nested/created.rs")).unwrap().as_deref(),
            Some("fn hi() {}\nfn bye() {}\n")
        );
        assert!(read_tree_file(&r.0, "deadbeef", Path::new("a.txt")).is_err());
        assert!(read_tree_file(&r.0, &pre, Path::new("../escape")).is_err());

        // Clean restore removes post-checkpoint added files & empty dirs without touching .git or HEAD.
        restore_tree_checkpoint_clean(&r.0, &pre).unwrap();
        assert_eq!(std::fs::read_to_string(r.0.join("a.txt")).unwrap(), "one\ntwo\n");
        assert_eq!(std::fs::read_to_string(r.0.join("sub/keep.txt")).unwrap(), "keep\n");
        assert!(!r.0.join("new_dir/nested/created.rs").exists());
        assert!(!r.0.join("new_dir").exists());
        assert!(!r.0.join("blob.bin").exists());
        assert!(r.0.join(".git").is_dir());
        assert_eq!(
            String::from_utf8_lossy(&run(&r.0, &["rev-parse", "HEAD"]).unwrap()).trim(),
            head_before
        );
    }

    #[test]
    fn clean_restore_preserves_partial_staging_and_pre_checkpoint_untracked_files() {
        let r = Repo::new();
        r.write("a.txt", "head\n");
        r.stage("a.txt");
        r.commit();

        // Set up partial staging (MM a.txt) and pre-checkpoint untracked file (?? notes.txt).
        r.write("a.txt", "staged\n");
        r.stage("a.txt");
        r.write("a.txt", "worktree-before\n");
        r.write("notes.txt", "pre-checkpoint-note\n");

        let status_before = String::from_utf8_lossy(&run(&r.0, &["status", "--porcelain"]).unwrap()).into_owned();
        assert_eq!(status_before, "MM a.txt\n?? notes.txt\n");
        let pre = create_tree_checkpoint(&r.0).unwrap();

        // Simulate agent turn modifying worktree, editing untracked notes, and creating new file.
        r.write("a.txt", "agent-mutated\n");
        r.write("notes.txt", "agent-mutated-note\n");
        std::fs::create_dir_all(r.0.join("agent_dir")).unwrap();
        r.write("agent_dir/extra.txt", "extra\n");

        restore_tree_checkpoint_clean(&r.0, &pre).unwrap();

        assert_eq!(std::fs::read_to_string(r.0.join("a.txt")).unwrap(), "worktree-before\n");
        assert_eq!(std::fs::read_to_string(r.0.join("notes.txt")).unwrap(), "pre-checkpoint-note\n");
        assert!(!r.0.join("agent_dir/extra.txt").exists());
        assert!(!r.0.join("agent_dir").exists());
        assert_eq!(
            String::from_utf8_lossy(&run(&r.0, &["show", ":a.txt"]).unwrap()),
            "staged\n"
        );
        assert_eq!(
            String::from_utf8_lossy(&run(&r.0, &["status", "--porcelain"]).unwrap()),
            status_before
        );
    }
}
