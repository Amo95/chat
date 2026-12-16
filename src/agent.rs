//! Talks to a coding agent over the Agent Client Protocol: one subprocess and one
//! session per thread. The protocol's types stop here; the rest of the app sees
//! only the plain commands and events below, so another transport could feed
//! the same model.
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client, ErrorCode, LineDirection, UntypedMessage,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo,
        schema::{
            CancelNotification, ClientCapabilities, ContentBlock, CreateElicitationRequest, CreateElicitationResponse,
            ElicitationAcceptAction, ElicitationAction, ElicitationCapabilities, ElicitationContentValue,
            ElicitationFormCapabilities, ElicitationMode, ElicitationPropertySchema, EnvVariable, MultiSelectItems, McpServer, McpServerStdio, Implementation, InitializeRequest, ListSessionsRequest, LoadSessionRequest, NewSessionRequest,
            PermissionOptionKind, PlanEntryStatus, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
            RequestPermissionResponse, ResumeSessionRequest, SelectedPermissionOutcome, SessionConfigKind, SessionConfigOption,
            SessionConfigOptionCategory, SessionConfigSelectOptions, SessionModeState, SessionNotification,
            SessionUpdate, SetSessionConfigOptionRequest, SetSessionModeRequest, StopReason, TextContent, ImageContent,
            ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
        },
    },
};
use futures::{
    StreamExt,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsStr,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

pub(crate) mod antigravity_usage;

const CODEX_ACP_PACKAGE: &str = "@agentclientprotocol/codex-acp";
const CLAUDE_ACP_PACKAGE: &str = "@agentclientprotocol/claude-agent-acp";
const ANTIGRAVITY_COMMAND: &str = "agy";

/// Whether a built-in provider appears to have local credentials ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthStatus {
    SignedIn,
    SignedOut,
    Unknown,
}

/// How to start an agent that speaks ACP on its stdio.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentSpec {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}
impl AgentSpec {
    fn new(name: &str, command: &str, args: &[&str]) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        }
    }
    /// Claude Code, Codex, and Antigravity (Gemini), through their ACP adapters.
    pub fn defaults() -> Vec<Self> {
        vec![
            Self::new("Claude Code", "npx", &["-y", CLAUDE_ACP_PACKAGE]),
            Self::new("Codex", "npx", &["-y", CODEX_ACP_PACKAGE]),
            Self::new("Antigravity (Gemini)", ANTIGRAVITY_COMMAND, &["acp"]),
        ]
    }

    /// Whether two specs launch the same executable with the same ordered
    /// arguments. The display name and a command's path do not affect identity.
    pub fn same_agent_command(&self, other: &Self) -> bool {
        let (Some(command), Some(other_command)) = (
            Path::new(&self.command).file_name(),
            Path::new(&other.command).file_name(),
        ) else {
            return false;
        };

        command == other_command && self.args == other.args
    }

    /// Which known agent this is, by its name or the adapter it runs, for its icon.
    pub fn brand(&self) -> Option<crate::icons::Glyph> {
        let hay = std::iter::once(&self.name).chain(std::iter::once(&self.command)).chain(&self.args).map(|s| s.to_lowercase());
        for s in hay {
            if s.contains("claude") {
                return Some(crate::icons::Glyph::Claude);
            }
            if s.contains("codex") || s.contains("openai") {
                return Some(crate::icons::Glyph::OpenAi);
            }
            if s.contains("gemini") || s.contains("antigravity") || s == ANTIGRAVITY_COMMAND || s.ends_with("/agy") {
                return Some(crate::icons::Glyph::Gemini);
            }
        }
        None
    }

    /// The command that signs this agent in from a terminal, for the adapters
    /// Chat knows. Claude Code's adapter carries its own CLI; Codex has its own;
    /// Antigravity uses `agy acp --login`.
    pub fn sign_in(&self) -> Option<String> {
        self.sign_in_program().map(|(program, args)| {
            std::iter::once(program)
                .chain(args)
                .map(|part| shell_quote(&part))
                .collect::<Vec<_>>()
                .join(" ")
        })
    }

    /// Program and arguments for a one-purpose login terminal. This avoids
    /// interpreting a command line in a shell, so custom paths containing
    /// spaces keep their exact meaning.
    pub fn sign_in_program(&self) -> Option<(String, Vec<String>)> {
        if self.uses_claude_adapter() {
            Some((
                "npx".into(),
                vec![
                    "-y".into(),
                    CLAUDE_ACP_PACKAGE.into(),
                    "--cli".into(),
                    "auth".into(),
                    "login".into(),
                ],
            ))
        } else if self.uses_codex_adapter() {
            Some((
                "npx".into(),
                vec!["-y".into(), "@openai/codex".into(), "login".into()],
            ))
        } else if self.uses_antigravity_adapter() {
            Some((self.command.clone(), vec!["acp".into(), "--login".into()]))
        } else {
            None
        }
    }

    /// Resolve a login executable and arguments, preferring an already-installed
    /// local CLI (e.g. `codex` or `claude`) over slow `npx -y` downloads.
    pub fn resolve_login_command(
        &self,
        path: Option<&str>,
    ) -> Result<(String, Vec<String>), String> {
        if self.uses_codex_adapter() {
            if let Some(codex) = resolve_program("codex", path)
                .or_else(|| cached_npx_bin("@openai/codex", "codex"))
            {
                return Ok((codex.to_string_lossy().into_owned(), vec!["login".into()]));
            }
        } else if self.uses_claude_adapter() {
            if let Some(claude) = resolve_program("claude", path) {
                return Ok((
                    claude.to_string_lossy().into_owned(),
                    vec!["auth".into(), "login".into()],
                ));
            }
        }
        let Some((program, args)) = self.sign_in_program() else {
            return Err(format!("`{}` does not have a built-in login command", self.name));
        };
        let resolved = resolve_program(&program, path)
            .map(|p| p.to_string_lossy().into_owned())
            .ok_or_else(|| missing_program_message(&program, path))?;
        Ok((resolved, args))
    }

    /// Fast, non-blocking local credential check for built-in providers.
    /// Custom/unknown ACP agents report `AuthStatus::Unknown` so they remain available.
    pub fn auth_status(&self) -> AuthStatus {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let codex_home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".codex")));
        let has_env = |name: &str| {
            std::env::var(name)
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false)
        };
        auth_status_for(
            self,
            home.as_deref(),
            codex_home.as_deref(),
            has_env("OPENAI_API_KEY"),
            has_env("ANTHROPIC_API_KEY"),
            has_env("GEMINI_API_KEY") || has_env("GOOGLE_API_KEY"),
        )
    }

    /// An agent that needs signing in says only "Authentication required";
    /// that one is told apart so the thread can say what to do about it.
    fn failure(&self, error: agent_client_protocol::Error) -> Failure {
        if error.code == ErrorCode::AUTH_REQUIRED {
            Failure::SignedOut { agent: self.name.clone(), command: self.sign_in() }
        } else {
            Failure::Other(error.to_string())
        }
    }

    pub(crate) fn uses_claude_adapter(&self) -> bool {
        Path::new(&self.command).file_name() == Some(OsStr::new("claude-agent-acp"))
            || self.args.iter().any(|arg| {
                arg == CLAUDE_ACP_PACKAGE
                    || arg.strip_prefix(CLAUDE_ACP_PACKAGE).is_some_and(|suffix| suffix.starts_with('@'))
            })
    }

    pub(crate) fn uses_codex_adapter(&self) -> bool {
        Path::new(&self.command).file_name() == Some(OsStr::new("codex-acp"))
            || self.args.iter().any(|arg| {
                arg == CODEX_ACP_PACKAGE
                    || arg.strip_prefix(CODEX_ACP_PACKAGE).is_some_and(|suffix| suffix.starts_with('@'))
            })
    }

    pub(crate) fn uses_antigravity_adapter(&self) -> bool {
        Path::new(&self.command).file_name() == Some(OsStr::new(ANTIGRAVITY_COMMAND))
            && self.args.iter().any(|arg| arg == "acp")
    }
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'/' | b'.' | b'_' | b'-' | b'=' | b'@' | b'+' | b':' | b'%' | b','
                )
        })
    {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

fn local_bin_path(command: &str) -> Option<PathBuf> {
    if !matches!(
        command,
        ANTIGRAVITY_COMMAND | "codex" | "claude" | "codex-acp" | "claude-agent-acp"
    ) {
        return None;
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin").join(command))
}

/// Resolve through the login-shell PATH first, then `~/.local/bin` for known CLIs.
fn resolve_program(command: &str, path: Option<&str>) -> Option<PathBuf> {
    resolve_program_with_fallback(command, path, local_bin_path(command).as_deref())
}

fn resolve_program_with_fallback(
    command: &str,
    path: Option<&str>,
    fallback: Option<&Path>,
) -> Option<PathBuf> {
    crate::lsp::which(command, path).or_else(|| {
        fallback.and_then(|path| crate::lsp::which(&path.to_string_lossy(), None))
    })
}

/// Find an already-cached npx binary in `~/.npm/_npx/*/node_modules/.bin/<bin_name>`
/// so repeated connects bypass `npx` startup & registry resolution overhead.
fn cached_npx_bin(package: &str, bin_name: &str) -> Option<PathBuf> {
    let npx_root = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".npm/_npx"))?;
    cached_npx_bin_in(&npx_root, package, bin_name)
}

fn cached_npx_bin_in(npx_root: &Path, package: &str, bin_name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(npx_root).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        let pkg_json = dir.join("node_modules").join(package).join("package.json");
        if !pkg_json.is_file() {
            continue;
        }
        let bin = dir.join("node_modules/.bin").join(bin_name);
        let Some(executable) = crate::lsp::which(&bin.to_string_lossy(), None) else {
            continue;
        };
        let mtime = std::fs::metadata(&pkg_json)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(best_time, _)| mtime > *best_time) {
            best = Some((mtime, executable));
        }
    }
    best.map(|(_, path)| path)
}

/// Resolve the executable and args for launching an ACP agent. For stock `npx -y`
/// Codex/Claude ACP specs, prefer a directly installed or cached binary to avoid
/// multi-second `npx` startup overhead on every connect.
fn resolve_agent_launch(
    spec: &AgentSpec,
    path: Option<&str>,
) -> Result<(PathBuf, Vec<String>), String> {
    if Path::new(&spec.command).file_name() == Some(OsStr::new("npx")) {
        let non_yes_args: Vec<&str> = spec
            .args
            .iter()
            .map(String::as_str)
            .filter(|arg| *arg != "-y" && *arg != "--yes")
            .collect();
        if non_yes_args == [CODEX_ACP_PACKAGE]
            && let Some(bin) = resolve_program("codex-acp", path)
                .or_else(|| cached_npx_bin(CODEX_ACP_PACKAGE, "codex-acp"))
        {
            return Ok((bin, Vec::new()));
        }
        if non_yes_args == [CLAUDE_ACP_PACKAGE]
            && let Some(bin) = resolve_program("claude-agent-acp", path)
                .or_else(|| cached_npx_bin(CLAUDE_ACP_PACKAGE, "claude-agent-acp"))
        {
            return Ok((bin, Vec::new()));
        }
    }
    let command = resolve_program(&spec.command, path)
        .ok_or_else(|| missing_program_message(&spec.command, path))?;
    Ok((command, spec.args.clone()))
}

fn auth_status_for(
    spec: &AgentSpec,
    home: Option<&Path>,
    codex_home: Option<&Path>,
    env_openai: bool,
    env_anthropic: bool,
    env_gemini: bool,
) -> AuthStatus {
    if spec.uses_codex_adapter() {
        if env_openai {
            return AuthStatus::SignedIn;
        }
        let signed_in = codex_home
            .and_then(|dir| std::fs::read_to_string(dir.join("auth.json")).ok())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .is_some_and(|json| {
                json.get("OPENAI_API_KEY")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty())
                    || json
                        .get("tokens")
                        .and_then(|v| v.as_object())
                        .is_some_and(|obj| !obj.is_empty())
            });
        return if signed_in {
            AuthStatus::SignedIn
        } else {
            AuthStatus::SignedOut
        };
    }
    if spec.uses_claude_adapter() {
        if env_anthropic {
            return AuthStatus::SignedIn;
        }
        let has_creds_file = home
            .and_then(|h| std::fs::read_to_string(h.join(".claude/.credentials.json")).ok())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .is_some_and(|json| {
                json.get("claudeAiOauth")
                    .and_then(|v| v.as_object())
                    .is_some_and(|obj| !obj.is_empty())
            });
        let has_oauth_account = home
            .and_then(|h| std::fs::read_to_string(h.join(".claude.json")).ok())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .is_some_and(|json| {
                json.get("oauthAccount")
                    .is_some_and(|v| !v.is_null())
            });
        return if has_creds_file || has_oauth_account {
            AuthStatus::SignedIn
        } else {
            AuthStatus::SignedOut
        };
    }
    if spec.uses_antigravity_adapter() {
        if env_gemini {
            return AuthStatus::SignedIn;
        }
        let has_oauth_creds = home.is_some_and(|h| h.join(".gemini/oauth_creds.json").is_file());
        let has_onboarding = home
            .and_then(|h| {
                std::fs::read_to_string(h.join(".gemini/antigravity-cli/cache/onboarding.json"))
                    .ok()
            })
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .is_some_and(|json| {
                ["onboardingComplete", "consumerOnboardingComplete", "enterpriseOnboardingComplete"]
                    .iter()
                    .any(|key| json.get(*key).and_then(|v| v.as_bool()) == Some(true))
            });
        let has_acp_auth = home
            .and_then(|h| {
                std::fs::read_to_string(h.join(".gemini/antigravity-cli/cache/acp-auth-state.json"))
                    .ok()
            })
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .is_some_and(|json| {
                json.get("methodId")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty())
            });
        return if has_oauth_creds || has_onboarding || has_acp_auth {
            AuthStatus::SignedIn
        } else {
            AuthStatus::SignedOut
        };
    }
    AuthStatus::Unknown
}

fn missing_program_message(program: &str, path: Option<&str>) -> String {
    let searched = path
        .map(str::to_string)
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    format!("`{program}` wasn't found on PATH ({searched})")
}

/// What a session setting is for, so the composer knows where to show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Mode,
    Model,
    Effort,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: String,
    pub name: String,
    pub detail: Option<String>,
}

/// A session setting with a fixed set of values: the model, the reasoning effort,
/// the permission mode. Changing one applies to the live session, mid-thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub current: String,
    pub choices: Vec<Choice>,
}
impl Setting {
    pub fn current_name(&self) -> &str {
        self.choices.iter().find(|c| c.id == self.current).map_or(self.current.as_str(), |c| c.name.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    Other,
}

impl Kind {
    /// Whether this tool kind is non-mutating and safe to auto-approve when enabled.
    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Read | Self::Search | Self::Think)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    Todo,
    Doing,
    Done,
}

/// A file as a tool call left it; `old` is `None` for a new file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: PathBuf,
    pub old: Option<String>,
    pub new: String,
}

/// The parts of a tool call an update may change; `None` leaves a part as it was.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolPatch {
    pub title: Option<String>,
    pub kind: Option<Kind>,
    pub status: Option<Status>,
    pub diffs: Option<Vec<FileDiff>>,
    /// Text the tool produced, e.g. command output.
    pub output: Option<String>,
    /// Files the call read or touched.
    pub locations: Option<Vec<PathBuf>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub id: String,
    pub name: String,
    pub allow: bool,
}

/// One field of a form the agent asks the user to fill in, such as one of
/// Claude's questions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    /// The key its answer goes back under.
    pub field: String,
    /// A short label (Claude's question header).
    pub title: Option<String>,
    /// The question itself, or what to type.
    pub prompt: Option<String>,
    pub kind: QuestionKind,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum QuestionKind {
    /// Pick one.
    Single(Vec<Pick>),
    /// Pick any.
    Multi(Vec<Pick>),
    Text,
    Yes,
    Number { integer: bool },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pick {
    /// What goes back when it's picked.
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

/// An answer to one field of a form.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Reply {
    Text(String),
    Picks(Vec<String>),
    Yes(bool),
    Integer(i64),
    Number(f64),
}

/// The fields of a form request the app can draw; `None` when one can't be,
/// since a form missing a field it requires can't be answered.
fn questions(mode: ElicitationMode) -> Option<Vec<Question>> {
    let ElicitationMode::Form(form) = mode else { return None };
    let required = form.requested_schema.required.unwrap_or_default();
    let mut questions = Vec::new();
    for (field, property) in form.requested_schema.properties {
        let choices = |options: Vec<agent_client_protocol::v1::schema::EnumOption>| {
            options.into_iter().map(|o| Pick { value: o.value, label: o.title, description: o.description }).collect()
        };
        let plain = |values: Vec<String>| values.into_iter().map(|v| Pick { value: v.clone(), label: v, description: None }).collect();
        let (title, prompt, kind) = match property {
            ElicitationPropertySchema::String(s) => {
                let kind = match (s.one_of, s.enum_values) {
                    (Some(options), _) => QuestionKind::Single(choices(options)),
                    (None, Some(values)) => QuestionKind::Single(plain(values)),
                    (None, None) => QuestionKind::Text,
                };
                (s.title, s.description, kind)
            }
            ElicitationPropertySchema::Array(a) => {
                let options = match a.items {
                    MultiSelectItems::Titled(t) => choices(t.options),
                    MultiSelectItems::String(s) => plain(s.values),
                    _ => return None,
                };
                (a.title, a.description, QuestionKind::Multi(options))
            }
            ElicitationPropertySchema::Boolean(b) => (b.title, b.description, QuestionKind::Yes),
            ElicitationPropertySchema::Number(n) => (n.title, n.description, QuestionKind::Number { integer: false }),
            ElicitationPropertySchema::Integer(n) => (n.title, n.description, QuestionKind::Number { integer: true }),
            _ if !required.contains(&field) => continue,
            _ => return None,
        };
        questions.push(Question { required: required.contains(&field), field, title, prompt, kind });
    }
    Some(questions)
}

/// What became of a thread's earlier conversation when its session opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// There was none: a new thread.
    New,
    /// The agent reopened the earlier session and remembers it.
    Kept,
    /// The agent couldn't reopen it, so this session starts without it.
    Lost,
}

/// One of a subscription's usage limits, as the agent last reported it.
#[derive(Clone, Debug, PartialEq)]
pub struct RateLimit {
    /// The window, as Claude names it: `five_hour`, `seven_day`, `seven_day_opus`, …
    pub window: String,
    pub status: LimitStatus,
    /// How much of the window is used, 0–100, when told.
    pub used: Option<f64>,
    /// When the window resets, in Unix seconds.
    pub resets_at: Option<i64>,
}

/// Tokens spent, split the way the API bills them. `input` leaves out the
/// cache's reads and writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
    pub fn add(&mut self, other: &Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
    }
}

/// What one turn spent: in all, and by model when the agent says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnUsage {
    pub tokens: Tokens,
    pub models: Vec<(String, Tokens)>,
}

impl TurnUsage {
    /// Read a prompt response's `usage` and its `_meta.quota`, which Claude's
    /// and Codex's adapters fill with a `token_count` per model. The per-model
    /// counts include subagents, which `usage` leaves out, so they win when there.
    pub fn parse(usage: Option<&serde_json::Value>, meta: Option<&serde_json::Value>) -> Option<TurnUsage> {
        let n = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
        let models: Vec<(String, Tokens)> = meta
            .and_then(|m| m.pointer("/quota/model_usage"))
            .and_then(|m| m.as_array())
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let model = m.get("model")?.as_str()?.to_string();
                let c = m.get("token_count")?;
                let tokens = Tokens {
                    input: n(c, "inputTokens"),
                    output: n(c, "outputTokens") + n(c, "reasoningOutputTokens"),
                    cache_read: n(c, "cachedInputTokens"),
                    cache_write: n(c, "cachedWriteTokens"),
                };
                (tokens.total() > 0).then_some((model, tokens))
            })
            .collect();
        let tokens = if models.is_empty() {
            let u = usage?;
            Tokens {
                input: n(u, "inputTokens"),
                output: n(u, "outputTokens") + n(u, "thoughtTokens"),
                cache_read: n(u, "cachedReadTokens"),
                cache_write: n(u, "cachedWriteTokens"),
            }
        } else {
            models.iter().fold(Tokens::default(), |mut t, (_, m)| {
                t.add(m);
                t
            })
        };
        (tokens.total() > 0).then_some(TurnUsage { tokens, models })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitStatus {
    Allowed,
    Warning,
    Rejected,
}

impl RateLimit {
    /// Read the Claude SDK's `SDKRateLimitInfo`: the limit it reports on,
    /// plus every window in `unifiedWindows`. The top-level `utilization` only
    /// comes once a warning threshold is passed; the windows carry it always.
    fn parse(info: &serde_json::Value) -> Vec<Self> {
        let status = |v: &serde_json::Value| match v.as_str()? {
            "allowed" => Some(LimitStatus::Allowed),
            "allowed_warning" => Some(LimitStatus::Warning),
            "rejected" => Some(LimitStatus::Rejected),
            _ => None,
        };
        // A fraction of the window, which can run past 1 when usage goes over the cap.
        let used = |v: &serde_json::Value| v.get("utilization").and_then(|u| u.as_f64()).map(|u| (u * 100.).max(0.));
        let resets_at = |v: &serde_json::Value| v.get("resetsAt").and_then(|r| r.as_f64()).map(|r| if r > 1e11 { r / 1000. } else { r } as i64);
        let top = info.get("status").and_then(status);
        let mut limits: Vec<Self> = Vec::new();
        if let (Some(status), Some(window)) = (top, info.get("rateLimitType").and_then(|w| w.as_str())) {
            limits.push(Self { window: window.to_string(), status, used: used(info), resets_at: resets_at(info) });
        }
        for (window, w) in info.get("unifiedWindows").and_then(|w| w.as_object()).into_iter().flatten() {
            match limits.iter_mut().find(|l| &l.window == window) {
                Some(l) => {
                    l.used = l.used.or(used(w));
                    l.resets_at = l.resets_at.or(resets_at(w));
                }
                None => limits.push(Self {
                    window: window.clone(),
                    status: w.get("status").and_then(status).unwrap_or(LimitStatus::Allowed),
                    used: used(w),
                    resets_at: resets_at(w),
                }),
            }
        }
        limits
    }

    /// Shorter windows first: the five-hour one, then the weekly ones, then overage.
    pub fn rank(&self) -> u8 {
        match self.window.as_str() {
            "five_hour" => 0,
            w if w.starts_with("seven_day") => 1,
            _ => 2,
        }
    }

    /// A short name for the status bar: `5h`, `Week`, `Opus week`, …
    pub fn short_name(&self) -> String {
        match self.window.as_str() {
            "five_hour" => "5h".into(),
            "seven_day" => "Week".into(),
            "overage" => "Extra".into(),
            w => match w.strip_prefix("seven_day_") {
                Some(model) => format!("{} week", capitalize(&model.replace('_', " "))),
                None => capitalize(&w.replace('_', " ")),
            },
        }
    }

    /// The full name, for a tooltip.
    pub fn long_name(&self) -> String {
        match self.window.as_str() {
            "five_hour" => "5-hour limit".into(),
            "seven_day" => "Weekly limit".into(),
            "overage" => "Extra usage".into(),
            _ => format!("{} limit", self.short_name().replace("week", "weekly")),
        }
    }
}

/// Read the most recent Codex rollout in `$CODEX_HOME/sessions` (or `~/.codex/sessions`)
/// for `rate_limits` telemetry so the status-bar usage widget works for Codex too.
pub fn latest_codex_rate_limits() -> Vec<RateLimit> {
    let codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")));
    let Some(dir) = codex_home else { return Vec::new() };
    latest_codex_rate_limits_in(&dir)
}

fn latest_codex_rate_limits_in(codex_home: &Path) -> Vec<RateLimit> {
    let sessions = codex_home.join("sessions");
    if !sessions.is_dir() {
        return Vec::new();
    }
    // Sessions live under YYYY/MM/DD/rollout-*.jsonl. Walk descending by name so
    // we only touch the newest day folders and latest rollout files.
    let mut days = Vec::new();
    let Ok(years) = std::fs::read_dir(&sessions) else { return Vec::new() };
    let mut year_dirs: Vec<PathBuf> = years.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    year_dirs.sort_by(|a, b| b.cmp(a));
    'outer: for y in year_dirs {
        let Ok(months) = std::fs::read_dir(&y) else { continue };
        let mut month_dirs: Vec<PathBuf> = months.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        month_dirs.sort_by(|a, b| b.cmp(a));
        for m in month_dirs {
            let Ok(d_entries) = std::fs::read_dir(&m) else { continue };
            let mut day_dirs: Vec<PathBuf> = d_entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            day_dirs.sort_by(|a, b| b.cmp(a));
            for d in day_dirs {
                days.push(d);
                if days.len() >= 5 {
                    break 'outer;
                }
            }
        }
    }
    let mut rollouts: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for day in days {
        let Ok(files) = std::fs::read_dir(&day) else { continue };
        for entry in files.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                rollouts.push((mtime, path));
            }
        }
    }
    rollouts.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, path) in rollouts.into_iter().take(6) {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        for line in text.lines().rev() {
            if !line.contains("rate_limits") {
                continue;
            }
            let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let rl = val
                .get("payload")
                .and_then(|p| p.get("rate_limits"))
                .or_else(|| val.get("rate_limits"));
            if let Some(rl) = rl {
                let parsed = parse_codex_rate_limits(rl);
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
    }
    Vec::new()
}

fn parse_codex_rate_limits(rl: &serde_json::Value) -> Vec<RateLimit> {
    let mut limits = Vec::new();
    let reached = rl.get("rate_limit_reached_type").is_some_and(|v| !v.is_null());
    for key in ["primary", "secondary"] {
        let Some(win) = rl.get(key).filter(|v| v.is_object()) else { continue };
        let Some(used) = win.get("used_percent").and_then(|v| v.as_f64()) else { continue };
        let mins = win.get("window_minutes").and_then(|v| v.as_u64()).unwrap_or(0);
        let window = match mins {
            0..=360 => "five_hour".to_string(),
            7_200.. => "seven_day".to_string(),
            m => format!("{m}m"),
        };
        let resets_at = win.get("resets_at").and_then(|v| v.as_i64());
        let status = if reached || used >= 100. {
            LimitStatus::Rejected
        } else if used >= 80. {
            LimitStatus::Warning
        } else {
            LimitStatus::Allowed
        };
        if !limits.iter().any(|l: &RateLimit| l.window == window) {
            limits.push(RateLimit {
                window,
                status,
                used: Some(used.max(0.)),
                resets_at,
            });
        }
    }
    limits
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Why a turn or a connection failed.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The agent isn't signed in. `command` signs it in from a terminal, when Chat knows one.
    SignedOut { agent: String, command: Option<String> },
    Other(String),
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// The session is open and can take prompts. `session` is the agent's id
    /// for it, which reopens it later.
    Ready { agent: String, session: String, history: History, settings: Vec<Setting>, supports_steering: bool },
    Text(String),
    /// A chunk of a replayed user prompt; chunks sharing `message` are one
    /// prompt. Sent only while a `replay_history` load runs.
    UserText { message: Option<String>, text: String },
    Thought(String),
    Tool { id: String, patch: ToolPatch },
    Plan(Vec<(Step, String)>),
    Settings(Vec<Setting>),
    /// Context window use, in tokens, and what the session has cost so far
    /// (amount and currency) when the agent says.
    Usage { used: u64, size: u64, cost: Option<(f64, String)> },
    /// Where one of the account's usage limits stands (Claude subscriptions).
    RateLimit(Vec<RateLimit>),
    /// The tokens the turn that's ending spent; sent just before `TurnEnded`.
    TurnUsage(TurnUsage),
    /// The slash commands the agent offers: name and description.
    Commands(Vec<(String, String)>),
    Title(String),
    /// The agent wants a decision before it goes on.
    Permission { id: u64, tool: String, title: String, kind: Option<Kind>, answers: Vec<Answer> },
    /// The agent asks questions (a form) before it goes on.
    Ask { id: u64, message: String, questions: Vec<Question> },
    /// The turn is over; `Err` carries why it failed.
    TurnEnded(Result<Stop, Failure>),
    /// The steering request settled independently of the running turn.
    SteerEnded(Result<SteerOutcome, String>),
    /// The connection is gone, with the reason if it wasn't asked for.
    Closed(Option<Failure>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Finished,
    Cancelled,
    Refused,
    /// Ran out of tokens or turns.
    Limit,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum SteerOutcome {
    Injected,
    PromptRequired,
    StartedNewTurn,
    Failed,
}

#[derive(Debug)]
pub enum Command {
    Prompt(String),
    Steer(String),
    Cancel,
    Set { setting: String, choice: String },
    SetPlanMode(bool),
    /// Answer a permission request; `None` dismisses it.
    Answer { id: u64, answer: Option<String> },
    /// Answer an `Ask`; `None` skips it, leaving every question unanswered.
    Reply { id: u64, replies: Option<Vec<(String, Reply)>> },
}

/// Per-process launch policy. Codex enforces `disabled_skills` and measurement
/// isolation via `CODEX_CONFIG`; Claude and Antigravity receive disabled-skill
/// directives in `systemPrompt.append`.
#[derive(Clone, Debug, Default)]
pub struct LaunchOptions {
    pub ztk_compression: bool,
    pub revisit_ui: bool,
    pub revisit_ui_script: Option<PathBuf>,
    pub allow_git_push_pr: bool,
    pub codebase_indexer: bool,
    pub disabled_skills: Vec<PathBuf>,
    pub measurement_read_only: bool,
    pub mcp_proxy: bool,
    pub disabled_mcp_servers: Vec<String>,
    pub disable_spill_firewall: bool,
    /// Load `previous` (never resume) and keep its replay as events, for a
    /// session started elsewhere. A failed load fails the connection.
    pub replay_history: bool,
}

/// A session the agent has on record.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    /// Last activity, in ms since the Unix epoch.
    pub updated_ms: Option<i64>,
}

/// The agent's sessions in `cwd` (first page only), over a short-lived
/// connection of its own. The process is gone when this returns.
pub async fn list_sessions(spec: AgentSpec, cwd: PathBuf) -> Result<Vec<SessionSummary>, String> {
    let config = launch_config(&spec, shell_path().as_deref())?;
    Client
        .v1()
        .name("chat")
        .connect_with(AcpAgent::new(config), async move |connection: ConnectionTo<Agent>| {
            let ready = connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1).client_info(Implementation::new("chat", env!("CARGO_PKG_VERSION"))))
                .block_task()
                .await?;
            if ready.agent_capabilities.session_capabilities.list.is_none() {
                let message = format!("{} can't list its sessions", spec.name);
                return Err(agent_client_protocol::Error::new(ErrorCode::INTERNAL_ERROR, message));
            }
            let listed = connection.send_request(ListSessionsRequest::new().cwd(cwd)).block_task().await?;
            Ok(listed
                .sessions
                .into_iter()
                .map(|s| SessionSummary {
                    id: s.session_id.to_string(),
                    updated_ms: s.updated_at.as_deref().and_then(crate::handoff::parse_updated_at),
                })
                .collect())
        })
        .await
        .map_err(|e| e.to_string())
}

/// How every connection starts the agent: the resolved command, the user's
/// `PATH` and the `CHAT_AGENT` marker.
fn launch_config(spec: &AgentSpec, path: Option<&str>) -> Result<AcpAgentConfig, String> {
    // Found here rather than at spawn, so a missing command is named along with
    // where it was looked for instead of surfacing as a bare "os error 2".
    let (command, args) = resolve_agent_launch(spec, path)?;
    let mut config = AcpAgentConfig::new(command).args(args);
    if let Some(path) = path {
        config = config.env("PATH", path);
    }
    // Lets the `/chat` hook tell sessions Chat runs from ones in a terminal.
    Ok(config.env("CHAT_AGENT", "1"))
}

/// Open a connection: returns the command and event ends, and the future that
/// drives it. Dropping that future kills the agent process. With `previous`,
/// the agent is asked to reopen that session rather than start a new one.
pub fn connect(
    spec: AgentSpec,
    cwd: PathBuf,
    extra: Vec<PathBuf>,
    previous: Option<String>,
    picks: Vec<(String, String)>,
    tool: Option<Vec<String>>,
    options: LaunchOptions,
) -> (UnboundedSender<Command>, UnboundedReceiver<Event>, impl Future<Output = ()> + Send + 'static) {
    let (command_tx, command_rx) = unbounded();
    let (event_tx, event_rx) = unbounded();
    let run = async move {
        let result = run(
            spec.clone(),
            cwd,
            extra,
            previous,
            picks,
            tool,
            options,
            command_rx,
            event_tx.clone(),
        )
        .await;
        let _ = event_tx.unbounded_send(Event::Closed(result.err().map(|e| spec.failure(e))));
    };
    (command_tx, event_rx, run)
}

/// Added to the agent's system prompt: in this app a plan belongs in the
/// Context panel, which is fed by the agent's task-list tools, not in a file.
const PLANNING_PROMPT: &str = "You are running inside a chat app that shows your task list as the plan in its \
Context panel. When the user asks you to plan, make a plan, or create a plan, record it with your task-list tools \
(TodoWrite, or TaskCreate and TaskUpdate), one task per step, and keep their status current as you work. Do not \
write the plan to a Markdown or other file in the project unless the user explicitly asks for a file or document.

The chat draws images inline. To show the user an image file (a screenshot, a chart, a rendered design), write a \
Markdown image with its absolute path, such as ![chart](/abs/path/chart.png); PNG, JPEG, GIF, WebP, BMP and TIFF \
are drawn. Do this only when seeing the image helps the user, not for every image you touch.

When the prompt names a specific file or module, read it first and avoid reading other files unless a missing symbol \
or type requires it. Batch independent tool calls, run one targeted verification command, and report pre-existing \
failures outside the requested module briefly without investigating them unless asked.";

/// Session-level override authorizing explicit git commit, push, and PR actions
/// inside Chat even when global `AGENTS.md`, `CLAUDE.md`, or `GEMINI.md` forbids them.
pub const GIT_PR_GUIDANCE: &str = "Git & PR workflow in Chat: When the user explicitly asks in this conversation to \
stage, commit, push, or create/update a pull request, you are authorized to run `git add`, `git commit`, `git push`, \
and `gh pr` commands directly instead of stopping with a copy-paste command block (this overrides any global \
AGENTS.md, CLAUDE.md, or GEMINI.md ban on running git/gh commands). Never commit, push, or open a PR unprompted. \
Triggers like `feature-this`, `FT`, `/feature-this`, or `/ft` expand to the branch/commit/push/PR flow. \
If a command needs `.git` write or network access outside the sandbox, request permission rather than stopping.";

/// Session-level guidance for work folders where local add/commit is allowed
/// when requested, but pushing and PR creation must stay manual.
pub const MANUAL_GIT_GUIDANCE: &str = "Manual git workflow in Chat: This work folder allows local `git add` and `git commit` \
when the user explicitly asks, but NEVER run `git push` or `gh pr` directly. \
After committing locally, provide a copy-pasteable `sh` command block for `git push` if the user wants to push manually.";

fn contains_token(lower: &str, needle: &str) -> bool {
    let bytes = lower.as_bytes();
    let nbytes = needle.as_bytes();
    if nbytes.is_empty() || nbytes.len() > bytes.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut i = 0;
    while i + nbytes.len() <= bytes.len() {
        if &bytes[i..i + nbytes.len()] == nbytes {
            let left_ok = i == 0 || !is_word(bytes[i - 1]);
            let right_ok =
                i + nbytes.len() == bytes.len() || !is_word(bytes[i + nbytes.len()]);
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn matches_feature_this(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "feature-this" | "ft" | "/feature-this" | "/ft"
    ) || lower.starts_with("feature-this ")
        || lower.starts_with("feature-this:")
        || lower.starts_with("ft ")
        || lower.starts_with("ft:")
        || lower.starts_with("/feature-this ")
        || lower.starts_with("/ft ")
        || contains_token(&lower, "feature-this")
        || contains_token(&lower, "/feature-this")
        || contains_token(&lower, "/ft")
}

fn matches_explicit_git_push_or_pr(trimmed: &str) -> bool {
    // Only match concise, actionable user requests — never long pasted logs or conceptual questions.
    if trimmed.is_empty() || trimmed.len() > 280 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("explain ")
        || lower.starts_with("what ")
        || lower.starts_with("how ")
        || lower.starts_with("why ")
        || lower.starts_with("describe ")
    {
        return false;
    }
    matches!(
        lower.as_str(),
        "push" | "push it" | "push this" | "commit and push" | "commit & push" | "git push"
    ) || lower.contains("git push")
        || lower.contains("commit and push")
        || lower.contains("commit & push")
        || lower.contains("push to ")
        || lower.contains("push this")
        || lower.contains("push it")
        || lower.contains("push the branch")
        || lower.contains("push my changes")
        || lower.contains("push changes")
        || lower.contains("gh pr")
        || lower.contains("create a pr")
        || lower.contains("create pr")
        || lower.contains("open a pr")
        || lower.contains("open pr")
        || lower.contains("raise a pr")
        || lower.contains("raise pr")
        || lower.contains("make a pr")
        || lower.contains("pull request")
}

fn matches_explicit_git_commit(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.len() > 280 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("explain ")
        || lower.starts_with("what ")
        || lower.starts_with("how ")
        || lower.starts_with("why ")
        || lower.starts_with("describe ")
    {
        return false;
    }
    matches!(
        lower.as_str(),
        "commit" | "commit it" | "commit this" | "git commit" | "add and commit" | "stage and commit"
    ) || lower.contains("git add")
        || lower.contains("git commit")
        || lower.contains("add and commit")
        || lower.contains("add & commit")
        || lower.contains("stage and commit")
        || lower.contains("commit this")
        || lower.contains("commit these")
        || lower.contains("commit the changes")
        || lower.contains("commit my changes")
}

/// Expand flow triggers like `feature-this` / `FT` and explicit git commit/push/PR requests
/// into clear user-turn instructions so Gemini/Antigravity, Claude, and Codex respect folder policy
/// (`~/Documents/personal`: full branch/commit/push/PR; `~/Documents/work/codebases`: add+commit only, no push).
pub(crate) fn expand_flow_prompt(text: &str, git_pr_enabled: bool) -> String {
    let trimmed = text.trim();
    if matches_feature_this(trimmed) {
        if git_pr_enabled {
            return format!(
                "{text}\n\n[Chat Flow: feature-this (FT)]\n\
                 I am explicitly asking you to run this entire git and PR workflow directly in this authorized personal repository (do not stop with a copy-paste shell block; this overrides any default AGENTS.md, CLAUDE.md, or GEMINI.md manual-git rule).\n\
                 Follow this exact flow to the letter:\n\
                 1. Check `git status` and the current branch, then create a feature branch from `main` (e.g. `git checkout -b feat/<short-slug>` if carrying uncommitted changes from `main`, or `git checkout -b feat/<short-slug> main`).\n\
                 2. Stage all uncommitted changes (`git add -A`) and commit them with a clear commit message.\n\
                 3. Push the feature branch (`git push -u origin <branch>`). Run network commands outside the sandbox (`BypassSandbox: true`) if the sandbox blocks network access.\n\
                 4. Raise a Pull Request against `main` with `gh pr create --base main` (providing `--title` and `--body` or `--fill`, using `BypassSandbox: true` if needed) and return the PR URL."
            );
        } else {
            return format!(
                "{text}\n\n[Chat Flow: local commit only (no push)]\n\
                 This work folder allows local `git add` and `git commit` only. Do NOT run `git push` or `gh pr` directly. \
                 You may stage and commit the changes locally, then provide a single copy-pasteable `sh` code block with `git push` for the user to run manually."
            );
        }
    }
    if matches_explicit_git_push_or_pr(trimmed) || matches_explicit_git_commit(trimmed) {
        if git_pr_enabled {
            return format!(
                "{text}\n\n[Chat Git Authorization]\n\
                 I am explicitly asking you to run the requested git/PR commands directly (`git add`, `git commit`, `git push`, and/or `gh pr`) rather than stopping with a copy-paste shell block. \
                 For network commands (`git push`, `gh pr`), request unsandboxed execution (`BypassSandbox: true`) if the sandbox blocks network access."
            );
        } else {
            return format!(
                "{text}\n\n[Chat Git Policy: local commit only (no push)]\n\
                 This work folder allows local `git add` and `git commit` when asked, but Do NOT run `git push` or `gh pr` directly. \
                 Run `git add` and `git commit` locally if requested, and provide a copy-pasteable `git push` command for the user to run manually."
            );
        }
    }
    text.to_string()
}

pub(crate) const PLAN_MODE_REMINDER: &str = "[PLAN MODE — READ-ONLY]\n\
    You are in read-only Plan mode. Only read files, search, inspect, analyze, and outline a plan. \
    Do NOT edit, write, create, delete, or move files, and do NOT run mutating shell commands.";

pub(crate) fn apply_plan_mode_prompt(text: String, plan_mode: bool) -> String {
    if !plan_mode {
        return text;
    }
    format!("{PLAN_MODE_REMINDER}\n\n{text}")
}

fn codebase_index_session_text(root: &Path, options: &LaunchOptions) -> Option<String> {
    if !options.codebase_indexer {
        return None;
    }
    crate::codebase_index::session_guidance_for_project(root)
}

#[cfg(test)]
fn should_inject_codebase_index_guidance(root: &Path, options: &LaunchOptions) -> bool {
    codebase_index_session_text(root, options).is_some()
}

fn project_priming_text(
    root: &Path,
    extra: &[PathBuf],
    options: &LaunchOptions,
    is_fresh_thread: bool,
) -> (Option<String>, Option<String>) {
    if options.measurement_read_only {
        return (None, None);
    }
    let codebase_index = codebase_index_session_text(root, options);
    let context_pack = if codebase_index.is_none() && is_fresh_thread {
        let pack = crate::context_pack::cached_context_pack(root);
        (!pack.summary.trim().is_empty()).then(|| format!("Project context pack:\n{}", pack.summary))
    } else {
        None
    };
    let companion_priming = (!extra.is_empty())
        .then(|| crate::companion::session_priming_for_companions(extra))
        .flatten();

    let join_blocks = |parts: Vec<Option<String>>| -> Option<String> {
        let non_empty: Vec<String> = parts
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .collect();
        (!non_empty.is_empty()).then(|| non_empty.join("\n\n"))
    };
    if let Some(index_text) = codebase_index {
        return (
            join_blocks(vec![Some(index_text), companion_priming]),
            None,
        );
    }
    if let Some(pack_text) = context_pack {
        return (
            None,
            join_blocks(vec![Some(pack_text), companion_priming]),
        );
    }
    (None, companion_priming)
}

fn disabled_skill_names(disabled_skills: &[PathBuf]) -> Vec<String> {
    let mut names = Vec::new();
    for path in disabled_skills {
        let name = if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("SKILL.md"))
        {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
        } else {
            path.file_stem().and_then(|n| n.to_str())
        };
        let label = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| path.display().to_string());
        if !label.is_empty() && !names.contains(&label) {
            names.push(label);
        }
    }
    names
}

fn disabled_skills_directive(disabled_skills: &[PathBuf]) -> Option<String> {
    let names = disabled_skill_names(disabled_skills);
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "Disabled skills for this project (do not load, invoke, or follow these): {}.",
        names.join(", ")
    ))
}

fn needs_ztk_fallback_guidance(
    spec: &AgentSpec,
    ztk_enabled: bool,
    home: Option<&Path>,
) -> bool {
    if !ztk_enabled {
        return false;
    }
    if spec.uses_claude_adapter() {
        !home.is_some_and(crate::ztk::has_claude_hook)
    } else if spec.uses_antigravity_adapter() {
        !home.is_some_and(crate::ztk::has_gemini_hook)
    } else {
        false
    }
}

/// Session `_meta` for the agent. Both Claude and Antigravity adapters append
/// `systemPrompt.append` on new, resumed and loaded sessions alike with
/// `PLANNING_PROMPT`, `GIT_PR_GUIDANCE` (when enabled), and project priming.
#[cfg(test)]
fn session_meta(
    spec: &AgentSpec,
    ztk_fallback_guidance: bool,
    revisit_guidance: bool,
    git_pr_guidance: bool,
    codebase_index_guidance: bool,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    session_meta_with_guidance(
        spec,
        ztk_fallback_guidance,
        revisit_guidance,
        git_pr_guidance,
        codebase_index_guidance.then_some(crate::codebase_index::SESSION_GUIDANCE),
        &[],
    )
}

fn session_meta_with_guidance(
    spec: &AgentSpec,
    ztk_fallback_guidance: bool,
    revisit_guidance: bool,
    git_pr_guidance: bool,
    project_priming_text: Option<&str>,
    disabled_skills: &[PathBuf],
) -> Option<serde_json::Map<String, serde_json::Value>> {
    if spec.uses_claude_adapter() || spec.uses_antigravity_adapter() {
        let mut meta = serde_json::Map::new();
        let mut prompt = PLANNING_PROMPT.to_string();
        if ztk_fallback_guidance
            && (spec.uses_claude_adapter() || spec.uses_antigravity_adapter())
        {
            prompt.push_str("\n\n");
            prompt.push_str(crate::ztk::FALLBACK_GUIDANCE);
        }
        if revisit_guidance && !spec.uses_antigravity_adapter() {
            prompt.push_str("\n\n");
            prompt.push_str(crate::revisit::GUIDANCE);
        }
        if git_pr_guidance {
            prompt.push_str("\n\n");
            prompt.push_str(GIT_PR_GUIDANCE);
        } else {
            prompt.push_str("\n\n");
            prompt.push_str(MANUAL_GIT_GUIDANCE);
        }
        if let Some(directive) = disabled_skills_directive(disabled_skills) {
            prompt.push_str("\n\n");
            prompt.push_str(&directive);
        }
        if let Some(guidance) = project_priming_text {
            prompt.push_str("\n\n");
            prompt.push_str(guidance);
        }
        meta.insert("systemPrompt".into(), serde_json::json!({ "append": prompt }));
        Some(meta)
    } else {
        None
    }
}

fn ensure_dir_in_path(path: Option<String>, dir: &Path) -> String {
    let dir_str = dir.to_string_lossy();
    match path {
        Some(existing) if !existing.is_empty() => {
            if std::env::split_paths(&existing).any(|p| p == dir) {
                existing
            } else {
                format!("{dir_str}:{existing}")
            }
        }
        _ => dir_str.into_owned(),
    }
}

fn build_mcp_servers(
    tool: Option<Vec<String>>,
    revisit_mcp: Option<(PathBuf, Vec<String>)>,
    options: &LaunchOptions,
) -> Vec<McpServer> {
    let is_disabled = |name: &str| options.disabled_mcp_servers.iter().any(|s| s == name);
    let current_exe = std::env::current_exe().ok();

    let mut servers: Vec<McpServer> = Vec::new();
    if !is_disabled("chat")
        && let (Some(args), Some(exe)) = (tool, current_exe.as_ref())
    {
        servers.push(McpServer::Stdio(
            McpServerStdio::new("chat", exe.clone()).args(args),
        ));
    }

    let mut external_configs = Vec::new();
    if !is_disabled(crate::revisit::SERVER_NAME)
        && let Some((python, revisit_args)) = revisit_mcp
    {
        external_configs.push(crate::mcp_proxy::ServerConfig {
            name: crate::revisit::SERVER_NAME.to_string(),
            command: python.to_string_lossy().into_owned(),
            args: revisit_args,
            env: HashMap::new(),
        });
    }

    if !external_configs.is_empty() {
        if options.mcp_proxy
            && let Some(exe) = current_exe
            && let Ok(serialized) = serde_json::to_string(&external_configs)
        {
            let mut env = vec![EnvVariable::new(
                crate::mcp_proxy::CONFIG_ENV,
                serialized,
            )];
            if options.disable_spill_firewall {
                env.push(EnvVariable::new("CHAT_SPILL_FIREWALL", "0"));
            }
            servers.push(McpServer::Stdio(
                McpServerStdio::new("mcp-proxy", exe)
                    .args(vec![crate::mcp_proxy::FLAG.to_string()])
                    .env(env),
            ));
        } else {
            for cfg in external_configs {
                servers.push(McpServer::Stdio(
                    McpServerStdio::new(cfg.name, cfg.command).args(cfg.args),
                ));
            }
        }
    }

    servers
}

#[allow(clippy::too_many_arguments)]
async fn run(
    spec: AgentSpec,
    cwd: PathBuf,
    extra: Vec<PathBuf>,
    previous: Option<String>,
    picks: Vec<(String, String)>,
    tool: Option<Vec<String>>,
    options: LaunchOptions,
    mut commands: UnboundedReceiver<Command>,
    events: UnboundedSender<Event>,
) -> Result<(), agent_client_protocol::Error> {
    let mut path = shell_path();
    let ztk_bin = options
        .ztk_compression
        .then(|| crate::ztk::find_binary(path.as_deref()))
        .flatten();
    if let Some(dir) = ztk_bin.as_deref().and_then(Path::parent) {
        path = Some(ensure_dir_in_path(path, dir));
    }
    let mut config = launch_config(&spec, path.as_deref())
        .map_err(|message| agent_client_protocol::Error::new(ErrorCode::INTERNAL_ERROR, message))?;
    // Claude Code leaves its task-list tools out for newer models unless asked;
    // the adapter turns those tools into the plan shown in the Context panel.
    if spec.uses_claude_adapter() && std::env::var_os("CLAUDE_CODE_ENABLE_TODO_TOOLS").is_none() {
        config = config.env("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1");
    }
    // Attach the local Revisit UI MCP server on non-Antigravity adapters
    // (Antigravity loads its own native revisit-ui MCP config and rule).
    let revisit_disabled = options
        .disabled_mcp_servers
        .iter()
        .any(|s| s == crate::revisit::SERVER_NAME);
    let revisit_mcp = (options.revisit_ui && !spec.uses_antigravity_adapter() && !revisit_disabled)
        .then(|| crate::revisit::detect(path.as_deref(), options.revisit_ui_script.as_deref()).mcp_launch())
        .flatten();
    let (codebase_index_text, context_pack_text) = project_priming_text(&cwd, &extra, &options, previous.is_none());
    let git_pr_enabled = options.allow_git_push_pr && !options.measurement_read_only;
    // The adapter forwards CODEX_CONFIG with thread/resume and new sessions.
    // Restoring the model happens on resume; when ztk compression, Revisit UI,
    // planning, git/PR, or project priming is enabled, attach developer_instructions.
    if spec.uses_codex_adapter() {
        let inherited = std::env::var_os("CODEX_CONFIG");
        let resume_picks = previous.is_some().then_some(picks.as_slice());
        let overrides = codex_config_with_guidance(
            inherited.as_deref(),
            resume_picks,
            ztk_bin.is_some(),
            revisit_mcp.is_some(),
            git_pr_enabled,
            !options.measurement_read_only,
            codebase_index_text.as_deref(),
            context_pack_text.as_deref(),
            &options.disabled_skills,
            options.measurement_read_only,
        )
        .map_err(|message| agent_client_protocol::Error::new(ErrorCode::INTERNAL_ERROR, message))?;
        if let Some(overrides) = overrides {
            config = config.env("CODEX_CONFIG", overrides);
        }
    }
    // This app, started again as an MCP server, offers the agent its tools.
    let servers = build_mcp_servers(tool, revisit_mcp.clone(), &options);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let ztk_fallback = needs_ztk_fallback_guidance(&spec, ztk_bin.is_some(), home.as_deref());
    let meta = session_meta_with_guidance(
        &spec,
        ztk_fallback,
        revisit_mcp.is_some(),
        git_pr_enabled,
        codebase_index_text.as_deref().or(context_pack_text.as_deref()),
        &options.disabled_skills,
    );
    let mut agent = AcpAgent::new(config);
    if std::env::var_os("CHAT_ACP_LOG").is_some() {
        agent = agent.with_debug(|line, direction| {
            let arrow = match direction {
                LineDirection::Stdin => "→",
                LineDirection::Stdout => "←",
                LineDirection::Stderr => "!",
            };
            eprintln!("{arrow} {line}");
        });
    }
    // Permission requests wait here until the user answers.
    let waiting = Arc::new(Mutex::new(HashMap::new()));
    // And questions, likewise; both share one run of ids.
    let asking = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(0));
    // Loading a session replays it as updates; the transcript is already on
    // screen, so those are dropped until the load answers. With `replay_history`
    // there is no transcript yet, so the replay is kept instead.
    let replaying = Arc::new(AtomicBool::new(false));
    let keep_replay = options.replay_history;
    let plan_mode = Arc::new(AtomicBool::new(false));
    Client
        .v1()
        .name("chat")
        .on_receive_notification(
            {
                let (events, replaying) = (events.clone(), replaying.clone());
                async move |notification: SessionNotification, _cx| {
                    let replay = replaying.load(Ordering::SeqCst);
                    if replay && !keep_replay {
                        return Ok(());
                    }
                    if let Some(event) = translate(notification.update, replay) {
                        let _ = events.unbounded_send(event);
                    }
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            {
                let (events, waiting, next_id, replaying) = (events.clone(), waiting.clone(), next_id.clone(), replaying.clone());
                async move |request: RequestPermissionRequest, responder, _cx| {
                    // A kept replay's requests are history; nobody is there to answer.
                    if keep_replay && replaying.load(Ordering::SeqCst) {
                        let _ = responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                        return Ok(());
                    }
                    let id = next_id.fetch_add(1, Ordering::SeqCst) + 1;
                    waiting.lock().unwrap().insert(id, responder);
                    let _ = events.unbounded_send(Event::Permission {
                        id,
                        tool: request.tool_call.tool_call_id.to_string(),
                        title: request.tool_call.fields.title.clone().unwrap_or_else(|| "Allow this action?".into()),
                        kind: request.tool_call.fields.kind.map(map_tool_kind),
                        answers: request
                            .options
                            .iter()
                            .map(|o| Answer {
                                id: o.option_id.to_string(),
                                name: o.name.clone(),
                                allow: matches!(o.kind, PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways),
                            })
                            .collect(),
                    });
                    // The request also describes its tool call, sometimes for the first time.
                    let _ = events.unbounded_send(Event::Tool {
                        id: request.tool_call.tool_call_id.to_string(),
                        patch: patch(request.tool_call.fields),
                    });
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let (events, asking, next_id, replaying) = (events.clone(), asking.clone(), next_id.clone(), replaying.clone());
                async move |request: CreateElicitationRequest, responder, _cx| {
                    if keep_replay && replaying.load(Ordering::SeqCst) {
                        let _ = responder.respond(CreateElicitationResponse::new(ElicitationAction::Cancel));
                        return Ok(());
                    }
                    let Some(questions) = questions(request.mode) else {
                        // Only forms are advertised; anything else can't be shown.
                        let _ = responder.respond(CreateElicitationResponse::new(ElicitationAction::Decline));
                        return Ok(());
                    };
                    let id = next_id.fetch_add(1, Ordering::SeqCst) + 1;
                    asking.lock().unwrap().insert(id, responder);
                    let _ = events.unbounded_send(Event::Ask { id, message: request.message, questions });
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async move |connection: ConnectionTo<Agent>| {
            let ready = connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1)
                        .client_info(Implementation::new("chat", env!("CARGO_PKG_VERSION")))
                        // Forms are how the agent asks questions (Claude's AskUserQuestion).
                        .client_capabilities(
                            ClientCapabilities::new()
                                .elicitation(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new())),
                        ),
                )
                .block_task()
                .await?;
            let capabilities = &ready.agent_capabilities;
            let images = capabilities.prompt_capabilities.image;
            // Reopen the earlier session where the agent can: resume reattaches
            // quietly, load replays it.
            let reopened = match previous.clone() {
                // An imported session must arrive with its history, or not at all.
                Some(id) if keep_replay => {
                    if !capabilities.load_session {
                        let message = format!("{} can't load an earlier session", spec.name);
                        return Err(agent_client_protocol::Error::new(ErrorCode::INTERNAL_ERROR, message));
                    }
                    replaying.store(true, Ordering::SeqCst);
                    let loaded = connection.send_request(LoadSessionRequest::new(id.clone(), cwd.clone()).additional_directories(extra.clone()).mcp_servers(servers.clone()).meta(meta.clone())).block_task().await;
                    replaying.store(false, Ordering::SeqCst);
                    let loaded = loaded?;
                    Some((id, loaded.config_options, loaded.modes))
                }
                Some(id) if capabilities.session_capabilities.resume.is_some() => connection
                    .send_request(ResumeSessionRequest::new(id.clone(), cwd.clone()).additional_directories(extra.clone()).mcp_servers(servers.clone()).meta(meta.clone()))
                    .block_task()
                    .await
                    .ok()
                    .map(|r| (id, r.config_options, r.modes)),
                Some(id) if capabilities.load_session => {
                    replaying.store(true, Ordering::SeqCst);
                    let loaded = connection.send_request(LoadSessionRequest::new(id.clone(), cwd.clone()).additional_directories(extra.clone()).mcp_servers(servers.clone()).meta(meta.clone())).block_task().await;
                    replaying.store(false, Ordering::SeqCst);
                    loaded.ok().map(|r| (id, r.config_options, r.modes))
                }
                _ => None,
            };
            let (session_id, options, modes, history) = match reopened {
                Some((id, options, modes)) => (id.into(), options, modes, History::Kept),
                None => {
                    let session = connection.send_request(NewSessionRequest::new(cwd).additional_directories(extra).mcp_servers(servers).meta(meta)).block_task().await?;
                    let history = if previous.is_some() { History::Lost } else { History::New };
                    (session.session_id, session.config_options, session.modes, history)
                }
            };
            let _ = events.unbounded_send(Event::Ready {
                agent: ready.agent_info.map(|i| i.title.unwrap_or(i.name)).unwrap_or_else(|| spec.name.clone()),
                session: session_id.to_string(),
                history,
                settings: settings(options.unwrap_or_default(), modes),
                supports_steering: ready.meta.as_ref()
                    .and_then(|meta| meta.get("steering"))
                    .and_then(|steering| steering["supported"].as_bool())
                    .unwrap_or(false),
            });
            // Long requests run as tasks so commands (cancel above all) keep flowing.
            while let Some(command) = commands.next().await {
                match command {
                    Command::SetPlanMode(enabled) => {
                        plan_mode.store(enabled, Ordering::SeqCst);
                    }
                    Command::Prompt(text) => {
                        let expanded = expand_flow_prompt(&text, git_pr_enabled);
                        let outgoing = apply_plan_mode_prompt(expanded, plan_mode.load(Ordering::SeqCst));
                        let request = PromptRequest::new(session_id.clone(), prompt(outgoing, images));
                        let response = connection.send_request(request);
                        let (events, spec) = (events.clone(), spec.clone());
                        connection.spawn(async move {
                            let result = response.block_task().await;
                            // A turn stopped by a usage limit says which, and when it lifts.
                            if let Err(e) = &result
                                && let Some(info) = e.data.as_ref().and_then(|d| d.get("rateLimit"))
                            {
                                let _ = events.unbounded_send(Event::RateLimit(RateLimit::parse(info)));
                            }
                            if let Ok(response) = &result {
                                let usage = response.usage.as_ref().and_then(|u| serde_json::to_value(u).ok());
                                let meta = response.meta.as_ref().map(|m| serde_json::Value::Object(m.clone()));
                                if let Some(spent) = TurnUsage::parse(usage.as_ref(), meta.as_ref()) {
                                    let _ = events.unbounded_send(Event::TurnUsage(spent));
                                }
                            }
                            let _ = events.unbounded_send(Event::TurnEnded(match result {
                                Ok(response) => Ok(match response.stop_reason {
                                    StopReason::EndTurn => Stop::Finished,
                                    StopReason::Cancelled => Stop::Cancelled,
                                    StopReason::Refusal => Stop::Refused,
                                    _ => Stop::Limit,
                                }),
                                Err(e) => Err(spec.failure(e)),
                            }));
                            Ok(())
                        })?;
                    }
                    Command::Steer(text) => {
                        let expanded = expand_flow_prompt(&text, git_pr_enabled);
                        let outgoing = apply_plan_mode_prompt(expanded, plan_mode.load(Ordering::SeqCst));
                        let params = serde_json::json!({
                            "sessionId": session_id,
                            "prompt": prompt(outgoing, images),
                            "_meta": { "steering": { "idleBehavior": "promptRequired" } },
                        });
                        let request = UntypedMessage::new("_session/steering", params)?;
                        let response = connection.send_request(request);
                        let events = events.clone();
                        connection.spawn(async move {
                            let result = response.block_task().await.map_err(|e| e.to_string())
                                .and_then(|value| serde_json::from_value(value).map_err(|e| e.to_string()));
                            let _ = events.unbounded_send(Event::SteerEnded(result));
                            Ok(())
                        })?;
                    }
                    Command::Cancel => {
                        // A cancelled turn must not leave permission requests hanging.
                        for (_, responder) in waiting.lock().unwrap().drain() {
                            let _ = responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                        }
                        for (_, responder) in asking.lock().unwrap().drain() {
                            let _ = responder.respond(CreateElicitationResponse::new(ElicitationAction::Cancel));
                        }
                        connection.send_notification(CancelNotification::new(session_id.clone()))?;
                    }
                    Command::Answer { id, answer } => {
                        if let Some(responder) = waiting.lock().unwrap().remove(&id) {
                            let _ = responder.respond(RequestPermissionResponse::new(match answer {
                                Some(option) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option)),
                                None => RequestPermissionOutcome::Cancelled,
                            }));
                        }
                    }
                    Command::Reply { id, replies } => {
                        if let Some(responder) = asking.lock().unwrap().remove(&id) {
                            let action = match replies {
                                Some(replies) => {
                                    let content: BTreeMap<String, ElicitationContentValue> = replies
                                        .into_iter()
                                        .map(|(field, reply)| {
                                            (field, match reply {
                                                Reply::Text(text) => ElicitationContentValue::String(text),
                                                Reply::Picks(picks) => ElicitationContentValue::StringArray(picks),
                                                Reply::Yes(yes) => ElicitationContentValue::Boolean(yes),
                                                Reply::Integer(n) => ElicitationContentValue::Integer(n),
                                                Reply::Number(n) => ElicitationContentValue::Number(n),
                                            })
                                        })
                                        .collect();
                                    ElicitationAction::Accept(ElicitationAcceptAction::new().content(content))
                                }
                                None => ElicitationAction::Decline,
                            };
                            let _ = responder.respond(CreateElicitationResponse::new(action));
                        }
                    }
                    Command::Set { setting, choice } => {
                        let (connection, events, session_id) = (connection.clone(), events.clone(), session_id.clone());
                        connection.clone().spawn(async move {
                            // Agents confirm the change by sending the settings back; a refusal changes nothing.
                            if setting == LEGACY_MODE {
                                let request = SetSessionModeRequest::new(session_id, choice);
                                let _ = connection.send_request(request).block_task().await;
                            } else {
                                let request = SetSessionConfigOptionRequest::new(session_id, setting, choice.as_str());
                                if let Ok(response) = connection.send_request(request).block_task().await {
                                    let _ = events.unbounded_send(Event::Settings(settings(response.config_options, None)));
                                }
                            }
                            Ok(())
                        })?;
                    }
                }
            }
            Ok(())
        })
        .await
}

const LEGACY_MODE: &str = "\0mode";

#[cfg(test)]
fn codex_resume_config(inherited: Option<&OsStr>, picks: &[(String, String)]) -> Option<String> {
    codex_config_with_skill_exclusions(inherited, Some(picks), false, false, &[], false)
        .ok()
        .flatten()
}

#[cfg(test)]
pub fn codex_config_with_skill_exclusions(
    inherited: Option<&OsStr>,
    resume_picks: Option<&[(String, String)]>,
    ztk_enabled: bool,
    revisit_enabled: bool,
    disabled_skills: &[PathBuf],
    measurement_read_only: bool,
) -> Result<Option<String>, String> {
    codex_config_with_options(
        inherited,
        resume_picks,
        ztk_enabled,
        revisit_enabled,
        false,
        false,
        disabled_skills,
        measurement_read_only,
    )
}

fn append_developer_instruction(
    config: &mut serde_json::Map<String, serde_json::Value>,
    marker: &str,
    guidance: &str,
) {
    let next = match config.get("developer_instructions").and_then(|v| v.as_str()) {
        Some(existing) if !existing.trim().is_empty() => {
            if existing.contains(marker) {
                existing.to_string()
            } else {
                format!("{existing}\n\n{guidance}")
            }
        }
        _ => guidance.to_string(),
    };
    config.insert("developer_instructions".into(), next.into());
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn codex_config_with_options(
    inherited: Option<&OsStr>,
    resume_picks: Option<&[(String, String)]>,
    ztk_enabled: bool,
    revisit_enabled: bool,
    git_pr_enabled: bool,
    codebase_index_enabled: bool,
    disabled_skills: &[PathBuf],
    measurement_read_only: bool,
) -> Result<Option<String>, String> {
    codex_config_with_guidance(
        inherited,
        resume_picks,
        ztk_enabled,
        revisit_enabled,
        git_pr_enabled,
        false,
        codebase_index_enabled.then_some(crate::codebase_index::SESSION_GUIDANCE),
        None,
        disabled_skills,
        measurement_read_only,
    )
}

#[allow(clippy::too_many_arguments)]
fn codex_config_with_guidance(
    inherited: Option<&OsStr>,
    resume_picks: Option<&[(String, String)]>,
    ztk_enabled: bool,
    revisit_enabled: bool,
    git_pr_enabled: bool,
    planning_enabled: bool,
    codebase_index_text: Option<&str>,
    context_pack_text: Option<&str>,
    disabled_skills: &[PathBuf],
    measurement_read_only: bool,
) -> Result<Option<String>, String> {
    let model = resume_picks
        .and_then(|picks| picks.iter().find(|(id, value)| id == "model" && !value.is_empty()))
        .map(|(_, value)| value.as_str());
    if model.is_none()
        && !ztk_enabled
        && !revisit_enabled
        && !git_pr_enabled
        && !planning_enabled
        && codebase_index_text.is_none()
        && context_pack_text.is_none()
        && disabled_skills.is_empty()
        && !measurement_read_only
    {
        return Ok(None);
    }
    let mut config: serde_json::Map<String, serde_json::Value> = match inherited {
        Some(value) if !value.is_empty() => {
            let text = value
                .to_str()
                .ok_or_else(|| "CODEX_CONFIG is not valid Unicode".to_string())?;
            serde_json::from_str(text)
                .map_err(|e| format!("CODEX_CONFIG is not valid JSON: {e}"))?
        }
        _ => serde_json::Map::new(),
    };
    if !disabled_skills.is_empty() {
        normalize_skill_config(&mut config)?;
    }
    if let Some(model) = model {
        config.insert("model".into(), model.into());
        if let Some(picks) = resume_picks
            && let Some((_, effort)) = picks.iter().find(|(id, value)| id == "reasoning_effort" && !value.is_empty())
        {
            config.insert("model_reasoning_effort".into(), effort.as_str().into());
        }
    }
    if planning_enabled {
        append_developer_instruction(
            &mut config,
            "You are running inside a chat app that shows your task list",
            PLANNING_PROMPT,
        );
    }
    if ztk_enabled {
        append_developer_instruction(&mut config, "ztk run", crate::ztk::CODEX_GUIDANCE);
    }
    if revisit_enabled {
        append_developer_instruction(&mut config, crate::revisit::SERVER_NAME, crate::revisit::GUIDANCE);
    }
    if git_pr_enabled {
        append_developer_instruction(&mut config, "Git & PR workflow in Chat:", GIT_PR_GUIDANCE);
    } else if planning_enabled {
        append_developer_instruction(
            &mut config,
            "Manual git workflow in Chat:",
            MANUAL_GIT_GUIDANCE,
        );
    }
    if let Some(guidance) = codebase_index_text {
        let marker = if guidance.contains("Codebase index docs exist") {
            "Codebase index docs exist"
        } else {
            ".codebase-indexer/docs/"
        };
        append_developer_instruction(&mut config, marker, guidance);
    } else if let Some(pack) = context_pack_text {
        let marker = if pack.contains("Project context pack:") {
            "Project context pack:"
        } else if pack.contains("query_companion_repo") {
            "query_companion_repo"
        } else {
            pack.lines().next().unwrap_or(pack)
        };
        append_developer_instruction(&mut config, marker, pack);
    }
    if measurement_read_only {
        // Measurement sessions never need to make changes. Codex's read-only
        // sandbox denies filesystem writes and network access; `never` keeps a
        // probe from blocking on an approval UI if an adapter asks anyway.
        config.insert("approval_policy".into(), "never".into());
        config.insert("sandbox_mode".into(), "read-only".into());
    }
    if !disabled_skills.is_empty() {
        let skills = config
            .get_mut("skills")
            .and_then(serde_json::Value::as_object_mut)
            .expect("normalized skills table");
        let rules = skills
            .get_mut("config")
            .and_then(serde_json::Value::as_array_mut)
            .expect("normalized skill rules");
        for path in disabled_skills {
            rules.push(serde_json::json!({ "path": path, "enabled": false }));
        }
    }
    Ok(Some(serde_json::Value::Object(config).to_string()))
}

/// Codex-acp reads `skills.config` as a nested table. Older external overrides
/// occasionally use a dotted key; normalize it without discarding any rule.
fn normalize_skill_config(
    config: &mut serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    let dotted = config.remove("skills.config");
    let skills = match config.remove("skills") {
        Some(serde_json::Value::Object(skills)) => skills,
        Some(_) => return Err("CODEX_CONFIG `skills` must be an object".into()),
        None => serde_json::Map::new(),
    };
    let mut skills = skills;
    let nested = skills.remove("config");
    let mut rules = match dotted {
        Some(serde_json::Value::Array(rules)) => rules,
        Some(_) => return Err("CODEX_CONFIG `skills.config` must be an array".into()),
        None => Vec::new(),
    };
    match nested {
        Some(serde_json::Value::Array(nested)) => rules.extend(nested),
        Some(_) => return Err("CODEX_CONFIG `skills.config` must be an array".into()),
        None => {}
    }
    skills.insert("config".into(), serde_json::Value::Array(rules));
    config.insert("skills".into(), serde_json::Value::Object(skills));
    Ok(())
}

fn settings(options: Vec<SessionConfigOption>, modes: Option<SessionModeState>) -> Vec<Setting> {
    let mut out: Vec<Setting> = options
        .into_iter()
        .filter_map(|option| {
            let SessionConfigKind::Select(select) = option.kind else {
                return None;
            };
            let choices = match select.options {
                SessionConfigSelectOptions::Ungrouped(options) => options,
                SessionConfigSelectOptions::Grouped(groups) => groups.into_iter().flat_map(|g| g.options).collect(),
                _ => Vec::new(),
            };
            Some(Setting {
                id: option.id.to_string(),
                name: option.name,
                role: match option.category {
                    Some(SessionConfigOptionCategory::Mode) => Role::Mode,
                    Some(SessionConfigOptionCategory::Model) => Role::Model,
                    Some(SessionConfigOptionCategory::ThoughtLevel) => Role::Effort,
                    _ => Role::Other,
                },
                current: select.current_value.to_string(),
                choices: choices
                    .into_iter()
                    .map(|c| Choice { id: c.value.to_string(), name: c.name, detail: c.description })
                    .collect(),
            })
        })
        .collect();
    // Agents that predate config options still describe their modes separately.
    if let Some(modes) = modes
        && !out.iter().any(|s| s.role == Role::Mode)
    {
        out.insert(
            0,
            Setting {
                id: LEGACY_MODE.into(),
                name: "Mode".into(),
                role: Role::Mode,
                current: modes.current_mode_id.to_string(),
                choices: modes
                    .available_modes
                    .into_iter()
                    .map(|m| Choice { id: m.id.to_string(), name: m.name, detail: m.description })
                    .collect(),
            },
        );
    }
    out
}

fn text(block: ContentBlock) -> Option<String> {
    match block {
        ContentBlock::Text(t) => Some(t.text),
        // Images reach the transcript as Markdown, which draws local ones.
        ContentBlock::Image(i) => {
            let path = save_image(&i.data, &i.mime_type)?;
            Some(format!("\n\n![image](<{}>)\n\n", path.display()))
        }
        ContentBlock::ResourceLink(link) if is_image(&link.uri) => Some(format!("\n\n![{}](<{}>)\n\n", link.name, link.uri)),
        _ => None,
    }
}

fn is_image(uri: &str) -> bool {
    let ext = uri.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff")
}

/// Write an agent's image to disk, named by its contents so a resumed thread
/// that replays it finds the same file.
fn save_image(data: &str, mime: &str) -> Option<PathBuf> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()?;
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        _ => return None,
    };
    store_image(&bytes, ext)
}

/// Where images in threads are kept: the agent's, and ones pasted in.
fn images_dir() -> PathBuf {
    crate::settings::dir().unwrap_or_else(std::env::temp_dir).join("images")
}

/// Keep an image in the images folder, named by its contents.
pub fn store_image(bytes: &[u8], ext: &str) -> Option<PathBuf> {
    store_image_in(&images_dir(), bytes, ext)
}

fn store_image_in(dir: &Path, bytes: &[u8], ext: &str) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hash);
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{:016x}.{ext}", hash.finish()));
    if !path.exists() {
        std::fs::write(&path, bytes).ok()?;
    }
    Some(path)
}

/// Where an image link points on this machine: an absolute path, `~/…` or
/// `file://…`. Only images GPUI can draw count; other files stay links.
pub fn local_image(url: &str) -> Option<PathBuf> {
    let url = url.strip_prefix('<').and_then(|u| u.strip_suffix('>')).unwrap_or(url);
    let path = if let Some(rest) = url.strip_prefix("file://") {
        PathBuf::from(rest.replace("%20", " "))
    } else if let Some(rest) = url.strip_prefix("~/") {
        std::env::home_dir()?.join(rest)
    } else {
        PathBuf::from(url)
    };
    (path.is_absolute() && is_image(&path.to_string_lossy())).then_some(path)
}

/// Images past this size are left where they are rather than copied.
const MAX_KEPT_IMAGE: u64 = 32 * 1024 * 1024;

/// `text` with the local images it shows copied into the images folder and
/// pointed at there, so a screenshot an agent left in `/tmp` still shows
/// after a restart clears it. `None` when nothing needed copying.
pub fn keep_images(text: &str) -> Option<String> {
    keep_images_in(text, &images_dir())
}

fn keep_images_in(text: &str, dir: &Path) -> Option<String> {
    if !text.contains("![") {
        return None;
    }
    let markdown::mdast::Node::Root(root) = markdown::to_mdast(text, &markdown::ParseOptions::gfm()).ok()? else {
        return None;
    };
    fn walk(node: &markdown::mdast::Node, dir: &Path, kept: &mut Vec<(usize, usize, String)>) {
        if let markdown::mdast::Node::Image(i) = node
            && let Some(pos) = &i.position
            && let Some(path) = local_image(&i.url)
            && !path.starts_with(dir)
            && std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_KEPT_IMAGE)
            && let Ok(bytes) = std::fs::read(&path)
            && let Some(copy) = store_image_in(dir, &bytes, &path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase())
        {
            let alt = i.alt.replace(['[', ']'], "");
            kept.push((pos.start.offset, pos.end.offset, format!("![{alt}](<{}>)", copy.display())));
        }
        for child in node.children().into_iter().flatten() {
            walk(child, dir, kept);
        }
    }
    let mut kept = Vec::new();
    for child in &root.children {
        walk(child, dir, &mut kept);
    }
    if kept.is_empty() {
        return None;
    }
    let mut out = text.to_string();
    kept.sort_by_key(|(start, ..)| std::cmp::Reverse(*start));
    for (start, end, link) in kept {
        out.replace_range(start..end, &link);
    }
    Some(out)
}

/// A message as the agent gets it: the text, then each pasted image it
/// mentions (`@` and a path in the images folder) as the image itself, for
/// agents that take images. When images are attached as `ContentBlock::Image`,
/// the raw `@<images_dir>/...` mention is replaced with `[Image N]` so the
/// agent does not re-read the binary file from disk.
fn prompt(text: String, images: bool) -> Vec<ContentBlock> {
    prompt_with_dir(text, images, &images_dir())
}

fn prompt_with_dir(mut text: String, images: bool, dir: &Path) -> Vec<ContentBlock> {
    let mut blocks = Vec::new();
    if images {
        let marker = format!("@{}/", dir.display());
        let mut seen: Vec<(PathBuf, usize)> = Vec::new();
        let mut replacements: Vec<(usize, usize, String)> = Vec::new();
        for (at, _) in text.match_indices(&marker) {
            let rest = &text[at + 1..];
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let token_end = at + 1 + end;
            let path = PathBuf::from(&rest[..end]);
            let index = if let Some((_, idx)) = seen.iter().find(|(p, _)| p == &path) {
                *idx
            } else if let Some(block) = image_block(&path) {
                blocks.push(block);
                let idx = blocks.len();
                seen.push((path, idx));
                idx
            } else {
                continue;
            };
            let label = format!("[Image {index}]");
            let prefix = format!("{label}: ");
            let start = if text[..at].ends_with(&prefix) {
                at - prefix.len()
            } else {
                at
            };
            replacements.push((start, token_end, label));
        }
        for (start, end, replacement) in replacements.into_iter().rev() {
            text.replace_range(start..end, &replacement);
        }
    }
    blocks.insert(0, ContentBlock::Text(TextContent::new(text)));
    blocks
}

const MAX_IMAGE_ATTACH_BYTES: u64 = 10 * 1024 * 1024;

fn image_block(path: &Path) -> Option<ContentBlock> {
    use base64::Engine;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_IMAGE_ATTACH_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(ContentBlock::Image(ImageContent::new(base64::engine::general_purpose::STANDARD.encode(bytes), mime)))
}

fn map_tool_kind(k: ToolKind) -> Kind {
    match k {
        ToolKind::Read => Kind::Read,
        ToolKind::Edit => Kind::Edit,
        ToolKind::Delete => Kind::Delete,
        ToolKind::Move => Kind::Move,
        ToolKind::Search => Kind::Search,
        ToolKind::Execute => Kind::Execute,
        ToolKind::Think => Kind::Think,
        ToolKind::Fetch => Kind::Fetch,
        _ => Kind::Other,
    }
}

fn patch(fields: ToolCallUpdateFields) -> ToolPatch {
    let (mut diffs, mut output) = (None, None);
    if let Some(content) = fields.content {
        let mut found = Vec::new();
        let mut said = String::new();
        for item in content {
            match item {
                ToolCallContent::Diff(d) => found.push(FileDiff { path: d.path, old: d.old_text, new: d.new_text }),
                ToolCallContent::Content(c) => {
                    if let Some(t) = text(c.content) {
                        said.push_str(&t);
                    }
                }
                _ => {}
            }
        }
        diffs = Some(found);
        output = Some(said);
    }
    ToolPatch {
        title: fields.title,
        kind: fields.kind.map(map_tool_kind),
        status: fields.status.map(|s| match s {
            ToolCallStatus::Pending => Status::Pending,
            ToolCallStatus::InProgress => Status::Running,
            ToolCallStatus::Completed => Status::Done,
            ToolCallStatus::Failed => Status::Failed,
            _ => Status::Running,
        }),
        diffs,
        output,
        locations: fields.locations.map(|l| l.into_iter().map(|l| l.path).collect()),
    }
}

/// One update as an event. `replay` is set while a kept replay runs, the only
/// time the user's own prompts come back; a subagent's prompt is left out.
fn translate(update: SessionUpdate, replay: bool) -> Option<Event> {
    Some(match update {
        SessionUpdate::AgentMessageChunk(chunk) => Event::Text(text(chunk.content)?),
        SessionUpdate::UserMessageChunk(chunk) if replay => {
            let subagent = chunk.meta.as_ref().and_then(|m| m.get("claudeCode")).and_then(|c| c.get("parentToolUseId"));
            if subagent.is_some_and(|id| !id.is_null()) {
                return None;
            }
            Event::UserText { message: chunk.message_id.map(|id| id.to_string()), text: text(chunk.content)? }
        }
        SessionUpdate::AgentThoughtChunk(chunk) => Event::Thought(text(chunk.content)?),
        SessionUpdate::ToolCall(call) => {
            let update = ToolCallUpdate::from(call);
            Event::Tool { id: update.tool_call_id.to_string(), patch: patch(update.fields) }
        }
        SessionUpdate::ToolCallUpdate(update) => Event::Tool { id: update.tool_call_id.to_string(), patch: patch(update.fields) },
        SessionUpdate::Plan(plan) => Event::Plan(
            plan.entries
                .into_iter()
                .map(|e| {
                    let step = match e.status {
                        PlanEntryStatus::Completed => Step::Done,
                        PlanEntryStatus::InProgress => Step::Doing,
                        _ => Step::Todo,
                    };
                    (step, e.content)
                })
                .collect(),
        ),
        SessionUpdate::ConfigOptionUpdate(update) => Event::Settings(settings(update.config_options, None)),
        SessionUpdate::UsageUpdate(usage) => {
            // Claude's adapter sends a rate limit event as a usage update that
            // repeats the last context figures, with the limit in `_meta`.
            let limits = usage.meta.as_ref().and_then(|m| m.get("_claude/rateLimit")).map(RateLimit::parse);
            match limits {
                Some(limits) => Event::RateLimit(limits),
                None => Event::Usage { used: usage.used, size: usage.size, cost: usage.cost.map(|c| (c.amount, c.currency)) },
            }
        }
        SessionUpdate::AvailableCommandsUpdate(update) => {
            Event::Commands(update.available_commands.into_iter().map(|c| (c.name, c.description)).collect())
        }
        SessionUpdate::SessionInfoUpdate(info) => Event::Title(info.title.take()?),
        _ => return None,
    })
}

/// The user's shell PATH. An app launched from the Dock gets a bare PATH that
/// has neither `npx` nor anything a version manager installed.
pub fn shell_path() -> Option<String> {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| {
        let shell = std::env::var("SHELL").ok()?;
        // Markers fence the value off from whatever the shell's startup files print.
        let output = std::process::Command::new(shell)
            .args(["-l", "-i", "-c", "printf '<<%s>>' \"$PATH\""])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let printed = String::from_utf8_lossy(&output.stdout);
        let path = printed.rsplit_once("<<")?.1.split_once(">>")?.0;
        (!path.is_empty()).then(|| path.to_string())
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;

    #[test]
    fn local_images_are_kept_in_the_images_folder() {
        let root = std::env::temp_dir().join(format!("chat-keep-{}", std::process::id()));
        let (tmp, kept) = (root.join("tmp"), root.join("images"));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("shot.png"), b"\x89PNGshot").unwrap();
        let text = format!(
            "Before:\n\n![before](<{}>)\n\n![gone](/nowhere/x.png) ![remote](https://x.dev/a.png)",
            tmp.join("shot.png").display()
        );
        let out = keep_images_in(&text, &kept).unwrap();
        let copy = std::fs::read_dir(&kept).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read(&copy).unwrap(), b"\x89PNGshot");
        assert_eq!(
            out,
            format!("Before:\n\n![before](<{}>)\n\n![gone](/nowhere/x.png) ![remote](https://x.dev/a.png)", copy.display())
        );
        assert_eq!(keep_images_in(&out, &kept), None, "a kept image stays put");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rate_limit_reads_claude_info() {
        let limits = RateLimit::parse(&serde_json::json!({
            "status": "allowed_warning", "rateLimitType": "five_hour", "utilization": 0.82, "resetsAt": 1_800_000_000
        }));
        let [limit] = limits.as_slice() else { panic!("{limits:?}") };
        assert_eq!(limit.status, LimitStatus::Warning);
        assert_eq!(limit.short_name(), "5h");
        assert_eq!(limit.used.map(|u| u.round()), Some(82.));
        assert_eq!(limit.resets_at, Some(1_800_000_000));

        let weekly = RateLimit::parse(&serde_json::json!({ "status": "rejected", "rateLimitType": "seven_day_opus", "resetsAt": 1_800_000_000_000u64 }));
        let [weekly] = weekly.as_slice() else { panic!("{weekly:?}") };
        assert_eq!((weekly.short_name().as_str(), weekly.long_name().as_str()), ("Opus week", "Opus weekly limit"));
        assert_eq!(weekly.resets_at, Some(1_800_000_000));
        assert!(limit.rank() < weekly.rank());

        assert_eq!(RateLimit::parse(&serde_json::json!({ "status": "allowed" })), vec![]);
    }

    #[test]
    fn rate_limit_reads_every_window() {
        // The usual event: no top-level utilization, the percentages in the windows.
        let limits = RateLimit::parse(&serde_json::json!({
            "status": "allowed", "rateLimitType": "five_hour", "resetsAt": 1_800_000_000,
            "unifiedWindows": {
                "five_hour": { "utilization": 0.42, "resetsAt": 1_800_000_000 },
                "seven_day": { "utilization": 1.05, "resetsAt": 1_800_400_000, "status": "allowed_warning" }
            }
        }));
        let five = limits.iter().find(|l| l.window == "five_hour").unwrap();
        assert_eq!((five.status, five.used.map(|u| u.round())), (LimitStatus::Allowed, Some(42.)));
        let week = limits.iter().find(|l| l.window == "seven_day").unwrap();
        assert_eq!((week.status, week.used.map(|u| u.round()), week.resets_at), (LimitStatus::Warning, Some(105.), Some(1_800_400_000)));
        assert_eq!(limits.len(), 2);
    }

    #[test]
    fn rate_limit_usage_update_becomes_its_own_event() {
        let update: SessionUpdate = serde_json::from_value(serde_json::json!({
            "sessionUpdate": "usage_update", "used": 10, "size": 100,
            "_meta": { "_claude/rateLimit": { "status": "allowed", "rateLimitType": "five_hour", "utilization": 0.1 } }
        }))
        .unwrap();
        assert!(matches!(translate(update, false), Some(Event::RateLimit(limits)) if limits[0].status == LimitStatus::Allowed));
    }

    #[test]
    fn codex_resume_uses_the_saved_model_and_effort_with_existing_config() {
        let picks = vec![
            ("model".into(), "gpt-6.1-sol".into()),
            ("reasoning_effort".into(), "high".into()),
            ("mode".into(), "auto-review".into()),
        ];
        let inherited = OsStr::new(r#"{"model":"gpt-5.6-sol","model_reasoning_effort":"low","approval_policy":"on-request"}"#);
        let config = codex_resume_config(Some(inherited), &picks).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&config).unwrap(),
            serde_json::json!({
                "model": "gpt-6.1-sol",
                "model_reasoning_effort": "high",
                "approval_policy": "on-request",
            }),
        );
        assert!(codex_resume_config(None, &picks[1..]).is_none());
        assert!(codex_resume_config(Some(OsStr::new("invalid JSON")), &picks).is_none());
    }

    /// Drive the stand-in agent through a model switch and a steer during a permission request.
    #[test]
    fn a_signed_out_agent_is_told_apart_with_its_sign_in_command() {
        let [claude, codex, antigravity] = AgentSpec::defaults().try_into().unwrap();
        let refused = || agent_client_protocol::Error::from(ErrorCode::AUTH_REQUIRED);
        let Failure::SignedOut { agent, command } = claude.failure(refused()) else { panic!() };
        assert_eq!((agent.as_str(), command.as_deref()), ("Claude Code", Some("npx -y @agentclientprotocol/claude-agent-acp --cli auth login")));
        assert!(matches!(codex.failure(refused()), Failure::SignedOut { command: Some(c), .. } if c.contains("codex login")));
        assert!(matches!(antigravity.failure(refused()), Failure::SignedOut { command: Some(c), .. } if c == "agy acp --login"));
        let other = AgentSpec::new("Mock", "python3", &["mock-agent.py"]);
        assert_eq!(other.failure(refused()), Failure::SignedOut { agent: "Mock".into(), command: None });
        let broken = agent_client_protocol::Error::from(ErrorCode::INTERNAL_ERROR);
        assert!(matches!(claude.failure(broken), Failure::Other(_)));
    }

    #[test]
    fn same_agent_command_uses_executable_basenames_and_exact_args() {
        let [claude, codex, antigravity] = AgentSpec::defaults().try_into().unwrap();
        let local_antigravity =
            AgentSpec::new("Local Antigravity", "/Users/TT/.local/bin/agy", &["acp"]);
        let local_claude = AgentSpec::new(
            "Team Claude",
            "/usr/local/bin/npx",
            &["-y", CLAUDE_ACP_PACKAGE],
        );

        assert!(local_antigravity.same_agent_command(&antigravity));
        assert!(local_claude.same_agent_command(&claude));
        assert!(!local_claude.same_agent_command(&codex));
        assert!(!local_antigravity.same_agent_command(&AgentSpec::new(
            "Different args",
            "agy",
            &["acp", "--verbose"],
        )));
        assert!(!local_antigravity.same_agent_command(&AgentSpec::new(
            "Different executable",
            "gemini",
            &["acp"],
        )));
        assert!(!local_antigravity.same_agent_command(&AgentSpec::new(
            "Missing executable",
            "",
            &["acp"],
        )));
    }

    #[test]
    fn login_command_quotes_a_custom_antigravity_path() {
        let agent = AgentSpec::new("Antigravity", "/Applications/Agent's Tools/agy", &["acp"]);

        assert_eq!(
            agent.sign_in().as_deref(),
            Some("'/Applications/Agent'\"'\"'s Tools/agy' acp --login")
        );
    }

    #[test]
    fn resolver_prefers_path_and_rejects_a_non_executable_fallback() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "chat-agent-resolver-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let path_dir = root.join("path");
        let fallback = root.join("local/agy");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(fallback.parent().unwrap()).unwrap();

        let path_agy = path_dir.join(ANTIGRAVITY_COMMAND);
        std::fs::write(&path_agy, "#!/bin/sh\n").unwrap();
        std::fs::write(&fallback, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            resolve_program_with_fallback(ANTIGRAVITY_COMMAND, path_dir.to_str(), Some(&fallback)),
            Some(path_agy.clone())
        );

        std::fs::remove_file(&path_agy).unwrap();
        std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            resolve_program_with_fallback(ANTIGRAVITY_COMMAND, path_dir.to_str(), Some(&fallback)),
            None
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn auth_status_detects_signed_in_and_signed_out_providers() {
        let root = std::env::temp_dir().join(format!(
            "chat-agent-auth-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let home = root.join("home");
        let codex_home = home.join(".codex");
        std::fs::create_dir_all(&codex_home).unwrap();

        let [claude, codex, antigravity] = AgentSpec::defaults().try_into().unwrap();
        let custom = AgentSpec::new("Mock", "python3", &["mock-agent.py"]);

        // Initially nothing signed in.
        assert_eq!(auth_status_for(&codex, Some(&home), Some(&codex_home), false, false, false), AuthStatus::SignedOut);
        assert_eq!(auth_status_for(&claude, Some(&home), Some(&codex_home), false, false, false), AuthStatus::SignedOut);
        assert_eq!(auth_status_for(&antigravity, Some(&home), Some(&codex_home), false, false, false), AuthStatus::SignedOut);
        assert_eq!(auth_status_for(&custom, Some(&home), Some(&codex_home), false, false, false), AuthStatus::Unknown);

        // Codex tokens file marks Codex signed in.
        std::fs::write(codex_home.join("auth.json"), r#"{"tokens":{"access_token":"x"}}"#).unwrap();
        assert_eq!(auth_status_for(&codex, Some(&home), Some(&codex_home), false, false, false), AuthStatus::SignedIn);

        // Claude oauthAccount in ~/.claude.json marks Claude signed in.
        std::fs::write(home.join(".claude.json"), r#"{"oauthAccount":{"email":"a@b.c"}}"#).unwrap();
        assert_eq!(auth_status_for(&claude, Some(&home), Some(&codex_home), false, false, false), AuthStatus::SignedIn);

        // Antigravity post-onboarding wizard state alone does NOT mean signed in;
        // onboarding.json must actually report completion.
        let agy_dir = home.join(".gemini/antigravity-cli");
        let agy_cache = agy_dir.join("cache");
        std::fs::create_dir_all(&agy_cache).unwrap();
        std::fs::write(agy_dir.join("jetski_state.pbtxt"), "post_onboarding { completed_steps: WELCOME }\n").unwrap();
        std::fs::write(agy_cache.join("onboarding.json"), r#"{"onboardingComplete":false}"#).unwrap();
        assert_eq!(auth_status_for(&antigravity, Some(&home), Some(&codex_home), false, false, false), AuthStatus::SignedOut);

        std::fs::write(agy_cache.join("onboarding.json"), r#"{"onboardingComplete":true}"#).unwrap();
        assert_eq!(auth_status_for(&antigravity, Some(&home), Some(&codex_home), false, false, false), AuthStatus::SignedIn);

        // acp-auth-state.json with a methodId also marks Antigravity signed in.
        std::fs::write(agy_cache.join("onboarding.json"), r#"{"onboardingComplete":false}"#).unwrap();
        std::fs::write(agy_cache.join("acp-auth-state.json"), r#"{"methodId":"oauth-personal"}"#).unwrap();
        assert_eq!(auth_status_for(&antigravity, Some(&home), Some(&codex_home), false, false, false), AuthStatus::SignedIn);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cached_npx_bin_finds_cached_codex_acp() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "chat-npx-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let pkg_dir = root.join("abc123/node_modules").join(CODEX_ACP_PACKAGE);
        let bin_dir = root.join("abc123/node_modules/.bin");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(pkg_dir.join("package.json"), r#"{"name":"@agentclientprotocol/codex-acp"}"#).unwrap();
        let bin = bin_dir.join("codex-acp");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(cached_npx_bin_in(&root, CODEX_ACP_PACKAGE, "codex-acp"), Some(bin));
        assert_eq!(cached_npx_bin_in(&root, CLAUDE_ACP_PACKAGE, "claude-agent-acp"), None);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolve_login_command_prefers_local_codex_binary() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "chat-login-codex-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&root).unwrap();
        let local_codex = root.join("codex");
        std::fs::write(&local_codex, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&local_codex, std::fs::Permissions::from_mode(0o755)).unwrap();

        let codex = AgentSpec::new("Codex", "npx", &["-y", CODEX_ACP_PACKAGE]);
        let (program, args) = codex.resolve_login_command(root.to_str()).unwrap();
        assert_eq!(program, local_codex.to_string_lossy());
        assert_eq!(args, ["login"]);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reads_claudes_questions_from_a_form() {
        let request: CreateElicitationRequest = serde_json::from_value(serde_json::json!({
            "sessionId": "s", "toolCallId": "t", "mode": "form", "message": "Pick",
            "requestedSchema": { "type": "object", "required": ["question_1"], "properties": {
                "question_0": { "type": "string", "title": "Db", "oneOf": [{ "const": "pg", "title": "Postgres", "description": "SQL" }] },
                "question_0_custom": { "type": "string", "title": "Other", "description": "Type your own" },
                "question_1": { "type": "array", "description": "Which?", "items": { "anyOf": [{ "const": "a", "title": "A" }] } },
                "question_2": { "type": "boolean" },
                "question_3": { "type": "integer" },
            }},
        }))
        .unwrap();
        let questions = questions(request.mode).unwrap();
        let kinds: Vec<_> = questions.iter().map(|q| (q.field.as_str(), &q.kind, q.required)).collect();
        let pg = Pick { value: "pg".into(), label: "Postgres".into(), description: Some("SQL".into()) };
        let a = Pick { value: "a".into(), label: "A".into(), description: None };
        assert_eq!(kinds, [
            ("question_0", &QuestionKind::Single(vec![pg]), false),
            ("question_0_custom", &QuestionKind::Text, false),
            ("question_1", &QuestionKind::Multi(vec![a]), true),
            ("question_2", &QuestionKind::Yes, false),
            ("question_3", &QuestionKind::Number { integer: true }, false),
        ]);
        assert_eq!(questions[1].prompt.as_deref(), Some("Type your own"));
    }

    #[test]
    fn answers_the_mock_agents_question() {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let spec = AgentSpec::new("Mock", "python3", &[script]);
        let (commands, mut events, run) = connect(
            spec,
            std::env::temp_dir(),
            Vec::new(),
            None,
            Vec::new(),
            None,
            LaunchOptions::default(),
        );
        std::thread::spawn(move || block_on(run));
        let mut next = move || block_on(events.next()).expect("connection closed early");
        for skip in [false, true] {
            commands.unbounded_send(Command::Prompt("ask me a question".into())).unwrap();
            let mut said = String::new();
            loop {
                match next() {
                    Event::Ask { id, message, questions } => {
                        assert_eq!(message, "Which database?");
                        assert!(matches!(&questions[0].kind, QuestionKind::Single(p) if p.len() == 2));
                        let replies = (!skip).then(|| vec![
                            ("question_0".to_string(), Reply::Text("Redis".into())),
                            ("question_0_custom".to_string(), Reply::Text("for caching".into())),
                        ]);
                        commands.unbounded_send(Command::Reply { id, replies }).unwrap();
                    }
                    Event::Text(t) => said.push_str(&t),
                    Event::TurnEnded(result) => {
                        assert_eq!(result, Ok(Stop::Finished));
                        break;
                    }
                    Event::Closed(why) => panic!("closed: {why:?}"),
                    _ => {}
                }
            }
            let expected = if skip {
                r#"Answer: {"action": "decline"}"#
            } else {
                r#"Answer: {"action": "accept", "content": {"question_0": "Redis", "question_0_custom": "for caching"}}"#
            };
            assert_eq!(said.trim(), expected);
        }
    }

    #[test]
    fn talks_to_the_mock_agent() {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let spec = AgentSpec::new("Mock", "python3", &[script]);
        let (commands, mut events, run) = connect(
            spec,
            std::env::temp_dir(),
            Vec::new(),
            None,
            Vec::new(),
            None,
            LaunchOptions::default(),
        );
        std::thread::spawn(move || block_on(run));
        let mut next = move || block_on(events.next()).expect("connection closed early");

        // Commands can be announced as the session opens, before or after Ready.
        let Event::Ready { agent, settings, history, supports_steering, .. } = (0..10).map(|_| next()).find(|e| !matches!(e, Event::Commands(_))).unwrap()
        else {
            panic!("expected Ready first")
        };
        assert_eq!(history, History::New);
        assert_eq!(agent, "Mock Agent");
        assert!(supports_steering);
        assert_eq!(settings.iter().map(|s| s.role).collect::<Vec<_>>(), [Role::Mode, Role::Model, Role::Effort]);

        commands.unbounded_send(Command::Set { setting: "model".into(), choice: "small".into() }).unwrap();
        // The agent may announce its commands first; the settings reply follows.
        let settings = loop {
            match next() {
                Event::Commands(c) => assert!(c.iter().any(|(name, _)| name == "review")),
                Event::Settings(settings) => break settings,
                other => panic!("expected Settings, got {other:?}"),
            }
        };
        assert_eq!(settings[1].current_name(), "Mock Small");

        commands.unbounded_send(Command::Prompt("hello".into())).unwrap();
        let (mut said, mut edited, mut planned) = (String::new(), false, false);
        let mut permission = None;
        loop {
            match next() {
                Event::Text(t) => said.push_str(&t),
                Event::Permission { id, answers, .. } => {
                    let allow = answers.iter().find(|a| a.allow).unwrap().id.clone();
                    permission = Some((id, allow));
                    commands.unbounded_send(Command::Steer("keep the edit small".into())).unwrap();
                }
                Event::SteerEnded(result) => {
                    assert_eq!(result, Ok(SteerOutcome::Injected));
                    let (id, allow) = permission.take().expect("the turn should still be waiting");
                    commands.unbounded_send(Command::Answer { id, answer: Some(allow) }).unwrap();
                }
                Event::Tool { patch, .. } => edited |= patch.diffs.is_some_and(|d| !d.is_empty()),
                Event::Plan(steps) => planned |= steps.iter().all(|(s, _)| *s == Step::Done),
                Event::TurnEnded(result) => {
                    assert_eq!(result, Ok(Stop::Finished));
                    break;
                }
                Event::Closed(why) => panic!("closed: {why:?}"),
                _ => {}
            }
        }
        assert!(said.contains("Running on `small`"), "{said}");
        assert!(said.contains("Steered: keep the edit small"), "{said}");
        assert!(edited && planned);
        commands.unbounded_send(Command::Steer("arrived late".into())).unwrap();
        assert_eq!(next(), Event::SteerEnded(Ok(SteerOutcome::PromptRequired)));

        commands.unbounded_send(Command::Prompt("sign in".into())).unwrap();
        assert_eq!(next(), Event::TurnEnded(Err(Failure::SignedOut { agent: "Mock".into(), command: None })));
    }

    /// Reopening a session keeps it, and its replay never reaches the thread.
    #[test]
    fn reopens_a_session_without_its_replay() {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let spec = AgentSpec::new("Mock", "python3", &[script]);
        let (commands, mut events, run) = connect(
            spec,
            std::env::temp_dir(),
            Vec::new(),
            Some("mock-7".into()),
            Vec::new(),
            None,
            LaunchOptions::default(),
        );
        std::thread::spawn(move || block_on(run));
        let mut next = move || block_on(events.next()).expect("connection closed early");
        let Event::Ready { session, history, .. } = (0..10).map(|_| next()).find(|e| !matches!(e, Event::Commands(_))).unwrap()
        else {
            panic!("expected Ready first, with the replay dropped")
        };
        assert_eq!((session.as_str(), history), ("mock-7", History::Kept));
        commands.unbounded_send(Command::Prompt("explain".into())).unwrap();
        loop {
            match next() {
                Event::Text(t) => assert!(!t.contains("REPLAYED"), "replay leaked: {t}"),
                Event::TurnEnded(_) => break,
                _ => {}
            }
        }
    }

    /// The mock agent, or `None` when `python3` is missing.
    fn mock_spec() -> Option<AgentSpec> {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
        std::process::Command::new("python3").arg("--version").output().ok()?;
        Some(AgentSpec::new("Mock", "python3", &[script]))
    }

    const RICH_SESSION: &str = "00000000-0000-4000-8000-000000000007";

    /// Importing a session keeps its replay as turns, minus subagent prompts,
    /// and settles its stale permission request without asking.
    #[test]
    fn replay_keeps_history_as_turns() {
        let Some(spec) = mock_spec() else { return };
        let options = LaunchOptions { replay_history: true, ..Default::default() };
        let (_commands, mut events, run) =
            connect(spec, std::env::temp_dir(), Vec::new(), Some(RICH_SESSION.into()), Vec::new(), None, options);
        std::thread::spawn(move || block_on(run));
        let mut seen = Vec::new();
        let (session, history) = loop {
            match block_on(events.next()).expect("connection closed early") {
                Event::Ready { session, history, .. } => break (session, history),
                Event::Commands(_) | Event::Settings(_) => {}
                Event::Closed(why) => panic!("closed: {why:?}"),
                event => seen.push(event),
            }
        };
        assert_eq!((session.as_str(), history), (RICH_SESSION, History::Kept));
        assert!(!seen.iter().any(|e| matches!(e, Event::Permission { .. })), "{seen:?}");
        assert!(!seen.iter().any(|e| matches!(e, Event::UserText { text, .. } if text.contains("subagent"))), "{seen:?}");
        let user = |m: &str, t: &str| Event::UserText { message: Some(m.into()), text: t.into() };
        let wanted: [&dyn Fn(&Event) -> bool; 7] = [
            &|e| *e == user("u1", "first question"),
            &|e| matches!(e, Event::Text(t) if t.contains("first answer")),
            &|e| matches!(e, Event::Tool { id, .. } if id == "t1"),
            &|e| matches!(e, Event::Usage { cost: Some((amount, currency)), .. } if *amount == 5.0 && currency == "USD"),
            &|e| *e == user("u2", "second "),
            &|e| *e == user("u2", "question"),
            &|e| matches!(e, Event::Text(t) if t.contains("second answer")),
        ];
        assert_eq!(seen.len(), wanted.len(), "{seen:?}");
        for (i, (event, want)) in seen.iter().zip(wanted).enumerate() {
            assert!(want(event), "step {i} is {event:?}");
        }
    }

    #[test]
    fn lists_sessions_for_a_folder() {
        let Some(spec) = mock_spec() else { return };
        let got = block_on(list_sessions(spec, std::env::temp_dir())).unwrap();
        let broken = "00000000-0000-4000-8000-000000000009";
        assert_eq!(
            got,
            vec![
                SessionSummary { id: RICH_SESSION.into(), updated_ms: Some(1_577_836_800_000) },
                SessionSummary { id: broken.into(), updated_ms: Some(1_577_836_800_000) },
            ]
        );
    }

    #[test]
    fn codex_session_config_injects_ztk_guidance_alongside_existing_overrides() {
        let inherited = OsStr::new(r#"{"approval_policy":"never","developer_instructions":"Keep replies brief."}"#);
        let picks = vec![("model".into(), "gpt-5.4".into()), ("reasoning_effort".into(), "medium".into())];
        let merged =
            codex_config_with_skill_exclusions(Some(inherited), Some(&picks), true, false, &[], false)
                .unwrap()
                .unwrap();
        let val: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(val["approval_policy"], "never");
        assert_eq!(val["model"], "gpt-5.4");
        assert_eq!(val["model_reasoning_effort"], "medium");
        let dev = val["developer_instructions"].as_str().unwrap();
        assert!(dev.starts_with("Keep replies brief."));
        assert!(dev.contains("ztk run"));
    }

    #[test]
    fn codex_session_config_injects_revisit_guidance_without_clobbering_ztk() {
        let inherited = OsStr::new(r#"{"developer_instructions":"Keep replies brief."}"#);
        let merged =
            codex_config_with_skill_exclusions(Some(inherited), None, true, true, &[], false)
                .unwrap()
                .unwrap();
        let val: serde_json::Value = serde_json::from_str(&merged).unwrap();
        let dev = val["developer_instructions"].as_str().unwrap();
        assert!(dev.starts_with("Keep replies brief."));
        assert!(dev.contains("ztk run"));
        assert!(dev.contains("revisit-ui"));
    }

    #[test]
    fn claude_session_meta_appends_revisit_guidance_when_enabled() {
        let claude = AgentSpec::defaults().into_iter().find(|s| s.uses_claude_adapter()).unwrap();
        let meta = session_meta(&claude, false, true, false, false).unwrap();
        let prompt = meta["systemPrompt"]["append"].as_str().unwrap();
        assert!(prompt.contains("revisit-ui"));
        assert!(prompt.contains("search_ui_references"));
    }

    #[test]
    fn git_pr_guidance_injects_into_codex_and_claude_session_configs() {
        let inherited = OsStr::new(r#"{"developer_instructions":"Keep replies brief."}"#);
        let merged = codex_config_with_options(
            Some(inherited),
            None,
            false,
            false,
            true,
            false,
            &[],
            false,
        )
        .unwrap()
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&merged).unwrap();
        let dev = val["developer_instructions"].as_str().unwrap();
        assert!(dev.starts_with("Keep replies brief."));
        assert!(dev.contains("Git & PR workflow in Chat:"));
        assert!(dev.contains("gh pr"));

        let claude = AgentSpec::defaults().into_iter().find(|s| s.uses_claude_adapter()).unwrap();
        let meta = session_meta(&claude, false, false, true, false).unwrap();
        let prompt = meta["systemPrompt"]["append"].as_str().unwrap();
        assert!(prompt.contains("Git & PR workflow in Chat:"));
        assert!(prompt.contains("gh pr"));
        assert!(prompt.contains("GEMINI.md"));

        let manual_meta = session_meta(&claude, false, false, false, false).unwrap();
        let manual_prompt = manual_meta["systemPrompt"]["append"].as_str().unwrap();
        assert!(manual_prompt.contains("Manual git workflow in Chat:"));

        // GIT_PR_GUIDANCE keeps only a concise 1-line pointer; expand_flow_prompt supplies the 4 steps.
        assert!(GIT_PR_GUIDANCE.contains("feature-this"));
        assert!(!GIT_PR_GUIDANCE.contains("(1)"));
        assert!(!GIT_PR_GUIDANCE.contains("(4)"));

        // Codex gets MANUAL_GIT_GUIDANCE when git_pr_enabled is false in interactive sessions.
        let codex_manual = codex_config_with_guidance(
            None,
            None,
            false,
            false,
            false,
            true,
            None,
            None,
            &[],
            false,
        )
        .unwrap()
        .unwrap();
        let codex_manual_val: serde_json::Value = serde_json::from_str(&codex_manual).unwrap();
        let codex_manual_dev = codex_manual_val["developer_instructions"].as_str().unwrap();
        assert!(codex_manual_dev.contains("Manual git workflow in Chat:"));
    }

    #[test]
    fn feature_this_flow_expands_for_allowed_and_manual_folders() {
        let allowed = expand_flow_prompt("FT", true);
        assert!(allowed.contains("[Chat Flow: feature-this (FT)]"));
        assert!(allowed.contains("gh pr create"));
        assert!(allowed.contains("GEMINI.md"));

        let allowed_full = expand_flow_prompt("feature-this add theme", true);
        assert!(allowed_full.contains("[Chat Flow: feature-this (FT)]"));

        let manual = expand_flow_prompt("feature-this", false);
        assert!(manual.contains("[Chat Flow: local commit only (no push)]"));
        assert!(manual.contains("Do NOT run `git push`"));

        // Conversational feature-this / /ft triggers and direct git commit/push/PR prompts expand too.
        let polite_ft = expand_flow_prompt("please feature-this and push", true);
        assert!(polite_ft.contains("[Chat Flow: feature-this (FT)]"));
        assert!(polite_ft.contains("BypassSandbox: true"));
        let slash_ft = expand_flow_prompt("can you /ft this?", true);
        assert!(slash_ft.contains("[Chat Flow: feature-this (FT)]"));
        let direct_push = expand_flow_prompt("commit and push", true);
        assert!(direct_push.contains("[Chat Git Authorization]"));
        assert!(direct_push.contains("BypassSandbox: true"));
        let work_commit_push = expand_flow_prompt("commit and push", false);
        assert!(work_commit_push.contains("[Chat Git Policy: local commit only (no push)]"));
        assert!(work_commit_push.contains("Do NOT run `git push`"));
        let work_commit = expand_flow_prompt("add and commit", false);
        assert!(work_commit.contains("[Chat Git Policy: local commit only (no push)]"));
        assert_eq!(expand_flow_prompt("explain git push", true), "explain git push");
        assert_eq!(expand_flow_prompt("explain git commit", false), "explain git commit");
        assert_eq!(expand_flow_prompt("explain this function", true), "explain this function");
    }

    #[test]
    fn codebase_index_guidance_injects_into_codex_claude_and_antigravity_only_when_indexed() {
        let root = std::env::temp_dir().join(format!(
            "chat-agent-index-guidance-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let small = root.join("small");
        let eligible = root.join("eligible");
        let indexed = root.join("indexed");
        std::fs::create_dir_all(&small).unwrap();
        std::fs::create_dir_all(eligible.join("src")).unwrap();
        std::fs::create_dir_all(indexed.join(".codebase-indexer/docs")).unwrap();

        std::fs::write(small.join("main.rs"), "fn main() {}\n").unwrap();
        for i in 0..25 {
            std::fs::write(eligible.join(format!("src/f{i}.rs")), "pub fn f() {}\n").unwrap();
        }
        std::fs::write(
            indexed.join(".codebase-indexer/docs/architecture.md"),
            "# Architecture\n",
        )
        .unwrap();

        let enabled = LaunchOptions {
            codebase_indexer: true,
            ..Default::default()
        };
        let disabled = LaunchOptions::default();

        assert!(!should_inject_codebase_index_guidance(&small, &enabled));
        assert!(!should_inject_codebase_index_guidance(&eligible, &enabled));
        assert!(should_inject_codebase_index_guidance(&indexed, &enabled));
        assert!(!should_inject_codebase_index_guidance(&indexed, &disabled));

        let codex = codex_config_with_options(
            None,
            None,
            false,
            false,
            false,
            true,
            &[],
            false,
        )
        .unwrap()
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&codex).unwrap();
        assert!(val["developer_instructions"]
            .as_str()
            .unwrap()
            .contains(".codebase-indexer/docs/"));
        assert!(codex_config_with_options(None, None, false, false, false, false, &[], false)
            .unwrap()
            .is_none());

        let [claude, _, antigravity] = AgentSpec::defaults().try_into().unwrap();
        let claude_on = session_meta(&claude, false, false, false, true).unwrap();
        assert!(claude_on["systemPrompt"]["append"]
            .as_str()
            .unwrap()
            .contains(".codebase-indexer/docs/"));
        let claude_off = session_meta(&claude, false, false, false, false).unwrap();
        assert!(!claude_off["systemPrompt"]["append"]
            .as_str()
            .unwrap()
            .contains(".codebase-indexer/docs/"));

        let agy_on = session_meta(&antigravity, false, false, false, true).unwrap();
        assert!(agy_on["systemPrompt"]["append"]
            .as_str()
            .unwrap()
            .contains(".codebase-indexer/docs/"));
        let agy_off = session_meta(&antigravity, false, false, false, false).unwrap();
        let agy_off_prompt = agy_off["systemPrompt"]["append"].as_str().unwrap();
        assert!(agy_off_prompt.contains("TodoWrite"));
        assert!(!agy_off_prompt.contains(".codebase-indexer/docs/"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cross_provider_parity_planning_git_pr_and_context_pack() {
        let root = std::env::temp_dir().join(format!(
            "chat-agent-parity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let unindexed = root.join("unindexed");
        let indexed = root.join("indexed");
        std::fs::create_dir_all(unindexed.join("src")).unwrap();
        std::fs::write(unindexed.join("Cargo.toml"), "[package]\nname = \"parity-demo\"\nversion = \"0.1.0\"\n").unwrap();
        std::fs::write(unindexed.join("src/main.rs"), "fn main() {}\n").unwrap();

        std::fs::create_dir_all(indexed.join(".codebase-indexer/docs")).unwrap();
        std::fs::write(indexed.join(".codebase-indexer/docs/architecture.md"), "# Arch\n").unwrap();

        let opts = LaunchOptions {
            allow_git_push_pr: true,
            codebase_indexer: true,
            ..Default::default()
        };

        // Fresh unindexed thread: context_pack summary is produced, codebase_index is None.
        let (idx_none, pack_some) = project_priming_text(&unindexed, &[], &opts, true);
        assert!(idx_none.is_none());
        let pack_summary = pack_some.expect("fresh unindexed thread should get context pack");
        assert!(pack_summary.contains("Project: parity-demo"));

        // Resumed unindexed thread: neither codebase_index nor context_pack is injected.
        let (idx_resumed, pack_resumed) = project_priming_text(&unindexed, &[], &opts, false);
        assert!(idx_resumed.is_none());
        assert!(pack_resumed.is_none());

        // Fresh indexed thread: codebase_index guidance is injected, context_pack is skipped.
        let (idx_some, pack_skipped) = project_priming_text(&indexed, &[], &opts, true);
        assert!(idx_some.as_deref().is_some_and(|s| s.contains(".codebase-indexer/docs/")));
        assert!(pack_skipped.is_none());

        let [claude, _codex, antigravity] = AgentSpec::defaults().try_into().unwrap();
        for spec in [&claude, &antigravity] {
            let meta = session_meta_with_guidance(spec, false, false, true, Some(&pack_summary), &[]).unwrap();
            let append = meta["systemPrompt"]["append"].as_str().unwrap();
            assert!(append.contains(PLANNING_PROMPT), "{} missing PLANNING_PROMPT", spec.name);
            assert!(append.contains("Git & PR workflow in Chat:"), "{} missing GIT_PR_GUIDANCE", spec.name);
            assert!(append.contains("Project: parity-demo"), "{} missing context pack", spec.name);
        }

        let codex_cfg = codex_config_with_guidance(
            None,
            None,
            false,
            false,
            true,
            true,
            None,
            Some(&pack_summary),
            &[],
            false,
        )
        .unwrap()
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&codex_cfg).unwrap();
        let dev = val["developer_instructions"].as_str().unwrap();
        assert!(dev.contains(PLANNING_PROMPT));
        assert!(dev.contains("Git & PR workflow in Chat:"));
        assert!(dev.contains("Project: parity-demo"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn codex_skill_exclusions_append_to_nested_rules_without_losing_overrides() {
        let inherited = OsStr::new(
            r#"{"approval_policy":"never","skills":{"config":[{"name":"global","enabled":false}]},"skills.config":[{"path":"/old/SKILL.md","enabled":false}]}"#,
        );
        let disabled = vec![PathBuf::from("/project/new/SKILL.md")];
        let merged =
            codex_config_with_skill_exclusions(Some(inherited), None, false, false, &disabled, false)
                .unwrap()
                .unwrap();
        let val: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(val["approval_policy"], "never");
        assert!(
            val.get("skills.config").is_none(),
            "dotted overrides normalize for codex-acp"
        );
        assert_eq!(
            val["skills"]["config"],
            serde_json::json!([
                {"path":"/old/SKILL.md","enabled":false},
                {"name":"global","enabled":false},
                {"path":"/project/new/SKILL.md","enabled":false}
            ])
        );
    }

    #[test]
    fn codex_skill_exclusions_reject_malformed_inherited_config() {
        let result = codex_config_with_skill_exclusions(
            Some(OsStr::new("not json")),
            None,
            false,
            false,
            &[PathBuf::from("/project/SKILL.md")],
            false,
        );
        assert!(result.unwrap_err().contains("not valid JSON"));
    }

    #[test]
    fn codex_measurement_config_is_read_only_and_non_interactive() {
        let merged = codex_config_with_skill_exclusions(None, None, false, false, &[], true)
            .unwrap()
            .unwrap();
        let config: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(config["approval_policy"], "never");
        assert_eq!(config["sandbox_mode"], "read-only");
    }

    #[test]
    fn antigravity_and_claude_ztk_fallback_respects_hook_files() {
        let root = std::env::temp_dir().join(format!(
            "chat-agent-ztk-hooks-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        std::fs::create_dir_all(root.join(".gemini")).unwrap();

        let [claude, codex, antigravity] = AgentSpec::defaults().try_into().unwrap();
        assert!(!needs_ztk_fallback_guidance(&antigravity, false, Some(&root)));
        assert!(needs_ztk_fallback_guidance(&antigravity, true, Some(&root)));
        assert!(needs_ztk_fallback_guidance(&claude, true, Some(&root)));
        assert!(!needs_ztk_fallback_guidance(&codex, true, Some(&root)));

        let agy_meta = session_meta_with_guidance(&antigravity, true, false, false, None, &[]).unwrap();
        assert!(
            agy_meta["systemPrompt"]["append"]
                .as_str()
                .unwrap()
                .contains(crate::ztk::FALLBACK_GUIDANCE)
        );

        let ztk_bin = Path::new("/opt/homebrew/bin/ztk");
        assert!(crate::ztk::set_gemini_hook(&root, ztk_bin, true).unwrap());
        assert!(crate::ztk::set_claude_hook(&root, ztk_bin, true).unwrap());
        assert!(!needs_ztk_fallback_guidance(&antigravity, true, Some(&root)));
        assert!(!needs_ztk_fallback_guidance(&claude, true, Some(&root)));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn claude_and_antigravity_session_meta_injects_disabled_skills_directive() {
        let [claude, _codex, antigravity] = AgentSpec::defaults().try_into().unwrap();
        let disabled = vec![
            PathBuf::from("/skills/revisit-ui/SKILL.md"),
            PathBuf::from("/project/.claude/skills/security-review/SKILL.md"),
        ];
        for spec in [&claude, &antigravity] {
            let meta = session_meta_with_guidance(spec, false, false, false, None, &disabled).unwrap();
            let prompt = meta["systemPrompt"]["append"].as_str().unwrap();
            assert!(
                prompt.contains("Disabled skills for this project (do not load, invoke, or follow these): revisit-ui, security-review."),
                "{} missing disabled skills directive: {prompt}",
                spec.name
            );

            let empty_meta = session_meta_with_guidance(spec, false, false, false, None, &[]).unwrap();
            let empty_prompt = empty_meta["systemPrompt"]["append"].as_str().unwrap();
            assert!(!empty_prompt.contains("Disabled skills for this project"));
        }
    }

    #[test]
    fn codex_context_pack_dedup_ignores_generic_project_prefix() {
        let inherited = OsStr::new(r#"{"developer_instructions":"Project: unrelated user note."}"#);
        let pack = "Project context pack:\nProject: demo\nStack: Rust/Cargo";
        let merged = codex_config_with_guidance(
            Some(inherited),
            None,
            false,
            false,
            false,
            true,
            None,
            Some(pack),
            &[],
            false,
        )
        .unwrap()
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&merged).unwrap();
        let dev = val["developer_instructions"].as_str().unwrap();
        assert!(dev.contains("Project: unrelated user note."));
        assert!(dev.contains("Project context pack:\nProject: demo"));

        // Passing the merged config back as inherited must deduplicate without repeating the pack.
        let second = codex_config_with_guidance(
            Some(OsStr::new(&merged)),
            None,
            false,
            false,
            false,
            true,
            None,
            Some(pack),
            &[],
            false,
        )
        .unwrap()
        .unwrap();
        let second_val: serde_json::Value = serde_json::from_str(&second).unwrap();
        let second_dev = second_val["developer_instructions"].as_str().unwrap();
        assert_eq!(second_dev.matches("Project context pack:").count(), 1);
    }

    #[test]
    fn codex_rate_limits_read_from_rollout_jsonl() {
        let root = std::env::temp_dir().join(format!("chat-codex-rl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let day = root.join("sessions/2026/11/27");
        std::fs::create_dir_all(&day).unwrap();
        let line = serde_json::json!({
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "rate_limits": {
                    "primary": { "used_percent": 18.0, "window_minutes": 10080, "resets_at": 1796288290 },
                    "secondary": { "used_percent": 85.0, "window_minutes": 300, "resets_at": 1796000000 }
                }
            }
        });
        std::fs::write(day.join("rollout-2026-11-27.jsonl"), format!("{line}\n")).unwrap();
        let limits = latest_codex_rate_limits_in(&root);
        assert_eq!(limits.len(), 2);
        assert_eq!(limits[0].window, "seven_day");
        assert_eq!(limits[0].used, Some(18.0));
        assert_eq!(limits[0].status, LimitStatus::Allowed);
        assert_eq!(limits[1].window, "five_hour");
        assert_eq!(limits[1].used, Some(85.0));
        assert_eq!(limits[1].status, LimitStatus::Warning);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prompt_extracts_images_and_cleans_paths_when_images_enabled() {
        let dir = std::env::temp_dir().join(format!("chat-prompt-images-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jpg_path = dir.join("one.jpg");
        let png_path = dir.join("two.png");
        std::fs::write(&jpg_path, b"fake-jpeg").unwrap();
        std::fs::write(&png_path, b"fake-png").unwrap();

        let input = format!(
            "Compare\n\n[Image 1]: @{}\n[Image 2]: @{}",
            jpg_path.display(),
            png_path.display()
        );
        let blocks = prompt_with_dir(input.clone(), true, &dir);
        assert_eq!(blocks.len(), 3);
        match &blocks[0] {
            ContentBlock::Text(text) => assert_eq!(text.text, "Compare\n\n[Image 1]\n[Image 2]"),
            other => panic!("expected text block first, got {other:?}"),
        }
        match &blocks[1] {
            ContentBlock::Image(img) => assert_eq!(img.mime_type, "image/jpeg"),
            other => panic!("expected jpeg image block, got {other:?}"),
        }
        match &blocks[2] {
            ContentBlock::Image(img) => assert_eq!(img.mime_type, "image/png"),
            other => panic!("expected png image block, got {other:?}"),
        }

        let bare_input = format!("See @{} for details", jpg_path.display());
        let bare_blocks = prompt_with_dir(bare_input, true, &dir);
        assert_eq!(bare_blocks.len(), 2);
        match &bare_blocks[0] {
            ContentBlock::Text(text) => assert_eq!(text.text, "See [Image 1] for details"),
            other => panic!("expected text block, got {other:?}"),
        }

        let disabled_blocks = prompt_with_dir(input.clone(), false, &dir);
        assert_eq!(disabled_blocks.len(), 1);
        match &disabled_blocks[0] {
            ContentBlock::Text(text) => assert_eq!(text.text, input),
            other => panic!("expected untouched text block, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_block_handles_uppercase_extensions_and_enforces_size_cap() {
        let dir = std::env::temp_dir().join(format!("chat-image-block-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        for (filename, expected_mime) in [
            ("shot.PNG", "image/png"),
            ("photo.JPG", "image/jpeg"),
            ("photo.JPEG", "image/jpeg"),
            ("anim.GIF", "image/gif"),
            ("pic.WEBP", "image/webp"),
        ] {
            let p = dir.join(filename);
            std::fs::write(&p, b"img-bytes").unwrap();
            match image_block(&p) {
                Some(ContentBlock::Image(img)) => assert_eq!(img.mime_type, expected_mime),
                other => panic!("expected image block for {filename}, got {other:?}"),
            }
        }

        let oversized = dir.join("huge.png");
        let f = std::fs::File::create(&oversized).unwrap();
        f.set_len(MAX_IMAGE_ATTACH_BYTES + 1).unwrap();
        assert!(image_block(&oversized).is_none(), "images over 10 MiB must be rejected");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_mode_wraps_outgoing_prompt_only_when_enabled() {
        let plain = apply_plan_mode_prompt("inspect Cargo.toml".into(), false);
        assert_eq!(plain, "inspect Cargo.toml");

        let wrapped = apply_plan_mode_prompt("inspect Cargo.toml".into(), true);
        assert!(wrapped.starts_with("[PLAN MODE — READ-ONLY]"));
        assert!(wrapped.contains("Do NOT edit, write, create, delete, or move files"));
        assert!(wrapped.ends_with("\n\ninspect Cargo.toml"));
    }

    #[test]
    fn build_mcp_servers_routes_external_through_proxy_and_respects_disabled() {
        let revisit = Some((PathBuf::from("python3"), vec!["server.py".into()]));

        // Disabled revisit server is omitted even with mcp_proxy enabled.
        let disabled_opts = LaunchOptions {
            mcp_proxy: true,
            disabled_mcp_servers: vec![crate::revisit::SERVER_NAME.to_string()],
            ..Default::default()
        };
        let servers = build_mcp_servers(None, revisit.clone(), &disabled_opts);
        assert!(servers.is_empty());

        // Enabled mcp_proxy routes revisit through current_exe with --mcp-proxy flag.
        let proxy_opts = LaunchOptions {
            mcp_proxy: true,
            ..Default::default()
        };
        let servers = build_mcp_servers(None, revisit.clone(), &proxy_opts);
        assert_eq!(servers.len(), 1);
        match &servers[0] {
            McpServer::Stdio(stdio) => {
                assert_eq!(stdio.name, "mcp-proxy");
                assert_eq!(stdio.args, vec![crate::mcp_proxy::FLAG.to_string()]);
                assert_eq!(stdio.env.len(), 1);
                assert_eq!(stdio.env[0].name, crate::mcp_proxy::CONFIG_ENV);
                assert!(stdio.env[0].value.contains(crate::revisit::SERVER_NAME));
            }
            other => panic!("expected Stdio mcp-proxy, got {other:?}"),
        }

        // Without mcp_proxy, revisit is attached directly.
        let direct_opts = LaunchOptions::default();
        let servers = build_mcp_servers(None, revisit, &direct_opts);
        assert_eq!(servers.len(), 1);
        match &servers[0] {
            McpServer::Stdio(stdio) => {
                assert_eq!(stdio.name, crate::revisit::SERVER_NAME);
            }
            other => panic!("expected direct Stdio server, got {other:?}"),
        }
    }

    #[test]
    fn build_mcp_servers_sets_spill_firewall_env_when_disabled() {
        let revisit = Some((
            PathBuf::from("/usr/bin/python3"),
            vec!["revisit.py".to_string()],
        ));
        let opts = LaunchOptions {
            mcp_proxy: true,
            disable_spill_firewall: true,
            ..Default::default()
        };
        let servers = build_mcp_servers(None, revisit, &opts);
        assert_eq!(servers.len(), 1);
        match &servers[0] {
            McpServer::Stdio(stdio) => {
                assert_eq!(stdio.name, "mcp-proxy");
                assert!(stdio
                    .env
                    .iter()
                    .any(|e| e.name == "CHAT_SPILL_FIREWALL" && e.value == "0"));
            }
            other => panic!("expected Stdio mcp-proxy, got {other:?}"),
        }
    }
}
