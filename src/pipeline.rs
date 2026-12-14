//! Multi-agent orchestration helpers: Scout-to-Surgeon prompt builders
//! and Worktree A/B Race scoring, selection, and worktree lifecycle.

use crate::shadow_verifier::{ShadowVerifyResult, ShadowVerifyStatus};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Build a read-only mapping prompt for a scout agent.
/// Instructs the scout to return only a <=1,500-token target brief without editing files.
pub fn build_scout_prompt(user_prompt: &str, root: Option<&Path>) -> String {
    let root_line = root
        .map(|p| format!("Project root: {}\n", p.display()))
        .unwrap_or_default();

    format!(
        "You are a read-only Scout agent. Do NOT edit any files or run mutating commands.\n\
         {root_line}\
         Task:\n\
         {user_prompt}\n\n\
         Output ONLY a compact target brief (at most 1,500 tokens) containing:\n\
         1. Exact file paths to modify or inspect\n\
         2. Relevant symbol names and line numbers\n\
         3. Key invariants, types, and call sites\n\
         4. Minimal verification command(s)"
    )
}

/// Pair the original user goal with a scout's target brief for a surgeon agent,
/// instructing it to apply the patch in 1-3 targeted edits without re-exploring.
pub fn build_surgeon_prompt(user_prompt: &str, scout_brief: &str) -> String {
    format!(
        "You are a Surgeon agent. Apply the requested change in 1-3 targeted edits \
         without re-exploring the repository.\n\n\
         Goal:\n\
         {user_prompt}\n\n\
         Scout Target Brief:\n\
         {scout_brief}\n\n\
         Instructions:\n\
         - Trust the scout brief and go directly to the listed files and line ranges.\n\
         - Make 1-3 minimal, clean edits and run the verification check."
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RaceCandidateScore {
    pub label: String,
    pub worktree: PathBuf,
    pub passed: bool,
    pub error_count: usize,
    pub diff_lines: usize,
}

/// Convert a candidate's shadow verification result and diff size into a comparable score.
pub fn score_race_candidate(
    label: &str,
    worktree: PathBuf,
    verify: &ShadowVerifyResult,
    diff_lines: usize,
) -> RaceCandidateScore {
    let (passed, error_count) = match &verify.status {
        ShadowVerifyStatus::Passed => (true, 0),
        ShadowVerifyStatus::Failed { error_count, .. } => (false, *error_count),
    };

    RaceCandidateScore {
        label: label.to_string(),
        worktree,
        passed,
        error_count,
        diff_lines,
    }
}

/// Pick the winning race candidate: prefers passing over failing, then fewer
/// errors, then a smaller diff.
pub fn pick_race_winner<'a>(
    a: &'a RaceCandidateScore,
    b: &'a RaceCandidateScore,
) -> &'a RaceCandidateScore {
    if a.passed != b.passed {
        return if a.passed { a } else { b };
    }
    if a.error_count != b.error_count {
        return if a.error_count < b.error_count { a } else { b };
    }
    if b.diff_lines < a.diff_lines { b } else { a }
}

fn sanitize_race_id(race_id: &str) -> String {
    let clean: String = race_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if clean.is_empty() {
        "race".to_string()
    } else {
        clean
    }
}

fn add_detached_worktree(root: &Path, worktree_path: &Path) -> Result<(), String> {
    let output = Command::new("git")
        .arg("worktree")
        .arg("add")
        .arg("--detach")
        .arg(worktree_path)
        .arg("HEAD")
        .current_dir(root)
        .output()
        .map_err(|e| format!("failed to run git worktree add: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git worktree add failed: {}", stderr.trim()));
    }
    Ok(())
}

fn remove_worktree(root: &Path, worktree_path: &Path) {
    let _ = Command::new("git")
        .arg("worktree")
        .arg("remove")
        .arg("--force")
        .arg(worktree_path)
        .current_dir(root)
        .output();
    if worktree_path.exists() {
        let _ = fs::remove_dir_all(worktree_path);
    }
}

/// Create two detached git worktrees (`a` and `b`) under `<temp_dir>/chat-race/<race_id>`.
pub fn create_race_worktrees(root: &Path, race_id: &str) -> Result<(PathBuf, PathBuf), String> {
    let race_dir = std::env::temp_dir()
        .join("chat-race")
        .join(sanitize_race_id(race_id));
    fs::create_dir_all(&race_dir)
        .map_err(|e| format!("failed to create race dir {}: {e}", race_dir.display()))?;

    let wt_a = race_dir.join("a");
    let wt_b = race_dir.join("b");

    add_detached_worktree(root, &wt_a)?;
    if let Err(err) = add_detached_worktree(root, &wt_b) {
        remove_worktree(root, &wt_a);
        let _ = fs::remove_dir(&race_dir);
        return Err(err);
    }

    Ok((wt_a, wt_b))
}

/// Force-remove both race worktrees and prune git worktree metadata.
pub fn cleanup_race_worktrees(root: &Path, a: &Path, b: &Path) {
    remove_worktree(root, a);
    remove_worktree(root, b);
    let _ = Command::new("git")
        .args(["worktree", "prune"])
        .current_dir(root)
        .output();
    if let Some(parent) = a.parent() {
        let _ = fs::remove_dir(parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn scout_and_surgeon_prompts_include_key_instructions() {
        let root = Path::new("/tmp/sample-repo");
        let scout = build_scout_prompt("Add retry logic", Some(root));
        assert!(scout.contains("read-only"));
        assert!(scout.contains("1,500 tokens"));
        assert!(scout.contains("/tmp/sample-repo"));
        assert!(scout.contains("Add retry logic"));

        let surgeon = build_surgeon_prompt("Add retry logic", "src/net.rs:42 fn send()");
        assert!(surgeon.contains("1-3 targeted edits"));
        assert!(surgeon.contains("Add retry logic"));
        assert!(surgeon.contains("src/net.rs:42 fn send()"));
    }

    #[test]
    fn pick_race_winner_prefers_passing_then_fewer_errors_then_smaller_diff() {
        let pass_big = score_race_candidate(
            "a",
            PathBuf::from("/tmp/a"),
            &ShadowVerifyResult {
                root: PathBuf::from("/tmp/a"),
                check_name: "cargo check".to_string(),
                status: ShadowVerifyStatus::Passed,
                duration_ms: 10,
            },
            100,
        );
        let pass_small = score_race_candidate(
            "b",
            PathBuf::from("/tmp/b"),
            &ShadowVerifyResult {
                root: PathBuf::from("/tmp/b"),
                check_name: "cargo check".to_string(),
                status: ShadowVerifyStatus::Passed,
                duration_ms: 10,
            },
            20,
        );
        let fail_few = score_race_candidate(
            "c",
            PathBuf::from("/tmp/c"),
            &ShadowVerifyResult {
                root: PathBuf::from("/tmp/c"),
                check_name: "cargo check".to_string(),
                status: ShadowVerifyStatus::Failed {
                    error_count: 1,
                    summary: "1 err".to_string(),
                    repair_prompt: "fix".to_string(),
                },
                duration_ms: 10,
            },
            5,
        );
        let fail_many = score_race_candidate(
            "d",
            PathBuf::from("/tmp/d"),
            &ShadowVerifyResult {
                root: PathBuf::from("/tmp/d"),
                check_name: "cargo check".to_string(),
                status: ShadowVerifyStatus::Failed {
                    error_count: 4,
                    summary: "4 err".to_string(),
                    repair_prompt: "fix".to_string(),
                },
                duration_ms: 10,
            },
            2,
        );

        assert_eq!(pick_race_winner(&pass_big, &fail_few).label, "a");
        assert_eq!(pick_race_winner(&fail_few, &pass_big).label, "a");
        assert_eq!(pick_race_winner(&pass_big, &pass_small).label, "b");
        assert_eq!(pick_race_winner(&fail_few, &fail_many).label, "c");
    }

    #[test]
    fn create_and_cleanup_race_worktrees_on_temp_git_repo() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!("chat-pipeline-test-{stamp}"));
        fs::create_dir_all(&repo).unwrap();

        let init = Command::new("git")
            .args(["init"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(init.status.success());

        let _ = Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(&repo)
            .output()
            .unwrap();
        let _ = Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&repo)
            .output()
            .unwrap();

        fs::write(repo.join("README.md"), "hello\n").unwrap();
        let add = Command::new("git")
            .args(["add", "README.md"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(add.status.success());
        let commit = Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(commit.status.success());

        let race_id = format!("test-{stamp}");
        let (wt_a, wt_b) = create_race_worktrees(&repo, &race_id).unwrap();
        assert!(wt_a.join("README.md").is_file());
        assert!(wt_b.join("README.md").is_file());

        cleanup_race_worktrees(&repo, &wt_a, &wt_b);
        assert!(!wt_a.exists());
        assert!(!wt_b.exists());

        let _ = fs::remove_dir_all(&repo);
    }
}
