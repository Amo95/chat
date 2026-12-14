//! Built-in P-Stack workflow phases and autonomous execution state machine:
//! Plan, Patch, Prove, Repair, and Polish.

use std::path::{Path, PathBuf};
use std::process::Command;

const PROVE_OUTPUT_TAIL_BYTES: usize = 4000;
const PROVE_OUTPUT_TAIL_LINES: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PStackPhase {
    Plan,
    Patch,
    Prove,
    Polish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RunPhase {
    Plan,
    Patch,
    Prove,
    Repair,
    Polish,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlanSpec {
    pub objective: String,
    #[serde(default)]
    pub target_files: Vec<PathBuf>,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub verification_cmd: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProveResult {
    pub command: String,
    pub exit_code: i32,
    pub passed: bool,
    pub diagnostics: (usize, usize),
    pub output_tail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PStackRun {
    pub phase: RunPhase,
    pub plan: Option<PlanSpec>,
    pub repair_attempt: u8,
    pub max_repair_attempts: u8,
    pub last_prove: Option<ProveResult>,
}

impl Default for PStackRun {
    fn default() -> Self {
        Self::new(2)
    }
}

impl PStackRun {
    /// Create a new P-Stack run starting in `RunPhase::Plan`.
    pub fn new(max_repair_attempts: u8) -> Self {
        Self {
            phase: RunPhase::Plan,
            plan: None,
            repair_attempt: 0,
            max_repair_attempts,
            last_prove: None,
        }
    }

    /// Transition after a Prove gate run:
    /// - `passed` -> `RunPhase::Polish`
    /// - failed with remaining budget -> increments `repair_attempt`, returns `RunPhase::Repair`
    /// - failed with exhausted budget -> `RunPhase::Failed`
    pub fn advance_after_prove(&mut self, result: ProveResult) -> RunPhase {
        let passed = result.passed;
        self.last_prove = Some(result);
        if passed {
            self.phase = RunPhase::Polish;
        } else if self.repair_attempt < self.max_repair_attempts {
            self.repair_attempt += 1;
            self.phase = RunPhase::Repair;
        } else {
            self.phase = RunPhase::Failed;
        }
        self.phase
    }

    /// Build the next prompt for the current `RunPhase`, or `None` for terminal phases.
    ///
    /// Sessions already receive project priming (`codebase_index` guidance or
    /// `ContextPack`) in their system prompt, so `_context_pack` is not
    /// re-embedded into user prompts; only phase-specific targeted context is kept.
    pub fn next_prompt(&self, root: Option<&Path>, _context_pack: Option<&str>) -> Option<String> {
        let task_hint = self.plan.as_ref().map(|p| p.objective.as_str());
        match self.phase {
            RunPhase::Plan => Some(PStackPhase::Plan.prompt_for_project(root, None, task_hint)),
            RunPhase::Patch => {
                let extra = self.plan.as_ref().map(format_plan_summary);
                Some(PStackPhase::Patch.prompt_with_extra(None, extra.as_deref()))
            }
            RunPhase::Prove => {
                let extra = self
                    .plan
                    .as_ref()
                    .and_then(|p| p.verification_cmd.as_deref())
                    .map(|cmd| format!("Verification command: {cmd}"));
                Some(PStackPhase::Prove.prompt_with_extra(None, extra.as_deref()))
            }
            RunPhase::Repair => Some(self.repair_prompt()),
            RunPhase::Polish => {
                Some(PStackPhase::Polish.prompt_for_project(root, None, task_hint))
            }
            RunPhase::Completed | RunPhase::Failed => None,
        }
    }

    fn repair_prompt(&self) -> String {
        let mut sections = Vec::new();
        let attempt = self.repair_attempt;
        let max_attempts = self.max_repair_attempts;
        if let Some(prove) = &self.last_prove {
            let tail = tail_bounded(&prove.output_tail, 2000, 40);
            let mut diag_section = format!(
                "Repair attempt {attempt}/{max_attempts} after failed Prove gate.\n\
                 Command: {}\n\
                 Exit code: {}\n\
                 Diagnostics: {} error(s), {} warning(s)",
                prove.command, prove.exit_code, prove.diagnostics.0, prove.diagnostics.1,
            );
            if !tail.is_empty() {
                diag_section.push_str(&format!("\nOutput tail:\n{tail}"));
            }
            sections.push(diag_section);
        } else {
            sections.push(format!(
                "Repair attempt {attempt}/{max_attempts} after failed Prove gate."
            ));
        }
        sections.push(
            "Fix only the failing checks and diagnostics within the approved plan scope.\n\
             - Do not expand scope or refactor unrelated files\n\
             - Address every error reported above before re-running Prove"
                .to_string(),
        );
        sections.join("\n\n")
    }
}

fn format_plan_summary(plan: &PlanSpec) -> String {
    let mut lines = vec![format!("Objective: {}", plan.objective)];
    if !plan.target_files.is_empty() {
        let files = plan
            .target_files
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("Target files: {files}"));
    }
    if !plan.acceptance_criteria.is_empty() {
        lines.push(format!(
            "Acceptance criteria: {}",
            plan.acceptance_criteria.join("; ")
        ));
    }
    if let Some(cmd) = &plan.verification_cmd {
        lines.push(format!("Verification command: {cmd}"));
    }
    lines.join("\n")
}

/// Extract a JSON `PlanSpec` from a ```json fenced block or raw JSON object in agent output.
pub fn parse_plan_spec(text: &str) -> Option<PlanSpec> {
    for block in fenced_json_blocks(text) {
        if let Ok(spec) = serde_json::from_str::<PlanSpec>(block.trim())
            && !spec.objective.trim().is_empty()
        {
            return Some(spec);
        }
    }
    for candidate in raw_json_objects(text) {
        if let Ok(spec) = serde_json::from_str::<PlanSpec>(candidate)
            && !spec.objective.trim().is_empty()
        {
            return Some(spec);
        }
    }
    None
}

fn fenced_json_blocks(text: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after_fence = &rest[start + 3..];
        let Some(newline) = after_fence.find('\n') else {
            break;
        };
        let lang = after_fence[..newline].trim();
        let body_start = &after_fence[newline + 1..];
        let Some(end) = body_start.find("```") else {
            break;
        };
        if lang.is_empty() || lang.eq_ignore_ascii_case("json") {
            blocks.push(&body_start[..end]);
        }
        rest = &body_start[end + 3..];
    }
    blocks
}

fn raw_json_objects(text: &str) -> Vec<&str> {
    let mut objects = Vec::new();
    let mut depth = 0usize;
    let mut start_idx = None;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start_idx = Some(idx);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0
                    && let Some(start) = start_idx.take()
                {
                    objects.push(&text[start..=idx]);
                }
            }
            _ => {}
        }
    }
    objects
}

/// Execute `sh -c <command>` in `root`, capture a bounded tail of combined
/// stdout/stderr, and compute `passed = exit_code == 0 && diagnostics.0 == 0`.
pub fn run_prove(root: &Path, command: &str, diagnostics: (usize, usize)) -> ProveResult {
    let output = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(root)
        .output();

    match output {
        Ok(out) => {
            let exit_code = out.status.code().unwrap_or(-1);
            let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&stderr);
            }
            let output_tail = tail_bounded(
                combined.trim_end(),
                PROVE_OUTPUT_TAIL_BYTES,
                PROVE_OUTPUT_TAIL_LINES,
            );
            ProveResult {
                command: command.to_string(),
                exit_code,
                passed: exit_code == 0 && diagnostics.0 == 0,
                diagnostics,
                output_tail,
            }
        }
        Err(err) => ProveResult {
            command: command.to_string(),
            exit_code: -1,
            passed: false,
            diagnostics,
            output_tail: tail_bounded(
                &err.to_string(),
                PROVE_OUTPUT_TAIL_BYTES,
                PROVE_OUTPUT_TAIL_LINES,
            ),
        },
    }
}

fn tail_bounded(text: &str, max_bytes: usize, max_lines: usize) -> String {
    if text.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let start_line = lines.len().saturating_sub(max_lines);
    let joined = lines[start_line..].join("\n");
    if joined.len() <= max_bytes {
        return joined;
    }
    let mut start = joined.len() - max_bytes;
    while !joined.is_char_boundary(start) {
        start += 1;
    }
    joined[start..].to_string()
}

impl PStackPhase {
    pub const ALL: [PStackPhase; 4] = [
        Self::Plan,
        Self::Patch,
        Self::Prove,
        Self::Polish,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Plan => "P-Stack: Plan",
            Self::Patch => "P-Stack: Patch",
            Self::Prove => "P-Stack: Prove",
            Self::Polish => "P-Stack: Polish",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Plan => "Read-only exploration for a compact edit spec",
            Self::Patch => "Scoped implementation following the plan strictly",
            Self::Prove => "Run verification gate with compact failure-only output",
            Self::Polish => "Fresh-context read-only review against git diff",
        }
    }

    pub fn requires_read_only(self) -> bool {
        matches!(self, Self::Plan | Self::Polish)
    }

    pub fn prompt(self, context_pack: Option<&str>) -> String {
        self.prompt_with_extra(context_pack, None)
    }

    /// Build a phase prompt with an optional project context pack and optional
    /// phase-specific extra context (ranked context for `Plan`, L2 diff summary
    /// for `Polish`).
    pub fn prompt_with_extra(
        self,
        context_pack: Option<&str>,
        extra_context: Option<&str>,
    ) -> String {
        let body = self.body();
        let pack = context_pack.map(str::trim).filter(|s| !s.is_empty());
        let extra = extra_context.map(str::trim).filter(|s| !s.is_empty());

        let mut sections = Vec::new();
        if let Some(pack) = pack {
            sections.push(format!("Project context:\n{pack}"));
        }
        if let Some(extra) = extra {
            let label = match self {
                Self::Plan => "Ranked codebase context",
                Self::Polish => "Diff summary",
                Self::Patch | Self::Prove => "Additional context",
            };
            sections.push(format!("{label}:\n{extra}"));
        }
        sections.push(body.to_string());
        sections.join("\n\n")
    }

    /// Build a phase prompt for `root`, automatically attaching ranked context
    /// for `Plan` (when `task_hint` is non-empty) or an L2 git diff summary for
    /// `Polish`. When `root` is `Some(_)`, the session's system prompt already
    /// receives project priming, so `context_pack` is omitted to avoid duplication.
    pub fn prompt_for_project(
        self,
        root: Option<&std::path::Path>,
        context_pack: Option<&str>,
        task_hint: Option<&str>,
    ) -> String {
        let task = task_hint.map(str::trim).filter(|q| !q.is_empty());
        let extra = match (self, root) {
            (Self::Plan, Some(root)) => task
                .map(|q| crate::codebase_index::pack_context(root, q, 1200, 8))
                .filter(|s| !s.is_empty()),
            (Self::Polish, Some(root)) => {
                crate::codebase_index::summarize_git_diff(root, 2000)
            }
            _ => None,
        };
        let effective_pack = if root.is_some() { None } else { context_pack };
        let prompt = self.prompt_with_extra(effective_pack, extra.as_deref());
        match task {
            Some(task) => format!("Task:\n{task}\n\n{prompt}"),
            None => prompt,
        }
    }

    fn body(self) -> &'static str {
        match self {
            Self::Plan => concat!(
                "Run a read-only exploration for this task. Do not edit files yet.\n",
                "Output a compact spec with:\n",
                "1. Target files with line ranges\n",
                "2. Exact edits to apply\n",
                "3. Acceptance criteria\n",
                "4. The single verification command",
            ),
            Self::Patch => concat!(
                "Implement the approved plan strictly within scope.\n",
                "- Follow the plan strictly and edit only the target files\n",
                "- Avoid extra repository exploration\n",
                "- Keep edits minimal",
            ),
            Self::Prove => concat!(
                "Run the exact build/test/lint verification command as a gate.\n",
                "- Use compact failure-only output (`ztk run` or quiet flags)\n",
                "- Report pass/fail counts and only failing assertions",
            ),
            Self::Polish => concat!(
                "Perform a fresh-context read-only review against `git diff`.\n",
                "- Do not edit any files\n",
                "- Flag bugs, regressions, or token/perf issues concisely",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PStackPhase;
    use std::collections::HashSet;

    #[test]
    fn all_phases_have_expected_titles_and_non_empty_subtitles() {
        assert_eq!(
            PStackPhase::ALL,
            [
                PStackPhase::Plan,
                PStackPhase::Patch,
                PStackPhase::Prove,
                PStackPhase::Polish,
            ]
        );
        let expected_titles = [
            "P-Stack: Plan",
            "P-Stack: Patch",
            "P-Stack: Prove",
            "P-Stack: Polish",
        ];
        let mut subtitles = HashSet::new();
        for (phase, expected_title) in PStackPhase::ALL.into_iter().zip(expected_titles) {
            assert_eq!(phase.title(), expected_title);
            let sub = phase.subtitle();
            assert!(!sub.trim().is_empty(), "subtitle missing for {phase:?}");
            assert!(subtitles.insert(sub), "duplicate subtitle for {phase:?}");
        }
    }

    #[test]
    fn phase_prompts_cover_their_gates() {
        let plan = PStackPhase::Plan.prompt(None);
        assert!(plan.contains("read-only"));
        assert!(plan.contains("line ranges"));
        assert!(plan.contains("Acceptance criteria"));
        assert!(plan.contains("single verification command"));
        assert!(plan.contains("Do not edit files yet"));

        let patch = PStackPhase::Patch.prompt(None);
        assert!(patch.contains("Follow the plan strictly"));
        assert!(patch.contains("target files"));
        assert!(patch.contains("Avoid extra repository exploration"));
        assert!(patch.contains("Keep edits minimal"));

        let prove = PStackPhase::Prove.prompt(None);
        assert!(prove.contains("verification command"));
        assert!(prove.contains("ztk run"));
        assert!(prove.contains("pass/fail counts"));
        assert!(prove.contains("failing assertions"));

        let polish = PStackPhase::Polish.prompt(None);
        assert!(polish.contains("read-only review"));
        assert!(polish.contains("git diff"));
        assert!(polish.contains("Do not edit any files"));
        assert!(polish.contains("token/perf issues"));
    }

    #[test]
    fn context_pack_is_prepended_only_when_non_empty() {
        for phase in PStackPhase::ALL {
            let base = phase.prompt(None);
            assert!(!base.starts_with("Project context:"));
            assert_eq!(phase.prompt(Some("")), base);
            assert_eq!(phase.prompt(Some("   \n\t  ")), base);

            let with_context = phase.prompt(Some("  repo: chat\ncmd: cargo test  "));
            assert_eq!(
                with_context,
                format!("Project context:\nrepo: chat\ncmd: cargo test\n\n{base}")
            );
        }
    }

    #[test]
    fn prompt_with_extra_labels_plan_and_polish_context() {
        let plan = PStackPhase::Plan.prompt_with_extra(
            Some("Project: chat"),
            Some("--- [L0] src/pstack.rs ---"),
        );
        assert!(plan.contains("Project context:\nProject: chat"));
        assert!(plan.contains("Ranked codebase context:\n--- [L0] src/pstack.rs ---"));
        assert!(plan.contains("Run a read-only exploration"));

        let polish = PStackPhase::Polish.prompt_with_extra(None, Some("file: src/pstack.rs\n  @@ +10..20"));
        assert!(!polish.contains("Project context:"));
        assert!(polish.contains("Diff summary:\nfile: src/pstack.rs"));
        assert!(polish.contains("fresh-context read-only review"));

        assert_eq!(
            PStackPhase::Patch.prompt_with_extra(Some("Project: chat"), Some("   ")),
            PStackPhase::Patch.prompt(Some("Project: chat"))
        );
    }

    #[test]
    fn prompt_for_project_preserves_non_empty_task_hint() {
        for phase in PStackPhase::ALL {
            let without_hint = phase.prompt_for_project(None, Some("Project: chat"), None);
            let blank_hint = phase.prompt_for_project(None, Some("Project: chat"), Some("   \n\t "));
            assert_eq!(blank_hint, without_hint);

            let with_hint = phase.prompt_for_project(
                None,
                Some("Project: chat"),
                Some("  Fix composer handoff seed  "),
            );
            assert!(
                with_hint.starts_with("Task:\nFix composer handoff seed\n\n"),
                "expected task hint at top for {phase:?}, got: {with_hint}"
            );
            assert!(with_hint.contains(&without_hint));
        }
    }

    #[test]
    fn requires_read_only_matches_phase_contract() {
        assert!(PStackPhase::Plan.requires_read_only());
        assert!(!PStackPhase::Patch.requires_read_only());
        assert!(!PStackPhase::Prove.requires_read_only());
        assert!(PStackPhase::Polish.requires_read_only());
    }

    #[test]
    fn parse_plan_spec_extracts_fenced_and_raw_json() {
        let fenced = r#"
Here is the exploration plan:
```json
{
  "objective": "Add P-Stack state machine",
  "target_files": ["src/pstack.rs"],
  "acceptance_criteria": ["Unit tests pass", "Read-only gate enforced"],
  "verification_cmd": "cargo test pstack"
}
```
"#;
        let spec = super::parse_plan_spec(fenced).expect("should parse fenced json");
        assert_eq!(spec.objective, "Add P-Stack state machine");
        assert_eq!(spec.target_files, vec![super::PathBuf::from("src/pstack.rs")]);
        assert_eq!(
            spec.acceptance_criteria,
            vec!["Unit tests pass", "Read-only gate enforced"]
        );
        assert_eq!(spec.verification_cmd.as_deref(), Some("cargo test pstack"));

        let raw = r#"Plan: {"objective": "Fix {braces} in parser", "target_files": []} done."#;
        let raw_spec = super::parse_plan_spec(raw).expect("should parse raw json");
        assert_eq!(raw_spec.objective, "Fix {braces} in parser");
        assert!(raw_spec.target_files.is_empty());
        assert_eq!(raw_spec.verification_cmd, None);

        assert_eq!(super::parse_plan_spec("no json here"), None);
        assert_eq!(super::parse_plan_spec(r#"{"objective": "   "}"#), None);
    }

    #[test]
    fn advance_after_prove_transitions_pass_repair_and_failed() {
        let prove_pass = super::ProveResult {
            command: "cargo test".into(),
            exit_code: 0,
            passed: true,
            diagnostics: (0, 1),
            output_tail: "ok".into(),
        };
        let mut passing_run = super::PStackRun::new(2);
        passing_run.phase = super::RunPhase::Prove;
        assert_eq!(
            passing_run.advance_after_prove(prove_pass.clone()),
            super::RunPhase::Polish
        );
        assert_eq!(passing_run.repair_attempt, 0);
        assert_eq!(passing_run.last_prove, Some(prove_pass));

        let prove_fail = super::ProveResult {
            command: "cargo test".into(),
            exit_code: 101,
            passed: false,
            diagnostics: (2, 0),
            output_tail: "error[E0425]: cannot find value".into(),
        };
        let mut run = super::PStackRun::new(2);
        run.phase = super::RunPhase::Prove;

        assert_eq!(run.advance_after_prove(prove_fail.clone()), super::RunPhase::Repair);
        assert_eq!(run.repair_attempt, 1);

        run.phase = super::RunPhase::Prove;
        assert_eq!(run.advance_after_prove(prove_fail.clone()), super::RunPhase::Repair);
        assert_eq!(run.repair_attempt, 2);

        run.phase = super::RunPhase::Prove;
        assert_eq!(run.advance_after_prove(prove_fail), super::RunPhase::Failed);
        assert_eq!(run.repair_attempt, 2);
        assert!(run.next_prompt(None, None).is_none());
    }

    #[test]
    fn run_prove_captures_exit_code_diagnostics_and_bounded_tail() {
        let dir = std::env::temp_dir();
        let ok = super::run_prove(&dir, "printf 'line1\\nline2\\n'", (0, 3));
        assert!(ok.passed);
        assert_eq!(ok.exit_code, 0);
        assert_eq!(ok.diagnostics, (0, 3));
        assert!(ok.output_tail.contains("line2"));

        let diag_fail = super::run_prove(&dir, "true", (1, 0));
        assert!(!diag_fail.passed);
        assert_eq!(diag_fail.exit_code, 0);

        let cmd_fail = super::run_prove(&dir, "echo 'boom' >&2; exit 2", (0, 0));
        assert!(!cmd_fail.passed);
        assert_eq!(cmd_fail.exit_code, 2);
        assert!(cmd_fail.output_tail.contains("boom"));

        let noisy = super::run_prove(&dir, "seq 1 120", (0, 0));
        assert!(noisy.passed);
        assert!(noisy.output_tail.lines().count() <= super::PROVE_OUTPUT_TAIL_LINES);
        assert!(noisy.output_tail.contains("120"));
    }

    #[test]
    fn next_prompt_builds_repair_prompt_with_tail_and_diagnostics() {
        let mut run = super::PStackRun::new(2);
        run.phase = super::RunPhase::Prove;
        run.advance_after_prove(super::ProveResult {
            command: "cargo check".into(),
            exit_code: 1,
            passed: false,
            diagnostics: (3, 1),
            output_tail: "mismatched types at src/pstack.rs:42".into(),
        });
        let large_pack = "PROJECT_PACK_HEADER\n".to_string() + &"a".repeat(3200);
        let prompt = run
            .next_prompt(None, Some(&large_pack))
            .expect("Repair should produce a prompt");
        assert!(!prompt.contains("Project context:"));
        assert!(!prompt.contains("PROJECT_PACK_HEADER"));
        assert!(prompt.contains("Repair attempt 1/2"));
        assert!(prompt.contains("3 error(s), 1 warning(s)"));
        assert!(prompt.contains("mismatched types at src/pstack.rs:42"));

        run.phase = super::RunPhase::Completed;
        assert!(run.next_prompt(None, None).is_none());
    }

    #[test]
    fn pstack_prompts_omit_full_context_pack_when_project_primed() {
        let large_pack = format!("PACK_MARKER\n{}", "summary ".repeat(400));
        assert!(large_pack.len() >= 3200);

        let dir = std::env::temp_dir().join("chat_pstack_compact_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn compact_target() -> usize { 42 }\n",
        )
        .unwrap();

        let mut run = super::PStackRun::new(2);
        run.plan = Some(super::PlanSpec {
            objective: "compact_target".into(),
            target_files: vec![super::PathBuf::from("src/lib.rs")],
            acceptance_criteria: vec!["Tests pass".into()],
            verification_cmd: Some("cargo test pstack".into()),
        });

        for phase in [
            super::RunPhase::Plan,
            super::RunPhase::Patch,
            super::RunPhase::Prove,
            super::RunPhase::Repair,
            super::RunPhase::Polish,
        ] {
            run.phase = phase;
            let prompt = run
                .next_prompt(Some(&dir), Some(&large_pack))
                .expect("non-terminal phase should build prompt");
            assert!(
                !prompt.contains("Project context:") && !prompt.contains("PACK_MARKER"),
                "{phase:?} must not embed full ContextPack"
            );
            assert!(
                prompt.len() < large_pack.len(),
                "{phase:?} prompt should remain compact (got {} bytes)",
                prompt.len()
            );
        }

        let plan_for_project = PStackPhase::Plan.prompt_for_project(
            Some(&dir),
            Some(&large_pack),
            Some("compact_target"),
        );
        assert!(!plan_for_project.contains("Project context:"));
        assert!(!plan_for_project.contains("PACK_MARKER"));
        assert!(plan_for_project.contains("Ranked codebase context:"));
        assert!(plan_for_project.contains("src/lib.rs"));

        let polish_for_project =
            PStackPhase::Polish.prompt_for_project(Some(&dir), Some(&large_pack), None);
        assert!(!polish_for_project.contains("Project context:"));
        assert!(!polish_for_project.contains("PACK_MARKER"));
        assert!(polish_for_project.contains("fresh-context read-only review"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
