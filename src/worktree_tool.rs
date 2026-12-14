//! Tools the agent can call to tell the app about its thread: which Git
//! worktree it is working in for a project folder (`set_worktree`), and what
//! the thread is called (`set_title`). The agent starts this binary again as a
//! stdio MCP server (`chat --worktree-tool …`); a call is checked and passed to
//! the running app over a Unix socket, so the Changes page and the thread list
//! can follow the thread.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{OnceLock, mpsc::SyncSender},
    time::Duration,
};

/// The flag that starts the binary as the tool server instead of the app.
pub const FLAG: &str = "--worktree-tool";
const TOOL: &str = "set_worktree";
const TITLE_TOOL: &str = "set_title";
const PROTOTYPE_CREATE_TOOL: &str = "prototype_create";
const PROTOTYPE_OPEN_TOOL: &str = "prototype_open";
const QUERY_CODEBASE_TOOL: &str = "query_codebase";
const AST_SLICE_TOOL: &str = "ast_slice";
const READ_SPILL_TOOL: &str = "read_spill";
/// Longer titles are cut here; the thread list shows far less anyway.
const TITLE_LIMIT: usize = 120;

/// A report from a thread's agent: `folder` is the project folder, `worktree`
/// the checkout it now works in, or `None` for the folder itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Report {
    pub thread: usize,
    pub folder: PathBuf,
    pub worktree: Option<PathBuf>,
}

/// What an agent's tool call tells the app.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Message {
    Worktree(Report),
    Title { thread: usize, title: String },
    Prototype { thread: usize, call: PrototypeCall },
    RefreshRepo { folder: PathBuf },
}

/// A deliberately narrow request for the native prototype tab. Paths are
/// resolved by the app from the thread's active worktree, never supplied by
/// the agent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PrototypeCall {
    Create { name: String, platform: String },
    Open { canvas: String },
}

static SOCKET: OnceLock<PathBuf> = OnceLock::new();

/// Where the app listens, once it does.
pub fn socket() -> Option<&'static Path> {
    SOCKET.get().map(PathBuf::as_path)
}

/// Listen for reports; each arrives on `send`. Failing to listen leaves the
/// tool out of new sessions and nothing else.
pub fn listen(
    send: impl Fn(Message, Option<SyncSender<Result<String, String>>>) + Send + 'static,
) -> std::io::Result<()> {
    let path = std::env::temp_dir().join(format!("chat-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let _ = SOCKET.set(path);
    std::thread::Builder::new()
        .name("worktree-tool".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let mut line = String::new();
                let mut reader = BufReader::new(&stream);
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let reply: Result<String, String> = match serde_json::from_str::<Message>(&line) {
                    Ok(message) => dispatch_legacy_message(message, &send),
                    Err(_) => Err("bad report".into()),
                };
                let encoded_reply =
                    serde_json::to_string(&reply).unwrap_or_else(|_| "\"error\"".into());
                let _ = (&stream).write_all(format!("{encoded_reply}\n").as_bytes());
            }
        })?;
    Ok(())
}

fn dispatch_legacy_message(
    message: Message,
    send: &impl Fn(Message, Option<SyncSender<Result<String, String>>>),
) -> Result<String, String> {
    match message {
        message @ Message::Prototype { .. } => {
            let (result, received) = std::sync::mpsc::sync_channel(1);
            send(message, Some(result));
            match received.recv_timeout(Duration::from_secs(5)) {
                Ok(result) => result,
                Err(_) => Err("The app did not finish opening the prototype in time.".into()),
            }
        }
        message => {
            send(message, None);
            Ok(String::new())
        }
    }
}

/// Remove the socket as the app quits.
pub fn cleanup() {
    if let Some(path) = socket() {
        let _ = std::fs::remove_file(path);
    }
}

/// The arguments the agent starts the tool server with.
pub fn args(socket: &Path, thread: usize, folders: &[PathBuf]) -> Vec<String> {
    let mut args = vec![
        FLAG.to_owned(),
        socket.to_string_lossy().into_owned(),
        thread.to_string(),
    ];
    args.extend(folders.iter().map(|f| f.to_string_lossy().into_owned()));
    args
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches('\n')
            .to_owned()
    })
}

/// A checkout's top level and the repository it belongs to, both absolute.
fn checkout(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let out = git(
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ],
    )?;
    let mut lines = out.lines();
    let top = std::fs::canonicalize(lines.next()?).ok()?;
    let common = std::fs::canonicalize(lines.next()?).ok()?;
    Some((top, common))
}

/// Which project folder `worktree` belongs to, and whether it is that folder's
/// own checkout. `folder`, when given, picks among several.
fn resolve(folders: &[PathBuf], folder: Option<&str>, worktree: &str) -> Result<Report, String> {
    let path = Path::new(worktree);
    if !path.is_absolute() {
        return Err(format!(
            "`worktree` must be an absolute path, not {worktree:?}."
        ));
    }
    let (top, common) =
        checkout(path).ok_or_else(|| format!("{worktree} is not inside a Git checkout."))?;
    let wanted = folder.map(|f| std::fs::canonicalize(f).unwrap_or_else(|_| PathBuf::from(f)));
    let mut matches = folders.iter().filter_map(|f| {
        let (own, repo) = checkout(f)?;
        let named = wanted
            .as_ref()
            .is_none_or(|w| std::fs::canonicalize(f).is_ok_and(|c| &c == w));
        (repo == common && named).then(|| (f.clone(), own))
    });
    let Some((folder, own)) = matches.next() else {
        let list = folders
            .iter()
            .map(|f| f.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "{} is not a worktree of any project folder ({list}).",
            top.display()
        ));
    };
    if matches.next().is_some() {
        return Err(
            "Several project folders share this repository; pass `folder` to pick one.".into(),
        );
    }
    Ok(Report {
        thread: 0,
        folder,
        worktree: (top != own).then_some(top),
    })
}

fn send(socket: &Path, message: &Message) -> Result<String, String> {
    send_json_line(socket, message)
}

fn send_json_line<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
    socket: &Path,
    message: &Req,
) -> Result<Res, String> {
    let mut stream =
        UnixStream::connect(socket).map_err(|e| format!("The app isn't listening: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(7)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut line = serde_json::to_string(message).map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(&stream)
        .read_line(&mut reply)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(reply.trim())
        .map_err(|error| format!("The app returned an invalid reply: {error}"))
}

/// A title as the agent gave it, on one line and not too long.
fn clean_title(title: &str) -> Result<String, String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err("`title` must not be empty.".into());
    }
    Ok(match title.char_indices().nth(TITLE_LIMIT) {
        Some((at, _)) => format!("{}…", title[..at].trim_end()),
        None => title,
    })
}

fn describe_title() -> Value {
    json!({
        "name": TITLE_TOOL,
        "description": "Rename this chat thread in the user's app. The title is what the user sees in their thread \
            list, so keep it short and specific. Call this when the user asks you to name or rename the thread, or \
            once the thread's subject is clear (for example an issue key and summary).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {"type": "string", "description": "The new title, on one line."}
            },
            "required": ["title"]
        }
    })
}

fn describe() -> Value {
    json!({
        "name": TOOL,
        "description": "Tell the app which Git worktree you are editing (e.g. after `git worktree add`), once per \
            project folder, so the Changes panel tracks it for this thread. Pass the project folder's own path \
            to return to it.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "worktree": {"type": "string", "description": "Absolute path of the worktree checkout you are working in."},
                "folder": {"type": "string", "description": "The project folder this worktree belongs to. Only needed when several project folders share one repository."}
            },
            "required": ["worktree"]
        }
    })
}

fn describe_prototypes() -> [Value; 2] {
    [
        json!({
            "name": PROTOTYPE_CREATE_TOOL,
            "description": "Create and open an HTML/CSS mockup canvas in .chat/canvases/<name>/ for UX concepts (use synthetic roles, never real auth).",
            "inputSchema": {"type": "object", "properties": {
                "name": {"type": "string", "description": "Short canvas name, e.g. 'Team inbox'."},
                "platform": {"type": "string", "enum": ["mobile", "web"], "description": "The intended canvas frame."}
            }, "required": ["name", "platform"]}
        }),
        json!({
            "name": PROTOTYPE_OPEN_TOOL,
            "description": "Open an existing prototype canvas in the active worktree by its folder or display name.",
            "inputSchema": {"type": "object", "properties": {
                "canvas": {"type": "string", "description": "Existing canvas folder or display name."}
            }, "required": ["canvas"]}
        }),
    ]
}

fn prototype_call(name: &str, args: &Value) -> Result<PrototypeCall, String> {
    let text = |key: &str| {
        args[key]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    match name {
        PROTOTYPE_CREATE_TOOL => match (text("name"), text("platform")) {
            (Some(name), Some(platform)) if matches!(platform.as_str(), "mobile" | "web") => {
                Ok(PrototypeCall::Create { name, platform })
            }
            (None, _) => Err("`name` is required.".into()),
            _ => Err("`platform` must be `mobile` or `web`.".into()),
        },
        PROTOTYPE_OPEN_TOOL => text("canvas")
            .map(|canvas| PrototypeCall::Open { canvas })
            .ok_or_else(|| "`canvas` is required.".into()),
        _ => Err(format!("Unknown tool {name}.")),
    }
}

fn describe_query_codebase() -> Value {
    json!({
        "name": QUERY_CODEBASE_TOOL,
        "description": "Run a zero-token ranked L0/L1 source lookup in the primary project folder. Prefer this over broad greps or multi-file reads when locating symbols or files.",
        "inputSchema": {
            "type": "object",
            "properties": {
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
    })
}

fn handle_query_codebase(args: &Value, folders: &[PathBuf]) -> Result<String, String> {
    let Some(root) = folders.first() else {
        return Err("No project folder is open for this thread.".to_owned());
    };
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "`query` is required.".to_owned())?;
    let token_budget = args
        .get("token_budget")
        .and_then(Value::as_u64)
        .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
        .unwrap_or(650)
        .clamp(150, 1800);
    let max_files = args
        .get("max_files")
        .and_then(Value::as_u64)
        .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
        .unwrap_or(6)
        .clamp(1, 12);

    let packed = crate::codebase_index::pack_context(root, query, token_budget, max_files);
    if packed.trim().is_empty() {
        Ok(format!(
            "No ranked matches found in {} for {query:?}. Try broader symbol or file identifiers.",
            root.display()
        ))
    } else {
        Ok(packed)
    }
}

const AST_SLICE_MAX_LINES: usize = 160;
const AST_SLICE_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

fn describe_ast_slice() -> Value {
    json!({
        "name": AST_SLICE_TOOL,
        "description": "Read a symbol, line range, or L1 outline of a file in the project or companion roots without loading the whole file.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Relative or absolute path inside a project or companion folder."},
                "symbol": {"type": "string", "description": "Optional symbol name (fn, struct, enum, class, def, etc.) to slice."},
                "start_line": {"type": "integer", "description": "Optional 1-based start line (capped at 160 lines)."},
                "end_line": {"type": "integer", "description": "Optional 1-based end line (capped at 160 lines)."}
            },
            "required": ["path"]
        }
    })
}

fn describe_read_spill() -> Value {
    json!({
        "name": READ_SPILL_TOOL,
        "description": "Query a spilled tool output by handle using either a line range (<=120 lines) or a grep pattern (<=40 matches).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "handle": {"type": "string", "description": "Spill handle returned by the output spill firewall."},
                "start_line": {"type": "integer", "description": "Optional 1-based start line."},
                "end_line": {"type": "integer", "description": "Optional 1-based end line."},
                "query": {"type": "string", "description": "Optional case-insensitive substring to grep with 2 lines of context."}
            },
            "required": ["handle"]
        }
    })
}

fn resolve_file_in_roots(raw_path: &str, folders: &[PathBuf]) -> Result<(String, String), String> {
    if folders.is_empty() {
        return Err("No project folder is open for this thread.".to_owned());
    }
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("`path` must be a non-empty file path.".to_owned());
    }
    let req = Path::new(trimmed);

    for root in folders {
        let Ok(canon_root) = std::fs::canonicalize(root) else {
            continue;
        };
        let candidate = if req.is_absolute() {
            req.to_path_buf()
        } else {
            canon_root.join(req)
        };
        let Ok(canon_target) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon_target.starts_with(&canon_root) {
            continue;
        }
        let meta = std::fs::metadata(&canon_target)
            .map_err(|e| format!("Failed to stat {trimmed:?}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("{trimmed:?} is not a regular file."));
        }
        if meta.len() > AST_SLICE_MAX_FILE_BYTES {
            return Err(format!("{trimmed:?} exceeds the 16 MiB read limit."));
        }
        let bytes = std::fs::read(&canon_target)
            .map_err(|e| format!("Failed to read {trimmed:?}: {e}"))?;
        if bytes.contains(&0) {
            return Err(format!("File {trimmed:?} appears to be binary."));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| format!("File {trimmed:?} is not valid UTF-8."))?;
        let rel = canon_target
            .strip_prefix(&canon_root)
            .unwrap_or(&canon_target)
            .to_string_lossy()
            .into_owned();
        return Ok((rel, text));
    }

    Err(format!(
        "Path {trimmed:?} was not found inside any open project or companion folder."
    ))
}

#[cfg(test)]
fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
fn contains_ident(haystack: &str, ident: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(ident) {
        let start = offset + pos;
        let end = start + ident.len();
        let left_ok = start == 0 || !is_ident_char(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident_char(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        offset = start + haystack[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn format_line_slice(
    rel_path: &str,
    lines: &[&str],
    start: usize,
    end: usize,
    label: Option<&str>,
) -> String {
    let total = lines.len();
    let clamped_end = end.min(start.saturating_add(AST_SLICE_MAX_LINES - 1)).min(total);
    let truncated = clamped_end < end.min(total);
    let mut out = vec![format!(
        "{} ({}lines {}..={} of {}{})",
        rel_path,
        label.map(|s| format!("symbol {s}, ")).unwrap_or_default(),
        start,
        clamped_end,
        total,
        if truncated { ", capped at 160 lines" } else { "" }
    )];
    for idx in (start - 1)..clamped_end {
        out.push(format!("{}: {}", idx + 1, lines[idx]));
    }
    out.join("\n")
}

fn handle_ast_slice(args: &Value, folders: &[PathBuf]) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "`path` is required.".to_owned())?;
    let (rel_path, content) = resolve_file_in_roots(raw_path, folders)?;
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();

    let symbol = args
        .get("symbol")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let start_line = args
        .get("start_line")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok());
    let end_line = args
        .get("end_line")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok());

    if let Some(sym) = symbol {
        let Some((start, end, numbered)) =
            crate::codebase_index::extract_symbol_slice(&rel_path, &content, sym, AST_SLICE_MAX_LINES)
        else {
            return Err(format!("Symbol {sym:?} not found in {rel_path}."));
        };
        return Ok(format!(
            "{rel_path} (symbol {sym}, lines {start}..={end} of {total_lines})\n{numbered}"
        ));
    }

    if start_line.is_none() && end_line.is_none() {
        return Ok(crate::codebase_index::extract_l1(&rel_path, &content));
    }

    if total_lines == 0 {
        return Ok(format!("{rel_path} (empty file)"));
    }
    let start = start_line.unwrap_or(1).max(1);
    if start > total_lines {
        return Err(format!(
            "Requested start_line={start} exceeds {rel_path} length ({total_lines} lines)."
        ));
    }
    let end = end_line
        .unwrap_or_else(|| start.saturating_add(AST_SLICE_MAX_LINES - 1))
        .min(total_lines);
    if end < start {
        return Err(format!(
            "end_line ({end}) must be >= start_line ({start})."
        ));
    }
    Ok(format_line_slice(&rel_path, &lines, start, end, None))
}

fn handle_read_spill(args: &Value) -> Result<String, String> {
    let handle = args
        .get("handle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "`handle` is required.".to_owned())?;
    let start_line = args
        .get("start_line")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok());
    let end_line = args
        .get("end_line")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok());
    let query = args.get("query").and_then(Value::as_str);
    crate::spill_firewall::query_spill(handle, start_line, end_line, query)
}

/// Answer one JSON-RPC message; `None` for notifications.
fn handle(message: &Value, socket: &Path, thread: usize, folders: &[PathBuf]) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "chat", "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => {
            let mut tools = vec![describe_title()];
            if !folders.is_empty() {
                tools.push(describe());
                tools.extend(describe_prototypes());
                tools.push(describe_query_codebase());
                tools.push(describe_ast_slice());
            }
            tools.push(describe_read_spill());
            if folders.len() > 1 {
                tools.extend(crate::companion::describe_tools());
            }
            json!({"tools": tools})
        }
        "tools/call" if message["params"]["name"] == AST_SLICE_TOOL => {
            let outcome = handle_ast_slice(&message["params"]["arguments"], folders);
            tool_result(outcome)
        }
        "tools/call" if message["params"]["name"] == READ_SPILL_TOOL => {
            let outcome = handle_read_spill(&message["params"]["arguments"]);
            tool_result(outcome)
        }
        "tools/call" if message["params"]["name"] == QUERY_CODEBASE_TOOL => {
            let outcome = handle_query_codebase(&message["params"]["arguments"], folders);
            tool_result(outcome)
        }
        "tools/call"
            if message["params"]["name"]
                .as_str()
                .is_some_and(crate::companion::is_companion_tool) =>
        {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            let outcome = crate::companion::handle_tool_call(
                name,
                &message["params"]["arguments"],
                folders,
            )
            .map(|(text, maybe_edited_root)| {
                if let Some(folder) = maybe_edited_root {
                    let _ = send(socket, &Message::RefreshRepo { folder });
                }
                text
            });
            tool_result(outcome)
        }
        "tools/call"
            if matches!(
                message["params"]["name"].as_str(),
                Some(PROTOTYPE_CREATE_TOOL | PROTOTYPE_OPEN_TOOL)
            ) =>
        {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            let outcome = prototype_call(name, &message["params"]["arguments"])
                .and_then(|call| send(socket, &Message::Prototype { thread, call }));
            tool_result(outcome)
        }
        "tools/call" if message["params"]["name"] == TITLE_TOOL => {
            let outcome = match message["params"]["arguments"]["title"].as_str() {
                None => Err("`title` is required.".to_owned()),
                Some(title) => clean_title(title).and_then(|title| {
                    send(
                        socket,
                        &Message::Title {
                            thread,
                            title: title.clone(),
                        },
                    )?;
                    Ok(format!("Renamed this thread to {title:?}."))
                }),
            };
            tool_result(outcome)
        }
        "tools/call" if message["params"]["name"] == TOOL => {
            let args = &message["params"]["arguments"];
            let outcome = match args["worktree"].as_str() {
                None => Err("`worktree` is required.".to_owned()),
                Some(worktree) => {
                    resolve(folders, args["folder"].as_str(), worktree).and_then(|mut report| {
                        report.thread = thread;
                        send(socket, &Message::Worktree(report.clone()))?;
                        Ok(match &report.worktree {
                            Some(w) => format!(
                                "Recorded: {} is being worked on in {}.",
                                report.folder.display(),
                                w.display()
                            ),
                            None => format!(
                                "Recorded: back to working in {} itself.",
                                report.folder.display()
                            ),
                        })
                    })
                }
            };
            tool_result(outcome)
        }
        _ => {
            return Some(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Unknown method {method}")}}),
            );
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn tool_result(outcome: Result<String, String>) -> Value {
    let (text, error) = match outcome {
        Ok(text) => (text, false),
        Err(text) => (text, true),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": error})
}

/// Run as the tool server: `FLAG socket thread folder…`, MCP over stdio.
pub fn serve(args: &[String]) {
    let (Some(socket), Some(thread)) = (args.first(), args.get(1).and_then(|t| t.parse().ok()))
    else {
        eprintln!("usage: chat {FLAG} <socket> <thread> <folder>…");
        std::process::exit(2);
    };
    let folders: Vec<PathBuf> = args[2..].iter().map(PathBuf::from).collect();
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = handle(&message, Path::new(socket), thread, &folders) {
            let _ = writeln!(out, "{reply}");
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "chat-wt-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("main")).unwrap();
        let main = root.join("main");
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@e",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
            &["worktree", "add", "-q", "-b", "side", "../side"],
        ] {
            assert!(
                Command::new("git")
                    .arg("-c")
                    .arg("core.hooksPath=/dev/null")
                    .arg("-C")
                    .arg(&main)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        std::fs::canonicalize(root).unwrap()
    }

    #[test]
    fn resolves_worktrees_to_their_project_folder() {
        let root = repo();
        let folders = vec![root.join("main")];
        let side = root.join("side");
        let report = resolve(&folders, None, side.to_str().unwrap()).unwrap();
        assert_eq!(
            (report.folder, report.worktree),
            (root.join("main"), Some(side.clone()))
        );
        // The folder itself clears the report.
        let report = resolve(&folders, None, root.join("main").to_str().unwrap()).unwrap();
        assert_eq!(report.worktree, None);
        assert!(resolve(&folders, None, "relative").is_err());
        assert!(resolve(&folders, None, std::env::temp_dir().to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn speaks_enough_mcp() {
        let folders = vec![PathBuf::from("/nope")];
        let init = handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(
            handle(
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                Path::new("/nope"),
                1,
                &folders
            )
            .is_none()
        );
        let list = handle(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        let names: Vec<_> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].clone())
            .collect();
        assert_eq!(
            names,
            [
                TITLE_TOOL,
                TOOL,
                PROTOTYPE_CREATE_TOOL,
                PROTOTYPE_OPEN_TOOL,
                QUERY_CODEBASE_TOOL,
                AST_SLICE_TOOL,
                READ_SPILL_TOOL,
            ]
        );
        for schema in list["result"]["tools"].as_array().unwrap() {
            let desc = schema["description"].as_str().unwrap();
            assert!(
                desc.len() <= 300,
                "tool `{}` description should stay concise, got {} chars: {desc}",
                schema["name"],
                desc.len()
            );
        }
        let bare = handle(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            Path::new("/nope"),
            1,
            &[],
        )
        .unwrap();
        assert_eq!(bare["result"]["tools"].as_array().unwrap().len(), 2);
        let call = handle(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": TOOL, "arguments": {}}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(call["result"]["isError"], true);
        let call = handle(&json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": TITLE_TOOL, "arguments": {"title": "  "}}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(call["result"]["isError"], true);
    }

    #[test]
    fn restricts_prototype_calls_to_names_and_platforms() {
        assert_eq!(
            prototype_call(
                PROTOTYPE_CREATE_TOOL,
                &json!({"name": "Roster", "platform": "web"})
            ),
            Ok(PrototypeCall::Create {
                name: "Roster".into(),
                platform: "web".into()
            })
        );
        assert!(
            prototype_call(
                PROTOTYPE_CREATE_TOOL,
                &json!({"name": "Roster", "platform": "desktop"})
            )
            .is_err()
        );
        assert!(prototype_call(PROTOTYPE_OPEN_TOOL, &json!({"canvas": "  "})).is_err());
        assert_eq!(
            prototype_call(PROTOTYPE_OPEN_TOOL, &json!({"canvas": "roster"})),
            Ok(PrototypeCall::Open {
                canvas: "roster".into()
            })
        );
    }

    #[test]
    fn cleans_titles() {
        assert_eq!(
            clean_title("  ENG-1166:\n Highlight  memo ").unwrap(),
            "ENG-1166: Highlight memo"
        );
        assert!(clean_title(" \n ").is_err());
        let long = clean_title(&"a".repeat(200)).unwrap();
        assert_eq!(long.chars().count(), TITLE_LIMIT + 1);
    }

    #[test]
    fn companion_tools_gated_on_extra_folders_and_sandboxed_in_mcp_handle() {
        let base = std::env::temp_dir().join(format!("chat-wt-comp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let primary = base.join("primary");
        let companion = base.join("companion-lib");
        std::fs::create_dir_all(primary.join("src")).unwrap();
        std::fs::create_dir_all(companion.join("src")).unwrap();
        std::fs::write(primary.join("src/main.rs"), "pub fn primary_entry() {}\n").unwrap();
        std::fs::write(
            companion.join("Cargo.toml"),
            "[package]\nname = \"companion-lib\"\n",
        )
        .unwrap();
        std::fs::write(
            companion.join("src/tokens.rs"),
            "pub struct TokenCache {\n    pub cap: usize,\n}\npub fn lookup_token() {}\n",
        )
        .unwrap();

        let single = [primary.clone()];
        let list_single = handle(
            &json!({"jsonrpc": "2.0", "id": 10, "method": "tools/list"}),
            Path::new("/nope"),
            1,
            &single,
        )
        .unwrap();
        let names_single: Vec<&str> = list_single["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(!names_single.contains(&"companion_repo_overview"));
        assert!(!names_single.contains(&"query_companion_repo"));
        assert!(!names_single.contains(&"read_companion_file"));
        assert!(!names_single.contains(&"delegate_companion_edit"));

        let multi = [primary.clone(), companion.clone()];
        let list_multi = handle(
            &json!({"jsonrpc": "2.0", "id": 11, "method": "tools/list"}),
            Path::new("/nope"),
            1,
            &multi,
        )
        .unwrap();
        let names_multi: Vec<&str> = list_multi["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names_multi.contains(&"query_codebase"));
        assert!(names_multi.contains(&"companion_repo_overview"));
        assert!(names_multi.contains(&"query_companion_repo"));
        assert!(names_multi.contains(&"read_companion_file"));
        assert!(names_multi.contains(&"delegate_companion_edit"));
        for schema in list_multi["result"]["tools"].as_array().unwrap() {
            let desc = schema["description"].as_str().unwrap();
            assert!(
                desc.len() <= 280,
                "tool `{}` description exceeds 280 chars ({}): {desc}",
                schema["name"],
                desc.len()
            );
        }

        let overview = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {"name": "companion_repo_overview", "arguments": {}}
            }),
            Path::new("/nope"),
            1,
            &multi,
        )
        .unwrap();
        assert_eq!(overview["result"]["isError"], false);
        assert!(
            overview["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("companion-lib")
        );

        let query = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "query_companion_repo",
                    "arguments": {"repo": "companion-lib", "query": "TokenCache lookup_token"}
                }
            }),
            Path::new("/nope"),
            1,
            &multi,
        )
        .unwrap();
        assert_eq!(query["result"]["isError"], false);
        assert!(
            query["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("src/tokens.rs")
        );

        let rejected = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": {
                    "name": "query_companion_repo",
                    "arguments": {"repo": primary.to_string_lossy(), "query": "primary_entry"}
                }
            }),
            Path::new("/nope"),
            1,
            &multi,
        )
        .unwrap();
        assert_eq!(rejected["result"]["isError"], true);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn query_codebase_ranks_primary_repo_and_validates_args() {
        let base = std::env::temp_dir().join(format!("chat-wt-qc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let primary = base.join("primary");
        std::fs::create_dir_all(primary.join("src")).unwrap();
        std::fs::write(
            primary.join("src/rate_limit.rs"),
            "pub struct LeakyBucket {\n    pub capacity: usize,\n}\npub fn refill_bucket() {}\n",
        )
        .unwrap();
        std::fs::write(primary.join("src/other.rs"), "pub fn unrelated_helper() {}\n").unwrap();

        let folders = [primary.clone()];
        let ok = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 20,
                "method": "tools/call",
                "params": {
                    "name": QUERY_CODEBASE_TOOL,
                    "arguments": {"query": "LeakyBucket refill_bucket", "token_budget": 99999, "max_files": 99}
                }
            }),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        assert_eq!(ok["result"]["isError"], false);
        let text = ok["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("src/rate_limit.rs"));
        assert!(text.contains("LeakyBucket"));

        let missing_query = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 21,
                "method": "tools/call",
                "params": {"name": QUERY_CODEBASE_TOOL, "arguments": {"query": "   "}}
            }),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        assert_eq!(missing_query["result"]["isError"], true);

        let no_folder = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 22,
                "method": "tools/call",
                "params": {"name": QUERY_CODEBASE_TOOL, "arguments": {"query": "LeakyBucket"}}
            }),
            Path::new("/nope"),
            1,
            &[],
        )
        .unwrap();
        assert_eq!(no_folder["result"]["isError"], true);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ast_slice_and_read_spill_work_via_mcp_handle() {
        let base = std::env::temp_dir().join(format!("chat-wt-ast-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let primary = base.join("primary");
        std::fs::create_dir_all(primary.join("src")).unwrap();
        std::fs::write(
            primary.join("src/lib.rs"),
            "pub struct Widget {\n    pub id: usize,\n}\n\npub fn build_widget(id: usize) -> Widget {\n    Widget { id }\n}\n",
        )
        .unwrap();
        let folders = [primary.clone()];

        // L1 outline when no symbol or line range is given.
        let l1 = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 30,
                "method": "tools/call",
                "params": {"name": AST_SLICE_TOOL, "arguments": {"path": "src/lib.rs"}}
            }),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        assert_eq!(l1["result"]["isError"], false);
        let l1_text = l1["result"]["content"][0]["text"].as_str().unwrap();
        assert!(l1_text.contains("Widget"));

        // Symbol slice.
        let sym = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 31,
                "method": "tools/call",
                "params": {"name": AST_SLICE_TOOL, "arguments": {"path": "src/lib.rs", "symbol": "build_widget"}}
            }),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        assert_eq!(sym["result"]["isError"], false);
        let sym_text = sym["result"]["content"][0]["text"].as_str().unwrap();
        assert!(sym_text.contains("5: pub fn build_widget"));
        assert!(sym_text.contains("7: }"));
        assert!(!sym_text.contains("pub struct Widget"));

        // Line range slice.
        let range = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 32,
                "method": "tools/call",
                "params": {"name": AST_SLICE_TOOL, "arguments": {"path": "src/lib.rs", "start_line": 1, "end_line": 3}}
            }),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        assert_eq!(range["result"]["isError"], false);
        assert!(range["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("1: pub struct Widget"));

        // Path traversal rejected.
        let escape = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 33,
                "method": "tools/call",
                "params": {"name": AST_SLICE_TOOL, "arguments": {"path": "../outside.rs"}}
            }),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        assert_eq!(escape["result"]["isError"], true);

        // read_spill integration.
        let summary = crate::spill_firewall::spill_text("wt-test", "alpha\nbeta\ngamma\n");
        let spill = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 34,
                "method": "tools/call",
                "params": {"name": READ_SPILL_TOOL, "arguments": {"handle": summary.handle, "query": "beta"}}
            }),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        assert_eq!(spill["result"]["isError"], false);
        assert!(spill["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("2> beta"));

        let _ = std::fs::remove_file(
            crate::spill_firewall::spill_dir().join(format!("{}.txt", summary.handle)),
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn contains_ident_handles_multibyte_utf8_without_panic() {
        assert!(!contains_ident("aα", "α"));
        assert!(contains_ident("aα α", "α"));
        assert!(contains_ident("α_1 α", "α"));
    }

    #[test]
    fn ast_slice_skips_param_and_return_type_false_matches() {
        let base = std::env::temp_dir().join(format!("chat-wt-ast-decl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let primary = base.join("primary");
        std::fs::create_dir_all(primary.join("src")).unwrap();
        std::fs::write(
            primary.join("src/lib.rs"),
            "pub fn helper(w: Widget) -> Widget {\n    w\n}\n\npub struct Widget {\n    pub id: usize,\n}\n",
        )
        .unwrap();
        let folders = [primary];

        let sym = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 35,
                "method": "tools/call",
                "params": {"name": AST_SLICE_TOOL, "arguments": {"path": "src/lib.rs", "symbol": "Widget"}}
            }),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        assert_eq!(sym["result"]["isError"], false);
        let text = sym["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("5: pub struct Widget {"));
        assert!(!text.contains("pub fn helper"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
