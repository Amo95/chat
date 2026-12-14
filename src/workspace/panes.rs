//! What opens beside the chat: a file, a diff, or a terminal.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{ActiveTheme, Icon, IconName};

const LINE: f32 = 20.;
/// The file header's Open with button, where its list opens.
pub(super) const OPEN_WITH: &str = "open-with";
/// Unchanged lines kept around each change in a diff.
const CONTEXT: usize = 3;

thread_local! {
    static DIFF_SIDE_BY_SIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SideBySideRow {
    Hunk(usize),
    Pair { old: Option<usize>, new: Option<usize> },
}

fn side_by_side_rows(lines: &[CachedDiffLine], start: usize) -> Vec<SideBySideRow> {
    let mut rows = Vec::new();
    let mut i = start;
    while i < lines.len() {
        match lines[i].kind {
            LineKind::Hunk => {
                rows.push(SideBySideRow::Hunk(i));
                i += 1;
            }
            LineKind::Context => {
                rows.push(SideBySideRow::Pair { old: Some(i), new: Some(i) });
                i += 1;
            }
            LineKind::Del | LineKind::Add => {
                let del_start = i;
                while i < lines.len() && lines[i].kind == LineKind::Del {
                    i += 1;
                }
                let del_end = i;
                let add_start = i;
                while i < lines.len() && lines[i].kind == LineKind::Add {
                    i += 1;
                }
                let add_end = i;
                let count = (del_end - del_start).max(add_end - add_start);
                for k in 0..count {
                    rows.push(SideBySideRow::Pair {
                        old: (del_start + k < del_end).then_some(del_start + k),
                        new: (add_start + k < add_end).then_some(add_start + k),
                    });
                }
            }
        }
    }
    rows
}

fn build_hunk_patch(rel_path: &Path, old: &str, new: &str, hunk_idx: usize) -> Option<String> {
    let lines = diff_lines(old, new);
    let hunk = lines.get(hunk_idx).filter(|l| l.kind == LineKind::Hunk)?;
    let old_raw: Vec<&str> = old.lines().collect();
    let new_raw: Vec<&str> = new.lines().collect();
    let rel = rel_path.to_string_lossy().replace('\\', "/");
    let mut out = format!("--- a/{rel}\n+++ b/{rel}\n{}\n", hunk.text);
    let mut body_len = 0usize;
    for line in &lines[hunk_idx + 1..] {
        if line.kind == LineKind::Hunk {
            break;
        }
        match line.kind {
            LineKind::Context => {
                let raw = line.old.and_then(|n| old_raw.get(n - 1).copied()).unwrap_or(&line.text);
                out.push(' ');
                out.push_str(raw);
                out.push('\n');
            }
            LineKind::Del => {
                let raw = line.old.and_then(|n| old_raw.get(n - 1).copied()).unwrap_or(&line.text);
                out.push('-');
                out.push_str(raw);
                out.push('\n');
            }
            LineKind::Add => {
                let raw = line.new.and_then(|n| new_raw.get(n - 1).copied()).unwrap_or(&line.text);
                out.push('+');
                out.push_str(raw);
                out.push('\n');
            }
            LineKind::Hunk => break,
        }
        body_len += 1;
    }
    (body_len > 0).then_some(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LineKind {
    Hunk,
    Context,
    Add,
    Del,
}

pub(super) struct DiffLine {
    pub kind: LineKind,
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub text: String,
}

/// Blame for both sides of a diff pane, and which texts it was read for.
#[derive(Clone)]
pub(super) struct DiffBlame {
    sides: (u64, u64),
    old: Option<Rc<crate::git::FileInfo>>,
    new: Option<Rc<crate::git::FileInfo>>,
}

fn hash_text(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Where a diff pane's cursor is, and what to say about who wrote that line.
pub(super) struct Cursor {
    row: usize,
    blame: Option<DiffBlame>,
    now: i64,
}

/// The pane whose lines are selected.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum LineSource {
    File(PathBuf),
    /// A file's change in the current thread.
    Diff(PathBuf),
    /// A file's change from the Git panel, staged or not.
    GitDiff(PathBuf, bool),
    /// A file's change in a commit: repository root, commit, then file path.
    Commit(PathBuf, String, PathBuf),
}

/// Whole lines selected in a file or diff pane, by row: a file's line index, or
/// a diff's row in `diff_lines`.
pub(super) struct LineSelection {
    pub source: LineSource,
    anchor: usize,
    head: usize,
    dragging: bool,
}
impl LineSelection {
    fn rows(&self) -> std::ops::RangeInclusive<usize> {
        self.anchor.min(self.head)..=self.anchor.max(self.head)
    }
}

/// The tint over selected code, as the transcript draws its selection.
fn text_tint(colors: Palette) -> Hsla {
    Hsla::from(rgb(colors.blue)).opacity(0.28)
}

/// Width of the column the line-selection controls sit in.
const GUTTER: f32 = 22.;

/// How a code view lets lines be picked: who to tell, which pane this is, and
/// the rows already picked.
type Select<'a> = (&'a WeakEntity<Workspace>, &'a LineSource, Option<std::ops::RangeInclusive<usize>>);

/// A code row, led by a gutter for picking lines: a `+` shows on hover; a click
/// picks the line, shift-click extends, and a drag from the gutter extends over
/// the rows it passes. Picked lines draw as one pill down the gutter with the
/// `+` at its top, which adds them to the chat.
fn code_row(colors: Palette, select: Option<&Select>, n: usize) -> Div {
    // Full width, so a flashed or selected line is tinted to the pane's edge.
    let line = row().w_full().h(px(LINE)).group("code-line");
    let Some((this, source, picked)) = select else {
        return line;
    };
    let span = picked.as_ref().filter(|rows| rows.contains(&n)).map(|rows| (*rows.start(), *rows.end()));
    let plus = || icon(gpui_component::IconName::Plus).size(px(11.)).text_color(rgb(colors.primary_text));
    let mark = match span {
        Some((a, b)) if a != b => {
            let (first, last) = (n == a, n == b);
            div().w(px(16.)).h_full().flex().flex_col().child(
                div()
                    .flex_1()
                    .w_full()
                    .when(first, |s| s.mt(px((LINE - 16.) / 2.)).rounded_t(px(8.)))
                    .when(last, |s| s.mb(px((LINE - 16.) / 2.)).rounded_b(px(8.)))
                    .bg(rgb(colors.blue))
                    .when(first, |s| s.child(div().h(px(16.)).flex().items_center().justify_center().child(plus()))),
            )
        }
        _ => div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(16.))
            .rounded(px(4.))
            .bg(rgb(colors.blue))
            .when(span.is_none(), |s| s.opacity(0.).group_hover("code-line", |s| s.opacity(1.)))
            .child(plus()),
    };
    let adds = span.is_some_and(|(a, _)| a == n);
    let (down, moved, up) = ((*this).clone(), (*this).clone(), (*this).clone());
    let (press_source, drag_source) = ((*source).clone(), (*source).clone());
    let gutter = div()
        .id(("code-gutter", n))
        .w(px(GUTTER))
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .child(mark)
        .when(adds, |s| s.tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("Add to chat · ⌘ ⇧ L").build(w, cx)))
        .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, window, cx| {
            down.update(cx, |s, cx| s.press_gutter(press_source.clone(), n, e.modifiers.shift, window, cx)).ok();
        });
    line.child(gutter)
        .on_mouse_move(move |e: &MouseMoveEvent, _, cx| {
            if e.pressed_button == Some(MouseButton::Left) {
                moved.update(cx, |s, cx| s.drag_line(&drag_source, n, cx)).ok();
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            up.update(cx, |s, _| {
                if let Some(lines) = &mut s.line_selection {
                    lines.dragging = false;
                }
            })
            .ok();
        })
}

/// A diff's rows as a unified diff: hunk headers and `+`/`-`/` ` lines.
fn diff_text(lines: &[DiffLine]) -> String {
    lines
        .iter()
        .map(|l| match l.kind {
            LineKind::Hunk => l.text.clone(),
            LineKind::Add => format!("+{}", l.text),
            LineKind::Del => format!("-{}", l.text),
            LineKind::Context => format!(" {}", l.text),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The line numbers `lines` cover: new-side ones, or old-side when only removals.
fn diff_span(lines: &[DiffLine]) -> Option<(usize, usize)> {
    let span = |nums: Vec<usize>| Some((*nums.iter().min()?, *nums.iter().max()?));
    span(lines.iter().filter_map(|l| l.new).collect()).or_else(|| span(lines.iter().filter_map(|l| l.old).collect()))
}

/// A unified diff of two texts, hunk by hunk.
pub(super) fn diff_lines(old: &str, new: &str) -> Vec<DiffLine> {
    use similar::ChangeTag;
    let diff = similar::TextDiff::from_lines(old, new);
    let mut lines = Vec::new();
    for group in diff.grouped_ops(CONTEXT) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        let (old_range, new_range) = (first.old_range().start..last.old_range().end, first.new_range().start..last.new_range().end);
        lines.push(DiffLine {
            kind: LineKind::Hunk,
            old: None,
            new: None,
            text: format!("@@ -{},{} +{},{} @@", old_range.start + 1, old_range.len(), new_range.start + 1, new_range.len()),
        });
        for change in group.iter().flat_map(|op| diff.iter_changes(op)) {
            lines.push(DiffLine {
                kind: match change.tag() {
                    ChangeTag::Insert => LineKind::Add,
                    ChangeTag::Delete => LineKind::Del,
                    ChangeTag::Equal => LineKind::Context,
                },
                old: change.old_index().map(|i| i + 1),
                new: change.new_index().map(|i| i + 1),
                text: syntax::expand_tabs(change.value().trim_end_matches(['\n', '\r'])),
            });
        }
    }
    lines
}

/// Where a pane's content came from: a path, and whatever belongs at the far end.
pub(super) fn pane_header(colors: Palette, glyph: impl Into<Icon>, path: &str, trailing: impl IntoElement) -> Div {
    let (name, dir) = split_path(path);
    row()
        .h(px(30.))
        .flex_shrink_0()
        .px_3()
        .gap(px(6.))
        .border_b_1()
        .border_color(rgb(colors.row_border))
        .font_family(mono())
        .text_size(px(crate::theme::mono_size()))
        .child(icon(glyph).size(px(13.)).flex_shrink_0().text_color(rgb(colors.muted)))
        // A long path gives way: its folders shrink to an ellipsis, while the
        // file's name and what's on the right stay whole.
        .child(
            row()
                .debug_selector(|| "pane-path".into())
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .when(!dir.is_empty(), |s| {
                    s.child(div().min_w_0().flex_shrink().overflow_hidden().text_ellipsis().text_color(rgb(colors.muted)).child(format!("{dir}/")))
                })
                .child(div().flex_shrink_0().child(name.to_string())),
        )
        .child(div().debug_selector(|| "pane-trailing".into()).flex_shrink_0().child(trailing))
}

/// A file's change drawn as Zed draws one: hunks of the new file with the removed
/// lines among them, a coloured bar down the gutter beside each change, line
/// numbers, syntax colours, and a quiet gap between hunks instead of `@@` lines.
#[derive(Clone, Copy)]
enum BarKind {
    Add,
    Del,
    Replace,
}

struct CachedDiffLine {
    kind: LineKind,
    old: Option<usize>,
    new: Option<usize>,
    text: SharedString,
}

struct CachedDiff {
    lines: Vec<CachedDiffLine>,
    bars: Vec<Option<BarKind>>,
    unit: usize,
    levels: Vec<u16>,
    longest: usize,
    width: f32,
}

#[derive(Clone, PartialEq, Eq)]
struct DiffCacheKey {
    source_key: String,
    old_hash: u64,
    new_hash: u64,
    old_len: usize,
    new_len: usize,
}

const DIFF_CACHE_MAX: usize = 64;

#[derive(Default)]
struct DiffCache {
    entries: std::collections::VecDeque<(DiffCacheKey, Option<Rc<CachedDiff>>)>,
}

impl DiffCache {
    fn get(&mut self, key: &DiffCacheKey) -> Option<Option<Rc<CachedDiff>>> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos).expect("matching diff cache entry");
        let val = entry.1.clone();
        self.entries.push_back(entry);
        Some(val)
    }

    fn insert(&mut self, key: DiffCacheKey, val: Option<Rc<CachedDiff>>) {
        if self.entries.len() >= DIFF_CACHE_MAX {
            self.entries.pop_front();
        }
        self.entries.push_back((key, val));
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
    }
}

thread_local! {
    static DIFF_CACHE: std::cell::RefCell<DiffCache> = std::cell::RefCell::default();
    static TREE_FILE_CACHE: std::cell::RefCell<TreeFileCache> = std::cell::RefCell::default();
}

#[derive(Clone, PartialEq, Eq)]
struct TreeFileCacheKey {
    root: PathBuf,
    tree_sha: String,
    rel_path: PathBuf,
}

const TREE_FILE_CACHE_MAX: usize = 128;

#[derive(Default)]
struct TreeFileCache {
    entries: std::collections::VecDeque<(TreeFileCacheKey, Result<Option<String>, String>)>,
}

impl TreeFileCache {
    fn get(&mut self, key: &TreeFileCacheKey) -> Option<Result<Option<String>, String>> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos).expect("matching tree file cache entry");
        let val = entry.1.clone();
        self.entries.push_back(entry);
        Some(val)
    }

    fn insert(&mut self, key: TreeFileCacheKey, val: Result<Option<String>, String>) {
        if self.entries.len() >= TREE_FILE_CACHE_MAX {
            self.entries.pop_front();
        }
        self.entries.push_back((key, val));
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
    }
}

fn clean_rel_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_matches_roots(candidate: &Path, target: &Path, roots: &[PathBuf]) -> bool {
    if candidate == target {
        return true;
    }
    let cand_clean = clean_rel_path(candidate);
    let targ_clean = clean_rel_path(target);
    if cand_clean == targ_clean {
        return true;
    }
    for root in roots {
        if candidate.is_relative() && clean_rel_path(&root.join(&cand_clean)) == targ_clean {
            return true;
        }
        if target.is_relative() && clean_rel_path(&root.join(&targ_clean)) == cand_clean {
            return true;
        }
        if let (Ok(c_rel), Ok(t_rel)) = (candidate.strip_prefix(root), target.strip_prefix(root))
            && clean_rel_path(c_rel) == clean_rel_path(t_rel)
        {
            return true;
        }
    }
    false
}

fn cached_read_tree_file(
    root: &Path,
    tree_sha: &str,
    rel_path: &Path,
) -> Result<Option<String>, String> {
    let rel_path = clean_rel_path(rel_path);
    let key = TreeFileCacheKey {
        root: root.to_path_buf(),
        tree_sha: tree_sha.to_string(),
        rel_path: rel_path.clone(),
    };
    if let Some(hit) = TREE_FILE_CACHE.with_borrow_mut(|cache| cache.get(&key)) {
        return hit;
    }
    let fetched = crate::git::read_tree_file(root, tree_sha, &rel_path);
    TREE_FILE_CACHE.with_borrow_mut(|cache| cache.insert(key, fetched.clone()));
    fetched
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedThreadDiff {
    old: Option<String>,
    new: String,
    adds: u64,
    dels: u64,
}

fn resolve_thread_diff(
    thread: &crate::model::Thread,
    roots: &[PathBuf],
    path: &Path,
) -> Option<ResolvedThreadDiff> {
    resolve_thread_diff_with(thread, roots, path, cached_read_tree_file)
}

fn resolve_thread_diff_with(
    thread: &crate::model::Thread,
    roots: &[PathBuf],
    path: &Path,
    read_tree: impl Fn(&Path, &str, &Path) -> Result<Option<String>, String>,
) -> Option<ResolvedThreadDiff> {
    if let Some(change) = thread
        .changes()
        .into_iter()
        .find(|c| path_matches_roots(&c.path, path, roots))
    {
        return Some(ResolvedThreadDiff {
            old: change.old,
            new: change.new,
            adds: change.adds as u64,
            dels: change.dels as u64,
        });
    }

    for summary in thread.turn_diffs.iter().rev() {
        let (Some(pre_tree), Some(post_tree)) = (
            summary.pre_tree.as_deref(),
            summary.post_tree.as_deref(),
        ) else {
            continue;
        };
        let candidate_roots: Vec<&PathBuf> = if path.is_absolute() {
            let mut matched: Vec<&PathBuf> = roots
                .iter()
                .filter(|r| path.strip_prefix(r).is_ok())
                .collect();
            matched.sort_by_key(|r| std::cmp::Reverse(r.components().count()));
            matched
        } else {
            roots.iter().collect()
        };
        for root in candidate_roots {
            let Some(stat) = summary.files.iter().find(|f| {
                let rel = clean_rel_path(f.path.strip_prefix(root).unwrap_or(&f.path));
                path_matches_roots(&rel, path, std::slice::from_ref(root))
            }) else {
                continue;
            };
            let rel_path = clean_rel_path(stat.path.strip_prefix(root).unwrap_or(&stat.path));
            let Ok(old_opt) = read_tree(root, pre_tree, &rel_path) else {
                continue;
            };
            let Ok(new_opt) = read_tree(root, post_tree, &rel_path) else {
                continue;
            };
            if old_opt.is_none() && new_opt.is_none() {
                continue;
            }
            return Some(ResolvedThreadDiff {
                old: old_opt,
                new: new_opt.unwrap_or_default(),
                adds: stat.adds,
                dels: stat.dels,
            });
        }
    }
    None
}

fn cached_diff(source_key: &str, old: &str, new: &str) -> Option<Rc<CachedDiff>> {
    let key = DiffCacheKey {
        source_key: source_key.to_string(),
        old_hash: hash_text(old),
        new_hash: hash_text(new),
        old_len: old.len(),
        new_len: new.len(),
    };
    DIFF_CACHE.with_borrow_mut(|cache| {
        if let Some(hit) = cache.get(&key) {
            return hit;
        }
        let computed = compute_cached_diff(old, new).map(Rc::new);
        cache.insert(key, computed.clone());
        computed
    })
}

fn compute_cached_diff(old: &str, new: &str) -> Option<CachedDiff> {
    let lines = diff_lines(old, new);
    if lines.is_empty() {
        return None;
    }
    let longest = lines.iter().map(|l| l.text.chars().count()).max().unwrap_or(0);
    // Each run of changed lines gets one bar colour: green for only added,
    // red for only removed, amber when lines were replaced.
    let mut bars = vec![None; lines.len()];
    let mut i = 0;
    while i < lines.len() {
        if matches!(lines[i].kind, LineKind::Add | LineKind::Del) {
            let start = i;
            while i < lines.len() && matches!(lines[i].kind, LineKind::Add | LineKind::Del) {
                i += 1;
            }
            let run = &lines[start..i];
            let adds = run.iter().any(|l| l.kind == LineKind::Add);
            let dels = run.iter().any(|l| l.kind == LineKind::Del);
            let kind = match (adds, dels) {
                (true, true) => BarKind::Replace,
                (true, false) => BarKind::Add,
                _ => BarKind::Del,
            };
            bars[start..i].fill(Some(kind));
        } else {
            i += 1;
        }
    }
    let text_refs: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    let (unit, levels) = syntax::indent_guides(&text_refs);
    let width = lines.iter().filter_map(|l| l.new.or(l.old)).max().unwrap_or(1).to_string().len() as f32 * 8. + 20.;
    let lines = lines
        .into_iter()
        .map(|l| CachedDiffLine {
            kind: l.kind,
            old: l.old,
            new: l.new,
            text: SharedString::from(l.text),
        })
        .collect();
    Some(CachedDiff { lines, bars, unit, levels, longest, width })
}

/// Vertical indent guides for one code row: how many, the gap between them
/// (an indent step in pixels), and their colour.
#[derive(Clone, Copy)]
struct Guides {
    count: u16,
    step: Pixels,
    color: Hsla,
}

impl Guides {
    /// A code view's guide spacing and colour; each row then sets its own count.
    fn new(colors: Palette, window: &Window, unit: usize) -> Self {
        Self { count: 0, step: glyph_width(window) * unit as f32, color: rgb(colors.row_border).into() }
    }

    fn at(self, count: u16) -> Self {
        // With guides turned off, every row has none.
        Self { count: if syntax::show_guides() { count } else { 0 }, ..self }
    }
}

/// The width of one character in the code font.
pub(super) fn glyph_width(window: &Window) -> Pixels {
    text_width_in(window, "0000000000", crate::theme::mono_size(), mono()) / 10.
}

/// Who to tell when a line's code is clicked or hovered, which pane and row
/// it is, and the line as shown.
struct Pick {
    this: WeakEntity<Workspace>,
    source: LineSource,
    line: SharedString,
    row: usize,
    /// The word under the pointer here is a link (⌘ held).
    linked: bool,
    /// Text selected in the pane.
    text: select::Shared,
    tint: Hsla,
}

/// The marks code views draw over their lines: the picked symbol and the link
/// under the pointer while ⌘ is held.
pub(super) struct Decor<'a> {
    pub symbol: Option<&'a symbols::SymbolMark>,
    pub link: Option<&'a super::lsp::Link>,
}
impl Decor<'_> {
    fn row(&self, source: &LineSource, row: usize) -> symbols::RowMarks<'_> {
        let mut marks = self.symbol.map(|s| s.row(source, row)).unwrap_or_default();
        marks.link = self.link.filter(|l| &l.source == source && l.row == row).map(|l| l.range.clone());
        marks
    }
}

pub(super) fn tints(colors: Palette) -> symbols::Tints {
    symbols::Tints {
        read: Hsla::from(rgb(colors.blue)).opacity(if colors.dark { 0.24 } else { 0.18 }),
        write: Hsla::from(rgb(colors.amber)).opacity(if colors.dark { 0.28 } else { 0.24 }),
        link: rgb(colors.blue).into(),
    }
}

/// A line's code, shifted left by how far the view has scrolled sideways and
/// clipped at the gutter, which stays put. Indent guides scroll with the code.
/// A plain click on a word picks it, anywhere else lets it go; ⌘-click goes to
/// its definition and ⌘⇧-click lists its references. Resting on a word shows
/// what the server knows about it.
fn code_cell(offset: Pixels, text: StyledText, guides: Guides, pick: Option<Pick>, after: Option<AnyElement>) -> Stateful<Div> {
    let lines = (0..guides.count).map(|k| {
        div().absolute().top_0().bottom_0().left(guides.step * k as f32).w(px(1.)).bg(guides.color)
    });
    let layout = text.layout().clone();
    let id = pick.as_ref().map_or(0, |p| p.row);
    let text = match &pick {
        Some(p) => select::selectable(&p.text, (p.row, 0), layout.clone(), p.line.clone(), text.into_any_element(), p.tint)
            .cursor(!p.linked)
            .into_any_element(),
        None => text.into_any_element(),
    };
    div()
        .id(("code-cell", id))
        .flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .items_center()
        .overflow_hidden()
        .when_some(pick, |s, pick| {
            let s = s.when(pick.linked, |s| s.cursor_pointer());
            let pick = Rc::new(pick);
            let (down, moved, left) = (pick.clone(), pick.clone(), pick);
            let (l1, l2) = (layout.clone(), layout);
            s.on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, window, cx| {
                let at = l1.index_for_position(e.position).ok();
                let Pick { this, source, line, row, .. } = &*down;
                let m = e.modifiers;
                let (source, row) = (source.clone(), *row);
                this.update(cx, |s, cx| {
                    s.place_cursor(&source, row, cx);
                    if !m.platform {
                        s.press_text(&source, e.position, e.click_count, m.shift, window, cx);
                    }
                    match (m.platform, m.shift, m.alt || m.control) {
                    (true, true, false) => s.find_references_at(source, row, line, at, e.position, window, cx),
                    (true, false, false) => s.go_to_definition_at(source, row, line, at, e.position, window, cx),
                    (false, false, false) => s.pick_symbol(source, row, line, at, e.position, window, cx),
                    _ => {}
                    }
                })
                .ok();
            })
            .on_mouse_move(move |e: &MouseMoveEvent, _, cx| {
                // The text hasn't been laid out yet on the frame it first shows.
                let at = l2.index_for_position(e.position).ok();
                let Pick { this, source, line, row, text, .. } = &*moved;
                if text.borrow().dragging {
                    return;
                }
                this.update(cx, |s, cx| s.hover_code(source, *row, line, at, e.modifiers.platform, e.position, cx)).ok();
            })
            .on_hover(move |hovered: &bool, _, cx| {
                if !*hovered {
                    let Pick { this, source, row, .. } = &*left;
                    this.update(cx, |s, cx| s.leave_code(source, *row, cx)).ok();
                }
            })
        })
        .child(
        div()
            .relative()
            .h_full()
            .flex()
            .items_center()
            .flex_shrink_0()
            .whitespace_nowrap()
            .pr_4()
            .ml(-offset)
            // Where a row's code starts, for tests that point at words.
            .debug_selector(move || format!("code:{id}"))
            .children(lines)
            .child(text)
            .children(after),
    )
}

/// How far a code view has scrolled sideways, how wide its longest line is, and
/// how much room its code has: enough to keep the scroll in bounds.
#[derive(Clone, Default)]
pub(super) struct Sideways {
    offset: Pixels,
    content: Pixels,
    viewport: Pixels,
    /// Up-and-down scroll of a view that has no handle of its own, for its scrollbar.
    scroll: UniformListScrollHandle,
    /// The axis the current trackpad swipe is held to.
    axis: Option<Axis>,
    /// Where a drag on the sideways scrollbar began, and the offset then.
    drag: Option<(Pixels, Pixels)>,
    hover: bool,
}

impl Sideways {
    fn max(&self) -> Pixels {
        (self.content - self.viewport).max(px(0.))
    }

    /// The sideways scrollbar's thumb within `track`, when there is anywhere to scroll.
    fn thumb(&self, track: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
        let max = self.max();
        if max <= px(0.) || self.content <= px(0.) {
            return None;
        }
        let width = (track.size.width * (self.viewport / self.content)).max(px(24.)).min(track.size.width);
        let left = track.left() + (track.size.width - width) * (self.offset / max);
        Some(Bounds::new(point(left, track.top() + px(2.)), size(width, track.size.height - px(4.))))
    }
}

/// Where a code view's sideways scrollbar runs: along the bottom, right of the
/// line numbers and clear of the up-and-down scrollbar.
fn sideways_track(bounds: Bounds<Pixels>, gutter: f32) -> Bounds<Pixels> {
    let left = bounds.left() + px(gutter);
    let right = bounds.right() - px(12.);
    Bounds::new(point(left, bounds.bottom() - px(10.)), size((right - left).max(px(0.)), px(10.)))
}

/// Who last changed a file's line and when, written after the code of the
/// line the cursor is on; hovering shows the commit.
fn blame_note(colors: Palette, git: &crate::git::FileInfo, i: usize, now: i64) -> Option<AnyElement> {
    let commit = &git.commits[(*git.blame.get(i)?)?];
    let (who, tip) = if commit.committed() {
        let date = chrono::DateTime::from_timestamp(commit.time, 0).map(|d| d.format("%b %-d, %Y").to_string()).unwrap_or_default();
        (
            format!("{}, {}", commit.author, ago(now - commit.time)),
            format!("{} · {} · {}\n{}", &commit.sha[..7.min(commit.sha.len())], commit.author, date, commit.summary),
        )
    } else {
        ("You, not committed yet".to_owned(), "Not committed yet".to_owned())
    };
    Some(
        row()
            .id(("blame", i))
            .ml(px(48.))
            .gap_1()
            .flex_shrink_0()
            .text_color(rgb(colors.quiet))
            .hover(|s| s.text_color(rgb(colors.muted)))
            .child(icon(Glyph::Branch).size(px(12.)))
            .child(who)
            .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx))
            .into_any_element(),
    )
}

fn diag_note(colors: Palette, severity: lsp_types::DiagnosticSeverity, message: &str) -> AnyElement {
    let (hue, tint, label_prefix) = if severity == lsp_types::DiagnosticSeverity::ERROR {
        (colors.red, colors.red_tint, "error")
    } else {
        (colors.amber, colors.amber_tint, "warning")
    };
    row()
        .ml(px(24.))
        .px(px(6.))
        .py(px(1.))
        .gap_1()
        .rounded(px(4.))
        .flex_shrink_0()
        .bg(rgb(tint))
        .font_family(crate::theme::ui_font())
        .text_size(px(crate::theme::scaled_ui(11.)))
        .text_color(rgb(hue))
        .child(format!("{label_prefix}: {message}"))
        .into_any_element()
}

/// A span of seconds as a short "how long ago".
pub(super) fn ago(seconds: i64) -> String {
    let (minute, hour, day) = (60, 3600, 86400);
    match seconds.max(0) {
        s if s < hour => format!("{} min ago", (s / minute).max(1)),
        s if s < day => format!("{} hr ago", s / hour),
        s if s < 2 * day => "yesterday".to_owned(),
        s if s < 30 * day => format!("{} days ago", s / day),
        s if s < 365 * day => format!("{} mo ago", s / (30 * day)),
        s => format!("{} yr ago", s / (365 * day)),
    }
}

/// The bar beside a file's line numbers marking its change since HEAD: green
/// for added, amber for changed, and a red notch where lines were removed.
fn change_bar(colors: Palette, mark: Option<crate::git::Mark>) -> Div {
    use crate::git::Mark;
    let notch = || div().absolute().left(px(-2.)).w(px(7.)).h(px(2.)).bg(rgb(colors.red));
    div()
        .relative()
        .w(px(3.))
        .h_full()
        .mr(px(10.))
        .flex_shrink_0()
        .when_some(mark, |s, mark| match mark {
            Mark::Added => s.bg(rgb(colors.green)),
            Mark::Modified => s.bg(rgb(colors.amber)),
            Mark::RemovedAbove => s.child(notch().top_0()),
            Mark::RemovedBelow => s.child(notch().bottom_0()),
        })
}

fn number(colors: Palette, n: Option<usize>, width: f32) -> Div {
    div()
        .w(px(width))
        .flex_shrink_0()
        .text_right()
        .text_color(rgb(colors.quiet))
        .child(n.map(|n| n.to_string()).unwrap_or_default())
}

impl Workspace {
    /// A path as headers show it: from its project root, or from home (`~/…`)
    /// when it's outside the project, such as a library's source.
    pub(super) fn relative(&self, path: &Path) -> String {
        let relative = self.current_project().relative(path);
        if relative.is_absolute() { crate::model::tilde(&relative) } else { relative.to_string_lossy().into_owned() }
    }

    pub(super) fn file_view(&self, path: PathBuf, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        if let Some(media) = self.media.get(&path) {
            return self.media_view(&path, media, cx);
        }
        let relative = self.relative(&path);
        let file = match self.files.get(&path) {
            Some(Ok(file)) => file.clone(),
            Some(Err(why)) => return empty(colors, Glyph::FileText, relative, why.clone()).into_any_element(),
            None => return empty(colors, Glyph::FileText, relative, "This file is no longer open.").into_any_element(),
        };
        let copy_id: ElementId = SharedString::from(format!("copy-file-contents-{}", path.display())).into();
        let copied = md::recently_copied(&copy_id);
        let file_for_copy = file.clone();
        let diff_roots = self.diff_roots();
        let edited = self
            .current_thread()
            .is_some_and(|t| t.changes().iter().any(|c| path_matches_roots(&c.path, &path, &diff_roots)));
        let count = file.lines.len();
        let key = SharedString::from(format!("file-{}", path.display()));
        let offset = self.sideways_offset(&key);
        let longest = file.lines.get(file.longest).map_or(0, |l| l.chars().count());
        let source = LineSource::File(path.clone());
        let selected = self.selected_rows(&source);
        let this = cx.weak_entity();
        let flash = self.flash.as_ref().filter(|f| f.path == path).map(|f| (f.rows.clone(), f.strength())).filter(|(_, k)| *k > 0.);
        if flash.is_some() {
            window.request_animation_frame();
        }
        let scroll = self.file_scroll.get(&path).cloned().unwrap_or_default();
        let guides = Guides::new(colors, window, file.guides.0);
        let symbol = self.symbol.clone();
        let link = self.servers.link.clone();
        let tints = tints(colors);
        let git = self.file_git.get(&path).cloned();
        let has_blame = git.as_ref().is_some_and(|g| !g.blame.is_empty());
        let cursor = self.cursor_line.get(&source).copied();
        let blame = git.clone().filter(|_| has_blame && self.show_blame).zip(cursor);
        let now = chrono::Utc::now().timestamp();
        let code_text = self.code_text_for(&source);
        let file_path = path.clone();
        let mut diag_by_line: HashMap<usize, (lsp_types::DiagnosticSeverity, String)> = HashMap::new();
        for diag in self.diagnostics_for_path(&path) {
            let sev = match diag.severity {
                Some(lsp_types::DiagnosticSeverity::ERROR) => lsp_types::DiagnosticSeverity::ERROR,
                Some(lsp_types::DiagnosticSeverity::WARNING) => lsp_types::DiagnosticSeverity::WARNING,
                _ => continue,
            };
            let line_idx = diag.range.start.line as usize;
            let msg = diag.message.lines().next().unwrap_or("").trim().to_string();
            match diag_by_line.get_mut(&line_idx) {
                Some((existing_sev, existing_msg)) => {
                    if sev == lsp_types::DiagnosticSeverity::ERROR && *existing_sev != lsp_types::DiagnosticSeverity::ERROR {
                        *existing_sev = sev;
                        *existing_msg = msg;
                    } else if !msg.is_empty() && !existing_msg.contains(&msg) {
                        existing_msg.push_str("; ");
                        existing_msg.push_str(&msg);
                    }
                }
                None => {
                    diag_by_line.insert(line_idx, (sev, msg));
                }
            }
        }
        // Only the lines on screen are built, so long files stay cheap.
        let list = uniform_list(key.clone(), count, move |range, _, _| {
            // Rows paint themselves back in; ones scrolled away must not answer the pointer.
            code_text.borrow_mut().forget_layout();
            range
                .map(|i| {
                    let line = file.lines[i].clone();
                    let marks = file.highlights.as_ref().and_then(|h| h.line(colors.dark, i)).cloned().unwrap_or_default();
                    let decor = Decor { symbol: symbol.as_ref(), link: link.as_ref() };
                    let row_marks = decor.row(&source, i);
                    let linked = row_marks.link.is_some();
                    let marks = symbols::overlay(marks, &line, row_marks, tints);
                    let pick = Pick { this: this.clone(), source: source.clone(), line: line.clone(), row: i, linked, text: code_text.clone(), tint: text_tint(colors) };
                    let diag = diag_by_line.get(&i).cloned();
                    let is_selected = selected.as_ref().is_some_and(|rows| rows.contains(&i));
                    let show_diag_inline = (cursor == Some(i) || is_selected) && diag.is_some();
                    let blame_el = blame.as_ref().filter(|(_, at)| *at == i).and_then(|(g, _)| blame_note(colors, g, i, now));
                    let after_el = match (show_diag_inline.then(|| diag.clone()).flatten(), blame_el) {
                        (Some((sev, msg)), Some(b)) => Some(
                            row()
                                .gap_3()
                                .items_center()
                                .child(diag_note(colors, sev, &msg))
                                .child(b)
                                .into_any_element(),
                        ),
                        (Some((sev, msg)), None) => Some(diag_note(colors, sev, &msg)),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    code_row(colors, Some(&(&this, &source, selected.clone())), i)
                        .when_some(diag.as_ref(), |s, (sev, _)| {
                            let hue = if *sev == lsp_types::DiagnosticSeverity::ERROR { colors.red } else { colors.amber };
                            s.bg(Hsla::from(rgb(hue)).opacity(0.08))
                        })
                        .when_some(flash.as_ref().filter(|(rows, _)| rows.contains(&i)), |s, (_, k)| {
                            s.bg(Hsla::from(rgb(colors.amber)).opacity(0.22 * k))
                        })
                        .when(cursor == Some(i), |s| s.bg(rgb(colors.hover)))
                        .on_mouse_down(MouseButton::Right, {
                            let (this, path, selected) = (this.clone(), file_path.clone(), selected.clone());
                            move |e: &MouseDownEvent, window, cx| {
                                // The lines picked, when the press is on them; else this one.
                                let rows = selected.clone().filter(|rows| rows.contains(&i)).unwrap_or(i..=i);
                                let lines = (rows.start() + 1, rows.end() + 1);
                                this.update(cx, |s, cx| s.code_menu(path.clone(), lines, e.position, window, cx)).ok();
                            }
                        })
                        .when(is_selected, |s| s.bg(rgb(colors.selected)))
                        .child(
                            div()
                                .w(px(3.))
                                .h_full()
                                .flex_shrink_0()
                                .when_some(diag.as_ref(), |s, (sev, _)| {
                                    let hue = if *sev == lsp_types::DiagnosticSeverity::ERROR { colors.red } else { colors.amber };
                                    s.bg(rgb(hue))
                                }),
                        )
                        .child(number(colors, Some(i + 1), 44.).mr_2())
                        .child(change_bar(colors, git.as_ref().and_then(|g| g.marks.get(i).copied().flatten())))
                        .child(
                            code_cell(
                                offset,
                                StyledText::new(line).with_highlights(marks),
                                guides.at(file.guides.1[i]),
                                Some(pick),
                                after_el,
                            )
                                .text_color(rgb(colors.code)),
                        )
                })
                .collect()
        })
        .track_scroll(scroll.clone())
        .size_full()
        .py_2()
        .font_family(mono())
        .text_size(px(crate::theme::mono_size()));
        col()
            .size_full()
            .child(pane_header(
                colors,
                Glyph::FileCode,
                &relative,
                row()
                    .gap_2()
                    .font_family(crate::theme::ui_font())
                    .when(edited, |s| s.child(pill("Edited in this thread", colors.amber, colors.amber_tint)))
                    .when_some(self.lsp_badge(&path), |s, badge| {
                        let text = if badge.warn {
                            pill(badge.text, colors.amber, colors.amber_tint)
                        } else {
                            label(colors, badge.text)
                        };
                        let tip = badge.tooltip;
                        s.child(
                            div()
                                .id("lsp-badge")
                                .child(text)
                                .when_some(tip, |s, tip| s.tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx))),
                        )
                    })
                    .child(label(colors, format!("{count} lines")))
                    .child(
                        compact_icon_button(
                            colors,
                            copy_id.clone(),
                            if copied { IconName::Check } else { IconName::Copy },
                            if copied { "Copied file contents" } else { "Copy file contents" },
                        )
                        .debug_selector(|| "copy-file-contents".into())
                        .when(copied, |s| s.text_color(rgb(colors.green)))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(file_for_copy.text.clone()));
                            md::mark_copied(copy_id.clone(), cx);
                        })),
                    )
                    .child(self.open_with_button(&path, cx))
                    .when(has_blame, |s| {
                        s.child(
                            toggle(colors, "file-blame", Glyph::Branch, "Blame", self.show_blame)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.show_blame = !s.show_blame;
                                    cx.notify();
                                })),
                        )
                    }),
            ))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.scroll_sideways(key, longest, GUTTER + 65., window, list, cx))
                    .slim_vertical_scrollbar(&scroll)
                    .on_mouse_move(cx.listener(Self::drag_text))
                    .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, cx| s.release_text(cx)))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, cx| s.release_text(cx))),
            )
            .into_any_element()
    }

    /// The header's way out to another editor: a list of the installed ones.
    fn open_with_button(&self, path: &Path, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let trigger = row()
            .id(OPEN_WITH)
            .debug_selector(|| OPEN_WITH.into())
            .h(px(22.))
            .px(px(6.))
            .gap(px(4.))
            .rounded(px(4.))
            .cursor_pointer()
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.muted))
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .child(icon(IconName::ExternalLink).size(px(13.)))
            .child("Open with")
            .child(icon(IconName::ChevronDown).size(px(12.)));
        let path = path.to_path_buf();
        self.popover_trigger(OPEN_WITH, trigger, Corner::TopRight, 220., None, move |s, _, _| {
            super::chrome::open_with_entries(&s.editors, &path, false)
        }, cx)
    }

    pub(super) fn sideways_offset(&self, key: &SharedString) -> Pixels {
        self.sideways.borrow().get(key).map_or(px(0.), |s| s.offset)
    }

    /// Wrap a code view whose lines are drawn with `code_cell`: sideways scrolling
    /// over it shifts the code and leaves the line numbers where they are.
    fn scroll_sideways(&self, key: SharedString, longest: usize, gutter: f32, window: &Window, view: impl IntoElement, cx: &mut Context<Self>) -> Div {
        let glyph = glyph_width(window);
        let content = glyph * longest as f32 + px(16.);
        self.sideways.borrow_mut().entry(key.clone()).or_default().content = content;
        let store = self.sideways.clone();
        let view_id = cx.entity_id();
        let theme = cx.theme();
        let (thumb, thumb_hover) = (theme.scrollbar_thumb, theme.scrollbar_thumb_hover);
        div().relative().size_full().child(view).child(
            canvas(
                {
                    let store = store.clone();
                    let key = key.clone();
                    move |bounds, window, _| {
                        let mut all = store.borrow_mut();
                        let s = all.entry(key).or_default();
                        s.viewport = bounds.size.width - px(gutter);
                        s.offset = s.offset.min(s.max());
                        window.insert_hitbox(bounds, HitboxBehavior::Normal)
                    }
                },
                move |bounds, hitbox, window, _| {
                    let track = sideways_track(bounds, gutter);
                    if let Some(bar) = store.borrow().get(&key).and_then(|s| s.thumb(track)) {
                        let lit = store.borrow().get(&key).is_some_and(|s| s.drag.is_some()) || track.contains(&window.mouse_position());
                        let h = if lit { 5. } else { 3. };
                        let bottom_inset = if lit { 2.5 } else { 3. };
                        let slim = Bounds::new(
                            point(bar.left(), bounds.bottom() - px(bottom_inset + h)),
                            size(bar.size.width, px(h)),
                        );
                        window.paint_quad(fill(slim, if lit { thumb_hover } else { thumb }).corner_radii(px(h / 2.)));
                    }

                    // Trackpad swipes are taken whole: the axis the gesture starts
                    // along is the only one it moves, so code doesn't drift
                    // diagonally. Sideways ones are kept from the list beneath.
                    let (s1, k1, h1) = (store.clone(), key.clone(), hitbox.clone());
                    window.on_mouse_event(move |e: &ScrollWheelEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture || !h1.should_handle_scroll(window) {
                            return;
                        }
                        let mut all = s1.borrow_mut();
                        let side = all.entry(k1.clone()).or_default();
                        let d = e.delta.pixel_delta(px(LINE));
                        let sideways = match e.delta {
                            // A wheel turns sideways with shift.
                            ScrollDelta::Lines(_) => {
                                side.axis = None;
                                e.modifiers.shift || d.x.abs() > d.y.abs()
                            }
                            ScrollDelta::Pixels(_) => {
                                if matches!(e.touch_phase, TouchPhase::Started) {
                                    side.axis = None;
                                }
                                if side.axis.is_none() && (d.x != px(0.) || d.y != px(0.)) {
                                    side.axis = Some(if d.x.abs() > d.y.abs() { Axis::Horizontal } else { Axis::Vertical });
                                }
                                side.axis == Some(Axis::Horizontal)
                            }
                        };
                        if !sideways {
                            return;
                        }
                        cx.stop_propagation();
                        let dx = if d.x == px(0.) { d.y } else { d.x };
                        let next = (side.offset - dx).clamp(px(0.), side.max());
                        if next != side.offset {
                            side.offset = next;
                            cx.notify(view_id);
                        }
                    });

                    // The scrollbar: drag its thumb, or press the track to jump there.
                    let (s2, k2, h2) = (store.clone(), key.clone(), hitbox.clone());
                    window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || e.button != MouseButton::Left || !h2.is_hovered(window) || !track.contains(&e.position) {
                            return;
                        }
                        let mut all = s2.borrow_mut();
                        let Some(side) = all.get_mut(&k2) else { return };
                        let Some(bar) = side.thumb(track) else { return };
                        if !bar.contains(&e.position) {
                            // Center the thumb under the press.
                            let room = track.size.width - bar.size.width;
                            let at = (e.position.x - track.left() - bar.size.width / 2.).clamp(px(0.), room);
                            side.offset = if room > px(0.) { side.max() * (at / room) } else { px(0.) };
                        }
                        side.drag = Some((e.position.x, side.offset));
                        cx.stop_propagation();
                        cx.notify(view_id);
                    });
                    let s3 = store.clone();
                    let k3 = key.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, _, _, cx| {
                        let mut all = s3.borrow_mut();
                        let Some(side) = all.get_mut(&k3) else { return };
                        let hovering = track.contains(&e.position);
                        if side.drag.is_none() {
                            if hovering != side.hover {
                                side.hover = hovering;
                                cx.notify(view_id);
                            }
                            return;
                        }
                        let (Some((x, from)), Some(bar)) = (side.drag, side.thumb(track)) else { return };
                        let room = track.size.width - bar.size.width;
                        if room > px(0.) {
                            side.offset = (from + (e.position.x - x) * (side.max() / room)).clamp(px(0.), side.max());
                            cx.stop_propagation();
                            cx.notify(view_id);
                        }
                    });
                    let s4 = store.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, _, _, cx| {
                        if e.button == MouseButton::Left
                            && let Some(side) = s4.borrow_mut().get_mut(&key)
                            && side.drag.take().is_some()
                        {
                            cx.notify(view_id);
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
    }

    /// A change between two texts, virtualized row-by-row while scrolling
    /// sideways under a fixed gutter.
    pub(super) fn diff_pane(&self, key: SharedString, source: LineSource, old: &str, new: &str, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        syntax::set_dark(colors.dark);
        let name = match &source {
            LineSource::File(path) | LineSource::Diff(path) | LineSource::GitDiff(path, _) => path.to_string_lossy().into_owned(),
            LineSource::Commit(_, _, path) => path.to_string_lossy().into_owned(),
        };
        let Some(diff) = cached_diff(key.as_ref(), old, new) else {
            return empty(colors, Glyph::FileDiff, "No changes", "The two sides are the same.").into_any_element();
        };
        let show_hunks = matches!(source, LineSource::GitDiff(..) | LineSource::Diff(_));
        let row_offset = if show_hunks {
            0
        } else {
            usize::from(diff.lines.first().is_some_and(|l| l.kind == LineKind::Hunk))
        };
        let count = diff.lines.len().saturating_sub(row_offset);
        if count == 0 {
            return empty(colors, Glyph::FileDiff, "No changes", "The two sides are the same.").into_any_element();
        }
        let side_by_side = DIFF_SIDE_BY_SIDE.with(|c| c.get());
        let (before, after) = (syntax::cached(&name, old), syntax::cached(&name, new));
        let this = cx.weak_entity();
        let selected = self.selected_rows(&source);
        let symbol = self.symbol.clone();
        let link = self.servers.link.clone();
        let tints = tints(colors);
        let cursor = self.cursor_line.get(&source).map(|&row| Cursor {
            row,
            blame: self.show_blame.then(|| self.diff_blame_for(&source, old, new, cx)).flatten(),
            now: chrono::Utc::now().timestamp(),
        });
        let offset = self.sideways_offset(&key);
        let code_text = self.code_text_for(&source);
        let guides = Guides::new(colors, window, diff.unit);
        let gutter = GUTTER + 3. + diff.width + 12.;
        let longest = diff.longest;
        let scroll = self.sideways.borrow_mut().entry(key.clone()).or_default().scroll.clone();
        let can_queue = matches!(source, LineSource::Diff(_) | LineSource::GitDiff(..));
        let has_selection = selected.is_some() || cursor.is_some() || self.code_text_lines().is_some_and(|l| l.source == source);

        let hunk_bar: Rc<dyn Fn(usize, SharedString) -> AnyElement> = Rc::new({
            let (this, source) = (this.clone(), source.clone());
            move |hunk_idx: usize, header_text: SharedString| -> AnyElement {
                let hunk_actions = row().gap_2().items_center().font_family(crate::theme::ui_font()).text_size(px(crate::theme::scaled_ui(11.)));
                let hunk_actions = match &source {
                    LineSource::GitDiff(path, staged) => {
                        let staged = *staged;
                        let (path_stage, path_discard) = (path.clone(), path.clone());
                        let (this_stage, this_discard, this_queue) = (this.clone(), this.clone(), this.clone());
                        let src_q = source.clone();
                        if staged {
                            hunk_actions
                                .child(
                                    hunk_btn(("unstage-hunk", hunk_idx), "Unstage hunk", colors.text, colors.hover)
                                        .on_click(move |_, _, cx| {
                                            this_stage.update(cx, |s, cx| s.apply_hunk_action(path_stage.clone(), true, false, hunk_idx, cx)).ok();
                                        }),
                                )
                                .child(
                                    hunk_btn(("queue-hunk", hunk_idx), "Queue review", colors.blue, colors.hover)
                                        .on_click(move |_, window, cx| {
                                            this_queue.update(cx, |s, cx| s.queue_review(&src_q, Some(hunk_idx), window, cx)).ok();
                                        }),
                                )
                        } else {
                            hunk_actions
                                .child(
                                    hunk_btn(("stage-hunk", hunk_idx), "Stage hunk", colors.green, colors.green_tint)
                                        .on_click(move |_, _, cx| {
                                            this_stage.update(cx, |s, cx| s.apply_hunk_action(path_stage.clone(), false, false, hunk_idx, cx)).ok();
                                        }),
                                )
                                .child(
                                    hunk_btn(("discard-hunk", hunk_idx), "Discard hunk", colors.red, colors.red_tint)
                                        .on_click(move |_, _, cx| {
                                            this_discard.update(cx, |s, cx| s.apply_hunk_action(path_discard.clone(), false, true, hunk_idx, cx)).ok();
                                        }),
                                )
                                .child(
                                    hunk_btn(("queue-hunk", hunk_idx), "Queue review", colors.blue, colors.hover)
                                        .on_click(move |_, window, cx| {
                                            this_queue.update(cx, |s, cx| s.queue_review(&src_q, Some(hunk_idx), window, cx)).ok();
                                        }),
                                )
                        }
                    }
                    LineSource::Diff(_) => {
                        let (this_q, src_q) = (this.clone(), source.clone());
                        hunk_actions.child(
                            hunk_btn(("queue-hunk", hunk_idx), "Queue review", colors.blue, colors.hover)
                                .on_click(move |_, window, cx| {
                                    this_q.update(cx, |s, cx| s.queue_review(&src_q, Some(hunk_idx), window, cx)).ok();
                                }),
                        )
                    }
                    _ => hunk_actions,
                };
                if !show_hunks {
                    return div()
                        .w_full()
                        .h(px(LINE))
                        .flex()
                        .items_center()
                        .child(div().w_full().h(px(14.)).bg(rgb(colors.chrome)).border_y_1().border_color(rgb(colors.row_border)))
                        .into_any_element();
                }
                row()
                    .w_full()
                    .h(px(LINE))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .bg(rgb(colors.chrome))
                    .border_y_1()
                    .border_color(rgb(colors.row_border))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child(header_text))
                    .child(hunk_actions)
                    .into_any_element()
            }
        });

        let body = if side_by_side {
            let hunk_bar_sbs = hunk_bar.clone();
            let sbs_rows = Rc::new(side_by_side_rows(&diff.lines, row_offset));
            let sbs_count = sbs_rows.len();
            let diff_data = diff.clone();
            let (this_sbs, source_sbs, selected_sbs) = (this.clone(), source.clone(), selected.clone());
            let (before_sbs, after_sbs) = (before.clone(), after.clone());
            let (symbol_sbs, link_sbs, code_text_sbs) = (symbol.clone(), link.clone(), code_text.clone());
            let cursor_row = cursor.as_ref().map(|c| c.row);
            let list = uniform_list(SharedString::from(format!("{}-sbs", key)), sbs_count, move |range, _, _| {
                code_text_sbs.borrow_mut().forget_layout();
                range
                    .map(|idx| match sbs_rows[idx] {
                        SideBySideRow::Hunk(n) => hunk_bar_sbs(n, diff_data.lines[n].text.clone()),
                        SideBySideRow::Pair { old: old_idx, new: new_idx } => {
                            let render_side = |line_idx: Option<usize>, is_old: bool| -> AnyElement {
                                let Some(n) = line_idx else {
                                    return div().flex_1().min_w_0().h_full().bg(rgb(colors.chrome)).into_any_element();
                                };
                                let line = &diff_data.lines[n];
                                let styles = if is_old { before_sbs.as_ref() } else { after_sbs.as_ref() };
                                let ln = if is_old { line.old } else { line.new };
                                let marks = styles
                                    .zip(ln)
                                    .and_then(|(s, l)| s.line(colors.dark, l - 1))
                                    .filter(|marks| marks.iter().all(|(r, _)| r.end <= line.text.len() && line.text.is_char_boundary(r.end)))
                                    .cloned()
                                    .unwrap_or_default();
                                let decor = Decor { symbol: symbol_sbs.as_ref(), link: link_sbs.as_ref() };
                                let row_marks = decor.row(&source_sbs, n);
                                let linked = row_marks.link.is_some();
                                let marks = symbols::overlay(marks, &line.text, row_marks, tints);
                                let is_selected = selected_sbs.as_ref().is_some_and(|rows| rows.contains(&n));
                                let is_cursor = cursor_row == Some(n);
                                let bg = match line.kind {
                                    _ if is_selected => Some(colors.selected),
                                    LineKind::Del if is_old => Some(colors.red_tint),
                                    LineKind::Add if !is_old => Some(colors.green_tint),
                                    _ if is_cursor => Some(colors.hover),
                                    _ => None,
                                };
                                let text = line.text.clone();
                                let pick = Pick {
                                    this: this_sbs.clone(),
                                    source: source_sbs.clone(),
                                    line: text.clone(),
                                    row: n,
                                    linked,
                                    text: code_text_sbs.clone(),
                                    tint: text_tint(colors),
                                };
                                code_row(colors, Some(&(&this_sbs, &source_sbs, selected_sbs.clone())), n)
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .when_some(bg, |s, bg| s.bg(rgb(bg)))
                                    .child(number(colors, ln, diff_data.width).pr_2())
                                    .child(code_cell(px(0.), StyledText::new(text).with_highlights(marks), guides.at(diff_data.levels[n]), Some(pick), None))
                                    .into_any_element()
                            };
                            row()
                                .w_full()
                                .h(px(LINE))
                                .child(render_side(old_idx, true))
                                .child(div().w(px(1.)).h_full().flex_shrink_0().bg(rgb(colors.row_border)))
                                .child(render_side(new_idx, false))
                                .into_any_element()
                        }
                    })
                    .collect()
            })
            .track_scroll(scroll.clone())
            .size_full()
            .pb_4()
            .font_family(mono())
            .text_size(px(crate::theme::mono_size()));
            div()
                .relative()
                .size_full()
                .child(list)
                .slim_vertical_scrollbar(&scroll)
                .on_mouse_move(cx.listener(Self::drag_text))
                .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, cx| s.release_text(cx)))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, cx| s.release_text(cx)))
                .into_any_element()
        } else {
            let hunk_bar_u = hunk_bar;
            let diff_data = diff.clone();
            let (this_u, source_u, selected_u) = (this.clone(), source.clone(), selected.clone());
            let (before_u, after_u) = (before.clone(), after.clone());
            let (symbol_u, link_u, code_text_u) = (symbol.clone(), link.clone(), code_text.clone());
            let list = uniform_list(key.clone(), count, move |range, _, _| {
                code_text_u.borrow_mut().forget_layout();
                range
                    .map(|i| {
                        let n = i + row_offset;
                        let line = &diff_data.lines[n];
                        if line.kind == LineKind::Hunk {
                            return hunk_bar_u(n, line.text.clone());
                        }
                        let side = match line.kind {
                            LineKind::Del => before_u.as_ref().zip(line.old),
                            _ => after_u.as_ref().zip(line.new),
                        };
                        let marks = side
                            .and_then(|(styles, ln)| styles.line(colors.dark, ln - 1))
                            // A line that doesn't match its source can't take that source's ranges.
                            .filter(|marks| marks.iter().all(|(r, _)| r.end <= line.text.len() && line.text.is_char_boundary(r.end)))
                            .cloned()
                            .unwrap_or_default();
                        let decor = Decor { symbol: symbol_u.as_ref(), link: link_u.as_ref() };
                        let row_marks = decor.row(&source_u, n);
                        let linked = row_marks.link.is_some();
                        let marks = symbols::overlay(marks, &line.text, row_marks, tints);
                        let is_selected = selected_u.as_ref().is_some_and(|rows| rows.contains(&n));
                        let here = cursor.as_ref().filter(|c| c.row == n);
                        let bg = match line.kind {
                            _ if is_selected => Some(colors.selected),
                            LineKind::Add => Some(colors.green_tint),
                            LineKind::Del => Some(colors.red_tint),
                            _ if here.is_some() => Some(colors.hover),
                            _ => None,
                        };
                        // A removed line was last written in the old side; the rest, in the new.
                        let note = here.and_then(|c| {
                            let blame = c.blame.as_ref()?;
                            let (side, at) = match line.kind {
                                LineKind::Del => (blame.old.as_deref()?, line.old?),
                                _ => (blame.new.as_deref()?, line.new?),
                            };
                            blame_note(colors, side, at - 1, c.now)
                        });
                        let bar_color = diff_data.bars[n].map(|kind| match kind {
                            BarKind::Add => colors.green,
                            BarKind::Del => colors.red,
                            BarKind::Replace => colors.amber,
                        });
                        let text = line.text.clone();
                        let pick = Pick {
                            this: this_u.clone(),
                            source: source_u.clone(),
                            line: text.clone(),
                            row: n,
                            linked,
                            text: code_text_u.clone(),
                            tint: text_tint(colors),
                        };
                        code_row(colors, Some(&(&this_u, &source_u, selected_u.clone())), n)
                            .when_some(bg, |s, bg| s.bg(rgb(bg)))
                            .child(div().w(px(3.)).h_full().flex_shrink_0().when_some(bar_color, |s, hue| s.bg(rgb(hue))))
                            // Removed lines have no place in the new file, so no number.
                            .child(number(colors, if line.kind == LineKind::Del { None } else { line.new }, diff_data.width).pr_3())
                            .child(code_cell(
                                offset,
                                StyledText::new(text).with_highlights(marks),
                                guides.at(diff_data.levels[n]),
                                Some(pick),
                                note,
                            ))
                            .into_any_element()
                    })
                    .collect()
            })
            .track_scroll(scroll.clone())
            .size_full()
            .pb_4()
            .font_family(mono())
            .text_size(px(crate::theme::mono_size()));
            self.scroll_sideways(key, longest, gutter, window, list, cx)
                .slim_vertical_scrollbar(&scroll)
                .on_mouse_move(cx.listener(Self::drag_text))
                .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, cx| s.release_text(cx)))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, cx| s.release_text(cx)))
                .into_any_element()
        };

        let toolbar = row()
            .h(px(26.))
            .px_3()
            .gap_2()
            .flex_shrink_0()
            .items_center()
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .font_family(crate::theme::ui_font())
            .text_size(px(crate::theme::scaled_ui(11.)))
            .child(div().flex_1())
            .when(can_queue && has_selection, |s| {
                let src_q = source.clone();
                s.child(
                    hunk_btn("queue-review-selection", "Queue review", colors.blue, colors.hover)
                        .on_click(cx.listener(move |s, _, window, cx| s.queue_review(&src_q, None, window, cx))),
                )
            })
            .child(
                hunk_btn(
                    "diff-layout-toggle",
                    if side_by_side { "Unified" } else { "Side-by-Side" },
                    colors.muted,
                    colors.hover,
                )
                .on_click(cx.listener(|_, _, _, cx| {
                    DIFF_SIDE_BY_SIDE.with(|c| c.set(!c.get()));
                    cx.notify();
                })),
            );

        col()
            .size_full()
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn apply_hunk_action(&mut self, path: PathBuf, staged: bool, discard: bool, hunk_idx: usize, cx: &mut Context<Self>) {
        let Some((old, new)) = self.diff_sides(&LineSource::GitDiff(path.clone(), staged)) else {
            return;
        };
        let root = self
            .git_snapshots
            .values()
            .filter_map(|r| r.as_ref().ok())
            .find(|s| path.starts_with(&s.root))
            .map(|s| s.root.clone())
            .or_else(|| self.current_project().path.clone());
        let Some(root) = root else { return };
        let rel = path.strip_prefix(&root).unwrap_or(&path).to_path_buf();
        let Some(patch) = build_hunk_patch(&rel, &old, &new, hunk_idx) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if discard {
                        crate::git::discard_hunk(&root, &patch)
                    } else if !staged {
                        crate::git::stage_hunk(&root, &patch)
                    } else {
                        unstage_hunk(&root, &patch)
                    }
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if let Err(err) = result {
                    s.git_errors.insert(s.git_tree().unwrap_or(path), err);
                }
                s.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn queue_review(&mut self, source: &LineSource, hunk_idx: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let path = match source {
            LineSource::Diff(p) | LineSource::GitDiff(p, _) => p,
            _ => return,
        };
        let Some((old, new)) = self.diff_sides(source) else { return };
        let all = diff_lines(&old, &new);
        let picked: Vec<&DiffLine> = if let Some(h) = hunk_idx {
            all.iter().skip(h + 1).take_while(|l| l.kind != LineKind::Hunk).collect()
        } else if let Some(rows) = self.selected_rows(source) {
            all.iter()
                .enumerate()
                .filter(|(i, l)| rows.contains(i) && l.kind != LineKind::Hunk)
                .map(|(_, l)| l)
                .collect()
        } else if let Some(lines) = self.code_text_lines().filter(|l| &l.source == source) {
            let rows = lines.rows();
            all.iter()
                .enumerate()
                .filter(|(i, l)| rows.contains(i) && l.kind != LineKind::Hunk)
                .map(|(_, l)| l)
                .collect()
        } else if let Some(&row) = self.cursor_line.get(source) {
            all.get(row).filter(|l| l.kind != LineKind::Hunk).into_iter().collect()
        } else {
            Vec::new()
        };
        if picked.is_empty() {
            return;
        }
        let rel = self.relative(path);
        let line_nums: Vec<usize> = picked.iter().filter_map(|l| l.new.or(l.old)).collect();
        let line_label = match (line_nums.first(), line_nums.last()) {
            (Some(a), Some(b)) if a == b => format!("{a}"),
            (Some(a), Some(b)) => format!("{a}-{b}"),
            _ => "diff".to_string(),
        };
        let snippet: String = picked
            .iter()
            .map(|l| {
                let prefix = match l.kind {
                    LineKind::Add => '+',
                    LineKind::Del => '-',
                    LineKind::Context | LineKind::Hunk => ' ',
                };
                format!("{prefix}{}", l.text)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let block = format!("[{rel}:{line_label}]\n```diff\n{snippet}\n```\n");
        self.composer.update(cx, |input, cx| {
            let existing = input.value().to_string();
            let updated = if existing.trim().is_empty() {
                block
            } else if existing.ends_with('\n') {
                format!("{existing}\n{block}")
            } else {
                format!("{existing}\n\n{block}")
            };
            input.set_value(updated, window, cx);
        });
        cx.notify();
    }

    /// Put a pane's cursor on row `row`, where its blame shows.
    fn place_cursor(&mut self, source: &LineSource, row: usize, cx: &mut Context<Self>) {
        if self.cursor_line.insert(source.clone(), row) != Some(row) {
            cx.notify();
        }
    }

    /// Blame for a diff pane's sides, as last read; reads it again in the
    /// background when the sides have changed since.
    fn diff_blame_for(&self, source: &LineSource, old: &str, new: &str, cx: &mut Context<Self>) -> Option<DiffBlame> {
        let (LineSource::Diff(path) | LineSource::GitDiff(path, _)) = source else { return None };
        let sides = (hash_text(old), hash_text(new));
        let mut all = self.diff_blame.borrow_mut();
        match all.get(source) {
            Some(known) if known.sides == sides => return Some(known.clone()),
            _ => {}
        }
        // Marked as read, so the frames until it lands don't read it again.
        all.insert(source.clone(), DiffBlame { sides, old: None, new: None });
        let (source, path, old, new) = (source.clone(), path.clone(), old.to_owned(), new.to_owned());
        cx.spawn(async move |this, cx| {
            let read = cx.background_executor().spawn(async move {
                // A new file has no old side worth blaming.
                let old = (!old.is_empty()).then(|| crate::git::blame_text(&path, &old)).flatten();
                (old, crate::git::blame_text(&path, &new))
            });
            let (old, new) = read.await;
            let (old, new) = (old.map(Rc::new), new.map(Rc::new));
            let _ = this.update(cx, |s, cx| {
                let mut all = s.diff_blame.borrow_mut();
                // Unless the sides moved on meanwhile.
                if let Some(known) = all.get_mut(&source).filter(|k| k.sides == sides) {
                    (known.old, known.new) = (old, new);
                    cx.notify();
                }
            });
        })
        .detach();
        None
    }

    /// The text selection for a pane showing `source`: a selection made in
    /// another pane no longer shows.
    fn code_text_for(&self, source: &LineSource) -> select::Shared {
        if self.code_text_source.as_ref() != Some(source) {
            self.code_text.borrow_mut().clear();
        }
        self.code_text.clone()
    }

    /// A press on a line's code: places the text cursor, takes a word on a
    /// double click and the line on a triple, and extends with shift.
    fn press_text(&mut self, source: &LineSource, at: Point<Pixels>, clicks: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let same = self.code_text_source.as_ref() == Some(source);
        if !same {
            self.code_text.borrow_mut().clear();
            self.code_text_source = Some(source.clone());
        }
        self.line_selection = None;
        self.selection.borrow_mut().clear();
        self.code_text.borrow_mut().press_at(at, clicks, extend && same, false);
        // Away from the composer, so ⌘ C reaches the workspace.
        self.focus.focus(window);
        cx.notify();
    }

    fn drag_text(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if e.pressed_button == Some(MouseButton::Left) && self.code_text.borrow_mut().drag(e.position) {
            cx.notify();
        }
    }

    fn release_text(&mut self, cx: &mut Context<Self>) {
        let mut text = self.code_text.borrow_mut();
        if text.dragging {
            text.dragging = false;
            cx.notify();
        }
    }

    /// The code selected in a file or diff pane, as the lines show it.
    pub(super) fn code_text_selected(&self) -> Option<String> {
        let (((first, _), from), ((last, _), to)) = self.code_text.borrow().span()?;
        let source = self.code_text_source.as_ref()?;
        // Each row as drawn and as written, which differ where tabs were expanded.
        let lines: Vec<Option<(String, String)>> = match source {
            LineSource::File(path) => {
                let Some(Ok(file)) = self.files.get(path) else { return None };
                let shown = file.lines.get(first..=last.min(file.lines.len().checked_sub(1)?))?;
                shown.iter().zip(file.text.lines().skip(first)).map(|(s, raw)| Some((s.to_string(), raw.to_string()))).collect()
            }
            _ => {
                let (old, new) = self.diff_sides(source)?;
                let all = diff_lines(&old, &new);
                let raw = |text: &str, n: Option<usize>| n.and_then(|n| text.lines().nth(n - 1)).map(str::to_string);
                // Hunk headers aren't drawn, so they aren't copied.
                all.get(first..=last.min(all.len().checked_sub(1)?))?
                    .iter()
                    .map(|l| match l.kind {
                        LineKind::Hunk => None,
                        LineKind::Del => Some((l.text.clone(), raw(&old, l.old).unwrap_or_else(|| l.text.clone()))),
                        _ => Some((l.text.clone(), raw(&new, l.new).unwrap_or_else(|| l.text.clone()))),
                    })
                    .collect()
            }
        };
        let picked: Vec<&str> = lines
            .iter()
            .enumerate()
            .filter_map(|(k, line)| {
                let (shown, raw) = line.as_ref()?;
                let i = first + k;
                let a = if i == first { from.min(shown.len()) } else { 0 };
                let b = if i == last { to.min(shown.len()) } else { shown.len() };
                Some(syntax::source_span(raw, a, b.max(a)))
            })
            .collect();
        Some(picked.join("\n"))
    }

    /// The rows the code selection runs over, as whole lines to add to the chat.
    pub(super) fn code_text_lines(&self) -> Option<LineSelection> {
        let (((first, _), _), ((last, _), _)) = self.code_text.borrow().span()?;
        Some(LineSelection { source: self.code_text_source.clone()?, anchor: first, head: last, dragging: false })
    }

    /// The selected rows, when they are in `source`.
    fn selected_rows(&self, source: &LineSource) -> Option<std::ops::RangeInclusive<usize>> {
        self.line_selection.as_ref().filter(|l| &l.source == source).map(LineSelection::rows)
    }

    /// A press in a code row's gutter. The `+` atop picked lines adds them to
    /// the chat; anywhere else picks lines.
    fn press_gutter(&mut self, source: LineSource, n: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !extend && self.selected_rows(&source).is_some_and(|rows| *rows.start() == n) {
            self.add_to_chat(&AddToChat, window, cx);
            return;
        }
        self.press_line(source, n, extend, window, cx);
    }

    fn press_line(&mut self, source: LineSource, n: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.place_cursor(&source, n, cx);
        self.selection.borrow_mut().clear();
        self.code_text.borrow_mut().clear();
        match &mut self.line_selection {
            Some(lines) if extend && lines.source == source => {
                lines.head = n;
                lines.dragging = true;
            }
            _ => self.line_selection = Some(LineSelection { source, anchor: n, head: n, dragging: true }),
        }
        // Away from the composer, so Escape reaches the workspace.
        self.focus.focus(window);
        cx.notify();
    }

    fn drag_line(&mut self, source: &LineSource, n: usize, cx: &mut Context<Self>) {
        if let Some(lines) = &mut self.line_selection
            && lines.dragging
            && &lines.source == source
            && lines.head != n
        {
            lines.head = n;
            cx.notify();
        }
    }

    fn diff_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Some(tree) = self.git_tree() {
            roots.push(tree);
        }
        for tree in self.git_trees() {
            if !roots.contains(&tree) {
                roots.push(tree);
            }
        }
        if let Some(thread) = self.current_thread() {
            for tree in thread.worktrees.values() {
                if !roots.contains(tree) {
                    roots.push(tree.clone());
                }
            }
        }
        roots
    }

    /// The texts a diff source compares, as its pane shows them.
    pub(super) fn diff_sides(&self, source: &LineSource) -> Option<(String, String)> {
        match source {
            LineSource::File(_) => None,
            LineSource::Diff(path) => {
                let thread = self.current_thread()?;
                let roots = self.diff_roots();
                let diff = resolve_thread_diff(thread, &roots, path)?;
                Some((diff.old.unwrap_or_default(), diff.new))
            }
            LineSource::GitDiff(path, staged) => match self.git_diffs.get(&(path.clone(), *staged)) {
                Some(Ok(crate::git::Diff::Text { old, new })) => Some((old.clone(), new.clone())),
                _ => None,
            },
            LineSource::Commit(root, sha, path) => match self.histories.get(root)?.diffs.get(&(sha.clone(), path.clone())) {
                Some(Ok(crate::git::Diff::Text { old, new })) => Some((old.clone(), new.clone())),
                _ => None,
            },
        }
    }

    /// The selected lines as a mention to add to the composer.
    pub(super) fn lines_mention(&self, lines: &LineSelection) -> Option<FileMention> {
        let root = self.current_project().path.as_deref();
        let rows = lines.rows();
        match &lines.source {
            LineSource::File(path) => {
                let Some(Ok(file)) = self.files.get(path) else { return None };
                let picked = file.lines.get(*rows.start()..=(*rows.end()).min(file.lines.len().checked_sub(1)?))?;
                let text = picked.iter().map(|l| l.as_ref()).collect::<Vec<&str>>().join("\n");
                Some(super::mentions::file_lines_mention(path, root, rows.start() + 1, rows.start() + picked.len(), &text))
            }
            LineSource::Diff(path) | LineSource::GitDiff(path, _) | LineSource::Commit(_, _, path) => {
                let (old, new) = self.diff_sides(&lines.source)?;
                let all = diff_lines(&old, &new);
                let picked = all.get(*rows.start()..=(*rows.end()).min(all.len().checked_sub(1)?))?;
                // A leading hunk header says nothing a line range doesn't.
                let picked = if picked.first().is_some_and(|l| l.kind == LineKind::Hunk) { &picked[1..] } else { picked };
                if picked.is_empty() {
                    return None;
                }
                Some(super::mentions::diff_lines_mention(path, root, diff_span(picked), &diff_text(picked)))
            }
        }
    }

    pub(super) fn diff_view(&self, path: PathBuf, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let relative = self.relative(&path);
        let roots = self.diff_roots();
        let change = self
            .current_thread()
            .and_then(|t| resolve_thread_diff(t, &roots, &path));
        let Some(change) = change else {
            return empty(colors, Glyph::FileDiff, relative, "This thread hasn't changed this file.").into_any_element();
        };
        col()
            .size_full()
            .child(pane_header(
                colors,
                Glyph::FileDiff,
                &relative,
                row()
                    .gap_3()
                    .when(change.old.is_none(), |s| s.child(pill("New file", colors.green, colors.green_tint).font_family(crate::theme::ui_font())))
                    .child(stat(colors, change.adds as u32, change.dels as u32)),
            ))
            .child(div().flex_1().min_h_0().child(self.diff_pane(
                SharedString::from(format!("diff-{}", path.display())),
                LineSource::Diff(path.clone()),
                change.old.as_deref().unwrap_or(""),
                &change.new,
                window,
                cx,
            )))
            .into_any_element()
    }

    pub(super) fn terminal_view(&self, cwd: &Path, cx: &mut Context<Self>) -> AnyElement {
        self.terminal_view_for_key(&TerminalKey::Folder(cwd.to_path_buf()), cx)
    }

    pub(super) fn login_terminal_view(&self, id: usize, cx: &mut Context<Self>) -> AnyElement {
        self.terminal_view_for_key(&TerminalKey::Login(id), cx)
    }

    fn terminal_view_for_key(&self, key: &TerminalKey, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        match self.terminals.get(key) {
            Some(Ok(terminal)) => terminal.clone().into_any_element(),
            Some(Err(error)) => empty(colors, Glyph::Terminal, "Could not start terminal", error.clone()).into_any_element(),
            None => empty(colors, Glyph::Terminal, "Terminal", "Open a terminal to start a shell.").into_any_element(),
        }
    }
}

fn hunk_btn(id: impl Into<ElementId>, label: &'static str, fg: u32, hover_bg: u32) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .cursor_pointer()
        .text_color(rgb(fg))
        .hover(move |s| s.bg(rgb(hover_bg)))
        .child(label)
}

fn unstage_hunk(root: &Path, patch: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("git")
        .current_dir(root)
        .args(["apply", "--cached", "--unidiff-zero", "-R", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start git apply: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(patch.as_bytes()).map_err(|e| format!("Could not write patch: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("git apply failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        DIFF_CACHE, LineKind, SideBySideRow, build_hunk_patch, cached_diff, diff_lines,
        diff_span, diff_text, path_matches_roots, resolve_thread_diff_with, side_by_side_rows,
    };
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    #[test]
    fn diff_snippets_mark_lines_and_span_the_new_side() {
        let lines = diff_lines("a\nb\nc\n", "a\nB\nc\n");
        assert_eq!(diff_text(&lines[1..]), " a\n-b\n+B\n c");
        assert_eq!(diff_span(&lines[2..4]), Some((2, 2)));
        assert_eq!(diff_span(&lines[2..3]), Some((2, 2)));
    }

    #[test]
    fn numbers_both_sides_of_a_diff() {
        let lines = diff_lines("a\nb\nc\n", "a\nB\nc\nd\n");
        let shape: Vec<_> = lines.iter().map(|l| (l.kind == LineKind::Hunk, l.old, l.new, l.text.as_str())).collect();
        assert_eq!(
            shape,
            [
                (true, None, None, "@@ -1,3 +1,4 @@"),
                (false, Some(1), Some(1), "a"),
                (false, Some(2), None, "b"),
                (false, None, Some(2), "B"),
                (false, Some(3), Some(3), "c"),
                (false, None, Some(4), "d"),
            ]
        );
    }

    #[test]
    fn cached_diff_reuses_entries_by_source_and_content() {
        DIFF_CACHE.with_borrow_mut(|c| c.clear());
        let first = cached_diff("diff:a.rs", "fn a() {\n  1\n}\n", "fn a() {\n  2\n}\n").unwrap();
        let again = cached_diff("diff:a.rs", "fn a() {\n  1\n}\n", "fn a() {\n  2\n}\n").unwrap();
        assert!(Rc::ptr_eq(&first, &again));

        let changed = cached_diff("diff:a.rs", "fn a() {\n  1\n}\n", "fn a() {\n  3\n}\n").unwrap();
        assert!(!Rc::ptr_eq(&first, &changed));
    }

    #[test]
    fn side_by_side_pairs_deletes_and_adds() {
        let diff = cached_diff("sbs:test", "a\nb\nc\n", "a\nB\nc\nd\n").unwrap();
        let rows = side_by_side_rows(&diff.lines, 0);
        assert_eq!(
            rows,
            vec![
                SideBySideRow::Hunk(0),
                SideBySideRow::Pair { old: Some(1), new: Some(1) },
                SideBySideRow::Pair { old: Some(2), new: Some(3) },
                SideBySideRow::Pair { old: Some(4), new: Some(4) },
                SideBySideRow::Pair { old: None, new: Some(5) },
            ]
        );
    }

    #[test]
    fn build_hunk_patch_formats_unified_patch() {
        let patch = build_hunk_patch(Path::new("src/lib.rs"), "a\nb\nc\n", "a\nB\nc\n", 0).unwrap();
        assert_eq!(patch, "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n");
    }

    #[test]
    fn path_matches_roots_normalizes_relative_and_absolute_paths() {
        let root = PathBuf::from("/tmp/example-repo");
        let roots = vec![root.clone()];
        assert!(path_matches_roots(
            Path::new("src/lib.rs"),
            &root.join("src/lib.rs"),
            &roots
        ));
        assert!(path_matches_roots(
            &root.join("src/lib.rs"),
            Path::new("./src/lib.rs"),
            &roots
        ));
        assert!(!path_matches_roots(
            Path::new("src/other.rs"),
            &root.join("src/lib.rs"),
            &roots
        ));
    }

    #[test]
    fn resolve_thread_diff_matches_normalized_changes_and_falls_back_to_most_recent_turn_diff() {
        use crate::agent::{FileDiff, Kind, Status};
        use crate::model::{Block, Thread, ToolCall, TurnDiffSummary, TurnFileStat};

        let root = PathBuf::from("/tmp/repo");
        let roots = vec![root.clone()];
        let mut thread = Thread::new(1, 0);
        thread.blocks.push(Block::Tool(ToolCall {
            id: "t1".into(),
            title: "Edit".into(),
            kind: Kind::Edit,
            status: Status::Done,
            diffs: vec![FileDiff {
                path: PathBuf::from("src/direct.rs"),
                old: Some("old\n".into()),
                new: "new\n".into(),
            }],
            output: String::new(),
            locations: Vec::new(),
        }));
        thread.turn_diffs.push(TurnDiffSummary {
            turn_block: 0,
            pre_tree: Some("111111".into()),
            post_tree: Some("222222".into()),
            files: vec![TurnFileStat {
                path: PathBuf::from("src/shell_edited.rs"),
                adds: 1,
                dels: 1,
            }],
        });
        thread.turn_diffs.push(TurnDiffSummary {
            turn_block: 2,
            pre_tree: Some("333333".into()),
            post_tree: Some("444444".into()),
            files: vec![
                TurnFileStat {
                    path: PathBuf::from("src/shell_edited.rs"),
                    adds: 3,
                    dels: 2,
                },
                TurnFileStat {
                    path: PathBuf::from("src/created.rs"),
                    adds: 5,
                    dels: 0,
                },
            ],
        });

        let reader = |_r: &Path, sha: &str, rel: &Path| -> Result<Option<String>, String> {
            match (sha, rel.to_str()) {
                ("333333", Some("src/shell_edited.rs")) => Ok(Some("v1\n".into())),
                ("444444", Some("src/shell_edited.rs")) => Ok(Some("v2\n".into())),
                ("333333", Some("src/created.rs")) => Ok(None),
                ("444444", Some("src/created.rs")) => Ok(Some("brand new\n".into())),
                _ => Err("unexpected tree read".into()),
            }
        };

        // 1. Direct normalized match against thread.changes() (relative in change, absolute query).
        let direct = resolve_thread_diff_with(&thread, &roots, &root.join("src/direct.rs"), reader)
            .expect("direct normalized match");
        assert_eq!(direct.old.as_deref(), Some("old\n"));
        assert_eq!(direct.new, "new\n");

        // 2. Fallback picks most recent TurnDiffSummary (333333 -> 444444).
        let fallback = resolve_thread_diff_with(&thread, &roots, &root.join("src/shell_edited.rs"), reader)
            .expect("turn_diffs fallback");
        assert_eq!(fallback.old.as_deref(), Some("v1\n"));
        assert_eq!(fallback.new, "v2\n");
        assert_eq!((fallback.adds, fallback.dels), (3, 2));

        // 3. New file in TurnDiffSummary keeps old == None.
        let created = resolve_thread_diff_with(&thread, &roots, Path::new("src/created.rs"), reader)
            .expect("new file fallback");
        assert_eq!(created.old, None);
        assert_eq!(created.new, "brand new\n");

        // 4. Unchanged file returns None.
        assert!(resolve_thread_diff_with(&thread, &roots, &root.join("src/missing.rs"), reader).is_none());
    }

    #[test]
    fn cached_read_tree_file_caches_git_reads_across_frames() {
        use std::process::Command;

        super::TREE_FILE_CACHE.with_borrow_mut(|c| c.clear());
        let dir = std::env::temp_dir().join(format!(
            "chat-panes-tree-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let run_git = |args: &[&str]| {
            let out = Command::new("git").current_dir(&dir).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.name", "Test"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("a.txt"), "before\n").unwrap();
        let pre = crate::git::create_tree_checkpoint(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "after\n").unwrap();
        let post = crate::git::create_tree_checkpoint(&dir).unwrap();

        assert_eq!(
            super::cached_read_tree_file(&dir, &pre, Path::new("a.txt")).unwrap().as_deref(),
            Some("before\n")
        );
        assert_eq!(
            super::cached_read_tree_file(&dir, &post, Path::new("a.txt")).unwrap().as_deref(),
            Some("after\n")
        );

        // Remove the repository directory so any uncached git invocation would fail.
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            super::cached_read_tree_file(&dir, &pre, Path::new("a.txt")).unwrap().as_deref(),
            Some("before\n")
        );
        assert_eq!(
            super::cached_read_tree_file(&dir, &post, Path::new("a.txt")).unwrap().as_deref(),
            Some("after\n")
        );
    }
}
