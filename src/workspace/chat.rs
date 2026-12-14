//! The pinned chat tab: the thread's transcript above the composer.
use super::ui::*;
use super::*;
use crate::{
    agent::Status,
    icons::Glyph,
    menu::{Entry, Item},
};
#[cfg(test)]
use crate::agent::Kind;
use gpui_component::{IconName, Rope, input::DocumentColorProvider, tooltip::Tooltip};
use lsp_types::{Color, ColorInformation, Position, Range};
use std::{
    collections::{BTreeSet, HashMap},
    rc::Rc,
};

/// The transcript and composer share one readable column.
pub(super) const COLUMN: f32 = 760.;
pub(super) const CHAT_DROP: &str = "chat-file-drop";
use super::mentions::{ID_MARKER as FILE_ID_MARKER, MARKER as FILE_MARKER};

/// Stable, independently measured pieces of a transcript. Activity runs are a
/// single row so folding does not turn a long tool stream into hundreds of
/// list items.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum TranscriptRow {
    Block {
        index: usize,
        footer: Option<CopyFooter>,
    },
    Activity {
        start: usize,
        end: usize,
        live: bool,
    },
    Summary {
        start: usize,
        end: usize,
        expanded: bool,
    },
    Working,
    Problem,
    Changes,
}

impl TranscriptRow {
    fn block(self) -> Option<usize> {
        match self {
            Self::Block { index, .. } => Some(index),
            Self::Activity { start, .. } | Self::Summary { start, .. } => Some(start),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TranscriptPlanKey {
    thread: usize,
    revision: u64,
    blocks: usize,
    activity: ActivityMode,
    summary_revision: u64,
    queued: usize,
    state: ThreadState,
    has_problem: bool,
}

/// Presentation data that must remain stable while a virtual list scrolls.
/// The list itself retains only a shared pointer to rows, avoiding full-history
/// scans for prompt dots and block-to-row lookups on every redraw.
pub(super) struct TranscriptPlan {
    pub(super) rows: Rc<Vec<TranscriptRow>>,
    pub(super) prompts: Rc<Vec<(usize, String)>>,
    pub(super) block_rows: Rc<HashMap<usize, usize>>,
}

#[derive(Default)]
pub(super) struct TranscriptPlanCache {
    plan: Option<(TranscriptPlanKey, Rc<TranscriptPlan>)>,
}

/// The file a link points at, and the 1-based lines it names, if any:
/// `file://` URLs and paths, absolute or relative to `root`, ending in
/// `:12`, `:12:3`, `:12-20`, `#L12` or `#L12-L20`.
fn link_path(url: &str, root: Option<&Path>) -> Option<(PathBuf, Option<(usize, usize)>)> {
    let raw = url.strip_prefix("file://").unwrap_or(url);
    let (raw, anchor) = match raw.split_once('#') {
        Some((p, a)) => (p, Some(a)),
        None => (raw, None),
    };
    let raw = raw.split('?').next().unwrap_or(raw);
    let mut raw = percent_decode(raw);
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        raw = format!("{home}/{rest}");
    }
    if raw.is_empty() || raw.contains("://") {
        return None;
    }
    let resolve = |p: &str| -> PathBuf {
        let p = Path::new(p);
        match root {
            Some(root) if p.is_relative() => root.join(p),
            _ => p.to_path_buf(),
        }
    };
    let mut lines = anchor.and_then(anchor_lines);
    // A trailing `:line`, `:line:col` or `:line-line`, unless it's the file's name.
    let mut candidate = raw.as_str();
    let mut suffix = Vec::new();
    for _ in 0..2 {
        if resolve(candidate).exists() {
            break;
        }
        match candidate.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit() || b == b'-') => {
                suffix.insert(0, tail);
                candidate = head;
            }
            _ => break,
        }
    }
    if lines.is_none()
        && let Some(first) = suffix.first()
    {
        lines = line_range(first);
    }
    Some((resolve(candidate), lines))
}

/// `12` or `12-20` as a range of lines.
fn line_range(s: &str) -> Option<(usize, usize)> {
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    let a: usize = a.parse().ok().filter(|&n| n > 0)?;
    let b = b.parse::<usize>().unwrap_or(a).max(a);
    Some((a, b))
}

/// GitHub's `L12` or `L12-L20` anchors.
fn anchor_lines(anchor: &str) -> Option<(usize, usize)> {
    let a = anchor.strip_prefix('L')?;
    line_range(&a.replace("-L", "-"))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// When something happened, as briefly as it can be told from now: the time of
/// day today, then "Yesterday", then the date.
fn clock(at_ms: i64, now: chrono::DateTime<chrono::Local>) -> String {
    use chrono::{Datelike, TimeZone};
    let Some(at) = chrono::Local.timestamp_millis_opt(at_ms).single() else { return String::new() };
    let time = at.format("%-I:%M %p");
    let (day, today) = (at.date_naive(), now.date_naive());
    if day == today {
        time.to_string()
    } else if today.pred_opt() == Some(day) {
        format!("Yesterday {time}")
    } else if day.year() == today.year() {
        format!("{} · {time}", at.format("%b %-d"))
    } else {
        format!("{} · {time}", at.format("%b %-d, %Y"))
    }
}

/// How long something took: `42s`, `3m 05s`, `1h 12m`.
pub(super) fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// A quiet line of metadata under a message or turn.
fn meta(colors: Palette, text: String) -> Div {
    div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child(text)
}

fn is_suppressed_permission(block: &Block) -> bool {
    matches!(
        block,
        Block::Permission(p) if p.chosen.is_some() && p.allowed() == Some(true)
    )
}

/// Thinking and tool calls: what the activity setting folds or hides. Edits
/// that carry a diff are results, so they stay.
fn is_activity(block: &Block) -> bool {
    // File edits belong to the work run too, so a finished turn folds into one
    // row instead of splitting at every edited file.
    matches!(block, Block::Thought(_) | Block::Tool(_))
}

fn activity_run_end(blocks: &[Block], start: usize) -> usize {
    let mut end = start + 1;
    for (offset, block) in blocks.get(start + 1..).unwrap_or(&[]).iter().enumerate() {
        if is_activity(block) {
            end = start + 1 + offset + 1;
        } else if !is_suppressed_permission(block) {
            break;
        }
    }
    end
}

/// Each run of consecutive activity blocks, as `start..end`.
fn activity_runs(blocks: &[Block]) -> Vec<std::ops::Range<usize>> {
    let mut runs = Vec::new();
    let mut start = None;
    let mut end = 0;
    for (i, block) in blocks.iter().enumerate() {
        if is_activity(block) {
            if start.is_none() {
                start = Some(i);
            }
            end = i + 1;
        } else if is_suppressed_permission(block) && start.is_some() {
            // Keep settled-allowed permissions transparent so they never split
            // an inline timeline into 1-step fragments.
        } else if let Some(s) = start {
            runs.push(s..end);
            start = None;
        }
    }
    if let Some(s) = start {
        runs.push(s..end);
    }
    runs
}

fn assistant_turn_markdown(blocks: &[Block], start: usize, end: usize) -> String {
    blocks[start..end]
        .iter()
        .filter_map(|block| match block {
            Block::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) struct CopyFooter {
    render_at: usize,
    start: usize,
    end: usize,
}

/// Copy footer positions for modern marker-delimited and older prompt-delimited
/// transcripts. Older replies before the first marker remain separate; a
/// completed turn's recorded duration identifies its first timed prompt.
fn copy_footers(blocks: &[Block], active: bool) -> Vec<CopyFooter> {
    let mut footers = Vec::new();
    let Some(first_marker) = blocks
        .iter()
        .position(|block| matches!(block, Block::TurnEnded { .. }))
    else {
        return legacy_copy_footers(blocks, 0, blocks.len(), !active);
    };
    let Block::TurnEnded { at, worked_ms } = &blocks[first_marker] else {
        unreachable!()
    };
    let began = at.saturating_sub(*worked_ms as i64);
    let first_turn_start = blocks[..first_marker]
        .iter()
        .position(|block| matches!(block, Block::User(message) if message.at.is_some_and(|sent| sent >= began.saturating_sub(1_000) && sent <= *at)))
        .unwrap_or(0);

    footers.extend(legacy_copy_footers(blocks, 0, first_turn_start, true));
    let mut turn_start = first_turn_start;

    for (index, block) in blocks.iter().enumerate().skip(first_marker) {
        let Block::TurnEnded { .. } = block else {
            continue;
        };
        if blocks[turn_start..index]
            .iter()
            .any(|block| matches!(block, Block::Text(_)))
        {
            footers.push(CopyFooter {
                render_at: index,
                start: turn_start,
                end: index,
            });
        }
        turn_start = index + 1;
    }

    footers
}

/// Prompt-delimited replies in history saved before turn markers existed.
fn legacy_copy_footers(
    blocks: &[Block],
    start: usize,
    end: usize,
    complete: bool,
) -> Vec<CopyFooter> {
    let mut footers = Vec::new();
    let mut reply_start = start;
    let mut last_text = None;

    for (index, block) in blocks[start..end].iter().enumerate() {
        let index = start + index;
        match block {
            Block::User(_) => {
                if let Some(text_end) = last_text {
                    footers.push(CopyFooter {
                        render_at: text_end,
                        start: reply_start,
                        end: text_end + 1,
                    });
                }
                reply_start = index + 1;
                last_text = None;
            }
            Block::Text(_) => last_text = Some(index),
            _ => {}
        }
    }
    if complete && let Some(text_end) = last_text {
        footers.push(CopyFooter {
            render_at: text_end,
            start: reply_start,
            end: text_end + 1,
        });
    }
    footers
}

/// Flatten multi-line titles or answers into one space-separated line,
/// trimming per-line indentation so truncation keeps meaningful text.
pub(super) fn collapse_lines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        if trimmed.contains('\t') {
            out.push_str(&trimmed.replace('\t', " "));
        } else {
            out.push_str(trimmed);
        }
    }
    out
}

fn compact_title_for_root(raw: &str, root: Option<&Path>, max_chars: usize) -> String {
    let single = collapse_lines(raw);
    let shortened = if let Some(root) = root {
        let root_str = root.to_string_lossy();
        let root_no_slash = root_str.trim_start_matches('/');
        let with_slash = format!("{root_str}/");
        let no_slash = format!("{root_no_slash}/");
        if single.contains(&with_slash) {
            single.replace(&with_slash, "")
        } else if !root_no_slash.is_empty() && single.contains(&no_slash) {
            single.replace(&no_slash, "")
        } else {
            single
        }
    } else {
        single
    };
    middle_truncate(&shortened, max_chars)
}

/// Truncate long text in the middle so both the leading context and the
/// trailing filename or clause remain visible.
pub(super) fn middle_truncate(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 6 {
        return text.to_string();
    }
    let keep = max_chars - 1;
    let head = (keep / 3).max(2);
    let tail = keep - head;
    let mut out = String::with_capacity(text.len());
    out.extend(&chars[..head]);
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// One line for a run of activity, in the order things first happened:
/// "Ran 5 commands, read 4 files", "Read md.rs, ran 8 commands, 1 failed".
#[cfg(test)]
fn activity_summary(blocks: &[Block]) -> String {
    #[derive(PartialEq)]
    enum Part {
        Thought,
        Tool(Kind),
    }
    let mut parts: Vec<(Part, usize)> = Vec::new();
    let mut read: Option<String> = None;
    let mut failed = 0;
    for block in blocks {
        let part = match block {
            Block::Thought(_) => Part::Thought,
            Block::Tool(tool) => {
                if tool.status == Status::Failed {
                    failed += 1;
                }
                match tool.kind {
                    Kind::Think => Part::Thought,
                    Kind::Read => {
                        read = tool.locations.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
                        Part::Tool(Kind::Read)
                    }
                    Kind::Search | Kind::Execute | Kind::Fetch => Part::Tool(tool.kind),
                    _ => Part::Tool(Kind::Other),
                }
            }
            _ => continue,
        };
        match parts.iter_mut().find(|(p, _)| *p == part) {
            Some((_, n)) => *n += 1,
            None => parts.push((part, 1)),
        }
    }
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut words: Vec<String> = parts
        .into_iter()
        .map(|(part, n)| match part {
            Part::Thought => "thought".to_string(),
            Part::Tool(Kind::Read) => match (n, &read) {
                (1, Some(name)) => format!("read {name}"),
                _ => format!("read {}", count(n, "file", "files")),
            },
            Part::Tool(Kind::Search) => format!("ran {}", count(n, "search", "searches")),
            Part::Tool(Kind::Execute) => format!("ran {}", count(n, "command", "commands")),
            Part::Tool(Kind::Fetch) => format!("fetched {}", count(n, "page", "pages")),
            Part::Tool(_) => format!("used {}", count(n, "tool", "tools")),
        })
        .collect();
    if failed > 0 {
        words.push(format!("{failed} failed"));
    }
    let mut line = words.join(", ");
    if let Some(first) = line.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    line
}

pub(super) fn format_submitted_message(
    title: &str,
    shown: &str,
    text: &str,
    images: &[ImageAttachment],
) -> (String, String, String) {
    if images.is_empty() {
        return (title.to_string(), shown.to_string(), text.to_string());
    }
    let next_title = if !title.trim().is_empty() {
        title.to_string()
    } else if images.len() == 1 {
        "Image 1".to_string()
    } else {
        format!("{} images", images.len())
    };
    let shown_images = images
        .iter()
        .enumerate()
        .map(|(i, image)| format!("![Image {}](<{}>)", i + 1, image.path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    let next_shown = if shown.trim().is_empty() {
        shown_images
    } else {
        format!("{shown}\n\n{shown_images}")
    };
    let agent_images = images
        .iter()
        .enumerate()
        .map(|(i, image)| format!("[Image {}]: @{}", i + 1, image.path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    let next_text = if text.trim().is_empty() {
        agent_images
    } else {
        format!("{text}\n\n{agent_images}")
    };
    (next_title, next_shown, next_text)
}

/// What a mention becomes when the composer's text leaves it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mentions {
    /// Its name, as in a thread's title.
    Names,
    /// Its path, so the agent knows where the file is.
    Paths,
    /// A chip link the transcript draws as it looked in the composer.
    Chips,
}

/// Backslash-escape what Markdown would otherwise read as syntax.
fn escape_markdown(text: &str) -> String {
    text.chars().fold(String::new(), |mut out, c| {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>') {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

/// Remove only control characters belonging to a chip token. User text may
/// legitimately contain zero-width characters, so an identity payload is
/// stripped only after the chip's own delimiter.
fn strip_file_markers(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if FILE_MARKER.starts_with(c) {
            continue;
        }
        if FILE_ID_MARKER.starts_with(c) {
            while chars
                .peek()
                .is_some_and(|c| ('\u{fe00}'..='\u{fe0f}').contains(c))
            {
                chars.next();
            }
            continue;
        }
        clean.push(c);
    }
    clean
}

pub(super) fn replace_file_mentions(text: &str, mentions: &[FileMention], mode: Mentions) -> String {
    let mut occurrences = mentions
        .iter()
        .flat_map(|mention| {
            text.match_indices(&mention.token)
                .map(move |(start, _)| (start..start + mention.token.len(), mention))
        })
        .collect::<Vec<_>>();
    occurrences.sort_by_key(|(range, _)| range.start);

    let mut replaced = String::with_capacity(text.len());
    let mut cursor = 0;
    for (range, mention) in occurrences {
        if range.start < cursor {
            continue;
        }
        replaced.push_str(&text[cursor..range.start]);
        match mode {
            Mentions::Names => replaced.push_str(&mention.label),
            Mentions::Paths => replaced.push_str(&mention.sent),
            Mentions::Chips => replaced.push_str(&format!(
                "[{}](<chip:{}|{}>)",
                escape_markdown(&mention.label),
                mention.icon,
                mention.reference.replace(['<', '>', '\n'], "")
            )),
        }
        cursor = range.end;
    }
    replaced.push_str(&text[cursor..]);
    // If a token was partially edited, do not leak its invisible delimiters or
    // occurrence identity into a prompt, title, or transcript.
    strip_file_markers(&replaced)
}

pub(super) fn lsp_position(text: &str, offset: usize) -> Position {
    let before = &text[..offset];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let column = before.rsplit_once('\n').map_or(before, |(_, line)| line).encode_utf16().count() as u32;
    Position::new(line, column)
}

/// Uses the input's document-color hook to paint dropped basenames like inline
/// chips. The full path never enters the rendered text.
pub(super) struct FileMentionColors(Rc<RefCell<Vec<FileMention>>>);

impl FileMentionColors {
    pub(super) fn new(mentions: Rc<RefCell<Vec<FileMention>>>) -> Self {
        Self(mentions)
    }
}

impl DocumentColorProvider for FileMentionColors {
    fn document_colors(&self, text: &Rope, _: &mut Window, cx: &mut App) -> Task<anyhow::Result<Vec<ColorInformation>>> {
        let text = text.to_string();
        let color = palette(cx).hover;
        let color = Color {
            red: ((color >> 16) & 0xff) as f32 / 255.,
            green: ((color >> 8) & 0xff) as f32 / 255.,
            blue: (color & 0xff) as f32 / 255.,
            alpha: 1.,
        };
        let mut colors = Vec::new();
        let mut seen = HashSet::new();
        for mention in self.0.borrow().iter() {
            if !seen.insert(mention.token.clone()) {
                continue;
            }
            for (start, _) in text.match_indices(&mention.token) {
                let start = start + FILE_MARKER.len();
                let end = start + mention.token.len() - FILE_MARKER.len() * 2;
                colors.push(ColorInformation { range: Range::new(lsp_position(&text, start), lsp_position(&text, end)), color });
            }
        }
        Task::ready(Ok(colors))
    }
}

/// A quiet control in the composer's footer: glyph and current value.
fn model_family(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("orchestrator") {
        "Orchestrator"
    } else if lower.contains("gemini") {
        "Gemini"
    } else if lower.contains("claude") {
        "Claude"
    } else if lower.contains("gpt") || lower.contains("codex") || lower.starts_with('o') {
        "OpenAI"
    } else {
        "Models"
    }
}

/// A menu of everything a session setting can be, the current value checked.
/// Model lists are grouped by family when multiple families are present.
pub(super) fn choices(setting: &Setting, weak: WeakEntity<Workspace>, describe: bool) -> Vec<Entry> {
    if setting.role == Role::Model && setting.choices.len() > 4 {
        let families: Vec<&'static str> = setting
            .choices
            .iter()
            .map(|c| model_family(&c.name))
            .collect();
        let distinct = {
            let mut seen = Vec::new();
            for &f in &families {
                if !seen.contains(&f) {
                    seen.push(f);
                }
            }
            seen
        };
        if distinct.len() > 1 {
            let mut entries = Vec::new();
            for (group_idx, family) in distinct.into_iter().enumerate() {
                if group_idx > 0 {
                    entries.push(Entry::Separator);
                }
                entries.push(Entry::Label(family.into()));
                for (choice, &f) in setting.choices.iter().zip(&families) {
                    if f != family {
                        continue;
                    }
                    let (weak, id, value) = (weak.clone(), setting.id.clone(), choice.id.clone());
                    let mut item = Item::new(choice.name.clone())
                        .checked(choice.id == setting.current)
                        .on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.set_setting(id.clone(), value.clone(), cx));
                        });
                    if describe && let Some(detail) = &choice.detail {
                        item = item.description(detail.clone());
                    }
                    entries.push(Entry::Item(item));
                }
            }
            return entries;
        }
    }
    let mut entries = vec![Entry::Label(setting.name.clone().into())];
    for choice in &setting.choices {
        let (weak, id, value) = (weak.clone(), setting.id.clone(), choice.id.clone());
        let mut item = Item::new(choice.name.clone()).checked(choice.id == setting.current).on_click(move |_, cx| {
            let _ = weak.update(cx, |s, cx| s.set_setting(id.clone(), value.clone(), cx));
        });
        if describe && let Some(detail) = &choice.detail {
            item = item.description(detail.clone());
        }
        entries.push(Entry::Item(item));
    }
    entries
}

fn turn_record_for_end(thread: &Thread, at: i64) -> Option<&crate::model::TurnRecord> {
    let records = || {
        thread
            .turn_history
            .iter()
            .chain(thread.finished.iter())
            .filter(|rec| !rec.rebuilt)
    };
    records().find(|rec| rec.ended_at == at).or_else(|| {
        records()
            .filter(|rec| {
                let dist = (rec.ended_at - at).abs();
                if dist > 5_000 {
                    return false;
                }
                // Don't steal a record that belongs closer to another TurnEnded block.
                !thread.blocks.iter().any(|b| match b {
                    Block::TurnEnded { at: other, .. } if *other != at => {
                        (rec.ended_at - *other).abs() < dist
                    }
                    _ => false,
                })
            })
            .min_by_key(|rec| (rec.ended_at - at).abs())
    })
}

fn format_turn_cost(cost: f64, currency: Option<&str>) -> Option<String> {
    if cost <= 0.0 || !cost.is_finite() {
        return None;
    }
    let currency = currency.unwrap_or("USD");
    let symbol = match currency {
        "USD" | "usd" | "$" => Some("$"),
        "EUR" | "eur" | "€" => Some("€"),
        "GBP" | "gbp" | "£" => Some("£"),
        _ => None,
    };
    if cost < 0.001 {
        return Some(match symbol {
            Some(sym) => format!("<{sym}0.001"),
            None => format!("<0.001 {currency}"),
        });
    }
    let num = if cost < 0.01 {
        format!("{cost:.3}")
    } else {
        format!("{cost:.2}")
    };
    Some(match symbol {
        Some(sym) => format!("{sym}{num}"),
        None => format!("{num} {currency}"),
    })
}

fn turn_metrics_label(rec: &crate::model::TurnRecord) -> Option<String> {
    if rec.rebuilt {
        return None;
    }
    let mut parts = Vec::new();
    let total_tokens = rec.tokens.total();
    if total_tokens > 0 {
        parts.push(format!(
            "{} tok",
            super::side::compact_tokens_label(total_tokens)
        ));
        let input_all = rec.tokens.input + rec.tokens.cache_read + rec.tokens.cache_write;
        if rec.tokens.cache_read > 0 && input_all > 0 {
            let hit_pct =
                ((rec.tokens.cache_read as f64 / input_all as f64) * 100.0).round() as u64;
            parts.push(format!("{hit_pct}% cached"));
        }
    }
    if let Some(cost) = format_turn_cost(rec.cost, rec.currency.as_deref()) {
        parts.push(cost);
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

impl Workspace {
    /// What you sent, rendered as an OpenCode left-accented prompt block inside `COLUMN`.
    fn user_block(
        &self,
        colors: Palette,
        thread_obj: &Thread,
        block: usize,
        message: &crate::model::Message,
        now: chrono::DateTime<chrono::Local>,
        on_link: &md::OnLink,
        cx: &mut Context<Self>,
    ) -> Div {
        let thread = thread_obj.id;
        let busy = thread_obj.state.busy();
        let copy_id = ElementId::from(SharedString::from(format!("copy-user-{thread}-{block}")));
        let copied = md::recently_copied(&copy_id);
        let (body_text, pictures) = super::activity_cards::output_images(&message.text);
        let group_id = SharedString::from(format!("user-msg-{thread}-{block}"));

        let turn_completed = thread_obj
            .turn_bounds(block)
            .is_some_and(|(_, end)| end < thread_obj.blocks.len() || !busy);
        let turn_diff = if turn_completed {
            thread_obj
                .diff_summary_for_turn(block)
                .filter(|summary| !summary.files.is_empty())
        } else {
            None
        };

        let prompt_block = col()
            .w_full()
            .max_w(px(COLUMN))
            .px_3()
            .py_2()
            .gap(px(8.))
            .rounded(px(colors.corner(8.)))
            .bg(Hsla::from(rgb(colors.panel)).opacity(0.65))
            .when(!pictures.is_empty(), |s| {
                s.child(
                    row()
                        .gap(px(8.))
                        .flex_wrap()
                        .children(pictures.into_iter().enumerate().map(|(idx, path)| {
                            let badge = format!("Image {}", idx + 1);
                            let preview_label = SharedString::from(badge.clone());
                            let tip = format!("{badge} · Click to view");
                            let open_path = path.clone();
                            div()
                                .id(("user-msg-image", thread * 10_000 + block * 100 + idx))
                                .relative()
                                .size(px(56.))
                                .flex_shrink_0()
                                .rounded(px(colors.corner(8.)))
                                .overflow_hidden()
                                .bg(rgb(colors.chrome))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .cursor_pointer()
                                .hover(|s| s.border_color(rgb(colors.text)))
                                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                .child(img(path).size_full().object_fit(ObjectFit::Cover))
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(4.))
                                        .bottom(px(4.))
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(Hsla::from(rgb(colors.background)).opacity(0.86))
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.text))
                                        .child(badge),
                                )
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.preview_image = Some((open_path.clone(), preview_label.clone()));
                                    cx.notify();
                                }))
                        })),
                )
            })
            .when(!body_text.is_empty(), |s| {
                s.child(md::render(
                    SharedString::from(format!("user-{thread}-{block}")),
                    &body_text,
                    md::Breaks::Hard,
                    colors,
                    mono(),
                    px(crate::theme::mono_size()),
                    Some((self.selection.clone(), block)),
                    Some(on_link.clone()),
                ))
            });

        let revert_btn = row()
            .id(SharedString::from(format!("turn-revert-{thread}-{block}")))
            .debug_selector(move || format!("turn-revert-{block}"))
            .h(px(22.))
            .px(px(6.))
            .gap(px(4.))
            .items_center()
            .rounded(px(colors.corner(4.)))
            .text_size(px(crate::theme::scaled_ui(11.)))
            .when(busy, |s| {
                s.opacity(0.4)
                    .text_color(rgb(colors.quiet))
                    .tooltip(|w, cx| Tooltip::new("Stop the active turn before reverting").build(w, cx))
            })
            .when(!busy, |s| {
                s.text_color(rgb(colors.quiet))
                    .opacity(0.75)
                    .group_hover(group_id.clone(), |s| s.opacity(1.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .tooltip(|w, cx| Tooltip::new("Revert messages & working-tree edits back to this turn").build(w, cx))
                    .on_click(cx.listener(move |s, _, window, cx| s.revert_to_turn(block, window, cx)))
            })
            .child(icon(Glyph::RotateCcw).size(px(11.5)))
            .child("Revert");

        let fork_btn = row()
            .id(SharedString::from(format!("turn-fork-{thread}-{block}")))
            .debug_selector(move || format!("turn-fork-{block}"))
            .h(px(22.))
            .px(px(6.))
            .gap(px(4.))
            .items_center()
            .rounded(px(colors.corner(4.)))
            .text_size(px(crate::theme::scaled_ui(11.)))
            .text_color(rgb(colors.quiet))
            .opacity(0.75)
            .group_hover(group_id.clone(), |s| s.opacity(1.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .tooltip(|w, cx| Tooltip::new("Fork a new thread from this turn").build(w, cx))
            .on_click(cx.listener(move |s, _, window, cx| s.fork_from_turn(block, window, cx)))
            .child(icon(Glyph::Branch).size(px(11.5)))
            .child("Fork");

        let diff_chip = turn_diff.map(|summary| {
            let file_count = summary.files.len();
            let (adds, dels) = summary
                .files
                .iter()
                .fold((0u64, 0u64), |(a, d), f| (a + f.adds, d + f.dels));
            let file_label = if file_count == 1 {
                "1 file".to_string()
            } else {
                format!("{file_count} files")
            };
            let tip_files = summary
                .files
                .iter()
                .take(6)
                .map(|f| f.path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            let tip = if summary.files.len() > 6 {
                format!("{tip_files}\n… and {} more\nClick to open diff", summary.files.len() - 6)
            } else {
                format!("{tip_files}\nClick to open diff")
            };
            row()
                .id(SharedString::from(format!("turn-diff-chip-{thread}-{block}")))
                .debug_selector(move || format!("turn-diff-chip-{block}"))
                .h(px(22.))
                .px(px(7.))
                .gap(px(6.))
                .items_center()
                .rounded(px(colors.corner(4.)))
                .border_1()
                .border_color(rgb(colors.border))
                .bg(Hsla::from(rgb(colors.panel)).opacity(0.65))
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| {
                    s.bg(rgb(colors.hover))
                        .border_color(rgb(colors.quiet))
                        .text_color(rgb(colors.text))
                })
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .on_click(cx.listener(move |s, _, _, cx| s.open_turn_diff(block, cx)))
                .child(icon(Glyph::FileDiff).size(px(11.5)).text_color(rgb(colors.amber)))
                .child(file_label)
                .when(adds > 0 || dels > 0, |s| {
                    s.child(
                        row()
                            .gap(px(4.))
                            .font_family(mono())
                            .text_size(px(crate::theme::scaled_mono(10.5)))
                            .when(adds > 0, |s| {
                                s.child(div().text_color(rgb(colors.green)).child(format!("+{adds}")))
                            })
                            .when(dels > 0, |s| {
                                s.child(div().text_color(rgb(colors.red)).child(format!("-{dels}")))
                            }),
                    )
                })
        });

        col()
            .group(group_id.clone())
            .w_full()
            .max_w(px(COLUMN))
            .items_start()
            .mt_3()
            .mb_1()
            .gap_1()
            .child(prompt_block)
            .child(
                row()
                    .w_full()
                    .min_h(px(22.))
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .px(px(2.))
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(colors.quiet))
                    .child(
                        row()
                            .id(copy_id.clone())
                            .size(px(22.))
                            .justify_center()
                            .rounded(px(colors.corner(4.)))
                            .cursor_pointer()
                            .when(!copied, |s| {
                                s.opacity(0.).group_hover(
                                    group_id,
                                    |s| s.opacity(1.),
                                )
                            })
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .child(
                                icon(if copied {
                                    IconName::Check
                                } else {
                                    IconName::Copy
                                })
                                .size(px(12.5))
                                .text_color(rgb(if copied { colors.green } else { colors.quiet })),
                            )
                            .tooltip(|w, cx| Tooltip::new("Copy prompt").build(w, cx))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if let Some(Block::User(message)) = s
                                    .current_thread()
                                    .and_then(|thread| thread.blocks.get(block))
                                {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        message.text.to_string(),
                                    ));
                                    md::mark_copied(copy_id.clone(), cx);
                                }
                            })),
                    )
                    .when_some(message.at, |s, at| s.child(meta(colors, clock(at, now))))
                    .child(revert_btn)
                    .child(fork_btn)
                    .when_some(diff_chip, |s, chip| s.child(chip)),
            )
    }

    /// Inline shell execution (`!cmd`) rendered as a compact monospace card.
    /// Shorten an embedded project root path and middle-truncate long titles so
    /// the trailing filename or argument stays visible.
    pub(super) fn compact_title(&self, raw: &str, max_chars: usize) -> String {
        compact_title_for_root(raw, self.current_project().path.as_deref(), max_chars)
    }

    /// A file path as a mono name and a quiet folder, relative to the project:
    /// as wide as it needs, up to `max`, past which it ends in an ellipsis.
    pub(super) fn path_label(&self, window: &Window, colors: Palette, path: &Path, max: Pixels) -> Div {
        let relative = self.current_project().relative(path).to_string_lossy().into_owned();
        let (name, dir) = split_path(&relative);
        let shown = if dir.is_empty() {
            name.to_string()
        } else {
            format!("{name}  {dir}")
        };
        let size = crate::theme::scaled_mono(11.);
        let width = (text_width_in(window, &shown, size, mono()) + px(2.)).min(max);
        let dir = (!dir.is_empty()).then(|| {
            (
                SharedString::from(dir.to_string()),
                Hsla::from(rgb(colors.quiet)),
            )
        });
        line_with_detail(name.to_string(), dir, 18.)
            .w(width)
            .flex_initial()
            .min_w_0()
            .font_family(mono())
            .text_size(px(size))
    }

    /// An agent that isn't signed in: what is wrong, and the command that fixes
    /// it in a code block, so it can be copied.
    fn sign_in_block(&self, colors: Palette, thread: usize, index: usize, agent: &str, command: Option<&str>) -> Div {
        let steps = match command {
            Some(_) => "Run this in a terminal (⌃ `), finish signing in in your browser, then send your message again.",
            None => "Sign in with its own command-line tool, then send your message again.",
        };
        row()
            .items_start()
            .py(px(4.))
            .gap_2()
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .text_color(rgb(colors.muted))
            .child(row().h(px(19.)).child(icon(IconName::Info).size(px(13.)).text_color(rgb(colors.quiet))))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .child(div().line_height(relative(1.5)).child(format!("{agent} isn't signed in. {steps}")))
                    .children(command.map(|command| {
                        md::render(
                            SharedString::from(format!("sign-in-{thread}-{index}")),
                            &format!("```sh\n{command}\n```"),
                            md::Breaks::Hard,
                            colors,
                            mono(),
                            px(crate::theme::mono_size()),
                            Some((self.selection.clone(), index)),
                            None,
                        )
                    })),
            )
    }

    fn assistant_footer(
        &self,
        colors: Palette,
        thread: usize,
        footer: CopyFooter,
        at: Option<(i64, u64)>,
        turn_metrics: Option<String>,
        now: chrono::DateTime<chrono::Local>,
        cx: &mut Context<Self>,
    ) -> Div {
        let copy_id = ElementId::from(SharedString::from(format!(
            "copy-assistant-{thread}-{}",
            footer.end
        )));
        let copied = md::recently_copied(&copy_id);
        row()
            .h(px(24.))
            .mt_1()
            .gap_2()
            .text_size(px(crate::theme::scaled_ui(11.5)))
            .text_color(rgb(colors.quiet))
            .child(
                row()
                    .id(copy_id.clone())
                    .h(px(24.))
                    .px(px(5.))
                    .gap_1()
                    .rounded(px(colors.corner(8.)))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .active(|s| s.opacity(0.8))
                    .child(
                        icon(if copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        })
                        .size(px(12.5))
                        .text_color(rgb(if copied {
                            colors.green
                        } else {
                            colors.quiet
                        })),
                    )
                    .child(if copied { "Copied" } else { "Copy" })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(blocks) = s.current_thread().map(|thread| &thread.blocks)
                            && footer.start <= footer.end
                            && footer.end <= blocks.len()
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                assistant_turn_markdown(blocks, footer.start, footer.end),
                            ));
                            md::mark_copied(copy_id.clone(), cx);
                        }
                    })),
            )
            .when_some(at, |s, (at, worked_ms)| {
                s.child(format!(
                    "{} · {}",
                    clock(at, now),
                    duration(worked_ms)
                ))
            })
            .when_some(turn_metrics, |s, metrics| {
                s.child(div().text_color(rgb(colors.quiet)).child("·")).child(
                    div()
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(10.5)))
                        .text_color(rgb(colors.quiet))
                        .child(metrics),
                )
            })
    }

    pub(super) fn image_lightbox_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (path, _label_text) = self.preview_image.as_ref()?;
        let img_path = path.clone();

        Some(
            div()
                .id("image-lightbox-backdrop")
                .debug_selector(|| "image-lightbox".into())
                .occlude()
                .absolute()
                .inset_0()
                .bg(Hsla::from(rgb(0x000000)).opacity(0.72))
                .flex()
                .items_center()
                .justify_center()
                .p(px(32.))
                .on_click(cx.listener(|s, _, _, cx| {
                    s.preview_image = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("image-lightbox-card")
                        .max_w(relative(0.86))
                        .max_h(relative(0.84))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.stop_propagation();
                        }))
                        .child(
                            img(img_path)
                                .max_w_full()
                                .max_h_full()
                                .rounded(px(10.))
                                .shadow_xl()
                                .object_fit(ObjectFit::ScaleDown),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Clicking a link in the transcript: web links go to the browser, paths to
    /// the project's files (agents link them as `src/x.rs`, `src/x.rs:12` or
    /// `file:///…`, or just write them), opened in a tab beside the chat.
    /// ⌘-click shows the path in Finder instead.
    fn link_opener(&self, cx: &mut Context<Self>) -> md::OnLink {
        let root = self.current_project().path.clone();
        let this = cx.entity().downgrade();
        std::rc::Rc::new(move |url: &str, window: &mut Window, cx: &mut App| {
            if md::is_web(url) {
                return cx.open_url(url);
            }
            match link_path(url, root.as_deref()) {
                Some((path, _)) if window.modifiers().platform && path.exists() => cx.reveal_path(&path),
                Some((path, lines)) if path.is_file() => {
                    this.update(cx, |s, cx| s.open_at(path, lines, cx)).ok();
                }
                Some((path, _)) if path.exists() => cx.reveal_path(&path),
                // Some other app's scheme, such as `vscode://` or `zed://`.
                _ if url.contains("://") => cx.open_url(url),
                _ => {}
            }
        })
    }

    fn build_transcript_plan(&self, thread: &Thread) -> TranscriptPlan {
        let completed_end = thread.active_turn_start().unwrap_or(thread.blocks.len());
        let footers: HashMap<usize, CopyFooter> =
            copy_footers(&thread.blocks[..completed_end], false)
                .into_iter()
                .map(|footer| (footer.render_at, footer))
                .collect();
        let mode = self.settings.activity;
        let mut folded = HashMap::new();
        if mode != ActivityMode::Visible {
            for run in activity_runs(&thread.blocks) {
                if run.end < thread.blocks.len()
                    || !thread.is_active()
                    || mode == ActivityMode::Hidden
                {
                    folded.insert(run.start, run.end);
                }
            }
        }

        let mut rows = Vec::new();
        let mut skip_until = 0;
        for (index, block) in thread.blocks.iter().enumerate() {
            if index < skip_until {
                continue;
            }
            if is_suppressed_permission(block) {
                continue;
            }
            if let Some(&end) = folded.get(&index) {
                // Hidden mode hides the steps, but a run that changed files
                // still shows its collapsed line and file chips.
                if mode == ActivityMode::Hidden && super::activity_cards::run_edits(&thread.blocks[index..end]).is_empty() {
                    skip_until = end;
                    continue;
                }
                let live = thread.state == ThreadState::Running
                    && thread.blocks[end..].iter().all(is_suppressed_permission);
                if live {
                    // Still running: keep the live cue instead of a finished summary.
                    rows.push(TranscriptRow::Activity { start: index, end, live });
                    skip_until = end;
                    continue;
                }
                rows.push(TranscriptRow::Summary {
                    start: index,
                    end,
                    expanded: self.open_summaries.contains(&(thread.id, index)),
                });
                skip_until = end;
                continue;
            }
            if is_activity(block) {
                let end = activity_run_end(&thread.blocks, index);
                let live = thread.state == ThreadState::Running
                    && thread.blocks[end..].iter().all(is_suppressed_permission);
                rows.push(TranscriptRow::Activity {
                    start: index,
                    end,
                    live,
                });
                skip_until = end;
                continue;
            }
            rows.push(TranscriptRow::Block {
                index,
                footer: footers.get(&index).copied(),
            });
        }
        if thread.state == ThreadState::Running
            && (mode == ActivityMode::Hidden
                || !thread
                    .blocks
                    .iter()
                    .rev()
                    .find(|block| !is_suppressed_permission(block))
                    .is_some_and(is_activity))
        {
            rows.push(TranscriptRow::Working);
        }
        if thread.problem.is_some() {
            rows.push(TranscriptRow::Problem);
        }
        if thread.state == ThreadState::Done
            && thread.blocks.iter().any(|block| matches!(block, Block::Tool(tool) if tool.status == Status::Done && !tool.diffs.is_empty()))
        {
            rows.push(TranscriptRow::Changes);
        }
        let prompts = thread
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(index, block)| match block {
                Block::User(message) => {
                    let line = message
                        .text
                        .lines()
                        .find(|line| !line.trim().is_empty())
                        .unwrap_or("")
                        .trim();
                    let preview = if line.chars().count() > 48 {
                        format!("{}…", line.chars().take(48).collect::<String>())
                    } else if line.is_empty() {
                        "Prompt".into()
                    } else {
                        line.to_string()
                    };
                    Some((index, preview))
                }
                _ => None,
            })
            .collect();
        let block_rows = rows
            .iter()
            .enumerate()
            .filter_map(|(row, spec)| spec.block().map(|block| (block, row)))
            .collect();
        TranscriptPlan {
            rows: Rc::new(rows),
            prompts: Rc::new(prompts),
            block_rows: Rc::new(block_rows),
        }
    }

    fn transcript_plan(&self, thread: &Thread) -> (Rc<TranscriptPlan>, bool) {
        let key = TranscriptPlanKey {
            thread: thread.id,
            revision: thread.transcript_revision(),
            blocks: thread.blocks.len(),
            activity: self.settings.activity,
            summary_revision: self.transcript_summary_revision.get(),
            queued: thread.queued.len(),
            state: thread.state,
            has_problem: thread.problem.is_some(),
        };
        let mut cache = self.transcript_plan.borrow_mut();
        if let Some((cached_key, plan)) = &cache.plan
            && *cached_key == key
        {
            return (plan.clone(), false);
        }
        let plan = Rc::new(self.build_transcript_plan(thread));
        cache.plan = Some((key, plan.clone()));
        (plan, true)
    }

    pub(super) fn transcript_row_for_block(&self, block: usize) -> Option<usize> {
        let thread = self.current_thread()?;
        let (plan, changed) = self.transcript_plan(thread);
        if changed {
            self.sync_transcript_logical(thread, plan.rows.as_ref());
        }
        plan.block_rows.get(&block).copied()
    }

    fn sync_transcript_logical(&self, thread: &Thread, rows: &[TranscriptRow]) {
        let mut selection = self.selection.borrow_mut();
        selection.begin_transcript_sync(thread.id);
        let mut shown = BTreeSet::new();
        for row in rows {
            let Some(index) = row.block() else { continue };
            let source = match thread.blocks.get(index) {
                Some(Block::User(message)) => Some((message.text.as_ref(), false)),
                Some(Block::Text(text)) => Some((text.trim(), false)),
                Some(Block::SignIn {
                    command: Some(command),
                    ..
                }) => Some((command.as_str(), true)),
                _ => None,
            };
            let Some((source, fenced)) = source else {
                continue;
            };
            shown.insert(index);
            let unchanged = if fenced {
                selection.transcript_fenced_source_matches(index, source)
            } else {
                selection.transcript_source_matches(index, source)
            };
            if unchanged {
                continue;
            }
            let source = if fenced {
                format!("```sh\n{source}\n```")
            } else {
                source.to_string()
            };
            #[cfg(test)]
            {
                self.transcript_probe.borrow_mut().logical_markdown_parses += 1;
            }
            selection.update_transcript_block(
                index,
                source.clone(),
                md::logical_segments(&source, md::Breaks::Hard),
            );
        }
        selection.finish_transcript_sync(&shown);
    }

    #[cfg(test)]
    pub(super) fn transcript_render_probe(&self) -> super::transcript::TranscriptRenderProbe {
        self.transcript_probe.borrow().clone()
    }

    fn render_transcript_row(
        &self,
        row_spec: TranscriptRow,
        window: &Window,
        colors: Palette,
        now: chrono::DateTime<chrono::Local>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(thread) = self.current_thread() else {
            return div().into_any_element();
        };
        let on_link = self.link_opener(cx);
        match row_spec {
            TranscriptRow::Activity { start, end, live } => self
                .action_timeline_card(window, colors, thread, start, end, live, false, true, cx)
                .into_any_element(),
            TranscriptRow::Summary {
                start,
                end,
                expanded,
            } => self
                .action_timeline_card(window, colors, thread, start, end, false, true, expanded, cx)
                .into_any_element(),
            TranscriptRow::Block { index, footer } => {
                let Some(block) = thread.blocks.get(index) else {
                    return div().into_any_element();
                };
                let content = match block {
                    Block::User(message) => self
                        .user_block(colors, thread, index, message, now, &on_link, cx)
                        .into_any_element(),
                    Block::TurnEnded { at, worked_ms } => {
                        let turn_metrics =
                            turn_record_for_end(thread, *at).and_then(turn_metrics_label);
                        if let Some(footer) = footer {
                            self.assistant_footer(
                                colors,
                                thread.id,
                                footer,
                                Some((*at, *worked_ms)),
                                turn_metrics,
                                now,
                                cx,
                            )
                            .into_any_element()
                        } else {
                            row()
                                .h(px(22.))
                                .gap_2()
                                .child(meta(
                                    colors,
                                    format!(
                                        "{} · {}",
                                        duration(*worked_ms),
                                        clock(*at, now)
                                    ),
                                ))
                                .when_some(turn_metrics, |s, metrics| {
                                    s.child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(11.)))
                                            .text_color(rgb(colors.quiet))
                                            .child("·"),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono())
                                            .text_size(px(crate::theme::scaled_mono(10.)))
                                            .text_color(rgb(colors.quiet))
                                            .child(metrics),
                                    )
                                })
                                .into_any_element()
                        }
                    }
                    Block::Text(text) => {
                        let id = SharedString::from(format!("md-{}-{index}", thread.id));
                        let source = text.trim();
                        // Only the reply still arriving paces and fades in.
                        let streaming = thread.state.busy() && index + 1 == thread.blocks.len();
                        let reveal_at = std::time::Instant::now();
                        let body = match super::reveal::frame(&id, source, streaming, reveal_at) {
                            Some(frame) => {
                                let (body, words) = md::render_revealing(
                                    id.clone(),
                                    &frame.text,
                                    md::Breaks::Hard,
                                    colors,
                                    mono(),
                                    px(crate::theme::mono_size()),
                                    Some((self.selection.clone(), index)),
                                    Some(on_link.clone()),
                                    frame.fade,
                                );
                                if super::reveal::drew(&id, words, reveal_at) {
                                    window.request_animation_frame();
                                }
                                body
                            }
                            None => md::render(
                                id,
                                source,
                                md::Breaks::Hard,
                                colors,
                                mono(),
                                px(crate::theme::mono_size()),
                                Some((self.selection.clone(), index)),
                                Some(on_link.clone()),
                            ),
                        };
                        div()
                            .debug_selector(move || format!("prompt-text-{index}"))
                            .py(px(5.))
                            .child(body)
                            .into_any_element()
                    }
                    Block::Thought(text) => self
                        .thought_block(colors, thread.id, index, text, cx)
                        .into_any_element(),
                    Block::Tool(tool) => self
                        .tool_block(window, colors, thread.id, index, tool, cx)
                        .into_any_element(),
                    Block::Permission(permission) => {
                        if permission.chosen.is_some() && permission.allowed() == Some(true) {
                            div().into_any_element()
                        } else {
                            self.permission_block(colors, permission, cx)
                                .into_any_element()
                        }
                    }
                    Block::Shell(shell) => self
                        .shell_block(colors, thread.id, index, shell, cx)
                        .into_any_element(),
                    Block::Ask(ask) => self
                        .ask_block(window, colors, thread.id, ask, cx)
                        .into_any_element(),
                    Block::Notice(text) => row()
                        .items_start()
                        .py(px(4.))
                        .gap_2()
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .text_color(rgb(colors.muted))
                        .child(
                            row().h(px(19.)).child(
                                icon(IconName::Info)
                                    .size(px(13.))
                                    .text_color(rgb(colors.quiet)),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .line_height(relative(1.5))
                                .child(text.clone()),
                        )
                        .into_any_element(),
                    Block::SignIn { agent, command } => self
                        .sign_in_block(colors, thread.id, index, agent, command.as_deref())
                        .into_any_element(),
                    Block::Handoff { from, to, delta, note, brief, .. } => {
                        // Only the latest handoff, with nothing said since, can be taken back.
                        let undoable = thread.undoable_hand_off().is_some()
                            && !thread.blocks[index + 1..].iter().any(|b| matches!(b, Block::Handoff { .. }));
                        let mut label = if *delta {
                            format!("Handed back from {from} to {to} · {to} resumes its session")
                        } else {
                            format!("Handed off from {from} to {to}")
                        };
                        if *note {
                            label.push_str(" · with a note");
                        }
                        let key = (thread.id, index);
                        let open = self.open_handoffs.contains(&key);
                        let divider = row()
                            .py(px(6.))
                            .gap_2()
                            .child(div().flex_1().h(px(1.)).bg(rgb(colors.border)))
                            .child(
                                row()
                                    .id(ElementId::from(SharedString::from(format!("handoff-{}-{index}", thread.id))))
                                    .gap_1()
                                    .px(px(5.))
                                    .rounded(px(colors.corner(6.)))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(colors.hover)))
                                    .child(meta(colors, label))
                                    .child(meta(colors, if open { "Hide what was sent".into() } else { "Show what was sent".into() }))
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if !s.open_handoffs.remove(&key) {
                                            s.open_handoffs.insert(key);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .when(undoable, |row| {
                                row.child(
                                    div()
                                        .id(ElementId::from(SharedString::from(format!("undo-handoff-{}-{index}", thread.id))))
                                        .px(px(5.))
                                        .rounded(px(colors.corner(6.)))
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .text_color(rgb(colors.muted))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                        .child("Undo")
                                        .on_click(cx.listener(|s, _, _, cx| s.undo_agent_switch(cx))),
                                )
                            })
                            .child(div().flex_1().h(px(1.)).bg(rgb(colors.border)));
                        if open {
                            col()
                                .child(divider)
                                .child(
                                    div()
                                        .mb_2()
                                        .p_2()
                                        .rounded(px(colors.corner(8.)))
                                        .border_1()
                                        .border_color(rgb(colors.border))
                                        .text_size(px(crate::theme::scaled_ui(11.5)))
                                        .text_color(rgb(colors.muted))
                                        .line_height(relative(1.5))
                                        .child(brief.clone()),
                                )
                                .into_any_element()
                        } else {
                            divider.into_any_element()
                        }
                    }
                };
                if let Some(footer) = footer
                    && !matches!(block, Block::TurnEnded { .. })
                {
                    return col()
                        .child(content)
                        .child(self.assistant_footer(colors, thread.id, footer, None, None, now, cx))
                        .into_any_element();
                }
                content
            }
            TranscriptRow::Working => self.working_header(colors, thread.ready, thread.active_turn_worked_ms()).into_any_element(),
            TranscriptRow::Problem => thread.problem.as_ref().map_or_else(
                || div().into_any_element(),
                |problem| {
                    row()
                        .items_start()
                        .py(px(4.))
                        .gap_2()
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .child(
                            row().h(px(19.)).child(
                                icon(IconName::TriangleAlert)
                                    .size(px(13.))
                                    .text_color(rgb(colors.red)),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .line_height(relative(1.5))
                                .child(problem.clone()),
                        )
                        .into_any_element()
                },
            ),
            TranscriptRow::Changes => {
                let changes = thread.changes();
                let (adds, dels) = changes.iter().fold((0, 0), |(adds, dels), change| {
                    (adds + change.adds, dels + change.dels)
                });
                self.changes_card(colors, changes.len(), adds, dels, cx)
                    .into_any_element()
            }
        }
    }

    /// Minimal inline execution status strip docked flush above the composer divider,
    /// replacing the heavy floating "Working / esc to interrupt" card. Keeps
    /// `chat-plan-toggle` compact and functional whenever a plan checklist exists.
    fn shadow_verify_bar(&self, colors: Palette, thread: &Thread, cx: &mut Context<Self>) -> Option<Div> {
        if thread.state.busy() {
            return None;
        }
        let res = self.shadow_results.get(&thread.id)?;
        let bar = match &res.status {
            crate::shadow_verifier::ShadowVerifyStatus::Passed => row()
                .id(("shadow-verify-passed", thread.id))
                .h(px(24.))
                .px(px(10.))
                .gap(px(6.))
                .rounded_full()
                .bg(rgb(colors.green_tint))
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.green))
                .child("Verified ✓")
                .child(
                    div()
                        .text_size(px(crate::theme::scaled_ui(11.)))
                        .text_color(rgb(colors.muted))
                        .child(format!("{} · {}ms", res.check_name, res.duration_ms)),
                )
                .into_any_element(),
            crate::shadow_verifier::ShadowVerifyStatus::Failed {
                error_count,
                repair_prompt,
                ..
            } => {
                let repair = repair_prompt.clone();
                row()
                    .id(("shadow-verify-failed", thread.id))
                    .h(px(24.))
                    .px(px(10.))
                    .gap(px(6.))
                    .rounded_full()
                    .bg(rgb(colors.red_tint))
                    .border_1()
                    .border_color(rgb(colors.red))
                    .cursor_pointer()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.red))
                    .hover(|s| s.opacity(0.9))
                    .on_click(cx.listener(move |s, _, window, cx| {
                        s.apply_shadow_fix(repair.clone(), window, cx);
                    }))
                    .child(format!(
                        "Shadow check ({}): {} errors · Auto-Fix",
                        res.check_name, error_count
                    ))
                    .into_any_element()
            }
        };
        Some(
            div()
                .flex_shrink_0()
                .w_full()
                .px_5()
                .pb(px(4.))
                .child(div().w_full().max_w(px(COLUMN)).mx_auto().child(row().child(bar))),
        )
    }

    fn chat_plan_card(&self, colors: Palette, thread: &Thread, cx: &mut Context<Self>) -> Option<Div> {
        use crate::agent::Step;
        let busy = thread.state.busy();
        let has_plan = !thread.plan.is_empty();
        if !busy && !has_plan {
            return None;
        }
        let open = self.chat_plan_open;
        let elapsed_label = thread
            .active_turn_worked_ms()
            .filter(|&ms| ms >= 1000)
            .map(duration);

        let left_slot: AnyElement = if has_plan {
            let total = thread.plan.len();
            let done = thread.plan.iter().filter(|(s, _)| *s == Step::Done).count();
            let active_step = thread
                .plan
                .iter()
                .find(|(s, _)| *s == Step::Doing)
                .map(|(_, text)| text.as_str());
            let all_done = done == total;
            let header_status: AnyElement = if active_step.is_some() && busy {
                working_dots(("chat-plan-header", thread.id), colors.muted)
            } else if all_done {
                icon(IconName::CircleCheck)
                    .size(px(14.))
                    .text_color(rgb(colors.quiet))
                    .into_any_element()
            } else {
                div()
                    .size(px(14.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(colors.muted))
                    .into_any_element()
            };
            let header_title = if !open {
                active_step
                    .map(str::to_string)
                    .unwrap_or_else(|| if all_done { "All tasks done".into() } else { "Tasks".into() })
            } else if all_done {
                "Tasks · All done".into()
            } else {
                "Tasks".into()
            };
            row()
                .id("chat-plan-toggle")
                .debug_selector(|| "chat-plan-toggle".into())
                .flex_1()
                .min_w_0()
                .h(px(24.))
                .px(px(4.))
                .gap(px(6.))
                .items_center()
                .rounded(px(colors.corner(6.)))
                .cursor_pointer()
                .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.5)))
                .active(|s| s.opacity(0.8))
                .on_click(cx.listener(|s, _, _, cx| {
                    s.chat_plan_open = !s.chat_plan_open;
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(14.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(header_status),
                )
                .child(
                    one_line(header_title, 18.)
                        .flex_1()
                        .min_w_0()
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(11.5)))
                        .text_color(rgb(if !open && active_step.is_some() {
                            colors.text
                        } else {
                            colors.muted
                        })),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(10.5)))
                        .text_color(rgb(colors.quiet))
                        .child(format!("{done}/{total}")),
                )
                .child(
                    icon(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(12.))
                    .text_color(rgb(colors.quiet)),
                )
                .into_any_element()
        } else {
            let phase = if !thread.ready {
                "Starting agent…".to_string()
            } else if let Some(tool_title) = thread.blocks.iter().rev().find_map(|b| match b {
                Block::Tool(t) if t.status == Status::Running => {
                    Some(self.compact_title(&t.title, 56))
                }
                _ => None,
            }) {
                tool_title
            } else if let Some(thought) = thread.blocks.iter().rev().find_map(|b| match b {
                Block::Thought(text) => super::activity_cards::thought_lines(text).last().map(|l| middle_truncate(l.as_ref(), 56)),
                _ => None,
            }) {
                thought
            } else {
                "Running".to_string()
            };
            row()
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .items_center()
                .child(pulsating_dot(("chat-live-dot", thread.id), colors.amber))
                .child(
                    one_line(phase, 18.)
                        .flex_1()
                        .min_w_0()
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(11.5)))
                        .text_color(rgb(colors.muted)),
                )
                .into_any_element()
        };

        let header = row()
            .min_h(px(24.))
            .gap(px(8.))
            .items_center()
            .child(left_slot)
            .when_some(elapsed_label.filter(|_| busy), |s, dur| {
                s.child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(11.)))
                        .text_color(rgb(colors.quiet))
                        .child(dur),
                )
            })
            .when(busy, |s| {
                s.child(
                    div()
                        .id("inline-esc-interrupt")
                        .flex_shrink_0()
                        .h(px(20.))
                        .px(px(5.))
                        .flex()
                        .items_center()
                        .rounded(px(colors.corner(5.)))
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(10.5)))
                        .text_color(rgb(colors.quiet))
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(colors.red)).bg(Hsla::from(rgb(colors.red_tint)).opacity(0.6)))
                        .active(|s| s.opacity(0.8))
                        .on_click(cx.listener(|s, _, _, cx| s.stop(cx)))
                        .child("esc to interrupt"),
                )
            });

        let mut strip = col()
            .w_full()
            .px(px(6.))
            .py(px(4.))
            .border_t_1()
            .border_color(rgb(colors.row_border))
            .child(header);

        if has_plan && open {
            strip = strip.child(
                div()
                    .mt(px(4.))
                    .mb(px(2.))
                    .child(Self::plan_checklist(colors, thread.id, "chat-plan-step", &thread.plan, busy)),
            );
        }

        Some(
            div()
                .flex_shrink_0()
                .w_full()
                .px_5()
                .child(div().w_full().max_w(px(COLUMN)).mx_auto().px(px(14.)).child(strip)),
        )
    }

    pub(super) fn chat_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else {
            return empty(colors, Glyph::Message, "No thread selected", "Pick a thread on the left, or start a new one with ⌘ N.").into_any_element();
        };
        // The column gets its width in pixels, from the last frame's bounds. With a
        // percentage width GPUI sized the column before its text had wrapped, so the
        // scroll range stopped short of the last lines.
        let available = self.transcript.bounds().size.width;
        // ScrollHandle bounds are from the previous layout. Repaint this pane
        // once after its width changes, so the pixel-sized transcript column
        // remeasures after either widening or narrowing.
        let this = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            let _ = this.update(cx, |s, cx| {
                if s.transcript.bounds().size.width != available
                    || s.transcript
                        .has_stub_rows_above(super::transcript::LEADING_PREMEASURE_ROWS)
                {
                    cx.notify();
                }
            });
        });
        // Where the selection was last painted, for its "Add to chat" button,
        // before text records where it lands this time.
        let selection_ends = {
            let selection = self.selection.borrow();
            (!selection.is_empty() && !selection.dragging).then(|| selection.ends())
        };
        #[cfg(test)]
        {
            let peak_rich_rows_built = self.transcript_probe.borrow().peak_rich_rows_built;
            *self.transcript_probe.borrow_mut() = super::transcript::TranscriptRenderProbe {
                peak_rich_rows_built,
                ..Default::default()
            };
        }
        let (plan, plan_changed) = self.transcript_plan(thread);
        let prompts = plan.prompts.clone();
        let active_prompt = if prompts.is_empty() {
            None
        } else if self.follow {
            Some(prompts.len() - 1)
        } else {
            let view = self.transcript.bounds();
            let threshold = view.top() + view.size.height * 0.4;
            let first_row = self.transcript.first_visible_row();
            let selection = self.selection.borrow();
            let mut active = prompts
                .partition_point(|(block, _)| {
                    plan.block_rows
                        .get(block)
                        .is_some_and(|row| *row <= first_row)
                })
                .saturating_sub(1);
            for (idx, (block, _)) in prompts.iter().enumerate().skip(active + 1) {
                let row = plan.block_rows.get(block).copied().unwrap_or(usize::MAX);
                let Some(top) = selection.block_top(*block) else {
                    // Rows after the first visible one are ordered; the first
                    // unpainted prompt is beyond this virtual viewport.
                    if row > first_row {
                        break;
                    }
                    continue;
                };
                if top > threshold {
                    break;
                }
                active = idx;
            }
            Some(active)
        };
        let rows = plan.rows.clone();
        if plan_changed {
            // Logical source records must be current before find/reveal resolves
            // against them, but steady scroll frames need neither full scan.
            self.sync_transcript_logical(thread, rows.as_ref());
        }
        // Built before the segments are forgotten: it counts matches in them.
        let find_bar = self.thread_find_open.then(|| self.thread_find_bar(colors, cx));
        // A picked search result is found among them too.
        self.resolve_reveal(window, colors);
        self.selection.borrow_mut().begin_virtual_frame();
        let show_rail = !prompts.is_empty() && (available == px(0.) || available >= px(520.));
        let compact_rail = show_rail && (available == px(0.) || available < px(COLUMN + 56.));
        let row_count = rows.len();
        #[cfg(test)]
        {
            self.transcript_probe.borrow_mut().total_rows = row_count;
        }
        let thread_changed = self.transcript.sync_thread(thread.id, row_count);
        self.transcript.remeasure_for_geometry(
            self.transcript.bounds().size.width,
            px(crate::theme::scaled_ui(12.)),
        );
        {
            let mut bound = self.transcript_bound_rows.borrow_mut();
            let rows_changed = bound.as_ref().is_none_or(|old| !Rc::ptr_eq(old, &rows));
            if !thread_changed
                && rows_changed
                && let Some(previous) = bound.as_deref()
                && previous.as_slice() != rows.as_ref()
            {
                let prefix = previous
                    .iter()
                    .zip(rows.iter())
                    .take_while(|(old, new)| old == new)
                    .count();
                let suffix = previous[prefix..]
                    .iter()
                    .rev()
                    .zip(rows[prefix..].iter().rev())
                    .take_while(|(old, new)| old == new)
                    .count();
                let old_end = previous.len() - suffix;
                self.transcript.sync_rows(row_count, prefix..old_end);
            }
            if thread_changed || rows_changed {
                *bound = Some(rows.clone());
            }
        }
        if self.follow && self.holding_transcript.is_none() {
            self.transcript.scroll_to_bottom();
        }
        self.transcript
            .prepare_leading_overdraw(super::transcript::LEADING_PREMEASURE_ROWS);
        let row_state = self.transcript.state();
        let workspace = cx.entity().clone();
        let rows_for_render = rows;
        let initial_measurement_rows = self.transcript.initial_measurement_rows();
        let transcript_for_measure = self.transcript.clone();
        let left_padding = if compact_rail { 34. } else { 20. };
        #[cfg(test)]
        let probe = self.transcript_probe.clone();
        let now = chrono::Local::now();
        let list = gpui::list(row_state, move |index, window, app| {
            let Some(row) = rows_for_render.get(index).copied() else {
                return div().into_any_element();
            };
            if initial_measurement_rows.get() > 0 {
                initial_measurement_rows.set(initial_measurement_rows.get() - 1);
                return div().w_full().h(px(64.)).into_any_element();
            }
            transcript_for_measure.mark_measured(index);
            #[cfg(test)]
            {
                let mut probe = probe.borrow_mut();
                probe.built_rows.push(index);
                if let Some(block) = row.block() {
                    probe.built_block_ids.push(block);
                }
                probe.peak_rich_rows_built = probe.peak_rich_rows_built.max(probe.built_rows.len());
            }
            div()
                .w_full()
                .pl(px(left_padding))
                .pr_5()
                .pt(px(if index == 0 { 12. } else { 4. }))
                .pb(px(if index + 1 == rows_for_render.len() {
                    20.
                } else {
                    4.
                }))
                .child(div().w_full().max_w(px(COLUMN)).mx_auto().child(
                    workspace.update(app, |workspace, cx| {
                        workspace.render_transcript_row(row, window, colors, now, cx)
                    }),
                ))
                .into_any_element()
        })
        .size_full();
        let transcript = if thread.blocks.is_empty() && thread.problem.is_none() {
            div()
                .relative()
                .flex_1()
                .size_full()
                .child(super::ink_field::InkField::new(colors))
                .child(
                    col()
                        .relative()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .child(super::retro_mac::RetroMac::new(colors, self.composer.read(cx).value()))
                        .child(
                            col()
                                .mt_4()
                                .gap_1()
                                .items_center()
                                .text_size(px(crate::theme::scaled_ui(12.)))
                                .text_color(rgb(colors.muted))
                                .child(format!(
                                    "{} · {}",
                                    self.current_project().name,
                                    self.agent_name(thread)
                                ))
                                .child(
                                    row()
                                        .gap_2()
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .text_color(rgb(colors.quiet))
                                        .child("@ to mention files")
                                        .child("·")
                                        .child("/ for commands")
                                        .child("·")
                                        .child("⌃` for terminal"),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            let transcript = div()
                .id("transcript")
                .size_full()
                // A sideways swipe belongs to the code block under it. Unrestricted,
                // gpui turns a purely sideways delta into an up-and-down one here,
                // and the transcript jumps away from the block being scrolled.
                .map(|mut d| {
                    d.style().restrict_scroll_to_axis = Some(true);
                    d
                })
                // Any scroll up lets go of the end; reaching it again takes hold.
                .on_scroll_wheel(cx.listener(|s, e: &ScrollWheelEvent, _, cx| {
                    s.smooth_scroll_generation = s.smooth_scroll_generation.wrapping_add(1);
                    let prev_follow = s.follow;
                    let dy = e.delta.pixel_delta(px(16.)).y;
                    if dy > px(0.) {
                        s.follow = false;
                    } else if dy < px(0.) {
                        let end = -s.transcript.max_offset().height;
                        s.follow = s.transcript.offset().y + dy <= end + px(2.);
                    }
                    if s.follow != prev_follow {
                        cx.notify();
                    }
                }))
                // Dragging over text selects it; ⌘ C copies it.
                .on_mouse_down(MouseButton::Left, cx.listener(|s, e: &MouseDownEvent, window, cx| {
                    s.line_selection = None;
                    if s.selection.borrow_mut().press(e.position, e.click_count, e.modifiers.shift) {
                        // Away from the composer, so ⌘ C reaches the transcript.
                        s.focus.focus(window);
                    }
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                    if e.pressed_button == Some(MouseButton::Left) && s.selection.borrow_mut().drag(e.position) {
                        cx.notify();
                    }
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, cx| {
                    s.selection.borrow_mut().dragging = false;
                    cx.notify();
                }))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, cx| {
                    s.selection.borrow_mut().dragging = false;
                    cx.notify();
                }))
                .child(list.mx_auto());
            // The scrollbar moves the view without wheel events: a drag that ends
            // off the end lets go of it, and one that ends at the end takes hold.
            // A click that doesn't move the view leaves `follow` as it was.
            let release = |s: &mut Self, cx: &mut Context<Self>| {
                let Some(pressed) = s.holding_transcript.take() else { return };
                let now = s.transcript.offset().y;
                if now != pressed {
                    s.follow = now <= -s.transcript.max_offset().height + px(2.);
                }
                if s.follow {
                    s.transcript.scroll_to_bottom();
                }
                cx.notify();
            };
            div()
                .relative()
                .size_full()
                .capture_any_mouse_down(cx.listener(|s, _, _, _| s.holding_transcript = Some(s.transcript.offset().y)))
                .capture_any_mouse_up(cx.listener(move |s, _, _, cx| release(s, cx)))
                .on_mouse_up_out(MouseButton::Left, cx.listener(move |s, _, _, cx| release(s, cx)))
                .child(transcript)
                .slim_vertical_scrollbar(&self.transcript.state())
                .into_any_element()
        };
        let prompt_rail = show_rail.then(|| {
            div()
                .absolute()
                .left_3()
                .top_0()
                .bottom_0()
                .flex()
                .flex_col()
                .justify_center()
                .child(
                    col()
                        .id("prompt-rail")
                        .debug_selector(|| "prompt-rail".into())
                        .gap(px(1.))
                        .children(prompts.iter().cloned().enumerate().map(
                            |(idx, (block_idx, preview))| {
                                let is_active = active_prompt == Some(idx);
                                div()
                                    .id(("prompt-dot", block_idx))
                                    .debug_selector(move || format!("prompt-dot-{block_idx}"))
                                    .w(px(12.))
                                    .h(px(10.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(preview.clone()).build(window, cx)
                                    })
                                    .on_click(cx.listener(move |s, _, window, cx| {
                                        s.follow = false;
                                        let top = s.selection.borrow().block_top(block_idx);
                                        if let Some(y) = top {
                                            let view = s.transcript.bounds();
                                            let offset = s.transcript.offset();
                                            let max = s.transcript.max_offset().height;
                                            let to = (offset.y - (y - (view.top() + px(16.))))
                                                .clamp(-max, px(0.));
                                            s.scroll_transcript_smoothly(to, window, cx);
                                        } else if let Some(row) =
                                            s.transcript_row_for_block(block_idx)
                                        {
                                            s.transcript.reveal_row(row);
                                            cx.notify();
                                        } else {
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        div()
                                            .size(px(5.))
                                            .rounded_full()
                                            .bg(rgb(if is_active {
                                                colors.text
                                            } else {
                                                colors.quiet
                                            }))
                                            .when(!is_active, |d| {
                                                d.opacity(0.45).hover(|d| d.opacity(0.9))
                                            }),
                                    )
                            },
                        )),
                )
        });
        let show_scroll_to_latest = !(thread.blocks.is_empty() && thread.problem.is_none())
            && !self.follow
            && self.transcript.max_offset().height > px(24.)
            && self.transcript.offset().y > -self.transcript.max_offset().height + px(24.);
        let scroll_to_latest = show_scroll_to_latest.then(|| {
            div()
                .absolute()
                .bottom(px(14.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("scroll-to-latest")
                        .debug_selector(|| "scroll-to-latest".into())
                        .occlude()
                        .size(px(34.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(Hsla::from(rgb(colors.popover)).opacity(0.92))
                        .border_1()
                        .border_color(Hsla::from(rgb(colors.border)).opacity(0.85))
                        .shadow_md()
                        .text_color(rgb(colors.muted))
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(rgb(colors.popover_hover))
                                .border_color(rgb(colors.border))
                                .text_color(rgb(colors.text))
                        })
                        .active(|s| s.opacity(0.85))
                        .tooltip(|w, cx| Tooltip::new("Scroll to latest").build(w, cx))
                        .child(icon(IconName::ArrowDown).size(px(15.)))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.smooth_scroll_generation = s.smooth_scroll_generation.wrapping_add(1);
                            s.follow = true;
                            s.transcript.scroll_to_bottom();
                            cx.notify();
                        })),
                )
        });
        col()
            .id(CHAT_DROP)
            .group(CHAT_DROP)
            .relative()
            .size_full()
            .debug_selector(|| CHAT_DROP.into())
            .on_drop(cx.listener(|s, paths: &ExternalPaths, window, cx| {
                s.insert_dropped_paths(paths.paths(), window, cx);
            }))
            .child(div().relative().flex_1().min_h_0().child(transcript).children(prompt_rail).children(scroll_to_latest).children(find_bar).when_some(selection_ends, |s, (start, end)| {
                // Below the selection's last line; above its first when the end is
                // scrolled away; in the transcript's corner when both are.
                let view = self.transcript.bounds();
                let visible = |p: &Point<Pixels>| p.y >= view.top() && p.y <= view.bottom();
                let (corner, at) = match (end.filter(visible), start.filter(visible)) {
                    (Some(end), _) => (Corner::TopLeft, point(end.x, end.y + px(6.))),
                    (None, Some(start)) => (Corner::BottomLeft, point(start.x, start.y - px(6.))),
                    (None, None) => (Corner::BottomRight, view.bottom_right() - point(px(16.), px(12.))),
                };
                s.child(
                    deferred(
                        anchored()
                            .anchor(corner)
                            .position(at)
                            .snap_to_window_with_margin(px(8.))
                            .child(self.add_to_chat_button("add-selection", cx)),
                    )
                    .with_priority(1),
                )
            }))
            .when_some(self.chat_plan_card(colors, thread, cx), |c, card| c.child(card))
            .when_some(self.shadow_verify_bar(colors, thread, cx), |c, bar| c.child(bar))
            .child(div().flex_shrink_0().w_full().child(self.composer_view(colors, thread, window, cx)))
            .when(self.shooting_stars_on(), |c| {
                c.child(super::stars::ShootingStarsField::new(colors))
            })
            .when(self.snow_on(), |c| {
                c.child(super::snow::SnowField::new(
                    colors,
                    self.anchors.clone(),
                    self.snow_typing_pulse,
                    self.snow_typing_u,
                ))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tool_output_images_are_drawn_not_listed() {
        let dir = std::env::temp_dir().join(format!("chat-tool-images-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a b")).unwrap();
        let (one, two) = (dir.join("a b/one.jpg"), dir.join("two.png"));
        std::fs::write(&one, b"x").unwrap();
        std::fs::write(&two, b"x").unwrap();
        let output = format!(
            "Read /tmp/b.jpg\n\n\n![image](<{}>)\n\n![shot]({})\n![gone](/nowhere/x.png)",
            one.display(),
            two.display()
        );
        let (text, pictures) = super::super::activity_cards::output_images(&output);
        assert_eq!(pictures, [one, two]);
        assert_eq!(text, "Read /tmp/b.jpg\n\n![gone](/nowhere/x.png)", "one that isn't there stays as text");
        assert_eq!(super::super::activity_cards::output_images("plain").0, "plain");
        let _ = std::fs::remove_dir_all(dir);
    }

    use super::{
        CopyFooter, Mentions, activity_runs, activity_summary, assistant_turn_markdown,
        copy_footers, replace_file_mentions,
    };
    use crate::{
        agent::{Kind, Status},
        model::{Block, Message, ToolCall},
    };

    fn tool(kind: Kind, status: Status, file: Option<&str>) -> Block {
        Block::Tool(ToolCall {
            id: String::new(),
            title: "t".into(),
            kind,
            status,
            diffs: vec![],
            output: String::new(),
            locations: file.map(|f| vec![f.into()]).unwrap_or_default(),
        })
    }

    #[test]
    fn activity_runs_split_at_prose() {
        let blocks = vec![
            Block::Thought("Planning".into()),
            tool(Kind::Read, Status::Done, None),
            Block::Text("Found it".into()),
            tool(Kind::Execute, Status::Done, None),
        ];
        assert_eq!(activity_runs(&blocks), [0..2, 3..4]);
    }

    #[test]
    fn turn_copy_keeps_steered_prompts_inside_the_turn() {
        let blocks = vec![
            Block::User(Message {
                text: "Prompt".into(),
                at: None,
            }),
            Block::Text("One ".into()),
            Block::User(Message {
                text: "Steer".into(),
                at: None,
            }),
            Block::Text("Two".into()),
            Block::TurnEnded {
                at: 1,
                worked_ms: 2,
            },
        ];
        let end = blocks.len() - 1;
        assert_eq!(assistant_turn_markdown(&blocks, 0, end), "One \n\nTwo");
        assert_eq!(
            copy_footers(&blocks, false),
            [CopyFooter {
                render_at: end,
                start: 0,
                end
            }]
        );
    }

    #[test]
    fn legacy_and_modern_replies_get_separate_footers() {
        let blocks = vec![
            Block::User(Message {
                text: "One".into(),
                at: Some(1_000),
            }),
            Block::Text("Answer one".into()),
            Block::User(Message {
                text: "Two".into(),
                at: Some(2_000),
            }),
            Block::Text("Answer two".into()),
            Block::User(Message {
                text: "Modern".into(),
                at: Some(10_000),
            }),
            Block::Text("Modern answer".into()),
            Block::User(Message {
                text: "First steer".into(),
                at: Some(10_500),
            }),
            Block::User(Message {
                text: "Second steer".into(),
                at: Some(11_000),
            }),
            Block::Text("Steered conclusion".into()),
            Block::TurnEnded {
                at: 12_000,
                worked_ms: 2_500,
            },
        ];
        assert_eq!(
            copy_footers(&blocks, false),
            [
                CopyFooter {
                    render_at: 1,
                    start: 1,
                    end: 2
                },
                CopyFooter {
                    render_at: 3,
                    start: 3,
                    end: 4
                },
                CopyFooter {
                    render_at: 9,
                    start: 4,
                    end: 9
                },
            ]
        );

        let no_reply = [Block::User(Message {
            text: "Only prompt".into(),
            at: None,
        })];
        assert!(copy_footers(&no_reply, false).is_empty());
    }

    #[test]
    fn active_turn_cutoff_and_tool_only_turn_do_not_offer_copy() {
        let active = [
            Block::User(Message {
                text: "Prompt".into(),
                at: None,
            }),
            Block::Text("Partial".into()),
            Block::User(Message {
                text: "Steer".into(),
                at: None,
            }),
            Block::Text("Still partial".into()),
        ];
        let tool_only = [
            Block::User(Message {
                text: "Prompt".into(),
                at: None,
            }),
            tool(Kind::Execute, Status::Done, None),
            Block::TurnEnded {
                at: 1,
                worked_ms: 2,
            },
        ];

        assert!(copy_footers(&active[..0], false).is_empty());
        assert!(copy_footers(&tool_only, false).is_empty());
    }

    #[test]
    fn summaries_read_like_a_sentence() {
        let run = vec![
            tool(Kind::Execute, Status::Done, None),
            tool(Kind::Read, Status::Done, Some("/a/b.rs")),
            tool(Kind::Read, Status::Done, Some("/a/c.rs")),
            tool(Kind::Execute, Status::Failed, None),
        ];
        assert_eq!(activity_summary(&run), "Ran 2 commands, read 2 files, 1 failed");
        assert_eq!(activity_summary(&run[1..2]), "Read b.rs");
        assert_eq!(activity_summary(&[Block::Thought("x".into())]), "Thought");
    }
    use super::super::mentions::path_mention as file_mention;
    use std::path::Path;

    #[test]
    fn file_links_resolve_against_the_project() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let md = root.join("src/workspace/md.rs");
        for (url, lines) in [
            ("src/workspace/md.rs", None),
            ("src/workspace/md.rs:12", Some((12, 12))),
            ("src/workspace/md.rs:12:4", Some((12, 12))),
            ("src/workspace/md.rs:12-20", Some((12, 20))),
            ("src/workspace/md.rs#L12", Some((12, 12))),
            ("src/workspace/md.rs#L12-L20", Some((12, 20))),
        ] {
            assert_eq!(super::link_path(url, Some(root)), Some((md.clone(), lines)), "{url}");
        }
        let file_url = format!("file://{}#L3", md.display());
        assert_eq!(super::link_path(&file_url, None), Some((md.clone(), Some((3, 3)))));
        assert_eq!(super::link_path("/tmp/a%20b.txt", None), Some((std::path::PathBuf::from("/tmp/a b.txt"), None)));
        assert_eq!(super::link_path("zed://file", Some(root)), None);
    }
    #[test]
    fn dropped_project_file_shows_only_its_name_and_sends_its_path() {
        let mention = file_mention(Path::new("/project/src/main.rs"), Some(Path::new("/project")));
        assert!(!mention.token.contains("src/"));
        assert!(mention.token.contains("main.rs"));
        assert_eq!(replace_file_mentions(&mention.token, &[mention.clone()], Mentions::Names), "main.rs");
        assert_eq!(replace_file_mentions(&mention.token, &[mention.clone()], Mentions::Paths), "@src/main.rs");
        let chip = replace_file_mentions(&mention.token, &[mention.clone()], Mentions::Chips);
        assert!(chip.starts_with("[main.rs](<chip:") && chip.ends_with("|@src/main.rs>)"));
    }

    #[test]
    fn dropped_external_file_sends_its_absolute_path() {
        let mention = file_mention(Path::new("/tmp/example.txt"), Some(Path::new("/project")));
        assert_eq!(replace_file_mentions(&mention.token, &[mention.clone()], Mentions::Paths), "@/tmp/example.txt");
    }

    #[test]
    fn duplicate_labels_follow_their_unique_tokens_and_user_unicode_survives() {
        let first = file_mention(Path::new("/tmp/one/main.rs"), None);
        let second = file_mention(Path::new("/tmp/two/main.rs"), None);
        assert_eq!(first.label, second.label);
        assert_ne!(first.token, second.token);

        let text = format!("{} then {}", second.token, first.token);
        assert_eq!(
            replace_file_mentions(&text, &[first, second], Mentions::Paths),
            "@/tmp/two/main.rs then @/tmp/one/main.rs"
        );
        assert_eq!(
            replace_file_mentions("می\u{200c}خواهم", &[], Mentions::Paths),
            "می\u{200c}خواهم"
        );
    }

    #[test]
    fn middle_truncate_preserves_trailing_end_and_unicode() {
        assert_eq!(super::middle_truncate("short.rs", 20), "short.rs");
        let long = "File Users/TT/Documents/personal/ideas/events-management/src/lib/programme-schedule.ts";
        let truncated = super::middle_truncate(long, 36);
        assert!(truncated.contains('…'));
        assert!(truncated.ends_with("programme-schedule.ts"));
        assert_eq!(truncated.chars().count(), 36);
    }

    #[test]
    fn compact_title_flattens_multiline_commands_and_strips_project_root() {
        let multiline = "node -e '\nconst fs = require(\"fs\");\n  for (const x of y) {\n    console.log(s.slice(Math.max(0, idx - 60), idx + 320));\n    break;\n  }\n}'";
        let compact = super::compact_title_for_root(
            multiline,
            Some(std::path::Path::new("/Users/TT/project")),
            76,
        );
        assert!(!compact.contains('\n') && !compact.contains('\r'));
        assert!(compact.starts_with("node -e ' const fs ="));
        assert!(compact.ends_with("break; } }'"));
        assert!(compact.chars().count() <= 76);

        let with_root = "rg -n Allow /Users/TT/project/src/workspace/chat.rs";
        assert_eq!(
            super::compact_title_for_root(
                with_root,
                Some(std::path::Path::new("/Users/TT/project")),
                76,
            ),
            "rg -n Allow src/workspace/chat.rs"
        );
    }

    #[test]
    fn durations_read_briefly() {
        assert_eq!(super::duration(42_900), "42s");
        assert_eq!(super::duration(185_000), "3m 05s");
        assert_eq!(super::duration(4_320_000), "1h 12m");
    }

    #[test]
    fn thought_updates_ignore_spacing_lines() {
        let lines = super::super::activity_cards::thought_lines("Planning\n\n  Designing  \n\r\nRefining\n");
        assert_eq!(lines, ["Planning", "Designing", "Refining"]);
    }

    #[test]
    fn formats_multiple_images_with_cardinality_labels() {
        use super::{super::ImageAttachment, format_submitted_message};
        use std::path::PathBuf;
        let images = vec![
            ImageAttachment {
                path: PathBuf::from("/tmp/images/one.png"),
                label: "Screenshot 1.png".into(),
            },
            ImageAttachment {
                path: PathBuf::from("/tmp/images/two.png"),
                label: "Screenshot 2.png".into(),
            },
        ];
        let (title, shown, text) = format_submitted_message(
            "Compare Image 1 and Image 2",
            "Compare Image 1 and Image 2",
            "Compare Image 1 and Image 2",
            &images,
        );
        assert_eq!(title, "Compare Image 1 and Image 2");
        assert!(shown.contains("![Image 1](</tmp/images/one.png>)"));
        assert!(shown.contains("![Image 2](</tmp/images/two.png>)"));
        assert!(text.contains("[Image 1]: @/tmp/images/one.png"));
        assert!(text.contains("[Image 2]: @/tmp/images/two.png"));

        let (empty_title, _, _) = format_submitted_message("", "", "", &images);
        assert_eq!(empty_title, "2 images");
    }

    #[test]
    fn action_card_summary_formats_counts_failures_and_duration() {
        let run = vec![
            tool(Kind::Execute, Status::Done, None),
            tool(Kind::Read, Status::Done, Some("/a/b.rs")),
            tool(Kind::Search, Status::Failed, None),
        ];
        assert_eq!(
            super::super::activity_cards::action_card_summary(&run, false, Some(12_000)),
            "3 steps · 1 failed · 12s"
        );
        assert_eq!(
            super::super::activity_cards::action_card_summary(&run[..1], false, Some(4_000)),
            "1 step · 4s"
        );
        assert_eq!(
            super::super::activity_cards::action_card_summary(&run, true, Some(5_000)),
            "Running · 5s"
        );
        assert_eq!(
            super::super::activity_cards::action_card_summary(&run, true, Some(200)),
            "Running…"
        );
    }

    #[test]
    fn activity_runs_bridge_suppressed_permissions_and_split_on_pending_or_denied() {
        use crate::agent::Answer;
        use crate::model::Permission;

        let perm = |id: u64, chosen: Option<&str>| {
            Block::Permission(Permission {
                id,
                title: format!("Tool {id}"),
                answers: vec![
                    Answer {
                        id: "yes".into(),
                        name: "Allow".into(),
                        allow: true,
                    },
                    Answer {
                        id: "no".into(),
                        name: "Deny".into(),
                        allow: false,
                    },
                ],
                chosen: chosen.map(str::to_string),
                tool: format!("t-{id}"),
            })
        };

        let allowed = perm(1, Some("Allow"));
        let denied = perm(2, Some("Deny"));
        let blocked = perm(3, Some("Blocked (Plan)"));
        let pending = perm(4, None);
        let dismissed = perm(5, Some("Dismissed"));

        assert!(super::is_suppressed_permission(&allowed));
        assert!(!super::is_suppressed_permission(&denied));
        assert!(!super::is_suppressed_permission(&blocked));
        assert!(!super::is_suppressed_permission(&pending));
        assert!(!super::is_suppressed_permission(&dismissed));

        // Settled-allowed permissions stay transparent inside one timeline run,
        // while pending/denied permissions split the run so the prompt renders inline.
        let blocks = vec![
            tool(Kind::Read, Status::Done, None),
            allowed.clone(),
            tool(Kind::Execute, Status::Done, None),
            allowed,
            pending,
            tool(Kind::Search, Status::Done, None),
        ];
        assert_eq!(activity_runs(&blocks), [0..3, 5..6]);
    }

    #[test]
    fn turn_duration_for_run_reads_enclosing_turn_ended() {
        let blocks = vec![
            tool(Kind::Read, Status::Done, None),
            tool(Kind::Execute, Status::Done, None),
            Block::Text("Done".into()),
            Block::TurnEnded {
                at: 10_000,
                worked_ms: 8_500,
            },
        ];
        assert_eq!(super::super::activity_cards::turn_duration_for_run(&blocks, 2, false, None), Some(8_500));
        assert_eq!(super::Workspace::tool_step_weights(&blocks[..2]).len(), 2);
    }

    #[test]
    fn turn_metrics_formats_tokens_cache_hit_and_cost() {
        use crate::{agent::Tokens, model::TurnRecord};

        let empty = TurnRecord::default();
        assert_eq!(super::turn_metrics_label(&empty), None);

        let full = TurnRecord {
            ended_at: 50_000,
            tokens: Tokens {
                input: 2_000,
                output: 400,
                cache_read: 10_000,
                cache_write: 0,
            },
            cost: 0.04,
            currency: Some("USD".into()),
            ..Default::default()
        };
        assert_eq!(
            super::turn_metrics_label(&full).as_deref(),
            Some("12.4K tok · 83% cached · $0.04")
        );

        let no_cache = TurnRecord {
            tokens: Tokens {
                input: 1_500,
                output: 500,
                cache_read: 0,
                cache_write: 0,
            },
            cost: 0.004,
            currency: Some("USD".into()),
            ..Default::default()
        };
        assert_eq!(
            super::turn_metrics_label(&no_cache).as_deref(),
            Some("2.00K tok · $0.004")
        );

        let rebuilt = TurnRecord {
            rebuilt: true,
            cost: 0.12,
            currency: Some("USD".into()),
            ..Default::default()
        };
        assert_eq!(super::turn_metrics_label(&rebuilt), None);

        let mut thread = super::Thread::new(1, 0);
        thread.turn_history.push(full.clone());
        thread.turn_history.push(TurnRecord {
            ended_at: 60_000,
            rebuilt: true,
            cost: 0.12,
            currency: Some("USD".into()),
            ..Default::default()
        });
        assert_eq!(super::turn_record_for_end(&thread, 50_000), Some(&full));
        assert_eq!(super::turn_record_for_end(&thread, 52_000), Some(&full));
        assert_eq!(super::turn_record_for_end(&thread, 60_000), None);
        assert_eq!(super::turn_record_for_end(&thread, 90_000), None);

        // When a TurnEnded block owns 50_000 exactly, another TurnEnded at 52_000 must not steal it.
        thread.blocks.push(Block::TurnEnded { at: 50_000, worked_ms: 1_000 });
        thread.blocks.push(Block::TurnEnded { at: 52_000, worked_ms: 1_000 });
        assert_eq!(super::turn_record_for_end(&thread, 50_000), Some(&full));
        assert_eq!(super::turn_record_for_end(&thread, 52_000), None);
    }

    #[test]
    fn action_card_summary_flags_heavy_tool_outputs() {
        let mut small = tool(Kind::Execute, Status::Done, None);
        if let Block::Tool(ref mut tc) = small {
            tc.output = "x".repeat(19_996);
        }
        let small_run = [small];
        assert_eq!(super::super::activity_cards::heavy_tool_spike_tokens(&small_run), None);
        assert_eq!(super::super::activity_cards::action_card_summary(&small_run, false, Some(2_000)), "1 step · 2s");

        let mut heavy = tool(Kind::Read, Status::Done, Some("/a/log.txt"));
        if let Block::Tool(ref mut tc) = heavy {
            tc.output = "x".repeat(88_000);
        }
        let heavy_run = [heavy];
        assert_eq!(super::super::activity_cards::heavy_tool_spike_tokens(&heavy_run), Some(22_000));
        // Heavy spike is rendered via heavy_tool_pill, so action_card_summary stays concise without duplicating it.
        assert_eq!(
            super::super::activity_cards::action_card_summary(&heavy_run, false, Some(12_000)),
            "1 step · 12s"
        );
        assert_eq!(super::super::activity_cards::action_card_summary(&heavy_run, true, Some(5_000)), "Running · 5s");
    }

}

