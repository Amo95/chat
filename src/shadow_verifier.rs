//! Synchronous shadow verifier for fast post-edit feedback.
//! Detects a project's fast type/compile check (`cargo check`, `tsc --noEmit`, `go vet`),
//! runs it with a bounded timeout, strips passing/noisy lines, and produces a compact
//! <=200-token repair prompt with optional AST symbol context.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const MAX_FAILING_LINES: usize = 15;
const MAX_REPAIR_PROMPT_BYTES: usize = 800; // ~200 tokens
const MAX_FILE_READ_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShadowVerifyStatus {
    Passed,
    Failed {
        error_count: usize,
        summary: String,
        repair_prompt: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowVerifyResult {
    pub root: PathBuf,
    pub check_name: String,
    pub status: ShadowVerifyStatus,
    pub duration_ms: u64,
}

const CARGO_ARGS: &[&str] = &["check", "--offline", "--quiet"];
const TSC_ARGS: &[&str] = &["--no-install", "tsc", "--noEmit"];
const GO_ARGS: &[&str] = &["vet", "./..."];

/// Detect the fastest non-destructive project check command for `root`.
pub fn detect_fast_check_command(
    root: &Path,
) -> Option<(&'static str, &'static [&'static str])> {
    if root.join("Cargo.toml").is_file() {
        return Some(("cargo", CARGO_ARGS));
    }
    if root.join("tsconfig.json").is_file() {
        return Some(("npx", TSC_ARGS));
    }
    if root.join("go.mod").is_file() {
        return Some(("go", GO_ARGS));
    }
    None
}

fn spawn_capped_reader<R: Read + Send + 'static>(
    mut reader: R,
    tx: mpsc::SyncSender<Vec<u8>>,
) {
    thread::spawn(move || {
        let mut total = 0usize;
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let remaining = MAX_CAPTURE_BYTES.saturating_sub(total);
                    if remaining == 0 {
                        break;
                    }
                    let take = n.min(remaining);
                    total += take;
                    if tx.send(chunk[..take].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

fn drain_capped(rx: &mpsc::Receiver<Vec<u8>>, wait_for_eof: Duration) -> String {
    let mut buf = Vec::with_capacity(4096);
    let deadline = Instant::now() + wait_for_eof;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            while let Ok(chunk) = rx.try_recv() {
                let left = MAX_CAPTURE_BYTES.saturating_sub(buf.len());
                if left == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..chunk.len().min(left)]);
            }
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(chunk) => {
                let left = MAX_CAPTURE_BYTES.saturating_sub(buf.len());
                if left > 0 {
                    buf.extend_from_slice(&chunk[..chunk.len().min(left)]);
                }
                if buf.len() >= MAX_CAPTURE_BYTES {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) | Err(mpsc::RecvTimeoutError::Timeout) => {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn terminate_and_reap(child: &mut std::process::Child, pid: u32) {
    crate::dev_server::terminate_pid_group(pid);
    let deadline = Instant::now() + Duration::from_millis(100);
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    crate::dev_server::kill_pid_group(pid);
    let _ = child.kill();
    let _ = child.wait();
}

fn run_command_bounded(
    root: &Path,
    cmd: &str,
    args: &[&str],
) -> Result<(bool, String), String> {
    let mut command = Command::new(cmd);
    command
        .args(args)
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    let mut child = command
        .spawn()
        .map_err(|e| format!("failed to spawn {cmd}: {e}"))?;
    let pid = child.id();

    let (out_tx, out_rx) = mpsc::sync_channel(64);
    let (err_tx, err_rx) = mpsc::sync_channel(64);
    if let Some(stdout) = child.stdout.take() {
        spawn_capped_reader(stdout, out_tx);
    } else {
        drop(out_tx);
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_capped_reader(stderr, err_tx);
    } else {
        drop(err_tx);
    }

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if start.elapsed() >= CHECK_TIMEOUT {
                    timed_out = true;
                    terminate_and_reap(&mut child, pid);
                    break None;
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                terminate_and_reap(&mut child, pid);
                return Err(format!("wait failed for {cmd}: {e}"));
            }
        }
    };

    let stdout = drain_capped(&out_rx, Duration::from_millis(50));
    let stderr = drain_capped(&err_rx, Duration::from_millis(50));

    let mut combined = String::new();
    if !stderr.trim().is_empty() {
        combined.push_str(&stderr);
    }
    if !stdout.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&stdout);
    }

    if timed_out {
        return Err(format!(
            "{cmd} timed out after {}s\n{combined}",
            CHECK_TIMEOUT.as_secs()
        ));
    }

    let success = status.is_some_and(|s| s.success());
    Ok((success, combined))
}

fn is_noisy_or_passing_line(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return true;
    }
    const NOISE_PREFIXES: &[&str] = &[
        "Compiling ",
        "Checking ",
        "Finished ",
        "Downloading ",
        "Downloaded ",
        "Updating ",
        "Fresh ",
        "Blocking waiting for file lock",
        "Running ",
        "warning:",
        "ok ",
        "PASS",
        "=== RUN",
        "--- PASS",
        "| ",
        "|",
        "= note:",
        "= help:",
    ];
    if NOISE_PREFIXES.iter().any(|p| trimmed.starts_with(p)) {
        return true;
    }
    if trimmed.chars().all(|c| c == '|' || c == '^' || c == '-' || c == '~' || c == ' ') {
        return true;
    }
    false
}

fn is_error_line(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    lower.contains("error")
        || lower.contains("panic")
        || lower.contains("fatal")
        || lower.contains("failed")
        || lower.starts_with("fail ")
        || lower.starts_with("--> ")
        || has_file_line_ref(trimmed).is_some()
}

fn extract_failing_lines(raw_output: &str, command_failed: bool) -> Vec<String> {
    let mut kept = Vec::new();
    for line in raw_output.lines() {
        let trimmed = line.trim();
        if is_noisy_or_passing_line(trimmed) {
            continue;
        }
        if is_error_line(trimmed) {
            kept.push(trimmed.to_string());
            if kept.len() >= MAX_FAILING_LINES {
                break;
            }
        }
    }
    if kept.is_empty() && command_failed {
        for line in raw_output.lines().rev() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !is_noisy_or_passing_line(trimmed) {
                kept.push(trimmed.to_string());
                if kept.len() >= MAX_FAILING_LINES {
                    break;
                }
            }
        }
        kept.reverse();
    }
    kept
}

fn has_file_line_ref(line: &str) -> Option<(String, usize)> {
    // Handle `--> path/to/file.rs:42:5`, `path/to/file.go:42:5: ...`, `path/to/file.ts(42,5): ...`
    let cleaned = line.trim().strip_prefix("--> ").unwrap_or(line.trim());
    for token in cleaned.split_whitespace() {
        let candidate = token.trim_matches(|c: char| matches!(c, '`' | '\'' | '"' | ',' | ';'));
        // Format: file(line,col)
        if let Some((path, rest)) = candidate.split_once('(')
            && let Some(line_str) = rest.split([',', ')']).next()
            && let Ok(line_no) = line_str.parse::<usize>()
            && (path.contains('/') || path.contains('.'))
            && line_no > 0
        {
            return Some((path.to_string(), line_no));
        }
        // Format: file:line[:col][:] or file:Lline[:]
        let parts: Vec<&str> = candidate.split(':').collect();
        if parts.len() >= 2 {
            let path = parts[0];
            let line_str = parts[1].strip_prefix('L').unwrap_or(parts[1]);
            if (path.contains('/') || path.contains('.'))
                && let Ok(line_no) = line_str.parse::<usize>()
                && line_no > 0
            {
                return Some((path.to_string(), line_no));
            }
        }
    }
    None
}

fn infer_symbol_near_line(code: &str, target_line_1based: usize) -> Option<String> {
    let lines: Vec<&str> = code.lines().collect();
    if lines.is_empty() {
        return None;
    }
    let idx = target_line_1based.saturating_sub(1).min(lines.len() - 1);
    let search_start = idx.saturating_sub(30);
    for i in (search_start..=idx).rev() {
        let trimmed = lines[i].trim();
        for kw in ["fn ", "struct ", "enum ", "impl ", "def ", "function ", "func ", "class "] {
            if let Some(pos) = trimmed.find(kw) {
                let after = trimmed[pos + kw.len()..].trim_start();
                let ident: String = after
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if ident.len() >= 2 {
                    return Some(ident);
                }
            }
        }
    }
    None
}

fn ast_context_for_failures(
    root: &Path,
    failing_lines: &[String],
    _touched_files: &[PathBuf],
) -> Option<String> {
    let Ok(canon_root) = fs::canonicalize(root) else {
        return None;
    };
    for line in failing_lines {
        let Some((raw_path, line_no)) = has_file_line_ref(line) else {
            continue;
        };
        let path_obj = Path::new(&raw_path);
        let rel = path_obj
            .strip_prefix(root)
            .unwrap_or(path_obj)
            .to_string_lossy()
            .into_owned();
        let abs = if path_obj.is_absolute() {
            path_obj.to_path_buf()
        } else {
            root.join(&rel)
        };
        let Ok(canon_abs) = fs::canonicalize(&abs) else {
            continue;
        };
        if !canon_abs.starts_with(&canon_root) || !canon_abs.is_file() {
            continue;
        }
        let Ok(meta) = fs::metadata(&canon_abs) else {
            continue;
        };
        if meta.len() > MAX_FILE_READ_BYTES {
            continue;
        }
        let Ok(code) = fs::read_to_string(&canon_abs) else {
            continue;
        };
        if let Some(sym) = infer_symbol_near_line(&code, line_no)
            && let Some((start, end, slice)) =
                crate::codebase_index::extract_symbol_slice(&rel, &code, &sym, 45)
            && line_no >= start
            && line_no <= end
        {
            return Some(format!("Context ({rel}:L{start}-L{end} {sym}):\n{slice}"));
        }
        // Fallback: centered 30-line numbered window around line_no so the failing line is included.
        let lines: Vec<&str> = code.lines().collect();
        if !lines.is_empty() {
            let center = line_no.saturating_sub(1).min(lines.len() - 1);
            let start = center.saturating_sub(14);
            let end = (start + 29).min(lines.len() - 1);
            let snippet = (start..=end)
                .map(|i| format!("{}: {}", i + 1, lines[i]))
                .collect::<Vec<_>>()
                .join("\n");
            return Some(format!("Context ({rel}:{line_no}):\n{snippet}"));
        }
    }
    None
}

fn build_failure_result(
    root: &Path,
    check_name: String,
    duration_ms: u64,
    command_output: Option<(&str, bool)>,
    touched_files: &[PathBuf],
    lsp_errors: &[String],
    dev_crash: Option<&str>,
) -> ShadowVerifyResult {
    let mut failing_lines = Vec::new();

    if let Some((raw, failed)) = command_output {
        failing_lines.extend(extract_failing_lines(raw, failed));
    }

    for err in lsp_errors {
        let trimmed = err.trim();
        if !trimmed.is_empty() && failing_lines.len() < MAX_FAILING_LINES {
            failing_lines.push(trimmed.to_string());
        }
    }

    if let Some(crash) = dev_crash.map(str::trim).filter(|s| !s.is_empty()) {
        for line in crash.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !is_noisy_or_passing_line(trimmed) {
                failing_lines.push(trimmed.to_string());
                if failing_lines.len() >= MAX_FAILING_LINES {
                    break;
                }
            }
        }
    }

    if failing_lines.is_empty() {
        return ShadowVerifyResult {
            root: root.to_path_buf(),
            check_name,
            status: ShadowVerifyStatus::Passed,
            duration_ms,
        };
    }

    let error_count = failing_lines.len();
    let summary = format!(
        "{check_name} failed ({error_count} error line{})",
        if error_count == 1 { "" } else { "s" }
    );

    let mut prompt = format!("Fix {check_name} failures:\n{}", failing_lines.join("\n"));
    if let Some(ctx) = ast_context_for_failures(root, &failing_lines, touched_files) {
        prompt.push_str("\n\n");
        prompt.push_str(&ctx);
    }
    let repair_prompt = crate::context_pack::truncate_utf8(&prompt, MAX_REPAIR_PROMPT_BYTES).to_string();

    ShadowVerifyResult {
        root: root.to_path_buf(),
        check_name,
        status: ShadowVerifyStatus::Failed {
            error_count,
            summary,
            repair_prompt,
        },
        duration_ms,
    }
}

/// Synchronously verify `root` using its fast check command (if any), combined
/// with active `lsp_errors` and `dev_crash`.
pub fn verify_project_sync(
    root: &Path,
    touched_files: &[PathBuf],
    lsp_errors: &[String],
    dev_crash: Option<&str>,
) -> ShadowVerifyResult {
    let start = Instant::now();
    let detected = detect_fast_check_command(root);
    let check_name = detected
        .map(|(cmd, args)| format!("{cmd} {}", args.join(" ")))
        .unwrap_or_else(|| "diagnostics".to_string());

    let command_output = match detected {
        Some((cmd, args)) => match run_command_bounded(root, cmd, args) {
            Ok((true, _)) => None,
            Ok((false, out)) => Some((out, true)),
            Err(err_out) => Some((err_out, true)),
        },
        None => None,
    };

    let duration_ms = start.elapsed().as_millis() as u64;
    build_failure_result(
        root,
        check_name,
        duration_ms,
        command_output
            .as_ref()
            .map(|(s, failed)| (s.as_str(), *failed)),
        touched_files,
        lsp_errors,
        dev_crash,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let unique = format!(
                "chat-shadow-verify-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            );
            let path = std::env::temp_dir().join(unique);
            fs::create_dir_all(&path).unwrap();
            Self { path }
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
    fn detect_fast_check_command_matches_known_manifests() {
        let rust_dir = TempDir::new("detect-rust");
        rust_dir.write("Cargo.toml", "[package]\nname = \"demo\"\n");
        assert_eq!(
            detect_fast_check_command(&rust_dir.path),
            Some(("cargo", CARGO_ARGS))
        );

        let ts_dir = TempDir::new("detect-ts");
        ts_dir.write("tsconfig.json", "{}");
        assert_eq!(
            detect_fast_check_command(&ts_dir.path),
            Some(("npx", TSC_ARGS))
        );

        let go_dir = TempDir::new("detect-go");
        go_dir.write("go.mod", "module example.com/demo\n");
        assert_eq!(
            detect_fast_check_command(&go_dir.path),
            Some(("go", GO_ARGS))
        );

        let empty_dir = TempDir::new("detect-empty");
        assert_eq!(detect_fast_check_command(&empty_dir.path), None);
    }

    #[test]
    fn strips_passing_and_noisy_lines_into_compact_repair_prompt() {
        let dir = TempDir::new("strip-noise");
        dir.write(
            "src/lib.rs",
            "pub fn compute_sum(a: i32, b: i32) -> i32 {\n    a + \"bad\"\n}\n",
        );

        let noisy = "\
Compiling chat v0.1.0 (/tmp/demo)
Checking serde v1.0.0
warning: unused variable `x`
   |
   = note: `#[warn(unused_variables)]` on by default
error[E0308]: mismatched types
  --> src/lib.rs:2:9
Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.42s
";

        let res = build_failure_result(
            &dir.path,
            "cargo check --offline --quiet".to_string(),
            12,
            Some((noisy, true)),
            &[dir.path.join("src/lib.rs")],
            &[],
            None,
        );

        match res.status {
            ShadowVerifyStatus::Failed {
                error_count,
                repair_prompt,
                ..
            } => {
                assert_eq!(error_count, 2);
                assert!(repair_prompt.len() <= MAX_REPAIR_PROMPT_BYTES);
                assert!(repair_prompt.contains("error[E0308]: mismatched types"));
                assert!(repair_prompt.contains("--> src/lib.rs:2:9"));
                assert!(repair_prompt.contains("compute_sum"));
                assert!(!repair_prompt.contains("Compiling chat"));
                assert!(!repair_prompt.contains("Checking serde"));
                assert!(!repair_prompt.contains("Finished `dev`"));
                assert!(!repair_prompt.contains("unused variable"));
            }
            ShadowVerifyStatus::Passed => panic!("expected Failed status"),
        }
    }

    #[test]
    fn has_file_line_ref_handles_lsp_l_format_and_ts_parens() {
        assert_eq!(
            has_file_line_ref("src/main.rs:L42: mismatched types"),
            Some(("src/main.rs".to_string(), 42))
        );
        assert_eq!(
            has_file_line_ref("src/App.tsx(12,5): error TS2322"),
            Some(("src/App.tsx".to_string(), 12))
        );
    }

    #[test]
    fn ast_context_rejects_traversal_and_includes_deep_failing_line() {
        let dir = TempDir::new("ast-safety");
        let mut long_fn = String::from("pub fn long_fn() {\n");
        for i in 2..=60 {
            long_fn.push_str(&format!("    let x{i} = {i};\n"));
        }
        long_fn.push_str("}\n");
        dir.write("src/long.rs", &long_fn);

        assert_eq!(
            ast_context_for_failures(&dir.path, &["../../etc/passwd:1:1".to_string()], &[]),
            None
        );

        let ctx = ast_context_for_failures(&dir.path, &["src/long.rs:L55: bad".to_string()], &[])
            .expect("context for line 55");
        assert!(ctx.contains("55:     let x55 = 55;"));
    }
}
