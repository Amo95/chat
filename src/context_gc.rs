//! Dead-context garbage collection analyzer and clean-handoff brief builder.
//! Quantifies wasted tokens in a thread (superseded file reads, stale large
//! tool/shell outputs, and resolved thought blocks) and synthesizes a compact
//! continuation brief for fresh-context handoffs.

use crate::{
    agent::{Kind, Step},
    codebase_index,
    context_pack::clamp_summary,
    model::{Block, Thread, ToolCall},
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// Outputs larger than 8,000 bytes (~2,000 tokens) from earlier turns are
/// considered stale candidates for context GC.
const STALE_OUTPUT_BYTES: usize = 8_000;
const MAX_HANDOFF_BRIEF_BYTES: usize = 16_000;
const MAX_USER_GOAL_BYTES: usize = 4_000;
const MAX_LAST_REPLY_BYTES: usize = 4_000;
const MAX_DIFF_SUMMARY_BYTES: usize = 4_000;
const MAX_LSP_ERROR_LINES: usize = 10;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeadContextReport {
    pub dead_tokens: u64,
    pub dead_pct: u8,
    pub superseded_reads: usize,
    pub stale_tool_outputs: usize,
    pub total_estimated_tokens: u64,
}

fn estimate_tokens(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4)
}

fn tool_output_bytes(call: &ToolCall) -> usize {
    let diff_bytes: usize = call
        .diffs
        .iter()
        .map(|d| d.old.as_deref().map_or(0, str::len) + d.new.len())
        .sum();
    call.output.len() + diff_bytes
}

fn tool_paths(call: &ToolCall) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for p in call.locations.iter().chain(call.diffs.iter().map(|d| &d.path)) {
        if seen.insert(p.clone()) {
            paths.push(p.clone());
        }
    }
    paths
}

fn block_total_bytes(block: &Block) -> usize {
    match block {
        Block::User(msg) => msg.text.len(),
        Block::Text(s) | Block::Thought(s) | Block::Notice(s) => s.len(),
        Block::Tool(call) => call.title.len() + tool_output_bytes(call),
        Block::Shell(shell) => shell.command.len() + shell.output.len(),
        Block::Handoff { brief, .. } => brief.len(),
        Block::Permission(_) | Block::Ask(_) | Block::SignIn { .. } | Block::TurnEnded { .. } => 0,
    }
}

/// Analyze a thread's blocks for dead context: superseded file reads, stale
/// large tool/shell outputs from earlier turns, and resolved thought blocks.
pub fn analyze_dead_context(thread: &Thread) -> DeadContextReport {
    let blocks = &thread.blocks;
    if blocks.is_empty() {
        return DeadContextReport::default();
    }

    let last_turn_start = blocks
        .iter()
        .rposition(|b| matches!(b, Block::User(_)))
        .unwrap_or(0);
    let last_turn_ended = blocks
        .iter()
        .rposition(|b| matches!(b, Block::TurnEnded { .. }));

    // Walk backward to know whether a path is touched again later (re-read or edited).
    let mut later_touched_paths: HashSet<PathBuf> = HashSet::new();
    let mut superseded_indices: HashSet<usize> = HashSet::new();

    for (idx, block) in blocks.iter().enumerate().rev() {
        if let Block::Tool(call) = block {
            let paths = tool_paths(call);
            let is_read = call.kind == Kind::Read
                || (call.kind.is_read_only() && !call.locations.is_empty());
            if is_read && paths.iter().any(|p| later_touched_paths.contains(p)) {
                superseded_indices.insert(idx);
            }
            let touches_path = is_read
                || matches!(call.kind, Kind::Edit | Kind::Delete | Kind::Move)
                || !call.diffs.is_empty();
            if touches_path {
                for p in paths {
                    later_touched_paths.insert(p);
                }
            }
        }
    }

    let mut total_estimated_tokens: u64 = 0;
    let mut dead_tokens: u64 = 0;
    let mut superseded_reads: usize = 0;
    let mut stale_tool_outputs: usize = 0;

    for (idx, block) in blocks.iter().enumerate() {
        let block_tokens = estimate_tokens(block_total_bytes(block));
        total_estimated_tokens += block_tokens;

        match block {
            Block::Tool(call) => {
                let out_bytes = tool_output_bytes(call);
                if superseded_indices.contains(&idx) {
                    superseded_reads += 1;
                    dead_tokens += estimate_tokens(out_bytes);
                } else if idx < last_turn_start && out_bytes > STALE_OUTPUT_BYTES {
                    stale_tool_outputs += 1;
                    dead_tokens += estimate_tokens(out_bytes);
                }
            }
            Block::Shell(shell) => {
                if idx < last_turn_start && shell.output.len() > STALE_OUTPUT_BYTES {
                    stale_tool_outputs += 1;
                    dead_tokens += estimate_tokens(shell.output.len());
                }
            }
            Block::Thought(text) => {
                let resolved = idx < last_turn_start
                    || last_turn_ended.is_some_and(|ended| idx < ended);
                if resolved {
                    dead_tokens += estimate_tokens(text.len());
                }
            }
            _ => {}
        }
    }

    let dead_tokens = dead_tokens.min(total_estimated_tokens);
    let dead_pct = if total_estimated_tokens == 0 {
        0
    } else {
        ((dead_tokens.saturating_mul(100)) / total_estimated_tokens).min(100) as u8
    };

    DeadContextReport {
        dead_tokens,
        dead_pct,
        superseded_reads,
        stale_tool_outputs,
        total_estimated_tokens,
    }
}

/// Build a compact (~16 KB / ~4K tokens max) clean-handoff continuation brief
/// from the thread's latest goal, last response, active plan, git diff, and LSP errors.
pub fn build_clean_handoff_brief(
    thread: &Thread,
    root: Option<&Path>,
    lsp_errors: &[String],
) -> String {
    let mut sections: Vec<String> = Vec::new();

    if let Some(goal) = thread.blocks.iter().rev().find_map(|b| match b {
        Block::User(msg) if !msg.text.trim().is_empty() => Some(msg.text.trim().to_string()),
        _ => None,
    }) {
        let clamped = clamp_summary(goal, MAX_USER_GOAL_BYTES);
        sections.push(format!("## Latest User Goal\n{clamped}"));
    }

    if let Some(reply) = thread.blocks.iter().rev().find_map(|b| match b {
        Block::Text(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
        _ => None,
    }) {
        let clamped = clamp_summary(reply, MAX_LAST_REPLY_BYTES);
        sections.push(format!("## Last Assistant Summary\n{clamped}"));
    }

    if !thread.plan.is_empty() {
        let mut plan_lines = Vec::with_capacity(thread.plan.len());
        for (step, label) in &thread.plan {
            let marker = match step {
                Step::Todo => "[ ]",
                Step::Doing => "[~]",
                Step::Done => "[x]",
            };
            plan_lines.push(format!("- {marker} {label}"));
        }
        sections.push(format!("## Active Plan\n{}", plan_lines.join("\n")));
    }

    if let Some(root) = root
        && let Some(diff_summary) = codebase_index::summarize_git_diff(root, MAX_DIFF_SUMMARY_BYTES)
    {
        sections.push(format!("## Git Diff\n{diff_summary}"));
    }

    let active_errors: Vec<&str> = lsp_errors
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(MAX_LSP_ERROR_LINES)
        .collect();
    if !active_errors.is_empty() {
        sections.push(format!("## Active LSP Errors\n{}", active_errors.join("\n")));
    }

    if sections.is_empty() {
        return "No active handoff context available.".to_string();
    }

    clamp_summary(sections.join("\n\n"), MAX_HANDOFF_BRIEF_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{FileDiff, Status};
    use crate::model::{Message, ShellExecution};

    fn make_read_tool(id: &str, path: &str, output: String) -> Block {
        Block::Tool(ToolCall {
            id: id.to_string(),
            title: format!("Read {path}"),
            kind: Kind::Read,
            status: Status::Done,
            diffs: Vec::new(),
            output,
            locations: vec![PathBuf::from(path)],
        })
    }

    fn make_edit_tool(id: &str, path: &str, new_text: &str) -> Block {
        Block::Tool(ToolCall {
            id: id.to_string(),
            title: format!("Edit {path}"),
            kind: Kind::Edit,
            status: Status::Done,
            diffs: vec![FileDiff {
                path: PathBuf::from(path),
                old: Some("old".to_string()),
                new: new_text.to_string(),
            }],
            output: "ok".to_string(),
            locations: vec![PathBuf::from(path)],
        })
    }

    #[test]
    fn analyze_dead_context_counts_superseded_reads_and_thoughts() {
        let mut thread = Thread::new(1, 0);
        thread.blocks = vec![
            Block::User(Message::now("Fix bug in main.rs")),
            Block::Thought("Initial reasoning about main.rs".repeat(20)),
            make_read_tool("t1", "src/main.rs", "x".repeat(4_000)),
            make_edit_tool("t2", "src/main.rs", "fn main() {}"),
            Block::TurnEnded {
                at: 100,
                worked_ms: 50,
            },
            Block::User(Message::now("Verify it")),
            make_read_tool("t3", "src/main.rs", "fn main() {}".to_string()),
            Block::Text("Verified.".to_string()),
        ];

        let report = analyze_dead_context(&thread);
        assert_eq!(report.superseded_reads, 1);
        assert_eq!(report.stale_tool_outputs, 0);
        assert!(report.dead_tokens >= 1_000);
        assert!(report.total_estimated_tokens >= report.dead_tokens);
        assert!(report.dead_pct > 0 && report.dead_pct <= 100);
    }

    #[test]
    fn analyze_dead_context_counts_stale_large_outputs_from_earlier_turns() {
        let mut thread = Thread::new(2, 0);
        thread.blocks = vec![
            Block::User(Message::now("Run tests")),
            Block::Shell(ShellExecution {
                id: 1,
                command: "cargo test".to_string(),
                cwd: PathBuf::from("."),
                output: "line\n".repeat(2_500), // > 8,000 bytes
                exit_code: Some(0),
                running: false,
                attached_to_agent: true,
                consumed: true,
                at: 1,
            }),
            make_read_tool("t1", "src/lib.rs", "a".repeat(9_000)),
            Block::User(Message::now("Next turn")),
            // Large output in current turn should NOT be counted as stale.
            make_read_tool("t2", "src/current.rs", "b".repeat(9_000)),
        ];

        let report = analyze_dead_context(&thread);
        assert_eq!(report.superseded_reads, 0);
        assert_eq!(report.stale_tool_outputs, 2);
        assert!(report.dead_tokens > 4_000);
    }

    #[test]
    fn build_clean_handoff_brief_includes_goal_reply_plan_and_lsp_errors() {
        let mut thread = Thread::new(3, 0);
        thread.blocks = vec![
            Block::User(Message::now("Implement Phase C1")),
            Block::Text("Added context_gc and pipeline modules.".to_string()),
        ];
        thread.plan = vec![
            (Step::Done, "Create context_gc.rs".to_string()),
            (Step::Doing, "Create pipeline.rs".to_string()),
            (Step::Todo, "Run cargo test".to_string()),
        ];
        let lsp_errors: Vec<String> = (1..=12)
            .map(|i| format!("src/lib.rs:{i}:1: error E000{i}"))
            .collect();

        let brief = build_clean_handoff_brief(&thread, None, &lsp_errors);
        assert!(brief.len() <= MAX_HANDOFF_BRIEF_BYTES);
        assert!(brief.contains("Implement Phase C1"));
        assert!(brief.contains("Added context_gc and pipeline modules."));
        assert!(brief.contains("- [x] Create context_gc.rs"));
        assert!(brief.contains("- [~] Create pipeline.rs"));
        assert!(brief.contains("- [ ] Run cargo test"));
        assert!(brief.contains("error E00010"));
        assert!(!brief.contains("error E00011"));
    }
}
