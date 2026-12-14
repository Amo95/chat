//! Single-Meta-Tool MCP Proxy (`chat --mcp-proxy`):
//! Wraps any number of external stdio MCP servers behind just two tools
//! (`discover_tools` and `call_tool`) so downstream tool schemas never bloat
//! the agent's context window, and oversized responses are spilled via
//! `crate::spill_firewall::spill_if_large`.

use crate::spill_firewall;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

/// The CLI flag that starts the binary as the MCP proxy server.
pub const FLAG: &str = "--mcp-proxy";
pub const CONFIG_ENV: &str = "CHAT_MCP_PROXY_SERVERS";

const DISCOVER_TOOLS: &str = "discover_tools";
const CALL_TOOL: &str = "call_tool";
const MAX_DESC_CHARS: usize = 120;
const MAX_SCHEMA_SUMMARY_CHARS: usize = 160;
const MAX_DISCOVER_RESULTS: usize = 25;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Configuration for one downstream stdio MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ConfigEnvelope {
    List(Vec<ServerConfig>),
    Wrapped { servers: Vec<ServerConfig> },
}

/// Compact representation of a downstream tool returned by `discover_tools`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredTool {
    pub server: String,
    pub tool: String,
    pub description: String,
    #[serde(rename = "inputSchema_summary")]
    pub input_schema_summary: String,
}

struct DownstreamSession {
    child: Child,
    stdin: ChildStdin,
    stdout_rx: mpsc::Receiver<Result<String, String>>,
    next_id: u64,
}

impl Drop for DownstreamSession {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            if self.child.try_wait().ok().flatten().is_none() {
                let pgid = format!("-{}", self.child.id());
                let _ = Command::new("kill").args(["-TERM", &pgid]).status();
                let deadline = Instant::now() + Duration::from_millis(150);
                while Instant::now() < deadline {
                    if self.child.try_wait().ok().flatten().is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                if self.child.try_wait().ok().flatten().is_none() {
                    let _ = Command::new("kill").args(["-KILL", &pgid]).status();
                    let _ = self.child.kill();
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

impl DownstreamSession {
    fn spawn(cfg: &ServerConfig) -> Result<Self, String> {
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "Failed to spawn MCP server {:?} ({}): {e}",
                cfg.name, cfg.command
            )
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("MCP server {:?} has no stdin.", cfg.name))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("MCP server {:?} has no stdout.", cfg.name))?;

        let (tx, stdout_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if tx.send(Ok(std::mem::take(&mut line))).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        break;
                    }
                }
            }
        });

        let mut session = Self {
            child,
            stdin,
            stdout_rx,
            next_id: 1,
        };
        session.initialize()?;
        Ok(session)
    }

    fn send_json(&mut self, msg: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("Failed writing to downstream MCP server: {e}"))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request_with_timeout(method, params, REQUEST_TIMEOUT)
    }

    fn request_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send_json(&req)?;

        let deadline = Instant::now() + timeout;
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(format!(
                    "Downstream MCP server timed out after {}s waiting for {method}.",
                    timeout.as_secs()
                ));
            };
            let line = match self.stdout_rx.recv_timeout(remaining) {
                Ok(Ok(line)) => line,
                Ok(Err(e)) => {
                    return Err(format!("Failed reading from downstream MCP server: {e}"));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(format!(
                        "Downstream MCP server timed out after {}s waiting for {method}.",
                        timeout.as_secs()
                    ));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("Downstream MCP server closed stdout unexpectedly.".to_owned());
                }
            };
            let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = msg.get("error") {
                    let text = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Downstream JSON-RPC error");
                    return Err(text.to_owned());
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    fn initialize(&mut self) -> Result<(), String> {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "chat-mcp-proxy", "version": env!("CARGO_PKG_VERSION")},
            }),
        )?;
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }))
    }

    fn list_tools(&mut self, server_name: &str) -> Result<Vec<DiscoveredTool>, String> {
        let result = self.request("tools/list", json!({}))?;
        let tools = result
            .get("tools")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("Server {server_name:?} returned invalid tools/list."))?;
        Ok(tools
            .iter()
            .filter_map(|t| {
                let name = t.get("name")?.as_str()?.to_owned();
                let desc = t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let schema = t.get("inputSchema").unwrap_or(&Value::Null);
                Some(DiscoveredTool {
                    server: server_name.to_owned(),
                    tool: name,
                    description: truncate_str(
                        &desc.split_whitespace().collect::<Vec<_>>().join(" "),
                        MAX_DESC_CHARS,
                    ),
                    input_schema_summary: summarize_input_schema(schema),
                })
            })
            .collect())
    }

    fn call_tool(&mut self, tool: &str, arguments: Value) -> Result<(String, bool), String> {
        let result = self.request(
            "tools/call",
            json!({
                "name": tool,
                "arguments": arguments,
            }),
        )?;
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = extract_tool_text(&result);
        Ok((text, is_error))
    }
}

fn extract_tool_text(result: &Value) -> String {
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for item in content {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                parts.push(text.to_owned());
            } else {
                parts.push(item.to_string());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    serde_json::to_string_pretty(result).unwrap_or_else(|_| result.to_string())
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => format!("{}…", s[..idx].trim_end()),
        None => s.to_owned(),
    }
}

/// Summarize a JSON Schema `inputSchema` into a compact one-line signature.
pub fn summarize_input_schema(schema: &Value) -> String {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return "()".to_owned();
    };
    if props.is_empty() {
        return "()".to_owned();
    }
    let required: HashSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut keys: Vec<&String> = props.keys().collect();
    keys.sort_by(|a, b| {
        let ra = required.contains(a.as_str());
        let rb = required.contains(b.as_str());
        rb.cmp(&ra).then_with(|| a.cmp(b))
    });

    let mut parts = Vec::new();
    let mut omitted = 0usize;
    let mut len = 2usize; // "(" and ")"
    for key in keys {
        let prop = &props[key];
        let ty = prop
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("any");
        let req_mark = if required.contains(key.as_str()) {
            ""
        } else {
            "?"
        };
        let entry = format!("{key}{req_mark}: {ty}");
        let sep = if parts.is_empty() { 0 } else { 2 };
        if !parts.is_empty() && len + sep + entry.len() + 10 > MAX_SCHEMA_SUMMARY_CHARS {
            omitted += 1;
            continue;
        }
        len += sep + entry.len();
        parts.push(entry);
    }
    if omitted > 0 {
        parts.push(format!("+{omitted} more"));
    }
    format!("({})", parts.join(", "))
}

pub struct ProxyState {
    configs: Vec<ServerConfig>,
    tools_cache: HashMap<String, Vec<DiscoveredTool>>,
    sessions: HashMap<String, DownstreamSession>,
}

impl ProxyState {
    pub fn new(configs: Vec<ServerConfig>) -> Self {
        Self {
            configs,
            tools_cache: HashMap::new(),
            sessions: HashMap::new(),
        }
    }

    fn ensure_session(&mut self, server: &str) -> Result<&mut DownstreamSession, String> {
        let dead = match self.sessions.get_mut(server) {
            Some(session) => !matches!(session.child.try_wait(), Ok(None)),
            None => false,
        };
        if dead {
            self.sessions.remove(server);
        }
        if !self.sessions.contains_key(server) {
            let cfg = self
                .configs
                .iter()
                .find(|c| c.name == server)
                .cloned()
                .ok_or_else(|| format!("Unknown MCP server {server:?}."))?;
            let session = DownstreamSession::spawn(&cfg)?;
            self.sessions.insert(server.to_owned(), session);
        }
        self.sessions
            .get_mut(server)
            .ok_or_else(|| format!("Unknown MCP server {server:?}."))
    }

    fn ensure_tools_loaded(&mut self, server: &str) -> Result<(), String> {
        if self.tools_cache.contains_key(server) {
            return Ok(());
        }
        let session = self.ensure_session(server)?;
        let tools = session.list_tools(server)?;
        self.tools_cache.insert(server.to_owned(), tools);
        Ok(())
    }

    /// Filter cached/lazy-loaded tools by optional `server` and `query` keywords.
    pub fn discover_tools(
        &mut self,
        query: Option<&str>,
        server: Option<&str>,
    ) -> Result<Vec<DiscoveredTool>, String> {
        let target_servers: Vec<String> = match server.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => {
                if !self.tools_cache.contains_key(name)
                    && !self.configs.iter().any(|c| c.name == name)
                {
                    return Err(format!("Unknown MCP server {name:?}."));
                }
                vec![name.to_owned()]
            }
            None => {
                let mut names: Vec<String> = self.configs.iter().map(|c| c.name.clone()).collect();
                for cached in self.tools_cache.keys() {
                    if !names.contains(cached) {
                        names.push(cached.clone());
                    }
                }
                names
            }
        };

        let mut errors = Vec::new();
        for name in &target_servers {
            if let Err(err) = self.ensure_tools_loaded(name) {
                errors.push(format!("{name}: {err}"));
            }
        }
        if target_servers.len() == 1 && errors.len() == 1 {
            return Err(errors.remove(0));
        }

        let terms: Vec<String> = query
            .unwrap_or_default()
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();

        let mut matches = Vec::new();
        for name in &target_servers {
            let Some(tools) = self.tools_cache.get(name) else {
                continue;
            };
            for tool in tools {
                if terms.is_empty() || tool_matches_terms(tool, &terms) {
                    matches.push(tool.clone());
                    if matches.len() >= MAX_DISCOVER_RESULTS {
                        return Ok(matches);
                    }
                }
            }
        }
        Ok(matches)
    }

    fn call_tool(
        &mut self,
        server: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<(String, bool), String> {
        let session = self.ensure_session(server)?;
        let (raw_text, is_error) = session.call_tool(tool, arguments)?;
        let label = format!("{server}_{tool}");
        let text = maybe_spill(&label, raw_text);
        Ok((text, is_error))
    }
}

fn maybe_spill(label: &str, text: String) -> String {
    if std::env::var("CHAT_SPILL_FIREWALL").as_deref() != Ok("0") {
        spill_firewall::spill_if_large(label, &text)
    } else {
        text
    }
}

fn tool_matches_terms(tool: &DiscoveredTool, terms: &[String]) -> bool {
    let haystack = format!(
        "{} {} {} {}",
        tool.server, tool.tool, tool.description, tool.input_schema_summary
    )
    .to_ascii_lowercase();
    terms.iter().all(|term| haystack.contains(term))
}

/// Parse JSON server config from string (accepts either `[...]` or `{"servers": [...]}`).
pub fn parse_servers_json(raw: &str) -> Result<Vec<ServerConfig>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let env: ConfigEnvelope = serde_json::from_str(trimmed)
        .map_err(|e| format!("Invalid MCP proxy server config JSON: {e}"))?;
    Ok(match env {
        ConfigEnvelope::List(list) => list,
        ConfigEnvelope::Wrapped { servers } => servers,
    })
}

fn load_configs(args: &[String]) -> Result<Vec<ServerConfig>, String> {
    let mut config_path: Option<&str> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--config" {
            config_path = iter.next().map(String::as_str);
        } else if let Some(rest) = arg.strip_prefix("--config=") {
            config_path = Some(rest);
        }
    }

    if let Some(path) = config_path {
        let raw = std::fs::read_to_string(Path::new(path))
            .map_err(|e| format!("Failed to read --config {path:?}: {e}"))?;
        return parse_servers_json(&raw);
    }

    if let Ok(raw) = std::env::var(CONFIG_ENV) {
        return parse_servers_json(&raw);
    }

    Ok(Vec::new())
}

fn describe_tools() -> [Value; 2] {
    [
        json!({
            "name": DISCOVER_TOOLS,
            "description": "Search available external MCP tools by keyword or server name. Returns compact {server, tool, description, inputSchema_summary} entries.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Optional whitespace-separated keywords to match tool names or descriptions."},
                    "server": {"type": "string", "description": "Optional server name to inspect."}
                }
            }
        }),
        json!({
            "name": CALL_TOOL,
            "description": "Invoke an external MCP tool discovered via discover_tools. Oversized responses are automatically spilled; query them with read_spill.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "server": {"type": "string", "description": "Target server name."},
                    "tool": {"type": "string", "description": "Tool name on that server."},
                    "arguments": {"type": "object", "description": "JSON arguments object for the tool."}
                },
                "required": ["server", "tool"]
            }
        }),
    ]
}

fn tool_result(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// Handle one JSON-RPC message; returns `None` for notifications.
pub fn handle(message: &Value, state: &mut ProxyState) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "chat-mcp-proxy", "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": describe_tools()}),
        "tools/call" if message["params"]["name"] == DISCOVER_TOOLS => {
            let args = &message["params"]["arguments"];
            let query = args.get("query").and_then(Value::as_str);
            let server = args.get("server").and_then(Value::as_str);
            match state.discover_tools(query, server) {
                Ok(entries) => {
                    let text = if entries.is_empty() {
                        "No matching tools found.".to_owned()
                    } else {
                        serde_json::to_string_pretty(&entries)
                            .unwrap_or_else(|_| format!("{entries:?}"))
                    };
                    tool_result(maybe_spill("discover_tools", text), false)
                }
                Err(err) => tool_result(err, true),
            }
        }
        "tools/call" if message["params"]["name"] == CALL_TOOL => {
            let args = &message["params"]["arguments"];
            let server = args
                .get("server")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let tool = args
                .get("tool")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let call_args = args
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            match (server, tool) {
                (Some(server), Some(tool)) => match state.call_tool(server, tool, call_args) {
                    Ok((text, is_error)) => tool_result(text, is_error),
                    Err(err) => tool_result(err, true),
                },
                (None, _) => tool_result("`server` is required.".to_owned(), true),
                (_, None) => tool_result("`tool` is required.".to_owned(), true),
            }
        }
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            tool_result(format!("Unknown proxy tool {name:?}."), true)
        }
        _ => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("Unknown method {method}")}
            }));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Run as the MCP proxy server (`chat --mcp-proxy [--config <path>]`), MCP over stdio.
pub fn serve(args: &[String]) {
    let configs = match load_configs(args) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("mcp-proxy config error: {err}");
            std::process::exit(2);
        }
    };
    let mut state = ProxyState::new(configs);
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = handle(&message, &mut state) {
            let _ = writeln!(out, "{reply}");
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_input_schemas_compactly() {
        let schema = json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "limit": {"type": "integer"},
                "server": {"type": "string"}
            },
            "required": ["query"]
        });
        let summary = summarize_input_schema(&schema);
        assert_eq!(summary, "(query: string, limit?: integer, server?: string)");
        assert_eq!(summarize_input_schema(&json!({})), "()");

        let mut many_props = serde_json::Map::new();
        for i in 0..25 {
            many_props.insert(format!("param_{i:02}"), json!({"type": "string"}));
        }
        let wide = summarize_input_schema(&json!({"type": "object", "properties": many_props}));
        assert!(wide.len() <= MAX_SCHEMA_SUMMARY_CHARS + 16);
        assert!(wide.contains("more)"));
    }

    #[test]
    fn discover_tools_filters_by_server_and_query() {
        let mut state = ProxyState::new(vec![]);
        state.tools_cache.insert(
            "github".to_owned(),
            vec![
                DiscoveredTool {
                    server: "github".to_owned(),
                    tool: "search_issues".to_owned(),
                    description: "Search GitHub issues and pull requests".to_owned(),
                    input_schema_summary: "(query: string, repo?: string)".to_owned(),
                },
                DiscoveredTool {
                    server: "github".to_owned(),
                    tool: "create_branch".to_owned(),
                    description: "Create a new git branch".to_owned(),
                    input_schema_summary: "(branch: string)".to_owned(),
                },
            ],
        );
        state.tools_cache.insert(
            "linear".to_owned(),
            vec![DiscoveredTool {
                server: "linear".to_owned(),
                tool: "list_issues".to_owned(),
                description: "List Linear issues for a team".to_owned(),
                input_schema_summary: "(team?: string)".to_owned(),
            }],
        );

        let all = state.discover_tools(None, None).unwrap();
        assert_eq!(all.len(), 3);

        let gh_only = state.discover_tools(None, Some("github")).unwrap();
        assert_eq!(gh_only.len(), 2);

        let issues = state.discover_tools(Some("issues"), None).unwrap();
        assert_eq!(issues.len(), 2);

        let linear_issues = state.discover_tools(Some("team"), Some("linear")).unwrap();
        assert_eq!(linear_issues.len(), 1);
        assert_eq!(linear_issues[0].tool, "list_issues");

        assert!(state.discover_tools(None, Some("missing")).is_err());
    }

    #[test]
    fn json_rpc_framing_exposes_only_two_meta_tools() {
        let mut state = ProxyState::new(vec![]);
        let init = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-03-26"}
            }),
            &mut state,
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");

        assert!(
            handle(
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                &mut state
            )
            .is_none()
        );

        let list = handle(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            &mut state,
        )
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names, ["discover_tools", "call_tool"]);

        let missing_args = handle(
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "call_tool", "arguments": {"server": "gh"}}
            }),
            &mut state,
        )
        .unwrap();
        assert_eq!(missing_args["result"]["isError"], true);

        let unknown = handle(
            &json!({"jsonrpc": "2.0", "id": 4, "method": "nope/method"}),
            &mut state,
        )
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[cfg(unix)]
    #[test]
    fn ensure_session_evicts_exited_child_and_request_times_out() {
        // Spawn a tiny Python/sh mock MCP server that answers `initialize` and then sleeps.
        let mut state = ProxyState::new(vec![ServerConfig {
            name: "mock".to_owned(),
            command: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                "read line; printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{}}}\\n'; read line; sleep 5".to_owned(),
            ],
            env: HashMap::new(),
        }]);

        {
            let session = state.ensure_session("mock").unwrap();
            let err = session
                .request_with_timeout("tools/list", json!({}), Duration::from_millis(80))
                .unwrap_err();
            assert!(err.contains("timed out"), "unexpected error: {err}");
        }

        // Kill the child so it exits, then verify ensure_session evicts and respawns cleanly.
        {
            let session = state.sessions.get_mut("mock").unwrap();
            let _ = session.child.kill();
            let _ = session.child.wait();
        }
        let respawned = state.ensure_session("mock").unwrap();
        assert!(matches!(respawned.child.try_wait(), Ok(None)));
    }
}
