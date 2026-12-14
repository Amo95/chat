//! Output Spill Firewall: keeps oversized tool outputs out of the agent's
//! context window by writing them to disk and returning a compact structural
//! preview plus a handle that can be queried via `read_spill`.

use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Outputs larger than this threshold (8 KiB, ~2,000 tokens) are spilled to disk.
pub const SPILL_THRESHOLD_BYTES: usize = 8_192;

const PREVIEW_HEAD_LINES: usize = 8;
const PREVIEW_TAIL_LINES: usize = 5;
const PREVIEW_LINE_MAX_CHARS: usize = 240;
const QUERY_MAX_LINES: usize = 120;
const QUERY_MAX_MATCHES: usize = 40;
const QUERY_CONTEXT_LINES: usize = 2;
const MAX_SPILL_FILES: usize = 64;

static NEXT_SPILL_ID: AtomicU64 = AtomicU64::new(1);

/// Compact summary returned when an output is spilled to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpillSummary {
    pub handle: String,
    pub total_bytes: usize,
    pub total_lines: usize,
    pub est_tokens: usize,
    pub preview: String,
}

/// Directory where spilled outputs are stored.
pub fn spill_dir() -> PathBuf {
    #[cfg(test)]
    {
        std::env::temp_dir().join("chat-spills")
    }
    #[cfg(not(test))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            PathBuf::from(home)
                .join(".cache")
                .join("chat")
                .join("spills")
        } else {
            std::env::temp_dir().join("chat-spills")
        }
    }
}

/// Validate a spill handle strictly (`[a-zA-Z0-9_-]+`) to prevent path traversal.
pub fn is_valid_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 128
        && handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn sanitize_label(label: &str) -> String {
    let mut out: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(24)
        .collect();
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "out".to_owned()
    } else {
        out
    }
}

fn next_handle(label: &str) -> String {
    let seq = NEXT_SPILL_ID.fetch_add(1, Ordering::Relaxed);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let pid = std::process::id();
    let prefix = sanitize_label(label);
    format!("{prefix}_{seq:02}_{pid}_{ts}")
}

fn truncate_preview_line(line: &str) -> String {
    match line.char_indices().nth(PREVIEW_LINE_MAX_CHARS) {
        Some((idx, _)) => format!("{}…", &line[..idx]),
        None => line.to_owned(),
    }
}

fn build_preview(handle: Option<&str>, text: &str, total_bytes: usize, total_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::with_capacity(15);

    if lines.len() > PREVIEW_HEAD_LINES + PREVIEW_TAIL_LINES {
        for line in &lines[..PREVIEW_HEAD_LINES] {
            out.push(truncate_preview_line(line));
        }
        let omitted = lines.len() - (PREVIEW_HEAD_LINES + PREVIEW_TAIL_LINES);
        let notice = match handle {
            Some(h) => format!("... [{omitted} lines spilled to {h}; use read_spill] ..."),
            None => format!("... [{omitted} lines omitted; spill to disk failed] ..."),
        };
        out.push(notice);
        for line in &lines[lines.len() - PREVIEW_TAIL_LINES..] {
            out.push(truncate_preview_line(line));
        }
    } else {
        for line in &lines {
            out.push(truncate_preview_line(line));
        }
        let notice = match handle {
            Some(h) => format!(
                "... [{total_bytes} bytes ({total_lines} lines) spilled to {h}; use read_spill] ..."
            ),
            None => format!(
                "... [{total_bytes} bytes ({total_lines} lines); spill to disk failed] ..."
            ),
        };
        out.push(notice);
    }

    out.join("\n")
}

fn prune_old_spills(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("txt"))
        .map(|path| {
            let modified = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            (modified, path)
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = files.len() - keep;
    for (_, path) in files.into_iter().take(to_remove) {
        let _ = std::fs::remove_file(path);
    }
}

fn spill_text_in(dir: &Path, label: &str, text: &str) -> SpillSummary {
    let total_bytes = text.len();
    let total_lines = text.lines().count();
    let est_tokens = total_bytes.div_ceil(4);
    let handle = next_handle(label);

    let write_err = match std::fs::create_dir_all(dir) {
        Ok(()) => {
            let path = dir.join(format!("{handle}.txt"));
            match std::fs::write(&path, text) {
                Ok(()) => {
                    prune_old_spills(dir, MAX_SPILL_FILES);
                    None
                }
                Err(e) => Some(e),
            }
        }
        Err(e) => Some(e),
    };

    if let Some(err) = write_err {
        eprintln!("spill_firewall: failed to write spill {handle}: {err}");
        let preview = build_preview(None, text, total_bytes, total_lines);
        return SpillSummary {
            handle: String::new(),
            total_bytes,
            total_lines,
            est_tokens,
            preview,
        };
    }

    let preview = build_preview(Some(&handle), text, total_bytes, total_lines);
    SpillSummary {
        handle,
        total_bytes,
        total_lines,
        est_tokens,
        preview,
    }
}

/// Spill `text` to disk and return a compact `SpillSummary` with <=15-line preview.
pub fn spill_text(label: &str, text: &str) -> SpillSummary {
    spill_text_in(&spill_dir(), label, text)
}

/// Pass `text` through unchanged if within `SPILL_THRESHOLD_BYTES`; otherwise spill
/// it to disk and return a compact summary pointing to the spill handle.
pub fn spill_if_large(label: &str, text: &str) -> String {
    if text.len() <= SPILL_THRESHOLD_BYTES {
        return text.to_owned();
    }
    let summary = spill_text(label, text);
    if summary.handle.is_empty() {
        return format!(
            "[output truncated (spill write failed): bytes={} lines={} est_tokens={}]\n{}",
            summary.total_bytes, summary.total_lines, summary.est_tokens, summary.preview
        );
    }
    format!(
        "[output spilled: handle={} bytes={} lines={} est_tokens={}]\n{}",
        summary.handle, summary.total_bytes, summary.total_lines, summary.est_tokens, summary.preview
    )
}

fn spill_path(dir: &Path, handle: &str) -> Result<PathBuf, String> {
    if !is_valid_handle(handle) {
        return Err(format!(
            "Invalid spill handle {handle:?}: must match [a-zA-Z0-9_-]+."
        ));
    }
    Ok(dir.join(format!("{handle}.txt")))
}

/// Query a spilled output by handle, either by line range (capped at 120 lines)
/// or by case-insensitive substring pattern (with 2 lines of context, capped at 40 matches).
pub fn query_spill(
    handle: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
    pattern: Option<&str>,
) -> Result<String, String> {
    let path = spill_path(&spill_dir(), handle)?;
    let content = std::fs::read_to_string(&path)
        .map_err(|_| format!("Spill handle {handle:?} not found."))?;
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();

    if let Some(raw_pattern) = pattern {
        let needle = raw_pattern.trim();
        if needle.is_empty() {
            return Err("`query` pattern must not be empty.".to_owned());
        }
        return Ok(query_by_pattern(
            handle,
            &lines,
            needle,
            start_line,
            end_line,
        ));
    }

    if total_lines == 0 {
        return Ok(format!("Spill {handle} is empty (0 bytes)."));
    }

    let start = start_line.unwrap_or(1).max(1);
    if start > total_lines {
        return Err(format!(
            "Requested start_line={start} exceeds spill {handle} length ({total_lines} lines)."
        ));
    }
    let requested_end = end_line
        .unwrap_or_else(|| start.saturating_add(QUERY_MAX_LINES - 1))
        .min(total_lines);
    if requested_end < start {
        return Err(format!(
            "end_line ({requested_end}) must be >= start_line ({start})."
        ));
    }
    let clamped_end = requested_end.min(start.saturating_add(QUERY_MAX_LINES - 1));
    let truncated = clamped_end < requested_end;

    let mut out = vec![format!(
        "spill {handle}: lines {start}..={clamped_end} of {total_lines} ({} bytes){}",
        content.len(),
        if truncated {
            " [capped at 120 lines]"
        } else {
            ""
        }
    )];
    for idx in (start - 1)..clamped_end {
        out.push(format!("{}: {}", idx + 1, lines[idx]));
    }
    Ok(out.join("\n"))
}

fn query_by_pattern(
    handle: &str,
    lines: &[&str],
    needle: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> String {
    let total_lines = lines.len();
    let min_idx = start_line.unwrap_or(1).saturating_sub(1);
    let max_idx = end_line
        .map(|e| e.min(total_lines))
        .unwrap_or(total_lines);
    if min_idx >= max_idx {
        return format!("No matches for {needle:?} in spill {handle} (empty range).");
    }

    let needle_lower = needle.to_ascii_lowercase();
    let mut match_indices = Vec::new();
    for (idx, line) in lines.iter().enumerate().take(max_idx).skip(min_idx) {
        if line.to_ascii_lowercase().contains(&needle_lower) {
            match_indices.push(idx);
            if match_indices.len() >= QUERY_MAX_MATCHES {
                break;
            }
        }
    }

    if match_indices.is_empty() {
        return format!("No matches for {needle:?} in spill {handle} ({total_lines} lines).");
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for &m in &match_indices {
        let lo = m.saturating_sub(QUERY_CONTEXT_LINES).max(min_idx);
        let hi = (m + QUERY_CONTEXT_LINES).min(max_idx - 1);
        if let Some(last) = ranges.last_mut()
            && lo <= last.1 + 1
        {
            last.1 = last.1.max(hi);
        } else {
            ranges.push((lo, hi));
        }
    }

    let mut out = vec![format!(
        "spill {handle}: {} match(es) for {needle:?} (of {total_lines} lines)",
        match_indices.len()
    )];
    for (range_idx, (lo, hi)) in ranges.iter().enumerate() {
        if range_idx > 0 {
            out.push("--".to_owned());
        }
        for idx in *lo..=*hi {
            let marker = if match_indices.binary_search(&idx).is_ok() {
                '>'
            } else {
                ':'
            };
            out.push(format!("{}{marker} {}", idx + 1, lines[idx]));
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_if_large_passes_small_and_spills_oversized() {
        let small = "hello world\nline 2\n";
        assert_eq!(spill_if_large("small", small), small);

        let big_lines: Vec<String> = (1..=300)
            .map(|i| format!("line {i:03}: {}", "x".repeat(40)))
            .collect();
        let big = big_lines.join("\n");
        assert!(big.len() > SPILL_THRESHOLD_BYTES);

        let summary = spill_text("big-test", &big);
        assert!(is_valid_handle(&summary.handle));
        assert_eq!(summary.total_bytes, big.len());
        assert_eq!(summary.total_lines, 300);
        assert!(summary.est_tokens > 0);

        let preview_lines: Vec<&str> = summary.preview.lines().collect();
        assert!(
            preview_lines.len() <= 15,
            "preview exceeded 15 lines: {}",
            preview_lines.len()
        );
        assert!(summary.preview.contains("use read_spill"));
        assert!(summary.preview.contains("line 001:"));
        assert!(summary.preview.contains("line 300:"));

        let _ = std::fs::remove_file(spill_dir().join(format!("{}.txt", summary.handle)));
    }

    #[test]
    fn query_spill_reads_line_slices_and_caps_at_120_lines() {
        let lines: Vec<String> = (1..=200).map(|i| format!("row-{i}")).collect();
        let summary = spill_text("slice", &lines.join("\n"));

        let slice = query_spill(&summary.handle, Some(10), Some(15), None).unwrap();
        assert!(slice.contains("10: row-10"));
        assert!(slice.contains("15: row-15"));
        assert!(!slice.contains("16: row-16"));

        let capped = query_spill(&summary.handle, Some(1), Some(200), None).unwrap();
        assert!(capped.contains("[capped at 120 lines]"));
        assert!(capped.contains("120: row-120"));
        assert!(!capped.contains("121: row-121"));

        let _ = std::fs::remove_file(spill_dir().join(format!("{}.txt", summary.handle)));
    }

    #[test]
    fn query_spill_matches_patterns_with_context_and_caps_at_40() {
        let mut lines = Vec::new();
        for i in 1..=250 {
            if i % 5 == 0 {
                lines.push(format!("line {i}: NEEDLE_TOKEN_{i}"));
            } else {
                lines.push(format!("line {i}: filler"));
            }
        }
        let summary = spill_text("grep", &lines.join("\n"));

        let res = query_spill(&summary.handle, None, None, Some("needle_token")).unwrap();
        assert!(res.contains("40 match(es)"));
        assert!(res.contains("3: line 3: filler"));
        assert!(res.contains("5> line 5: NEEDLE_TOKEN_5"));
        assert!(res.contains("7: line 7: filler"));

        let _ = std::fs::remove_file(spill_dir().join(format!("{}.txt", summary.handle)));
    }

    #[test]
    fn query_spill_rejects_path_traversal() {
        for bad in ["../etc/passwd", "foo/bar", "foo\\bar", "..", "", "a.txt"] {
            let err = query_spill(bad, None, None, None).unwrap_err();
            assert!(err.contains("Invalid spill handle"), "for {bad:?}: {err}");
        }
    }

    #[test]
    fn spill_text_handles_write_failure_and_prunes_old_files() {
        let base = std::env::temp_dir().join(format!("chat-spill-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // Write failure: pass a regular file as the spill directory.
        let blocking_file = base.join("not-a-dir");
        std::fs::write(&blocking_file, "x").unwrap();
        let failed = spill_text_in(&blocking_file, "fail", "line1\nline2\n");
        assert!(failed.handle.is_empty());
        assert!(failed.preview.contains("spill to disk failed"));
        assert!(!failed.preview.contains("use read_spill"));

        // Pruning: create 70 spill files and verify only 64 remain.
        let prune_dir = base.join("spills");
        for i in 0..70 {
            let s = spill_text_in(&prune_dir, &format!("p{i}"), &format!("payload {i}\n"));
            assert!(!s.handle.is_empty());
        }
        let count = std::fs::read_dir(&prune_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("txt"))
            .count();
        assert_eq!(count, MAX_SPILL_FILES);

        let _ = std::fs::remove_dir_all(&base);
    }
}
