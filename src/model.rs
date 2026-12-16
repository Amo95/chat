//! Projects, threads and what a thread has gathered from its agent. A thread is
//! a fold over the agent's events; every panel reads from it.
use crate::agent::{Answer, Command, Question, QuestionKind, Reply, Event, Failure, FileDiff, History, Kind, Role, Setting, Status, SteerOutcome, Step, Stop, Tokens, TurnUsage};
use serde::{Deserialize, Serialize};
use futures::channel::mpsc::UnboundedSender;
use gpui::{SharedString, Task};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::Rc,
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThreadState {
    /// Nothing asked yet, or the last turn was stopped.
    Idle,
    Running,
    /// The agent is waiting on a permission answer or on its questions.
    Waiting,
    Done,
    Failed,
}
impl ThreadState {
    pub fn busy(self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkMode {
    #[default]
    Build,
    Plan,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellExecution {
    pub id: u64,
    pub command: String,
    pub cwd: PathBuf,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub attached_to_agent: bool,
    #[serde(default)]
    pub consumed: bool,
    #[serde(default)]
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnFileStat {
    pub path: PathBuf,
    pub adds: u64,
    pub dels: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnDiffSummary {
    /// Index in `Thread::blocks` of the `Block::User` that started this turn.
    pub turn_block: usize,
    #[serde(default)]
    pub pre_tree: Option<String>,
    #[serde(default)]
    pub post_tree: Option<String>,
    #[serde(default)]
    pub files: Vec<TurnFileStat>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub title: String,
    pub kind: Kind,
    pub status: Status,
    pub diffs: Vec<FileDiff>,
    pub output: String,
    /// Files the call read or touched.
    #[serde(default)]
    pub locations: Vec<PathBuf>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Permission {
    pub id: u64,
    pub title: String,
    pub answers: Vec<Answer>,
    /// The answer given, by name; `None` while the agent waits.
    pub chosen: Option<String>,
    /// The tool call it's about, by id.
    #[serde(default)]
    pub tool: String,
}

impl Permission {
    /// Whether the answer given let the call go ahead; `None` while waiting or dismissed.
    pub fn allowed(&self) -> Option<bool> {
        let chosen = self.chosen.as_ref()?;
        if chosen == "Blocked (Plan)" {
            return Some(false);
        }
        self.answers.iter().find(|a| &a.name == chosen).map(|a| a.allow)
    }
}

/// One finished turn, as the dashboard counts it. Kept on the thread until the
/// next save writes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnRecord {
    pub started_at: i64,
    pub ended_at: i64,
    pub tokens: Tokens,
    /// By model, when the agent says; else all under the thread's model.
    pub models: Vec<(String, Tokens)>,
    pub cost: f64,
    pub currency: Option<String>,
    /// Tool calls by kind: (kind, calls, denied).
    pub tools: Vec<(String, u32, u32)>,
    pub adds: u64,
    pub dels: u64,
    pub files: u64,
    pub allowed: u32,
    pub denied: u32,
    /// How it ended: `finished`, `cancelled`, `refused`, `limit`, `failed`, `interrupted`.
    pub stop: &'static str,
    /// Rebuilt from a thread saved before turns were counted: no tokens, and
    /// a share of the thread's cost rather than the turn's own.
    pub rebuilt: bool,
    /// Context window tokens reported when this turn closed, when available.
    pub context_used: Option<u64>,
}

/// Count what a turn's blocks did into `record`: tool calls by kind, the
/// lines and files its finished edits changed, and permission answers.
pub fn tally(turn: &[Block], record: &mut TurnRecord) {
    let kind_of = |id: &str| {
        turn.iter().find_map(|b| match b {
            Block::Tool(t) if t.id == id => Some(t.kind),
            _ => None,
        })
    };
    let mut bump = |name: &str, calls: u32, denied: u32| match record.tools.iter_mut().find(|t| t.0 == name) {
        Some(t) => {
            t.1 += calls;
            t.2 += denied;
        }
        None => record.tools.push((name.to_string(), calls, denied)),
    };
    let (mut adds, mut dels, mut allowed, mut denied) = (0, 0, 0, 0);
    let mut files: Vec<&Path> = Vec::new();
    for block in turn {
        match block {
            Block::Tool(t) => {
                bump(kind_name(t.kind), 1, 0);
                if t.status == Status::Done {
                    for d in &t.diffs {
                        let (a, r) = count(d.old.as_deref().unwrap_or(""), &d.new);
                        adds += a as u64;
                        dels += r as u64;
                        if !files.contains(&d.path.as_path()) {
                            files.push(&d.path);
                        }
                    }
                }
            }
            Block::Permission(p) => match p.allowed() {
                Some(true) => allowed += 1,
                Some(false) => {
                    denied += 1;
                    // Permissions saved before they named their call can't say which tool.
                    if let Some(kind) = kind_of(&p.tool) {
                        bump(kind_name(kind), 0, 1);
                    }
                }
                None => {}
            },
            _ => {}
        }
    }
    record.tools.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    record.adds += adds;
    record.dels += dels;
    record.files += files.len() as u64;
    record.allowed += allowed;
    record.denied += denied;
}

/// Clean an agent-supplied session title, rejecting raw handoff wrappers or
/// digest headers when the agent echoes a prepended handoff prompt.
pub(crate) fn sanitize_agent_title(raw: &str) -> Option<String> {
    let mut scope = raw;
    if let Some((_, after)) = scope.rsplit_once("Next task:") {
        scope = after;
    }
    if let Some((_, after)) = scope.rsplit_once("</handoff>") {
        scope = after;
    }
    if let Some((_, after)) = scope.rsplit_once("</shell_output>") {
        scope = after;
    }
    for line in scope.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let internal_tag = lower.starts_with("<handoff")
            || lower.starts_with("</handoff")
            || lower.starts_with("<system")
            || lower.starts_with("</system")
            || lower.starts_with("<context")
            || lower.starts_with("</context")
            || lower.starts_with("<user_request")
            || lower.starts_with("</user_request")
            || lower.starts_with("<shell_output")
            || lower.starts_with("</shell_output");
        let digest_header = trimmed.starts_with("Continuing from thread \"")
            || trimmed == "## Working Memory"
            || trimmed == "Project context:";
        if internal_tag || digest_header {
            continue;
        }
        return Some(trimmed.replace('\t', " "));
    }
    None
}

/// How a tool call's kind is named in stats.
pub fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Read => "Read",
        Kind::Edit => "Edit",
        Kind::Delete => "Delete",
        Kind::Move => "Move",
        Kind::Search => "Search",
        Kind::Execute => "Run",
        Kind::Think => "Think",
        Kind::Fetch => "Fetch",
        Kind::Other => "Other",
    }
}

/// Questions the agent asked, with what's been picked so far.
#[derive(Clone, Serialize, Deserialize)]
pub struct Ask {
    pub id: u64,
    pub message: String,
    pub questions: Vec<Question>,
    /// What's picked so far, by field; text fields are read from their inputs.
    pub picks: std::collections::BTreeMap<String, Vec<String>>,
    /// `None` while the agent waits.
    pub outcome: Option<AskOutcome>,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum AskOutcome {
    /// Each answered question, by its label, and the answer as shown.
    Answered(Vec<(String, String)>),
    Skipped,
    Dismissed,
}

impl Ask {
    /// How a question is named in its answer: its label, else its prompt, else its key.
    pub fn label(question: &Question) -> String {
        question.title.clone().or_else(|| question.prompt.clone()).unwrap_or_else(|| question.field.clone())
    }
    /// Tap a choice: picks it for a one-of question (tapping it again clears
    /// it), toggles it for a many-of one.
    pub fn toggle(&mut self, field: &str, value: &str) {
        let Some(question) = self.questions.iter().find(|q| q.field == field) else { return };
        let picks = self.picks.entry(field.to_string()).or_default();
        let had = picks.iter().any(|p| p == value);
        match question.kind {
            QuestionKind::Multi(_) => {
                if had {
                    picks.retain(|p| p != value);
                } else {
                    picks.push(value.to_string());
                }
            }
            _ => {
                picks.clear();
                if !had {
                    picks.push(value.to_string());
                }
            }
        }
    }
    /// The replies to send, given what's typed in each text field; `Err`
    /// names a required question left blank or a number that isn't one.
    pub fn replies(&self, typed: impl Fn(&str) -> String) -> Result<Vec<(String, Reply)>, String> {
        let mut replies = Vec::new();
        for q in &self.questions {
            let picks = self.picks.get(&q.field).cloned().unwrap_or_default();
            let reply = match &q.kind {
                QuestionKind::Single(_) => picks.into_iter().next().map(Reply::Text),
                QuestionKind::Multi(_) => (!picks.is_empty()).then_some(Reply::Picks(picks)),
                QuestionKind::Yes => picks.first().map(|p| Reply::Yes(p == "true")),
                QuestionKind::Text => Some(typed(&q.field).trim().to_string()).filter(|t| !t.is_empty()).map(Reply::Text),
                QuestionKind::Number { integer } => {
                    let text = typed(&q.field).trim().to_string();
                    if text.is_empty() {
                        None
                    } else if *integer {
                        Some(Reply::Integer(text.parse().map_err(|_| format!("{} needs a whole number", Self::label(q)))?))
                    } else {
                        Some(Reply::Number(text.parse().map_err(|_| format!("{} needs a number", Self::label(q)))?))
                    }
                }
            };
            match reply {
                Some(reply) => replies.push((q.field.clone(), reply)),
                None if q.required => return Err(format!("{} needs an answer", Self::label(q))),
                None => {}
            }
        }
        Ok(replies)
    }
    /// The answers as they read in the transcript once sent.
    pub fn shown(&self, replies: &[(String, Reply)]) -> Vec<(String, String)> {
        replies
            .iter()
            .filter_map(|(field, reply)| {
                let q = self.questions.iter().find(|q| &q.field == field)?;
                let name = |v: &String| match &q.kind {
                    QuestionKind::Single(c) | QuestionKind::Multi(c) => c.iter().find(|c| &c.value == v).map_or(v.clone(), |c| c.label.clone()),
                    _ => v.clone(),
                };
                let text = match reply {
                    Reply::Text(t) => name(t),
                    Reply::Picks(p) => p.iter().map(name).collect::<Vec<_>>().join(", "),
                    Reply::Yes(y) => if *y { "Yes" } else { "No" }.into(),
                    Reply::Integer(n) => n.to_string(),
                    Reply::Number(n) => n.to_string(),
                };
                Some((Self::label(q), text))
            })
            .collect()
    }
}

/// Milliseconds since the Unix epoch, by the wall clock.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// What the user sent, and when. Threads saved before messages carried a time
/// stored just the text, so either form reads back.
#[derive(Clone, Serialize, Deserialize)]
#[serde(from = "SavedMessage")]
pub struct Message {
    pub text: SharedString,
    /// `None` for messages from before times were kept.
    pub at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedMessage {
    Text(SharedString),
    Timed { text: SharedString, at: Option<i64> },
}

impl From<SavedMessage> for Message {
    fn from(saved: SavedMessage) -> Self {
        match saved {
            SavedMessage::Text(text) => Self { text, at: None },
            SavedMessage::Timed { text, at } => Self { text, at },
        }
    }
}

impl Message {
    pub fn now(text: impl Into<SharedString>) -> Self {
        Self { text: text.into(), at: Some(now_ms()) }
    }
}

/// Notices that mark a turn cut off before the agent finished.
const STOPPED: &str = "Stopped";
const INTERRUPTED: &str = "Interrupted when Chat closed.";

#[derive(Clone, Serialize, Deserialize)]
pub enum Block {
    User(Message),
    /// Agent prose, grown chunk by chunk.
    Text(String),
    Thought(String),
    Tool(ToolCall),
    Permission(Permission),
    Ask(Ask),
    /// Something the app has to say: a stop, a failure.
    Notice(String),
    /// The agent isn't signed in, with the command that signs it in when there is one.
    SignIn { agent: String, command: Option<String> },
    /// The close of an agent turn: when it ended and how long the agent worked.
    TurnEnded { at: i64, worked_ms: u64 },
    /// The thread moved to another agent. `brief` is the digest of everything
    /// above, sent ahead of the next message so the new agent can pick up.
    Handoff {
        from: String,
        to: String,
        at: i64,
        brief: String,
        /// The session `from` left behind. Switching back to `from` resumes it,
        /// and Undo restores it.
        #[serde(default)]
        session: Option<String>,
        /// The setting choices `from` had when it left.
        #[serde(default)]
        picks: Vec<(String, String)>,
        /// `to` resumes its own earlier session, so `brief` covers only what
        /// happened since it last had the thread.
        #[serde(default)]
        delta: bool,
        /// `brief` is a note `from` wrote for `to`, not the automatic digest.
        #[serde(default)]
        note: bool,
    },
    /// Inline shell command run directly by the user from the composer (`!cmd`).
    Shell(ShellExecution),
}

/// The live connection behind a thread. Dropping it stops the agent process.
pub struct Session {
    /// Identifies one connection attempt, so late events from a dropped
    /// provider session cannot mutate a newly handed-off thread.
    pub generation: u64,
    pub commands: UnboundedSender<Command>,
    pub _driver: Task<()>,
    pub _listener: Task<()>,
}

pub struct Thread {
    pub id: usize,
    pub title: SharedString,
    pub state: ThreadState,
    /// Finished while not being looked at, and not opened since.
    pub unread: bool,
    pub blocks: Vec<Block>,
    /// Index into the configured agents.
    pub agent: usize,
    /// Canonical skill paths excluded when this thread was created. This is a
    /// snapshot: later project-default changes must not alter old sessions.
    pub disabled_skills: Vec<PathBuf>,
    pub session: Option<Session>,
    /// The session has opened; until then prompts wait in the channel.
    pub ready: bool,
    pub supports_steering: bool,
    /// Model, effort, mode: whatever the agent lets the user change mid-thread.
    pub settings: Vec<Setting>,
    pub plan: Vec<(Step, String)>,
    /// Context window use in tokens: used, size.
    pub usage: Option<(u64, u64)>,
    /// What the session has cost so far, and in what currency, when the agent says.
    pub cost: Option<(f64, String)>,
    /// The slash commands the agent offers: name and description.
    pub commands: Vec<(String, String)>,
    /// Why the connection is down, when it wasn't closed on purpose. Kept apart
    /// from the transcript: it is about the session, not the conversation.
    pub problem: Option<String>,
    /// The agent's id for this thread's session, to reopen it after a restart.
    pub session_id: Option<String>,
    /// Setting choices (id, value) to put back once a reopened session is ready,
    /// so a thread keeps the model it was switched to.
    pub picks: Vec<(String, String)>,
    /// Worktrees the agent said it works in, by the project folder each belongs to.
    pub worktrees: std::collections::BTreeMap<PathBuf, PathBuf>,
    /// What each setting was when the session opened: the agent's defaults.
    pub defaults: Vec<(String, String)>,
    /// Index of the current turn's first block. Steering adds user blocks
    /// inside the turn, so the last user block no longer marks its start.
    turn_start: usize,
    /// When the running turn began, to tell how long it worked once it ends.
    /// Saved, so a turn cut off by quitting can still say how long it ran.
    pub turn_began: Option<i64>,
    /// When the running turn entered `Waiting` on a permission or question, if waiting now.
    waiting_since: Option<i64>,
    /// Accumulated milliseconds spent waiting on user responses during the running turn.
    turn_waited_ms: u64,
    /// When the first message was sent, in ms since the epoch. Saved, so the
    /// list can sort without reading the transcript.
    pub created_at: Option<i64>,
    /// When a message was last sent or a turn last ended. Saved, like `created_at`.
    pub active_at: Option<i64>,
    /// When the thread was pinned to the sidebar's Pinned section, in ms since the epoch.
    pub pinned_at: Option<i64>,
    /// The folder the agent runs in, when it differs from the project path. Saved.
    pub cwd: Option<PathBuf>,
    /// An import is replaying history, until the agent is ready. Not saved.
    pub importing: bool,
    /// Show the import reminder until the next prompt. Not saved.
    pub import_hint: bool,
    /// The agent's id of the replayed prompt being built, to join its parts.
    replay_message: Option<String>,
    /// Its row in the database, once saved.
    pub stored: Option<i64>,
    /// Saved, but its blocks not read back yet: they're read when it's opened.
    pub unloaded: bool,
    /// A hash of each block as last saved, so a save writes only what changed.
    pub saved: Vec<u64>,
    /// One steer awaits a reply before the next follow-up can be dispatched.
    pending_steer: Option<(usize, QueuedMessage)>,
    pub queued: VecDeque<QueuedMessage>,
    /// A switch to another agent waiting for the current turn or note to end.
    /// Follow-ups stay queued meanwhile, and go to the next agent.
    pub switch: Option<PendingSwitch>,
    /// What the running turn has spent so far, as the agent reports it.
    turn_spent: Option<TurnUsage>,
    turn_cost: f64,
    /// Finished turns not yet saved to the stats.
    pub finished: Vec<TurnRecord>,
    /// All finished turns for this thread (loaded from disk + recorded live),
    /// kept in memory for the Context analytics panel.
    pub turn_history: Vec<TurnRecord>,
    /// Latest context audit snapshot computed before saving, persisted to `context_audits`.
    pub latest_audit: Option<ContextAuditSnapshot>,
    /// The full audit is expensive: it walks the transcript and may inspect files.
    /// Keep it with its source thread, not the UI render path.
    audit_cache: RefCell<Option<(u64, Rc<ContextAudit>)>>,
    /// Cached `Thread::changes()` keyed by `(transcript_revision, blocks.len(), done_diff_count)`.
    changes_cache: RefCell<Option<((u64, usize, usize), Vec<Change>)>>,
    /// `transcript_revision` when `saved` block hashes were last synced by `Store::plan`.
    pub(crate) saved_revision: Option<u64>,
    /// Per-turn git tree checkpoints recorded as `(block_index, git_tree_sha)`.
    pub(crate) turn_checkpoints: Vec<(usize, String)>,
    /// Build (full tools) vs Plan (read-only) composer/session mode.
    pub work_mode: WorkMode,
    /// Pre-Plan `Role::Mode` choice id remembered so toggling back to Build restores it.
    pub build_mode_choice: Option<String>,
    /// Per-turn modified-file diff summaries indexed by `turn_block`.
    pub turn_diffs: Vec<TurnDiffSummary>,
    /// Compacted context injected on the first prompt of a newly forked or truncated thread.
    pub pending_fork_context: Option<String>,
    /// Set by `truncate_to_turn` so the next `Store::plan` trims stale `turns` rows in SQLite.
    pub(crate) turns_trimmed: bool,
    /// Session-only toggle: auto-approve all permission prompts in this thread.
    pub allow_all_permissions: bool,
    /// Changes whenever transcript-derived UI needs a new row plan.
    transcript_revision: Cell<u64>,
}

/// A switch to another agent, or a handoff to a fresh thread, that waits on
/// the running turn or on the note the current agent writes first. Not saved:
/// a restart drops it.
pub struct PendingSwitch {
    pub agent: usize,
    pub to: String,
    pub fresh_thread: bool,
    pub note: NoteStage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteStage {
    /// Hand off with the automatic digest.
    None,
    /// Ask the current agent for a note once its turn ends.
    Wanted,
    /// The current agent is writing the note; its turn starts at this block.
    Writing(usize),
}

/// Gives each queued message an id that survives the queue moving under it.
static NEXT_QUEUED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct QueuedMessage {
    /// Stable while the message waits, so edits and moves find it even after
    /// messages ahead of it were sent.
    pub id: u64,
    pub shown: SharedString,
    prompt: String,
    steer: bool,
    /// Held back while the user edits it, so it isn't sent half changed.
    pub editing: bool,
}

impl QueuedMessage {
    fn new(shown: SharedString, prompt: String, steer: bool) -> Self {
        let id = NEXT_QUEUED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self { id, shown, prompt, steer, editing: false }
    }

    pub fn prepend_handoff(&mut self, brief: &str) {
        self.prompt = format!("{brief}\n\nNext task:\n{}", self.prompt);
        self.steer = false;
    }
}

/// A file's net change across a thread: its text before the first edit and after the last.
#[derive(Clone)]
pub struct Change {
    pub path: PathBuf,
    pub old: Option<String>,
    pub new: String,
    pub adds: usize,
    pub dels: usize,
}

/// A thread's title until something names it.
const NEW_THREAD_TITLE: &str = "New thread";

impl Thread {
    pub fn new(id: usize, agent: usize) -> Self {
        Self::with_disabled_skills(id, agent, Vec::new())
    }

    pub fn with_disabled_skills(
        id: usize,
        agent: usize,
        mut disabled_skills: Vec<PathBuf>,
    ) -> Self {
        disabled_skills.sort();
        disabled_skills.dedup();
        Self {
            id,
            title: NEW_THREAD_TITLE.into(),
            state: ThreadState::Idle,
            unread: false,
            blocks: Vec::new(),
            agent,
            disabled_skills,
            session: None,
            ready: false,
            supports_steering: false,
            settings: Vec::new(),
            plan: Vec::new(),
            usage: None,
            cost: None,
            commands: Vec::new(),
            problem: None,
            session_id: None,
            picks: Vec::new(),
            worktrees: Default::default(),
            defaults: Vec::new(),
            turn_start: 0,
            turn_began: None,
            waiting_since: None,
            turn_waited_ms: 0,
            created_at: None,
            active_at: None,
            pinned_at: None,
            cwd: None,
            importing: false,
            import_hint: false,
            replay_message: None,
            stored: None,
            unloaded: false,
            saved: Vec::new(),
            pending_steer: None,
            queued: VecDeque::new(),
            switch: None,
            turn_spent: None,
            turn_cost: 0.,
            finished: Vec::new(),
            turn_history: Vec::new(),
            latest_audit: None,
            audit_cache: RefCell::new(None),
            changes_cache: RefCell::new(None),
            saved_revision: None,
            turn_checkpoints: Vec::new(),
            work_mode: WorkMode::Build,
            build_mode_choice: None,
            turn_diffs: Vec::new(),
            pending_fork_context: None,
            turns_trimmed: false,
            allow_all_permissions: false,
            transcript_revision: Cell::new(0),
        }
    }
    pub fn is_pinned(&self) -> bool {
        self.pinned_at.is_some()
    }

    /// Drop the derived context audit after any transcript or usage mutation.
    /// Persistence deliberately does not call this: saving consumes the cache.
    pub fn invalidate_context_audit(&self) {
        self.audit_cache.borrow_mut().take();
        self.invalidate_transcript();
    }
    /// Invalidate transcript presentation without discarding unrelated analysis.
    pub fn invalidate_transcript(&self) {
        self.transcript_revision
            .set(self.transcript_revision.get().wrapping_add(1));
    }
    /// Monotonic source version for cached transcript presentation data.
    pub fn transcript_revision(&self) -> u64 {
        self.transcript_revision.get()
    }
    pub fn send(&self, command: Command) {
        if let Some(session) = &self.session {
            let _ = session.commands.unbounded_send(command);
        }
    }
    /// Nothing said in it yet: a new thread. One saved but not read back
    /// has blocks, they just aren't here.
    pub fn is_blank(&self) -> bool {
        !self.unloaded && self.blocks.is_empty()
    }
    /// Blocks only Chat has (handoff markers, shell runs): an agent can't replay them.
    pub fn has_chat_only_blocks(&self) -> bool {
        self.blocks.iter().any(|b| matches!(b, Block::Handoff { .. } | Block::Shell(_)))
    }
    pub fn notice(&mut self, text: impl Into<String>) {
        self.invalidate_context_audit();
        self.blocks.push(Block::Notice(text.into()));
    }
    fn prompt(&mut self, shown: impl Into<SharedString>, mut prompt: String) {
        if let Some(brief) = self.pending_brief() {
            prompt = format!("{brief}\n\n{prompt}");
        } else if let Some(fork_ctx) = self.pending_fork_context.take() {
            prompt = format!("{fork_ctx}\n\n{prompt}");
        }
        self.import_hint = false;
        self.turn_start = self.blocks.len();
        self.blocks.push(Block::User(Message::now(shown)));
        let now = now_ms();
        self.turn_began = Some(now);
        self.waiting_since = None;
        self.turn_waited_ms = 0;
        self.mark_active(now);
        self.state = ThreadState::Running;
        self.send(Command::Prompt(prompt));
    }

    pub fn is_active(&self) -> bool {
        self.state.busy() || self.pending_steer.is_some()
    }

    /// A handoff must leave the current provider with no running work. Queued
    /// follow-ups are fine: they go to the next agent after the digest. The
    /// transcript must already be loaded, because its digest is built from the
    /// in-memory blocks rather than a partial saved summary.
    pub fn can_hand_off(&self) -> bool {
        !self.unloaded && !self.blocks.is_empty() && !self.is_active()
    }

    /// A pending switch whose running turn has ended: the next step, a note
    /// request or the handoff itself, can go ahead.
    pub fn switch_due(&self) -> bool {
        self.switch.is_some() && self.can_hand_off()
    }

    /// Ask the current agent for a note to the next one. Its reply is the
    /// note. Returns the block the note turn starts at.
    pub fn request_note(&mut self, to: &str) -> usize {
        let start = self.blocks.len();
        let to = clip(to, 100);
        self.prompt(
            format!("Write a handoff note for {to}"),
            format!(
                "{to} takes over this thread next and hasn't seen any of it. Write a handoff note for it. \
                 Cover what the user wants, what you did and why, the current state (what works, what is \
                 broken, what you verified and how), decisions and constraints the user gave, anything \
                 still undecided, and the next concrete steps. Name files, functions, and commands. Keep it \
                 under 600 words. Don't use tools or change anything; reply with the note only."
            ),
        );
        start
    }

    /// Ask the current agent for a handoff note before opening a fresh thread.
    /// Returns the block the note turn starts at.
    pub fn request_fresh_note(&mut self) -> usize {
        let start = self.blocks.len();
        self.prompt(
            "Write a handoff note for a fresh thread".to_string(),
            "A fresh session takes over this work next in a new thread and hasn't seen any of this conversation. \
             Write a handoff note for it. Cover what the user wants, what you did and why, the current state \
             (what works, what is broken, what you verified and how), decisions and constraints the user gave, \
             anything still undecided, and the next concrete steps. Name files, functions, and commands. Keep it \
             under 600 words. Don't use tools or change anything; reply with the note only."
                .to_string(),
        );
        start
    }

    /// The note the turn from `start` wrote, if it finished with one.
    pub fn take_note(&self, start: usize) -> Option<String> {
        if self.state != ThreadState::Done || self.interrupted() {
            return None;
        }
        let note = self
            .blocks
            .get(start..)?
            .iter()
            .filter_map(|b| match b {
                Block::Text(text) => Some(text.trim()),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        (!note.is_empty()).then_some(note)
    }

    /// Move an inactive, loaded thread to another agent. The live session does
    /// not travel. If `to` had this thread before, it resumes the session it
    /// left and gets a digest of only what happened since. Otherwise it opens
    /// a fresh session and gets one bounded digest of the whole thread. The
    /// digest goes with its first successful prompt.
    ///
    /// `picks` are the setting choices to open a fresh session with. A resumed
    /// session gets the choices it had when it left instead.
    ///
    /// Returns `false` without mutation if the thread still has work pending.
    #[cfg(test)]
    pub fn hand_off(
        &mut self,
        agent: usize,
        from: &str,
        to: &str,
        picks: Vec<(String, String)>,
    ) -> bool {
        self.hand_off_with(agent, from, to, picks, None)
    }

    /// `hand_off`, with a note `from` wrote for `to` in place of the digest.
    pub fn hand_off_with(
        &mut self,
        agent: usize,
        from: &str,
        to: &str,
        picks: Vec<(String, String)>,
        note: Option<String>,
    ) -> bool {
        if !self.can_hand_off() {
            return false;
        }
        self.switch = None;

        let resume = self.blocks.iter().enumerate().rev().find_map(|(i, block)| match block {
            Block::Handoff { from: left, session: Some(session), picks, .. } if left == to => {
                Some((i, session.clone(), picks.clone()))
            }
            _ => None,
        });
        let brief = match (&note, &resume) {
            (Some(note), _) => note_brief(note, from, to, resume.is_some()),
            (None, Some((i, ..))) => delta_brief(&self.blocks[i + 1..], &self.plan, from, to),
            (None, None) => brief(&self.blocks, &self.plan, from, to),
        };
        let leaving_picks = self.current_picks();
        self.blocks.push(Block::Handoff {
            from: from.into(),
            to: to.into(),
            at: now_ms(),
            brief,
            session: self.session_id.take(),
            picks: leaving_picks,
            delta: resume.is_some(),
            note: note.is_some(),
        });
        let (session_id, picks) = match resume {
            Some((_, session, kept)) => (Some(session), if kept.is_empty() { picks } else { kept }),
            None => (None, picks),
        };
        self.agent = agent;
        self.reset_provider(session_id, picks);
        true
    }

    /// Drop the live transport and provider-specific metadata, so the next
    /// connect starts from `session_id` and `picks` alone.
    fn reset_provider(&mut self, session_id: Option<String>, picks: Vec<(String, String)>) {
        self.session = None;
        self.session_id = session_id;
        self.ready = false;
        self.supports_steering = false;
        self.settings.clear();
        self.defaults.clear();
        self.commands.clear();
        self.picks = picks;
        self.usage = None;
        self.cost = None;
        self.problem = None;
        self.state = ThreadState::Idle;
        self.turn_start = self.blocks.len();
        self.turn_began = None;
        self.waiting_since = None;
        self.turn_waited_ms = 0;
        self.turn_spent = None;
        self.turn_cost = 0.;
        self.invalidate_context_audit();
    }

    /// The agent the latest handoff came from, while it can still be undone:
    /// nothing has been said since and no work is pending.
    pub fn undoable_hand_off(&self) -> Option<&str> {
        if self.is_active() || !self.queued.is_empty() {
            return None;
        }
        self.pending_handoff().map(|(i, _)| match &self.blocks[i] {
            Block::Handoff { from, .. } => from.as_str(),
            _ => unreachable!(),
        })
    }

    /// Take back the latest handoff: give the thread back to `agent`, which
    /// must be the one it came from, with the session and choices it left.
    /// What the new agent said since, such as a sign-in prompt, goes too.
    pub fn undo_hand_off(&mut self, agent: usize) -> bool {
        if self.undoable_hand_off().is_none() {
            return false;
        }
        let Some((i, _)) = self.pending_handoff() else { return false };
        let Some(Block::Handoff { session, picks, .. }) = self.blocks.drain(i..).next() else {
            return false;
        };
        self.agent = agent;
        self.reset_provider(session, picks);
        true
    }

    /// The latest handoff and its digest, while nothing has been said since.
    fn pending_handoff(&self) -> Option<(usize, &str)> {
        for (i, block) in self.blocks.iter().enumerate().rev() {
            match block {
                Block::User(_) => return None,
                Block::Handoff { brief, .. } => return Some((i, brief)),
                _ => {}
            }
        }
        None
    }

    /// The digest of the latest handoff, while nothing has been said since.
    fn pending_brief(&self) -> Option<&str> {
        self.pending_handoff().map(|(_, brief)| brief)
    }

    /// A handoff meant to resume an earlier session found it gone: swap its
    /// digest of recent turns for one of the whole thread. Returns whether
    /// there was such a digest to widen.
    fn widen_delta_brief(&mut self) -> bool {
        let Some((i, _)) = self.pending_handoff() else { return false };
        let (from, to) = match &self.blocks[i] {
            Block::Handoff { from, to, delta: true, note: false, .. } => (from.clone(), to.clone()),
            _ => return false,
        };
        let full = brief(&self.blocks[..i], &self.plan, &from, &to);
        if let Block::Handoff { brief, delta, .. } = &mut self.blocks[i] {
            *brief = full;
            *delta = false;
        }
        true
    }

    /// The first block in the currently running turn. `None` means every
    /// stored block belongs to completed or legacy history.
    pub fn active_turn_start(&self) -> Option<usize> {
        self.turn_began
            .map(|_| self.turn_start.min(self.blocks.len()))
    }

    /// The last turn was cut off, by quitting or by a stop, and nothing has
    /// been said since: the thread can be picked up where it left off.
    pub fn interrupted(&self) -> bool {
        !self.is_active()
            && self.queued.is_empty()
            && self
                .blocks
                .iter()
                .rev()
                .find(|b| !matches!(b, Block::TurnEnded { .. }))
                .is_some_and(|b| matches!(b, Block::Notice(n) if n == STOPPED || n == INTERRUPTED))
    }

    /// Send what was held back while a switch was pending.
    pub fn submit_queued(&mut self) {
        self.advance_follow_ups();
    }

    fn queued_index(&self, id: u64) -> Option<usize> {
        self.queued.iter().position(|message| message.id == id)
    }

    /// Take a message out of the queue unsent.
    pub fn remove_queued(&mut self, id: u64) -> bool {
        let Some(i) = self.queued_index(id) else { return false };
        self.queued.remove(i);
        self.invalidate_transcript();
        self.advance_follow_ups();
        true
    }

    /// Move a queued message to position `to`, counted in the queue as it is
    /// before the move. Moving to the front makes it the next one sent.
    pub fn move_queued(&mut self, id: u64, to: usize) -> bool {
        let Some(from) = self.queued_index(id) else { return false };
        let Some(message) = self.queued.remove(from) else { return false };
        let to = if to > from { to - 1 } else { to }.min(self.queued.len());
        self.queued.insert(to, message);
        self.invalidate_transcript();
        true
    }

    /// Hold a queued message for editing and return its text.
    pub fn begin_edit_queued(&mut self, id: u64) -> Option<String> {
        let i = self.queued_index(id)?;
        let message = &mut self.queued[i];
        message.editing = true;
        Some(message.prompt.clone())
    }

    /// Finish editing a queued message: `Some` replaces its text, and empty
    /// text removes it; `None` keeps it as it was. Either way it can be sent.
    pub fn finish_edit_queued(&mut self, id: u64, text: Option<String>) {
        let Some(i) = self.queued_index(id) else { return };
        match text.map(|text| text.trim().to_string()) {
            Some(text) if text.is_empty() => {
                self.queued.remove(i);
            }
            Some(text) => {
                let message = &mut self.queued[i];
                message.shown = text.clone().into();
                message.prompt = text;
                message.editing = false;
            }
            None => self.queued[i].editing = false,
        }
        self.invalidate_transcript();
        self.advance_follow_ups();
    }

    /// Send a queued message into the running turn now. Returns false, and
    /// leaves it queued, when the agent can't take a steer at the moment.
    pub fn steer_queued(&mut self, id: u64) -> bool {
        if !self.can_steer_now() {
            return false;
        }
        let Some(i) = self.queued_index(id) else { return false };
        let Some(mut message) = self.queued.remove(i) else { return false };
        message.steer = true;
        message.editing = false;
        self.invalidate_context_audit();
        self.dispatch_steer(message);
        true
    }

    pub fn submit(&mut self, shown: impl Into<SharedString>, prompt: String, steer: bool) {
        self.invalidate_context_audit();
        self.queued.push_back(QueuedMessage::new(shown.into(), prompt, steer));
        self.advance_follow_ups();
    }

    /// Queue a follow-up with steer intent ahead of ordinary queued messages,
    /// so it steers as soon as the session finishes connecting or an in-flight
    /// steer settles.
    pub fn queue_steer(&mut self, shown: impl Into<SharedString>, prompt: String) {
        self.invalidate_context_audit();
        let pos = self
            .queued
            .iter()
            .position(|message| !message.steer)
            .unwrap_or(self.queued.len());
        self.queued
            .insert(pos, QueuedMessage::new(shown.into(), prompt, true));
        self.advance_follow_ups();
    }

    /// A steer can be injected only into an already-running, ready session.
    /// Keeping this separate from `submit` lets desktop offer an explicit
    /// interrupt without changing the queued-follow-up contract used elsewhere.
    pub fn can_steer_now(&self) -> bool {
        self.state.busy() && self.ready && self.supports_steering && self.pending_steer.is_none()
    }

    /// Whether a running turn on an agent without native steering can be
    /// cancelled so a follow-up dispatches immediately.
    pub fn can_interrupt_now(&self) -> bool {
        self.state.busy() && self.ready && !self.supports_steering
    }

    /// Cancel the running turn on an agent without native steering and place
    /// this message ahead of ordinary queued work so it dispatches next.
    pub fn interrupt_now(&mut self, shown: impl Into<SharedString>, prompt: String) -> bool {
        if !self.can_interrupt_now() {
            return false;
        }
        self.invalidate_context_audit();
        let pos = self
            .queued
            .iter()
            .position(|message| !message.steer)
            .unwrap_or(self.queued.len());
        self.queued
            .insert(pos, QueuedMessage::new(shown.into(), prompt, true));
        self.send(Command::Cancel);
        true
    }

    /// Cancel the running turn on an agent without native steering and promote
    /// a queued message to run immediately when the turn ends.
    pub fn interrupt_queued(&mut self, id: u64) -> bool {
        if !self.can_interrupt_now() {
            return false;
        }
        let Some(i) = self.queued_index(id) else { return false };
        let Some(mut message) = self.queued.remove(i) else { return false };
        message.steer = true;
        message.editing = false;
        self.queued.push_front(message);
        self.invalidate_transcript();
        self.send(Command::Cancel);
        true
    }

    /// Send this follow-up to the active turn ahead of ordinary queued work.
    /// Returns false without changing the transcript or queue when the adapter
    /// cannot accept a steer at this moment.
    pub fn steer_now(&mut self, shown: impl Into<SharedString>, prompt: String) -> bool {
        if !self.can_steer_now() {
            return false;
        }
        self.invalidate_context_audit();
        self.dispatch_steer(QueuedMessage::new(shown.into(), prompt, true));
        true
    }

    fn dispatch_steer(&mut self, message: QueuedMessage) {
        let index = self.blocks.len();
        self.blocks
            .push(Block::User(Message::now(message.shown.clone())));
        self.mark_active(now_ms());
        self.send(Command::Steer(message.prompt.clone()));
        self.pending_steer = Some((index, message));
    }

    fn advance_follow_ups(&mut self) {
        // Keep the first handoff prompt queued until the replacement agent
        // has opened its session. A startup failure must leave the brief
        // available on retry.
        if self.pending_steer.is_some()
            || self.switch.is_some()
            || (!self.ready
                && (self.pending_brief().is_some()
                    || (self.blocks.is_empty() && !self.queued.is_empty())))
        {
            return;
        }
        if self.queued.front().is_some_and(|message| message.editing) {
            return;
        }
        let busy = self.state.busy();
        let can_steer = self.ready && self.supports_steering
            && self.queued.front().is_some_and(|message| message.steer);
        if busy && !can_steer {
            return;
        }
        let Some(message) = self.queued.pop_front() else { return };
        if busy {
            self.dispatch_steer(message);
        } else {
            self.prompt(message.shown, message.prompt);
        }
    }
    /// Unanswered permission requests can't be answered once a turn is over.
    fn dismiss_permissions(&mut self) {
        for block in &mut self.blocks {
            if let Block::Permission(p) = block
                && p.chosen.is_none()
            {
                p.chosen = Some("Dismissed".into());
            }
            if let Block::Ask(a) = block
                && a.outcome.is_none()
            {
                a.outcome = Some(AskOutcome::Dismissed);
            }
        }
    }
    /// Look up the tool kind for a tool call already seen in the current turn.
    pub fn tool_kind(&self, tool_id: &str) -> Option<Kind> {
        self.blocks[self.turn_start.min(self.blocks.len())..]
            .iter()
            .rev()
            .find_map(|b| match b {
                Block::Tool(t) if t.id == tool_id => Some(t.kind),
                _ => None,
            })
    }

    /// The earliest unanswered permission card in this thread, if any.
    pub fn first_pending_permission(&self) -> Option<&Permission> {
        self.blocks.iter().find_map(|b| match b {
            Block::Permission(p) if p.chosen.is_none() => Some(p),
            _ => None,
        })
    }

    /// Whether a permission or a question still waits on the user.
    pub fn awaiting_user(&self) -> bool {
        self.blocks.iter().any(|b| match b {
            Block::Permission(p) => p.chosen.is_none(),
            Block::Ask(a) => a.outcome.is_none(),
            _ => false,
        })
    }
    /// What a notification says of the turn that just ended: why it stopped
    /// when it didn't finish, else the start of the agent's last reply.
    pub fn ending_summary(&self) -> String {
        let turn = self.blocks.get(self.turn_start..).unwrap_or_default();
        let last = turn.iter().rev().find_map(|b| match b {
            Block::Text(text) if !text.trim().is_empty() => Some(Ok(text.as_str())),
            Block::Notice(notice) => Some(Err(notice.as_str())),
            Block::SignIn { .. } => Some(Err("The agent needs signing in.")),
            _ => None,
        });
        let failed = self.state == ThreadState::Failed;
        match (last, failed) {
            (Some(Ok(text)), false) => crate::notify::excerpt(text),
            (Some(Err(notice)), _) => crate::notify::excerpt(notice),
            _ if failed => self.problem.as_deref().map_or("Failed".into(), |p| crate::notify::excerpt(p)),
            _ => "Finished".into(),
        }
    }
    /// Active work duration of the running turn at `now`, excluding intervals
    /// spent waiting on user permission or question responses.
    pub fn active_turn_worked_ms_at(&self, now: i64) -> Option<u64> {
        let began = self.turn_began?;
        let elapsed = (now - began).max(0) as u64;
        let live_wait = self
            .waiting_since
            .map_or(0, |since| (now - since).max(0) as u64);
        Some(elapsed.saturating_sub(self.turn_waited_ms.saturating_add(live_wait)))
    }

    pub fn active_turn_worked_ms(&self) -> Option<u64> {
        self.active_turn_worked_ms_at(now_ms())
    }

    pub(crate) fn begin_user_wait_at(&mut self, now: i64) {
        if self.turn_began.is_some() && self.waiting_since.is_none() {
            self.waiting_since = Some(now);
        }
        self.state = ThreadState::Waiting;
    }

    /// Accumulate completed user-wait time and return to `Running` once no
    /// permission or question remains unanswered.
    pub fn resume_from_wait(&mut self) {
        self.resume_from_wait_at(now_ms());
    }

    pub(crate) fn resume_from_wait_at(&mut self, now: i64) {
        if !self.awaiting_user() {
            if let Some(since) = self.waiting_since.take() {
                self.turn_waited_ms = self
                    .turn_waited_ms
                    .saturating_add((now - since).max(0) as u64);
            }
            if self.state == ThreadState::Waiting {
                self.state = ThreadState::Running;
            }
        }
    }

    /// Close the running turn with when it ended and how long it worked.
    fn stamp_turn_at(&mut self, at: i64) {
        if let Some(worked_ms) = self.active_turn_worked_ms_at(at) {
            self.turn_began = None;
            self.waiting_since = None;
            self.turn_waited_ms = 0;
            self.blocks.push(Block::TurnEnded { at, worked_ms });
            self.mark_active(at);
        }
    }
    /// Copy the local images this turn's replies show into the images folder,
    /// so ones left in temporary places still show once those are cleared.
    fn keep_images(&mut self) {
        let start = self.turn_start.min(self.blocks.len());
        for block in &mut self.blocks[start..] {
            if let Block::Text(text) = block
                && let Some(kept) = crate::agent::keep_images(text)
            {
                *text = kept;
            }
        }
    }
    /// Note the running turn among the finished ones, with what it spent and
    /// did. Called before `stamp_turn_at`, while it still knows when it began.
    fn record_turn(&mut self, stop: &'static str, at: i64) {
        let Some(began) = self.turn_began else { return };
        let worked_ms = self.active_turn_worked_ms_at(at).unwrap_or(0);
        let started_at = at.saturating_sub(worked_ms as i64).max(began);
        let spent = self.turn_spent.take().unwrap_or_default();
        let start = self.turn_start.min(self.blocks.len());
        let mut record = TurnRecord::default();
        tally(&self.blocks[start..], &mut record);
        let mut models = spent.models;
        if models.is_empty() && spent.tokens.total() > 0 {
            let model = self.settings.iter().find(|s| s.role == Role::Model).map(|s| s.current_name().to_string());
            models.push((model.unwrap_or_else(|| "Unknown".into()), spent.tokens));
        }
        let record = TurnRecord {
            started_at,
            ended_at: at,
            tokens: spent.tokens,
            models,
            cost: std::mem::take(&mut self.turn_cost),
            currency: self.cost.as_ref().map(|c| c.1.clone()),
            stop,
            context_used: self.usage.map(|(used, _)| used),
            ..record
        };
        self.turn_history.push(record.clone());
        self.finished.push(record);
    }
    /// Drop the transcript, and what indexes into it, so an import replays it from scratch.
    pub fn reset_for_import(&mut self) {
        self.blocks.clear();
        self.turn_start = 0;
        self.replay_message = None;
        self.turn_checkpoints.clear();
        self.turn_diffs.clear();
        self.invalidate_transcript();
    }

    /// A turn that ends leaves no tool call running.
    fn settle_tools(&mut self) {
        for block in &mut self.blocks {
            if let Block::Tool(t) = block
                && matches!(t.status, Status::Pending | Status::Running)
            {
                t.status = Status::Failed;
            }
        }
    }

    pub fn apply(&mut self, event: Event) {
        // Setup can dispatch queued follow-ups, and control events may patch a
        // block in place, so those remain conservative invalidation boundaries.
        // These metadata-only events do not affect the audit and can arrive while
        // a reopened thread is being viewed or scrolled.
        let audit_neutral = matches!(
            &event,
            Event::Plan(_)
                | Event::Settings(_)
                | Event::RateLimit(_)
                | Event::Commands(_)
                | Event::Title(_)
        );
        if !audit_neutral {
            self.invalidate_context_audit();
        }
        match event {
            Event::Ready { settings, session, history, supports_steering, .. } => {
                if self.importing {
                    self.importing = false;
                    self.replay_message = None;
                    // The replay may leave calls with no final status.
                    self.settle_tools();
                    self.mark_active(now_ms());
                    // No title from the agent: name it after its first prompt.
                    if self.title == NEW_THREAD_TITLE
                        && let Some(title) = self.blocks.iter().find_map(|b| match b {
                            Block::User(m) => sanitize_agent_title(&m.text),
                            _ => None,
                        })
                    {
                        self.title = title.into();
                    }
                }
                self.ready = true;
                self.supports_steering = supports_steering;
                self.defaults = settings.iter().map(|s| (s.id.clone(), s.current.clone())).collect();
                self.settings = settings;
                self.session_id = Some(session);
                if history == History::Lost && !self.blocks.is_empty() && !self.widen_delta_brief() {
                    self.notice("The agent couldn't reopen this thread's earlier session, so it doesn't remember the turns above.");
                }
                // Put back what the thread was switched to before it was closed.
                for (id, value) in std::mem::take(&mut self.picks) {
                    let Some(setting) = self.settings.iter_mut().find(|s| s.id == id) else { continue };
                    if setting.current != value && setting.choices.iter().any(|c| c.id == value) {
                        setting.current = value.clone();
                        if let Some(session) = &self.session {
                            let _ = session.commands.unbounded_send(Command::Set { setting: id, choice: value });
                        }
                    }
                }
                if self.state.busy() || self.pending_brief().is_some() || !self.queued.is_empty() {
                    self.advance_follow_ups();
                }
            }
            Event::Text(text) => match self.blocks.last_mut() {
                Some(Block::Text(existing)) => existing.push_str(&text),
                _ => self.blocks.push(Block::Text(text)),
            },
            // Only an imported session replays prompts, and only before `Ready`.
            Event::UserText { message, text } if self.importing => match self.blocks.last_mut() {
                Some(Block::User(last)) if message.is_some() && message == self.replay_message => {
                    last.text = format!("{}{text}", last.text).into();
                }
                _ => {
                    self.turn_start = self.blocks.len();
                    self.blocks.push(Block::User(Message { text: text.into(), at: None }));
                    self.replay_message = message;
                }
            },
            Event::UserText { .. } => {}
            Event::Thought(text) => match self.blocks.last_mut() {
                Some(Block::Thought(existing)) => existing.push_str(&text),
                _ => self.blocks.push(Block::Thought(text)),
            },
            Event::Tool { id, patch } => {
                // Ids are only unique within a session, and a restored thread may
                // be on a new one; only this turn's calls can be the same call.
                let existing = self.blocks[self.turn_start..]
                    .iter_mut()
                    .rev()
                    .find_map(|b| match b {
                        Block::Tool(t) if t.id == id => Some(t),
                        _ => None,
                    });
                let tool = match existing {
                    Some(tool) => tool,
                    None => {
                        self.blocks.push(Block::Tool(ToolCall {
                            id,
                            title: String::new(),
                            kind: Kind::Other,
                            status: Status::Pending,
                            diffs: Vec::new(),
                            output: String::new(),
                            locations: Vec::new(),
                        }));
                        let Some(Block::Tool(tool)) = self.blocks.last_mut() else { unreachable!() };
                        tool
                    }
                };
                if let Some(title) = patch.title {
                    tool.title = title;
                }
                if let Some(kind) = patch.kind {
                    tool.kind = kind;
                }
                if let Some(status) = patch.status {
                    tool.status = status;
                }
                if let Some(diffs) = patch.diffs {
                    tool.diffs = diffs;
                }
                if let Some(output) = patch.output {
                    tool.output = output;
                }
                if let Some(locations) = patch.locations {
                    tool.locations = locations;
                }
            }
            Event::Plan(plan) => self.plan = plan,
            Event::Settings(settings) => self.settings = settings,
            Event::Usage { used, size, cost } => {
                self.usage = Some((used, size));
                if self.importing {
                    // Replayed spend is the past total: the baseline, not this turn's.
                    if cost.is_some() {
                        self.cost = cost;
                    }
                } else if let Some((amount, _)) = &cost {
                    // The agent reports what the session has cost in all. A
                    // reopened session may count again from nothing.
                    let before = self.cost.as_ref().map_or(0., |c| c.0);
                    self.turn_cost += if *amount >= before { amount - before } else { *amount };
                    self.cost = cost;
                }
            }
            Event::TurnUsage(spent) => self.turn_spent = Some(spent),
            // Limits are the account's, not the thread's: the workspace keeps them.
            Event::RateLimit(_) => {}
            Event::Commands(commands) => self.commands = commands,
            Event::Title(title) => {
                if let Some(clean) = sanitize_agent_title(&title) {
                    self.title = clean.into();
                }
            }
            Event::Permission { id, tool, title, answers, .. } => {
                self.blocks.push(Block::Permission(Permission { id, title, answers, chosen: None, tool }));
                self.begin_user_wait_at(now_ms());
            }
            Event::Ask { id, message, questions } => {
                self.blocks.push(Block::Ask(Ask { id, message, questions, picks: Default::default(), outcome: None }));
                self.begin_user_wait_at(now_ms());
            }
            Event::TurnEnded(result) => {
                self.keep_images();
                self.dismiss_permissions();
                let stop = match &result {
                    Ok(Stop::Finished) => "finished",
                    Ok(Stop::Cancelled) => "cancelled",
                    Ok(Stop::Refused) => "refused",
                    Ok(Stop::Limit) => "limit",
                    Err(_) => "failed",
                };
                self.state = match result {
                    Ok(Stop::Finished) => ThreadState::Done,
                    Ok(Stop::Cancelled) => {
                        self.settle_tools();
                        self.notice(STOPPED);
                        ThreadState::Idle
                    }
                    Ok(Stop::Refused) => {
                        self.notice("The agent declined to continue.");
                        ThreadState::Done
                    }
                    Ok(Stop::Limit) => {
                        self.notice("The agent hit its token or turn limit.");
                        ThreadState::Done
                    }
                    Err(failure) => {
                        self.settle_tools();
                        match failure {
                            Failure::SignedOut { agent, command } => self.blocks.push(Block::SignIn { agent, command }),
                            Failure::Other(error) => self.notice(error),
                        }
                        ThreadState::Failed
                    }
                };
                let at = now_ms();
                self.record_turn(stop, at);
                self.stamp_turn_at(at);
                self.advance_follow_ups();
            }
            Event::SteerEnded(result) => {
                let Some((index, mut message)) = self.pending_steer.take() else { return };
                match result {
                    Ok(SteerOutcome::Injected) => {}
                    Ok(SteerOutcome::PromptRequired) => {
                        self.blocks.remove(index);
                        message.steer = false;
                        self.queued.push_front(message);
                    }
                    Ok(SteerOutcome::StartedNewTurn) => {
                        self.notice("The adapter started a separate turn for this message.");
                    }
                    Ok(SteerOutcome::Failed) => self.notice("The agent could not apply the steering message."),
                    Err(error) => self.notice(format!("Steering failed: {error}")),
                }
                self.advance_follow_ups();
            }
            Event::Closed(reason) => {
                let interrupted = self.is_active() || !self.ready;
                // A failed load: a reconnect must not replay onto what's here, and a
                // thread left blank must not hold the session, so `/chat` starts over.
                if self.importing {
                    self.importing = false;
                    self.replay_message = None;
                    if self.blocks.is_empty() {
                        self.session_id = None;
                    }
                }
                self.session = None;
                self.ready = false;
                self.supports_steering = false;
                self.pending_steer = None;
                self.dismiss_permissions();
                self.settle_tools();
                let at = now_ms();
                self.record_turn("interrupted", at);
                self.stamp_turn_at(at);
                if reason.is_some() || interrupted {
                    match reason {
                        // How to sign in stays in the transcript; it outlasts the reconnect that clears a problem.
                        Some(Failure::SignedOut { agent, command }) => self.blocks.push(Block::SignIn { agent, command }),
                        Some(Failure::Other(reason)) => self.problem = Some(format!("The agent stopped: {reason}")),
                        None => self.problem = Some("The agent exited.".into()),
                    }
                    self.state = ThreadState::Failed;
                }
            }
        }
    }

    /// The choices to save: the live ones, or those still waiting to be put back.
    pub fn current_picks(&self) -> Vec<(String, String)> {
        if self.settings.is_empty() {
            return self.picks.clone();
        }
        self.settings.iter().map(|s| (s.id.clone(), s.current.clone())).collect()
    }
    /// Something happened at `at`: the thread's first time is when it began,
    /// its latest when it was last active.
    pub fn mark_active(&mut self, at: i64) {
        self.created_at.get_or_insert(at);
        self.active_at = Some(self.active_at.map_or(at, |a| a.max(at)));
    }

    /// When the thread began, in ms since the epoch: its first message sent.
    /// `None` for a thread with no times to go on.
    pub fn started(&self) -> Option<i64> {
        self.created_at
    }

    /// When anything last happened here, in ms since the epoch: now while a turn
    /// runs, else the latest message sent or turn ended. `None` for a thread
    /// with no times to go on.
    pub fn last_active(&self) -> Option<i64> {
        if self.state.busy() {
            return Some(now_ms());
        }
        self.active_at
    }

    /// Bring a thread read from disk to rest: nothing can still be running in a
    /// process that is gone. `saved_at` is when it was last written, about when
    /// the agent last did anything, so a cut-off turn's work ends there.
    pub fn settle(&mut self, saved_at: Option<i64>) {
        self.invalidate_context_audit();
        for block in &mut self.blocks {
            if let Block::Shell(s) = block {
                s.running = false;
            }
        }
        if self.state.busy() {
            self.dismiss_permissions();
            self.settle_tools();
            self.notice(INTERRUPTED);
            match saved_at {
                Some(at) => self.stamp_turn_at(at),
                None => self.turn_began = None,
            }
            self.state = ThreadState::Idle;
        }
        self.turn_began = None;
        self.waiting_since = None;
        self.turn_waited_ms = 0;
        self.turn_start = self.blocks.len();
    }

    fn done_diff_count(&self) -> usize {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Tool(t) if t.status == Status::Done => Some(t.diffs.len()),
                _ => None,
            })
            .sum()
    }

    /// Lightweight badge counts for the sidebar header: `(loaded_skills_count, context_pct)`
    /// computed from cached/O(1) fields without running `compute_context_audit`.
    pub(crate) fn side_badge_counts(&self) -> (usize, Option<u32>) {
        let (used_tokens, window_size) = self.usage.unwrap_or((0, 0));
        let pct = (window_size > 0 && used_tokens > 0).then(|| {
            ((used_tokens as f64 / window_size as f64) * 100.0)
                .min(100.0)
                .round() as u32
        });
        let loaded_skills = if let Some((_, audit)) = self.audit_cache.borrow().as_ref() {
            audit.loaded_skills.len()
        } else if let Some(snapshot) = self.latest_audit.as_ref() {
            snapshot.loaded_skills.len()
        } else {
            0
        };
        (loaded_skills, pct)
    }

    /// Every file the agent's finished edits touched, in the order first touched.
    pub fn changes(&self) -> Vec<Change> {
        let key = (self.transcript_revision(), self.blocks.len(), self.done_diff_count());
        if let Some((cached_key, cached)) = self.changes_cache.borrow().as_ref()
            && *cached_key == key
        {
            return cached.clone();
        }
        let changes = changes_in(&self.blocks);
        *self.changes_cache.borrow_mut() = Some((key, changes.clone()));
        changes
    }

    /// Completed inline shell executions whose output is attached and not yet sent to the agent.
    pub fn unconsumed_shell_outputs(&self) -> Vec<&ShellExecution> {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Shell(s) if s.attached_to_agent && !s.consumed && !s.running => Some(s),
                _ => None,
            })
            .collect()
    }

    /// Mark all completed attached shell outputs as consumed after sending them with a prompt.
    pub fn mark_shell_outputs_consumed(&mut self) {
        let mut changed = false;
        for block in &mut self.blocks {
            if let Block::Shell(s) = block
                && s.attached_to_agent
                && !s.consumed
                && !s.running
            {
                s.consumed = true;
                changed = true;
            }
        }
        if changed {
            self.invalidate_transcript();
        }
    }

    /// Half-open `[turn_block, end_exclusive)` block range for a turn starting at `Block::User`.
    pub fn turn_bounds(&self, turn_block: usize) -> Option<(usize, usize)> {
        if !matches!(self.blocks.get(turn_block), Some(Block::User(_))) {
            return None;
        }
        let end = self.blocks[turn_block + 1..]
            .iter()
            .position(|b| matches!(b, Block::User(_)))
            .map_or(self.blocks.len(), |rel| turn_block + 1 + rel);
        Some((turn_block, end))
    }

    /// Recorded per-turn git diff summary, or a fallback synthesized from finished
    /// `ToolCall::diffs` within `turn_bounds(turn_block)`.
    pub fn diff_summary_for_turn(&self, turn_block: usize) -> Option<TurnDiffSummary> {
        let (start, end) = self.turn_bounds(turn_block)?;
        if let Some(summary) = self.turn_diffs.iter().find(|d| d.turn_block == turn_block) {
            return Some(summary.clone());
        }
        let changes = changes_in(&self.blocks[start..end]);
        if changes.is_empty() {
            return None;
        }
        Some(TurnDiffSummary {
            turn_block,
            pre_tree: None,
            post_tree: None,
            files: changes
                .into_iter()
                .map(|c| TurnFileStat {
                    path: c.path,
                    adds: c.adds as u64,
                    dels: c.dels as u64,
                })
                .collect(),
        })
    }

    /// Revert the thread back to just before `turn_block`, returning the reverted user prompt.
    pub fn truncate_to_turn(&mut self, turn_block: usize) -> Option<String> {
        if self.unloaded {
            return None;
        }
        let (prompt_text, msg_at) = match self.blocks.get(turn_block) {
            Some(Block::User(m)) => (m.text.to_string(), m.at),
            _ => return None,
        };
        let own_cutoff = msg_at.filter(|&ts| ts > 0);
        let fallback_cutoff = if own_cutoff.is_none() {
            self.blocks[..turn_block].iter().rev().find_map(|b| match b {
                Block::TurnEnded { at, .. } if *at > 0 => Some((*at, true)),
                Block::User(prev) => prev.at.filter(|&ts| ts > 0).map(|ts| (ts, false)),
                Block::Shell(s) if s.at > 0 => Some((s.at, false)),
                _ => None,
            })
        } else {
            None
        };

        self.blocks.truncate(turn_block);
        self.turn_checkpoints.retain(|(idx, _)| *idx < turn_block);
        self.turn_diffs.retain(|d| d.turn_block < turn_block);

        if turn_block == 0 {
            self.turn_history.clear();
            self.finished.clear();
        } else if let Some(cutoff) = own_cutoff {
            self.turn_history.retain(|r| r.started_at < cutoff);
            self.finished.retain(|r| r.started_at < cutoff);
        } else if let Some((cutoff, is_turn_end)) = fallback_cutoff {
            let keep = |r: &TurnRecord| {
                if is_turn_end {
                    r.ended_at <= cutoff
                } else {
                    r.started_at <= cutoff
                }
            };
            self.turn_history.retain(keep);
            self.finished.retain(keep);
        } else {
            let kept_turns = self
                .blocks
                .iter()
                .filter(|b| matches!(b, Block::TurnEnded { .. }))
                .count();
            self.turn_history.truncate(kept_turns);
            self.finished.truncate(kept_turns);
        }

        self.turn_start = self.blocks.len();
        self.turn_began = None;
        self.waiting_since = None;
        self.turn_waited_ms = 0;
        self.pending_steer = None;
        self.state = ThreadState::Idle;
        self.problem = None;
        self.turn_spent = None;
        self.turn_cost = 0.;
        self.session_id = None;
        self.pending_fork_context = (turn_block > 0).then(|| self.compact_digest("Assistant"));
        if self.blocks.is_empty() {
            self.plan.clear();
        }
        self.changes_cache.borrow_mut().take();
        self.saved_revision = None;
        self.turns_trimmed = true;
        self.invalidate_context_audit();
        Some(prompt_text)
    }

    /// Create an independent forked thread snapshot ending at `turn_block`'s turn.
    pub fn fork_snapshot(
        &self,
        turn_block: usize,
        new_id: usize,
        title: SharedString,
        agent_name: &str,
    ) -> Option<Thread> {
        if self.unloaded {
            return None;
        }
        let (_, end_exclusive) = self.turn_bounds(turn_block)?;
        let mut forked =
            Thread::with_disabled_skills(new_id, self.agent, self.disabled_skills.clone());
        forked.blocks = self.blocks[..end_exclusive].to_vec();
        for block in &mut forked.blocks {
            match block {
                Block::Tool(t) if matches!(t.status, Status::Pending | Status::Running) => {
                    t.status = Status::Failed;
                }
                Block::Permission(p) if p.chosen.is_none() => {
                    p.chosen = Some("Dismissed".into());
                }
                Block::Ask(a) if a.outcome.is_none() => {
                    a.outcome = Some(AskOutcome::Dismissed);
                }
                Block::Shell(s) if s.running => {
                    s.running = false;
                }
                _ => {}
            }
        }
        forked.work_mode = self.work_mode;
        forked.build_mode_choice = self.build_mode_choice.clone();
        forked.picks = self.current_picks();
        forked.worktrees = self.worktrees.clone();
        forked.turn_diffs = self
            .turn_diffs
            .iter()
            .filter(|d| d.turn_block < end_exclusive)
            .cloned()
            .collect();
        forked.turn_checkpoints = self
            .turn_checkpoints
            .iter()
            .filter(|(idx, _)| *idx < end_exclusive)
            .cloned()
            .collect();

        let turn_ended_at = self.blocks[turn_block..end_exclusive]
            .iter()
            .rev()
            .find_map(|b| match b {
                Block::TurnEnded { at, .. } if *at > 0 => Some(*at),
                _ => None,
            });
        let next_turn_start = self.blocks.get(end_exclusive).and_then(|b| match b {
            Block::User(m) => m.at.filter(|&ts| ts > 0),
            _ => None,
        });
        forked.turn_history = if let Some(ended_at) = turn_ended_at {
            self.turn_history
                .iter()
                .filter(|r| r.ended_at <= ended_at)
                .cloned()
                .collect()
        } else if let Some(next_at) = next_turn_start {
            self.turn_history
                .iter()
                .filter(|r| r.started_at < next_at)
                .cloned()
                .collect()
        } else {
            let count = self.blocks[..end_exclusive]
                .iter()
                .filter(|b| matches!(b, Block::TurnEnded { .. }))
                .count();
            self.turn_history.iter().take(count).cloned().collect()
        };

        let now = now_ms();
        forked.title = title;
        forked.created_at = Some(now);
        forked.active_at = Some(now);
        forked.session_id = None;
        forked.turn_start = forked.blocks.len();
        forked.pending_fork_context = Some(forked.compact_digest(agent_name));
        forked.invalidate_context_audit();
        Some(forked)
    }
}

/// Every file finished edits in `blocks` touched, in the order first touched.
fn changes_in(blocks: &[Block]) -> Vec<Change> {
    let mut changes: Vec<Change> = Vec::new();
    let done = blocks.iter().filter_map(|b| match b {
        Block::Tool(t) if t.status == Status::Done => Some(&t.diffs),
        _ => None,
    });
    for diff in done.flatten() {
        match changes.iter_mut().find(|c| c.path == diff.path) {
            Some(change) => change.new = diff.new.clone(),
            None => changes.push(Change {
                path: diff.path.clone(),
                old: diff.old.clone(),
                new: diff.new.clone(),
                adds: 0,
                dels: 0,
            }),
        }
    }
    for change in &mut changes {
        (change.adds, change.dels) = count(change.old.as_deref().unwrap_or(""), &change.new);
    }
    changes
}

/// How a thread's agent has used a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touch {
    Read,
    Edited,
    Created,
}

impl Thread {
    /// The files the agent has read or changed in this thread, most recent first.
    /// It is what the agent has looked at, as far as it reports, not a token count.
    pub fn files(&self) -> Vec<(PathBuf, Touch)> {
        let mut seen: Vec<(PathBuf, Touch)> = Vec::new();
        let tools = self.blocks.iter().rev().filter_map(|b| match b {
            Block::Tool(t) if t.status != Status::Failed => Some(t),
            _ => None,
        });
        for tool in tools {
            let edited = tool.diffs.iter().map(|d| (d.path.clone(), if d.old.is_none() { Touch::Created } else { Touch::Edited }));
            let read = tool.locations.iter().map(|p| (p.clone(), if tool.kind == Kind::Edit { Touch::Edited } else { Touch::Read }));
            for (path, touch) in edited.chain(read) {
                match seen.iter_mut().find(|(p, _)| *p == path) {
                    // A file that was ever changed reads as changed.
                    Some(entry) => {
                        if entry.1 == Touch::Read {
                            entry.1 = touch;
                        }
                    }
                    None => seen.push((path, touch)),
                }
            }
        }
        seen
    }
}

/// One point on the Context panel's per-turn token timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelinePoint {
    /// 1-based turn index within the thread.
    pub turn: usize,
    /// Prompt/context tokens for this turn (`input + cache_read + cache_write`, or context window fallback).
    pub total: u64,
    /// Prompt tokens served from cache (`cache_read`).
    pub cached: u64,
    /// Output tokens generated in this turn.
    pub output: u64,
    /// Number of tool calls executed in this turn.
    pub tools: usize,
    /// Concise summary of the turn's tool activity.
    pub summary: String,
}

/// One row in the Context panel's Top Spikes list.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnSpike {
    /// 1-based turn index within the thread.
    pub turn: usize,
    /// Concise tool/file attribution (e.g. `read_file plugin.json +6`).
    pub summary: String,
    /// Newly added/generated tokens attributed to this turn.
    pub tokens: u64,
    /// Number of tool calls in this turn.
    pub tools: usize,
}

/// Per-thread token, cache, timeline, and spike analytics shown in the Context panel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadAnalytics {
    /// Cache hit percentage (`cache_read / (input + cache_read + cache_write) * 100`) on the latest turn with input tokens.
    pub cache_hit_pct: Option<f64>,
    /// Total output tokens across all turns in this thread.
    pub output_tokens: u64,
    /// Whether any turn reported token counts.
    pub has_token_breakdown: bool,
    /// Total turns in this thread (completed + active).
    pub turn_count: usize,
    /// Total tool calls across all turns in this thread.
    pub tool_count: usize,
    /// Average turn duration in milliseconds across turns with timing data.
    pub avg_turn_ms: Option<u64>,
    /// Chronological per-turn timeline series.
    pub timeline: Vec<TimelinePoint>,
    /// Top 5 turns ranked by token spike (or by tool count when per-turn tokens aren't reported).
    pub top_spikes: Vec<TurnSpike>,
    /// True when `top_spikes` reflects real token deltas; false when falling back to tool counts.
    pub spikes_by_tokens: bool,
}

fn tool_verb(tool: &ToolCall) -> &'static str {
    if tool.diffs.iter().any(|d| d.old.is_none()) {
        "write_file"
    } else if tool.kind == Kind::Edit || !tool.diffs.is_empty() {
        "edit_file"
    } else {
        match tool.kind {
            Kind::Read => "read_file",
            Kind::Edit => "edit_file",
            Kind::Delete => "delete_file",
            Kind::Move => "move_file",
            Kind::Search => "search",
            Kind::Execute => "run",
            Kind::Think => "think",
            Kind::Fetch => "fetch",
            Kind::Other => "tool",
        }
    }
}

fn tool_file_name(tool: &ToolCall) -> Option<String> {
    let path = tool.diffs.first().map(|d| d.path.as_path()).or_else(|| tool.locations.first().map(PathBuf::as_path))?;
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn trim_label(text: &str, max_chars: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut out = String::new();
    for (i, ch) in line.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn tool_target(tool: &ToolCall, verb: &str) -> Option<String> {
    if let Some(name) = tool_file_name(tool) {
        return Some(name);
    }
    let trimmed = trim_label(&tool.title, 28);
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if lower == verb || lower == kind_name(tool.kind).to_lowercase() {
        return None;
    }
    Some(trimmed)
}

fn summarize_turn_blocks(blocks: &[Block]) -> (String, usize) {
    let tools: Vec<&ToolCall> = blocks
        .iter()
        .filter_map(|b| match b {
            Block::Tool(t) => Some(t),
            _ => None,
        })
        .collect();
    let count = tools.len();
    if count == 0 {
        let prompt = blocks
            .iter()
            .find_map(|b| match b {
                Block::User(m) => {
                    let s = trim_label(m.text.as_ref(), 32);
                    (!s.is_empty()).then_some(s)
                }
                _ => None,
            })
            .unwrap_or_else(|| "reply".into());
        return (prompt, 0);
    }
    let primary = tools
        .iter()
        .copied()
        .max_by_key(|t| {
            let diff_bytes: usize = t
                .diffs
                .iter()
                .map(|d| d.old.as_deref().map_or(d.new.len(), |old| changed_diff_bytes(old, &d.new)))
                .sum();
            let weight = t.output.len() + diff_bytes + t.title.len();
            (weight, tool_file_name(t).is_some())
        })
        .unwrap_or(tools[0]);
    let verb = tool_verb(primary);
    let target = tool_target(primary, verb);
    if count == 1 {
        let summary = match target {
            Some(t) => format!("{verb} {t}"),
            None => verb.to_string(),
        };
        return (summary, 1);
    }
    let all_same_verb = tools.iter().all(|t| tool_verb(t) == verb);
    let summary = if all_same_verb {
        match target {
            Some(t) => format!("{verb} {t} +{}", count - 1),
            None => format!("{verb} +{}", count - 1),
        }
    } else {
        match target {
            Some(t) => format!("{count} tools · {verb} · {t}"),
            None => format!("{count} tools · {verb}"),
        }
    };
    (summary, count)
}

fn summarize_record_tools(tools: &[(String, u32, u32)]) -> (String, usize) {
    let count: usize = tools.iter().map(|(_, c, _)| *c as usize).sum();
    let Some((first_kind, _, _)) = tools.first() else {
        return ("turn".into(), 0);
    };
    let verb = match first_kind.as_str() {
        "Read" => "read_file",
        "Edit" => "edit_file",
        "Delete" => "delete_file",
        "Move" => "move_file",
        "Search" => "search",
        "Run" => "run",
        "Think" => "think",
        "Fetch" => "fetch",
        other => other,
    };
    let summary = if count <= 1 {
        verb.to_string()
    } else if tools.len() == 1 {
        format!("{verb} +{}", count - 1)
    } else {
        format!("{count} tools · {verb}")
    };
    (summary, count)
}

impl Thread {
    /// Compute per-turn KPIs, timeline series, and top token spikes for this thread.
    pub fn analytics(&self) -> ThreadAnalytics {
        struct BlockTurn<'a> {
            blocks: &'a [Block],
            ended_at: Option<i64>,
            worked_ms: u64,
        }
        let mut block_turns: Vec<BlockTurn<'_>> = Vec::new();
        let mut start = 0;
        for (i, block) in self.blocks.iter().enumerate() {
            if let Block::TurnEnded { at, worked_ms } = block {
                block_turns.push(BlockTurn {
                    blocks: &self.blocks[start..i],
                    ended_at: Some(*at),
                    worked_ms: *worked_ms,
                });
                start = i + 1;
            }
        }
        if start < self.blocks.len() {
            let tail = &self.blocks[start..];
            let meaningful = self.is_active()
                || tail.iter().any(|b| matches!(b, Block::User(_) | Block::Tool(_) | Block::Text(_) | Block::Thought(_)));
            if meaningful {
                let worked_ms = self.active_turn_worked_ms().unwrap_or(0);
                block_turns.push(BlockTurn { blocks: tail, ended_at: None, worked_ms });
            }
        }

        struct TurnEntry {
            tokens: Tokens,
            context_used: Option<u64>,
            duration_ms: u64,
            tools: usize,
            summary: String,
        }
        let mut entries: Vec<TurnEntry> = Vec::new();
        if !self.turn_history.is_empty() {
            let mut matched = vec![false; block_turns.len()];
            for rec in &self.turn_history {
                // Match by nearest TurnEnded timestamp (within 5s), else next unused completed slice.
                let mut best: Option<(usize, i64)> = None;
                for (bi, bt) in block_turns.iter().enumerate() {
                    if matched[bi] {
                        continue;
                    }
                    if let Some(at) = bt.ended_at {
                        let diff = (at - rec.ended_at).abs();
                        if diff <= 5_000 && best.is_none_or(|(_, d)| diff < d) {
                            best = Some((bi, diff));
                        }
                    }
                }
                let idx = best
                    .map(|(bi, _)| bi)
                    .or_else(|| block_turns.iter().enumerate().position(|(bi, bt)| !matched[bi] && bt.ended_at.is_some()));
                let (rec_summary, rec_tools) = summarize_record_tools(&rec.tools);
                let (summary, tools, bt_ms) = if let Some(bi) = idx {
                    matched[bi] = true;
                    let (s, c) = summarize_turn_blocks(block_turns[bi].blocks);
                    (s, c.max(rec_tools), block_turns[bi].worked_ms)
                } else {
                    (rec_summary, rec_tools, 0)
                };
                let rec_ms = (rec.ended_at - rec.started_at).max(0) as u64;
                entries.push(TurnEntry {
                    tokens: rec.tokens,
                    context_used: rec.context_used,
                    duration_ms: if rec_ms > 0 { rec_ms } else { bt_ms },
                    tools,
                    summary,
                });
            }
            for (bi, bt) in block_turns.iter().enumerate() {
                if matched[bi] {
                    continue;
                }
                let (summary, tools) = summarize_turn_blocks(bt.blocks);
                let active = bt.ended_at.is_none();
                entries.push(TurnEntry {
                    tokens: if active { self.turn_spent.as_ref().map(|s| s.tokens).unwrap_or_default() } else { Tokens::default() },
                    context_used: if active { self.usage.map(|(u, _)| u) } else { None },
                    duration_ms: bt.worked_ms,
                    tools,
                    summary,
                });
            }
        } else {
            let last_idx = block_turns.len().saturating_sub(1);
            for (i, bt) in block_turns.iter().enumerate() {
                let (summary, tools) = summarize_turn_blocks(bt.blocks);
                let is_last = i == last_idx;
                entries.push(TurnEntry {
                    tokens: if is_last { self.turn_spent.as_ref().map(|s| s.tokens).unwrap_or_default() } else { Tokens::default() },
                    context_used: if is_last && (bt.ended_at.is_none() || block_turns.len() == 1) {
                        self.usage.map(|(u, _)| u)
                    } else {
                        None
                    },
                    duration_ms: bt.worked_ms,
                    tools,
                    summary,
                });
            }
        }

        let turn_count = entries.len();
        let tool_count: usize = entries.iter().map(|e| e.tools).sum();
        let output_tokens: u64 = entries.iter().map(|e| e.tokens.output).sum();
        let has_token_breakdown = entries.iter().any(|e| e.tokens.total() > 0);
        let cache_hit_pct = entries.iter().rev().find_map(|e| {
            let input_all = e.tokens.input + e.tokens.cache_read + e.tokens.cache_write;
            (input_all > 0).then(|| (e.tokens.cache_read as f64 / input_all as f64) * 100.0)
        });
        let timed: Vec<u64> = entries.iter().filter(|e| e.duration_ms > 0).map(|e| e.duration_ms).collect();
        let avg_turn_ms = (!timed.is_empty()).then(|| timed.iter().sum::<u64>() / timed.len() as u64);

        let mut timeline = Vec::with_capacity(entries.len());
        let mut token_spikes = Vec::new();
        let mut prev_prompt: u64 = 0;
        let mut prev_context: u64 = 0;
        for (i, e) in entries.iter().enumerate() {
            let turn = i + 1;
            let prompt = e.tokens.input + e.tokens.cache_read + e.tokens.cache_write;
            let total = if prompt > 0 {
                prompt
            } else if !has_token_breakdown {
                e.context_used.unwrap_or(0)
            } else {
                e.tokens.total()
            };
            // Skip unreported / zero-token turns (e.g., an active turn before
            // TurnUsage arrives) so the curve never drops artificially to 0.
            if total > 0 {
                timeline.push(TimelinePoint {
                    turn,
                    total,
                    cached: e.tokens.cache_read,
                    output: e.tokens.output,
                    tools: e.tools,
                    summary: e.summary.clone(),
                });
            }
            let spike_tokens = if e.tokens.cache_read > 0 || e.tokens.cache_write > 0 {
                e.tokens.input + e.tokens.cache_write + e.tokens.output
            } else if prompt > 0 {
                if i == 0 {
                    e.tokens.total()
                } else {
                    prompt.saturating_sub(prev_prompt) + e.tokens.output
                }
            } else if let Some(used) = e.context_used {
                if i == 0 { used } else { used.saturating_sub(prev_context) }
            } else {
                e.tokens.output
            };
            if prompt > 0 {
                prev_prompt = prompt;
            }
            if let Some(used) = e.context_used {
                prev_context = used;
            }
            if spike_tokens > 0 {
                token_spikes.push(TurnSpike {
                    turn,
                    summary: e.summary.clone(),
                    tokens: spike_tokens,
                    tools: e.tools,
                });
            }
        }

        let spikes_by_tokens = !token_spikes.is_empty();
        let top_spikes = if spikes_by_tokens {
            token_spikes.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| b.turn.cmp(&a.turn)));
            token_spikes.truncate(5);
            token_spikes
        } else {
            let mut by_tools: Vec<TurnSpike> = entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.tools > 0)
                .map(|(i, e)| TurnSpike {
                    turn: i + 1,
                    summary: e.summary.clone(),
                    tokens: 0,
                    tools: e.tools,
                })
                .collect();
            by_tools.sort_by(|a, b| b.tools.cmp(&a.tools).then_with(|| b.turn.cmp(&a.turn)));
            by_tools.truncate(5);
            by_tools
        };

        ThreadAnalytics {
            cache_hit_pct,
            output_tokens,
            has_token_breakdown,
            turn_count,
            tool_count,
            avg_turn_ms,
            timeline,
            top_spikes,
            spikes_by_tokens,
        }
    }
}

/// An instruction file discovered on disk (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionDoc {
    pub path: PathBuf,
    pub scope: &'static str,
    pub bytes: u64,
    pub est_tokens: u64,
}

/// A skill discovered on disk (`SKILL.md` inside project or global skills folders).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillDoc {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub dir: PathBuf,
    pub scope: &'static str,
    /// Estimated prompt overhead of this skill's catalog header (name + description).
    pub frontmatter_tokens: u64,
    /// Estimated tokens when the full `SKILL.md` body is loaded into context.
    pub body_tokens: u64,
}

/// A skill that was actively read or invoked during a thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedSkill {
    pub name: String,
    pub path: Option<PathBuf>,
    pub scope: &'static str,
    /// `"read"` when a tool opened `SKILL.md` (or a file inside the skill dir),
    /// or `"invoked"` when referenced via `$skill` / `/skill` in a prompt.
    pub via: &'static str,
    pub first_turn: usize,
    pub hits: usize,
    pub est_tokens: u64,
}

/// Category of a context token contributor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DepletionKind {
    System,
    Instruction,
    Skill,
    ToolRead,
    ToolRun,
    ToolEdit,
    ToolSearch,
    Conversation,
}

impl DepletionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System & schemas",
            Self::Instruction => "Instruction",
            Self::Skill => "Skill",
            Self::ToolRead => "File read",
            Self::ToolRun => "Shell output",
            Self::ToolEdit => "Edit / diff",
            Self::ToolSearch => "Search / fetch",
            Self::Conversation => "Conversation",
        }
    }
}

/// One individual contributor to a thread's context window depletion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepletionItem {
    pub kind: DepletionKind,
    pub label: String,
    pub detail: String,
    pub est_tokens: u64,
    #[serde(skip)]
    pub path: Option<PathBuf>,
}

/// Persisted snapshot written to SQLite (`context_audits`) for longitudinal analysis.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextAuditSnapshot {
    pub used_tokens: u64,
    pub window_size: u64,
    pub instructions_tokens: u64,
    pub skills_tokens: u64,
    pub tool_output_tokens: u64,
    pub conversation_tokens: u64,
    pub system_tokens: u64,
    pub loaded_skills: Vec<String>,
    pub available_skills: usize,
    pub frontmatter_tokens: u64,
    pub top_contributors: Vec<DepletionItem>,
}

/// Cross-thread audit summary read from SQLite for workflow trend analysis.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuditHistorySummary {
    pub audited_threads: usize,
    pub avg_used_tokens: u64,
    pub avg_system_tokens: u64,
    pub avg_instructions_tokens: u64,
    pub avg_tool_output_tokens: u64,
    /// Most frequently loaded skills across threads: `(skill_name, thread_count)`.
    pub top_skills: Vec<(String, usize)>,
}

/// Estimated token threshold above which a single tool call is flagged as heavy.
pub const HEAVY_TOOL_OUTPUT_TOKENS: u64 = 5_000;

/// Full breakdown of what is contributing to a thread's context depletion and
/// which skills are loaded vs passively adding frontmatter overhead.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextAudit {
    pub used_tokens: u64,
    pub window_size: u64,
    pub instructions_tokens: u64,
    pub skills_loaded_tokens: u64,
    pub skills_frontmatter_tokens: u64,
    pub tool_read_tokens: u64,
    pub tool_run_tokens: u64,
    pub tool_edit_tokens: u64,
    pub tool_search_tokens: u64,
    pub conversation_tokens: u64,
    pub system_residual_tokens: u64,
    pub scaled_to_window: bool,
    pub loaded_skills: Vec<LoadedSkill>,
    pub available_skills: Vec<SkillDoc>,
    pub top_contributors: Vec<DepletionItem>,
    pub insights: Vec<String>,
    pub raw_shell_commands: usize,
    pub ztk_shell_commands: usize,
    pub large_edit_count: usize,
    pub heavy_tool_count: usize,
    pub largest_tool_tokens: u64,
    pub image_read_tokens: u64,
    pub tokens_per_turn: u64,
}

impl ContextAudit {
    pub fn tool_output_tokens(&self) -> u64 {
        self.tool_read_tokens + self.tool_run_tokens + self.tool_edit_tokens + self.tool_search_tokens
    }

    pub fn skills_total_tokens(&self) -> u64 {
        self.skills_loaded_tokens + self.skills_frontmatter_tokens
    }

    pub fn total_represented(&self) -> u64 {
        (self.instructions_tokens
            + self.skills_total_tokens()
            + self.tool_output_tokens()
            + self.conversation_tokens
            + self.system_residual_tokens)
            .max(self.used_tokens)
    }

    pub fn snapshot(&self) -> ContextAuditSnapshot {
        ContextAuditSnapshot {
            used_tokens: self.used_tokens,
            window_size: self.window_size,
            instructions_tokens: self.instructions_tokens,
            skills_tokens: self.skills_total_tokens(),
            tool_output_tokens: self.tool_output_tokens(),
            conversation_tokens: self.conversation_tokens,
            system_tokens: self.system_residual_tokens,
            loaded_skills: self.loaded_skills.iter().map(|s| s.name.clone()).collect(),
            available_skills: self.available_skills.len(),
            frontmatter_tokens: self.skills_frontmatter_tokens,
            top_contributors: self.top_contributors.iter().take(6).cloned().collect(),
        }
    }

    /// Render a structured Markdown report that can be copied and pasted into a
    /// chat later to diagnose token depletion and optimize skills/instructions.
    pub fn to_markdown(
        &self,
        thread_title: &str,
        agent_name: &str,
        analytics: &ThreadAnalytics,
        instructions: &[InstructionDoc],
        history: Option<&AuditHistorySummary>,
        ztk: Option<&crate::ztk::ZtkTelemetry>,
    ) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Context & Token Audit — {thread_title}\n\n"));
        out.push_str(&format!("- **Agent:** {agent_name}\n"));
        if self.window_size > 0 {
            let pct = (self.used_tokens as f64 / self.window_size as f64) * 100.0;
            out.push_str(&format!(
                "- **Context Window:** {} / {} tokens ({pct:.1}%)\n",
                fmt_audit_tokens(self.used_tokens),
                fmt_audit_tokens(self.window_size)
            ));
        }
        if let Some(hit) = analytics.cache_hit_pct {
            out.push_str(&format!("- **Last-Turn Cache Hit:** {hit:.1}%\n"));
        }
        if analytics.has_token_breakdown {
            let billed: u64 = analytics.timeline.iter().map(|p| p.total).sum();
            out.push_str(&format!(
                "- **Output / Billed Prompt:** {} output · {} total billed prompt across {} turns ({} tools)\n",
                fmt_audit_tokens(analytics.output_tokens),
                fmt_audit_tokens(billed),
                analytics.turn_count,
                analytics.tool_count
            ));
        } else {
            out.push_str(&format!("- **Activity:** {} turns · {} tools\n", analytics.turn_count, analytics.tool_count));
        }

        let denom = self.total_represented().max(1) as f64;
        out.push_str("\n## Context Breakdown (estimated)\n\n| Bucket | ~Tokens | Share |\n|---|---:|---:|\n");
        let rows = [
            ("Instructions", self.instructions_tokens),
            ("Skills (loaded + frontmatter)", self.skills_total_tokens()),
            ("Tool outputs — file reads", self.tool_read_tokens),
            ("Tool outputs — shell / run", self.tool_run_tokens),
            ("Tool outputs — edits / diffs", self.tool_edit_tokens),
            ("Tool outputs — search / fetch", self.tool_search_tokens),
            ("Conversation (prompts + replies)", self.conversation_tokens),
            ("System prompt & tool schemas (residual)", self.system_residual_tokens),
        ];
        for (name, val) in rows {
            if val > 0 {
                out.push_str(&format!("| {name} | ~{} | {:.1}% |\n", fmt_audit_tokens(val), val as f64 / denom * 100.0));
            }
        }

        out.push_str("\n## Token Efficiency & Waste\n\n");
        out.push_str(&format!(
            "- **Tokens per turn:** {}\n",
            if self.tokens_per_turn > 0 {
                format!("~{}", fmt_audit_tokens(self.tokens_per_turn))
            } else {
                "0".into()
            }
        ));
        out.push_str(&format!("- **Large-file edits (>10K):** {}\n", self.large_edit_count));
        out.push_str(&format!(
            "- **Image read tokens:** {}\n",
            if self.image_read_tokens > 0 {
                format!("~{}", fmt_audit_tokens(self.image_read_tokens))
            } else {
                "0".into()
            }
        ));
        let total_shell = self.raw_shell_commands + self.ztk_shell_commands;
        let (raw_shell_commands, ztk_shell_commands) = match ztk.filter(|z| z.thread.runs > 0) {
            Some(z) if self.ztk_shell_commands == 0 && total_shell > 0 => {
                let ztk_runs = z.thread.runs.min(total_shell);
                (total_shell.saturating_sub(ztk_runs), ztk_runs)
            }
            _ => (self.raw_shell_commands, self.ztk_shell_commands),
        };
        let shell_ratio = if total_shell > 0 {
            let ztk_pct = (ztk_shell_commands as f64 / total_shell as f64) * 100.0;
            format!("{raw_shell_commands} raw / {ztk_shell_commands} ztk ({ztk_pct:.0}% ztk)")
        } else {
            "0 raw / 0 ztk".into()
        };
        out.push_str(&format!("- **Shell command ratio (raw vs ztk):** {shell_ratio}\n"));

        out.push_str("\n## Skills\n\n");
        if self.loaded_skills.is_empty() {
            out.push_str("- **Loaded in this thread:** none\n");
        } else {
            out.push_str(&format!(
                "- **Loaded in this thread ({}, ~{}):**\n",
                self.loaded_skills.len(),
                fmt_audit_tokens(self.skills_loaded_tokens)
            ));
            for s in &self.loaded_skills {
                out.push_str(&format!(
                    "  - `{}` ({}, turn #{}, ~{} tokens, {})\n",
                    s.name,
                    s.via,
                    s.first_turn,
                    fmt_audit_tokens(s.est_tokens),
                    s.scope
                ));
            }
        }
        out.push_str(&format!(
            "- **Available catalog:** {} skills (~{} frontmatter tokens per session)\n",
            self.available_skills.len(),
            fmt_audit_tokens(self.skills_frontmatter_tokens)
        ));

        let active_inst: Vec<&InstructionDoc> = instructions
            .iter()
            .filter(|doc| scope_matches_agent(doc.scope, agent_name))
            .collect();
        if !active_inst.is_empty() {
            out.push_str("\n## Instruction Files\n\n");
            for doc in active_inst {
                out.push_str(&format!(
                    "- `{}` ({}) — ~{} tokens\n",
                    tilde(&doc.path),
                    doc.scope,
                    fmt_audit_tokens(doc.est_tokens)
                ));
            }
        }

        if !self.top_contributors.is_empty() {
            out.push_str("\n## Top Token Depletion Contributors\n\n");
            for (i, item) in self.top_contributors.iter().enumerate() {
                out.push_str(&format!(
                    "{}. **{}** (`{}`) — ~{} tokens{}\n",
                    i + 1,
                    item.label,
                    item.kind.label(),
                    fmt_audit_tokens(item.est_tokens),
                    if item.detail.is_empty() { String::new() } else { format!(" · {}", item.detail) }
                ));
            }
        }

        if !analytics.top_spikes.is_empty() {
            out.push_str("\n## Top Turn Spikes\n\n");
            for sp in &analytics.top_spikes {
                if analytics.spikes_by_tokens {
                    out.push_str(&format!("- Turn #{}: `{}` (+{})\n", sp.turn, sp.summary, fmt_audit_tokens(sp.tokens)));
                } else {
                    out.push_str(&format!("- Turn #{}: `{}` ({} tools)\n", sp.turn, sp.summary, sp.tools));
                }
            }
        }

        if !self.insights.is_empty() {
            out.push_str("\n## Workflow Observations\n\n");
            for note in &self.insights {
                out.push_str(&format!("- {note}\n"));
            }
        }

        if let Some(ztk) = ztk.filter(|z| z.all_time.runs > 0 || z.thread.runs > 0) {
            out.push_str("\n## ztk Shell Compression Savings\n\n");
            if ztk.thread.runs > 0 {
                out.push_str(&format!(
                    "- **This thread:** ~{} tokens saved across {} commands ({:.1}% reduction)\n",
                    fmt_audit_tokens(ztk.thread.saved_tokens()),
                    ztk.thread.runs,
                    ztk.thread.reduction_pct(),
                ));
            }
            if ztk.all_time.runs > 0 {
                out.push_str(&format!(
                    "- **All time:** ~{} tokens saved across {} commands ({:.1}% reduction)\n",
                    fmt_audit_tokens(ztk.all_time.saved_tokens()),
                    ztk.all_time.runs,
                    ztk.all_time.reduction_pct(),
                ));
                if !ztk.all_time.top_commands.is_empty() {
                    let cmds = ztk
                        .all_time
                        .top_commands
                        .iter()
                        .take(5)
                        .map(|c| {
                            format!(
                                "`{}` ({}×, ~{} saved, {:.0}%)",
                                c.command,
                                c.runs,
                                fmt_audit_tokens(c.saved_tokens()),
                                c.reduction_pct()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push_str(&format!("- **Top compressed commands:** {cmds}\n"));
                }
            }
        }

        if let Some(h) = history.filter(|h| h.audited_threads > 0) {
            out.push_str(&format!("\n## Historical Baseline ({} audited threads)\n\n", h.audited_threads));
            out.push_str(&format!(
                "- Avg context used: ~{} · Avg system/schemas: ~{} · Avg instructions: ~{} · Avg tool outputs: ~{}\n",
                fmt_audit_tokens(h.avg_used_tokens),
                fmt_audit_tokens(h.avg_system_tokens),
                fmt_audit_tokens(h.avg_instructions_tokens),
                fmt_audit_tokens(h.avg_tool_output_tokens),
            ));
            if !h.top_skills.is_empty() {
                let list = h
                    .top_skills
                    .iter()
                    .take(6)
                    .map(|(n, c)| format!("`{n}` ({c}×)"))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!("- Most frequently loaded skills: {list}\n"));
            }
        }

        out
    }
}

pub fn est_tokens_bytes(bytes: u64) -> u64 {
    bytes.div_ceil(4)
}

fn est_tokens_str(text: &str) -> u64 {
    est_tokens_bytes(text.len() as u64)
}

fn fmt_audit_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.)
    } else if n >= 100_000 {
        format!("{:.0}K", n as f64 / 1_000.)
    } else if n >= 10_000 {
        format!("{:.1}K", n as f64 / 1_000.)
    } else if n >= 1_000 {
        format!("{:.2}K", n as f64 / 1_000.)
    } else {
        n.to_string()
    }
}

/// Whether a discovered instruction or skill scope applies to the given agent.
pub fn scope_matches_agent(scope: &str, agent_name: &str) -> bool {
    if scope == "project" || scope == "global · Agents" {
        return true;
    }
    let a = agent_name.to_lowercase();
    if a.is_empty() {
        return true;
    }
    if scope.contains("Claude") {
        a.contains("claude")
    } else if scope.contains("Codex") {
        a.contains("codex") || a.contains("openai")
    } else if scope.contains("Gemini") {
        a.contains("gemini") || a.contains("antigravity") || a.contains("agy")
    } else {
        true
    }
}

/// Extract `$skill` and `/skill` tokens mentioned in a user prompt.
fn mentioned_skill_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let trimmed = word.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | '.' | ':' | ';' | '"' | '\'' | '`'));
        let Some(rest) = trimmed.strip_prefix('$').or_else(|| trimmed.strip_prefix('/')) else {
            continue;
        };
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            out.push(rest.to_lowercase());
        }
    }
    out
}

/// Extract path-like tokens from a shell tool title (e.g. `cat /.../SKILL.md`).
fn command_paths(title: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for raw in title.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| matches!(c, '\'' | '"' | '`' | ',' | ';'));
        if trimmed.contains('/') && !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            out.push(PathBuf::from(trimmed));
        }
    }
    out
}

fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "tiff"
            )
        })
}

fn title_targets_image(title: &str) -> bool {
    title
        .split(|c: char| {
            c.is_whitespace()
                || matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | ':' | '\'' | '"' | '`')
        })
        .filter(|s| !s.is_empty())
        .any(|part| is_image_path(Path::new(part)))
}

/// Hash only the external data that shapes an audit. The thread-owned cache is
/// explicitly invalidated for transcript changes, avoiding an O(transcript)
/// fingerprint during ordinary UI renders.
fn audit_inputs_fingerprint(
    agent_name: &str,
    instructions: &[InstructionDoc],
    skills: &[SkillDoc],
    ztk_active: bool,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    agent_name.hash(&mut hasher);
    ztk_active.hash(&mut hasher);
    for doc in instructions {
        doc.path.hash(&mut hasher);
        doc.scope.hash(&mut hasher);
        doc.bytes.hash(&mut hasher);
        doc.est_tokens.hash(&mut hasher);
    }
    for skill in skills {
        skill.name.hash(&mut hasher);
        skill.description.hash(&mut hasher);
        skill.path.hash(&mut hasher);
        skill.dir.hash(&mut hasher);
        skill.scope.hash(&mut hasher);
        skill.frontmatter_tokens.hash(&mut hasher);
        skill.body_tokens.hash(&mut hasher);
    }
    hasher.finish()
}

impl Thread {
    /// Compute what is contributing to this thread's context depletion and which
    /// skills are actively loaded vs passively adding frontmatter overhead.
    pub fn context_audit(
        &self,
        agent_name: &str,
        instructions: &[InstructionDoc],
        skills: &[SkillDoc],
        ztk_active: bool,
    ) -> Rc<ContextAudit> {
        let inputs = audit_inputs_fingerprint(agent_name, instructions, skills, ztk_active);
        if let Some((cached_inputs, audit)) = self.audit_cache.borrow().as_ref()
            && *cached_inputs == inputs
        {
            return Rc::clone(audit);
        }

        let audit =
            Rc::new(self.compute_context_audit(agent_name, instructions, skills, ztk_active));
        *self.audit_cache.borrow_mut() = Some((inputs, Rc::clone(&audit)));
        audit
    }

    fn compute_context_audit(
        &self,
        agent_name: &str,
        instructions: &[InstructionDoc],
        skills: &[SkillDoc],
        ztk_active: bool,
    ) -> ContextAudit {
        let (used_tokens, window_size) = self.usage.unwrap_or((0, 0));
        let active_instructions: Vec<&InstructionDoc> = instructions
            .iter()
            .filter(|doc| scope_matches_agent(doc.scope, agent_name))
            .collect();
        let available_skills: Vec<SkillDoc> = skills
            .iter()
            .filter(|s| scope_matches_agent(s.scope, agent_name))
            .cloned()
            .collect();
        // Canonicalization touches the filesystem. Resolve catalog roots once
        // per recomputation and each tool path at most once below.
        let canonical_skill_dirs: Vec<(&SkillDoc, Option<PathBuf>)> = skills
            .iter()
            .map(|skill| (skill, std::fs::canonicalize(&skill.dir).ok()))
            .collect();

        let instructions_tokens: u64 = active_instructions.iter().map(|d| d.est_tokens).sum();
        let skills_frontmatter_tokens: u64 = available_skills.iter().map(|s| s.frontmatter_tokens).sum();

        let mut loaded_skills: Vec<LoadedSkill> = Vec::new();
        let mut tool_read_tokens: u64 = 0;
        let mut tool_run_tokens: u64 = 0;
        let mut tool_edit_tokens: u64 = 0;
        let mut tool_search_tokens: u64 = 0;
        let mut conversation_tokens: u64 = 0;
        let mut raw_shell_commands: usize = 0;
        let mut ztk_shell_commands: usize = 0;
        let mut large_edit_count: usize = 0;
        let mut heavy_tool_count: usize = 0;
        let mut largest_tool_tokens: u64 = 0;
        let mut image_read_tokens: u64 = 0;

        // Aggregate tool drains by (kind, label) so repeated reads/runs combine cleanly.
        let mut tool_drains: std::collections::HashMap<(u8, String), DepletionItem> = Default::default();
        let mut seen_disk_reads: std::collections::HashSet<PathBuf> = Default::default();
        let mut canonical_paths: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();

        let mut turn_num: usize = 1;
        for block in &self.blocks {
            match block {
                Block::TurnEnded { .. } => {
                    turn_num += 1;
                }
                Block::User(m) => {
                    conversation_tokens += est_tokens_str(m.text.as_ref());
                    for mention in mentioned_skill_tokens(m.text.as_ref()) {
                        if let Some(skill) = available_skills.iter().find(|s| s.name.eq_ignore_ascii_case(&mention)) {
                            if let Some(existing) = loaded_skills.iter_mut().find(|l| l.name.eq_ignore_ascii_case(&skill.name)) {
                                existing.hits += 1;
                            } else {
                                loaded_skills.push(LoadedSkill {
                                    name: skill.name.clone(),
                                    path: Some(skill.path.clone()),
                                    scope: skill.scope,
                                    via: "invoked",
                                    first_turn: turn_num,
                                    hits: 1,
                                    est_tokens: skill.body_tokens,
                                });
                            }
                        }
                    }
                }
                Block::Text(text) | Block::Thought(text) => {
                    conversation_tokens += est_tokens_str(text);
                }
                Block::Tool(t) => {
                    // 1. Check whether this tool call read/loaded any skill file(s),
                    // either via `locations`/`diffs` (Read tool) or shell command args (Execute `cat ... SKILL.md`).
                    let cmd_paths = if t.kind == Kind::Execute {
                        command_paths(&t.title)
                    } else {
                        Vec::new()
                    };
                    let mut matched_skills: Vec<(String, Option<PathBuf>, &'static str, u64)> = Vec::new();
                    for path in t
                        .locations
                        .iter()
                        .chain(t.diffs.iter().map(|d| &d.path))
                        .chain(cmd_paths.iter())
                    {
                        let canonical = canonical_paths
                            .entry(path.clone())
                            .or_insert_with(|| std::fs::canonicalize(path).ok());
                        if let Some((skill, _)) = canonical_skill_dirs.iter().find(|(s, canonical_dir)| {
                            let direct = path == &s.path || path.starts_with(&s.dir);
                            let canon = canonical.as_ref().is_some_and(|c| {
                                canonical_dir.as_ref().is_some_and(|d| c.starts_with(d))
                            });
                            let by_name = path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
                                && path
                                    .parent()
                                    .and_then(|p| p.file_name())
                                    .and_then(|n| n.to_str())
                                    .is_some_and(|dir_name| dir_name.eq_ignore_ascii_case(&s.name));
                            direct || canon || by_name
                        }) {
                            if !matched_skills.iter().any(|(n, _, _, _)| n.eq_ignore_ascii_case(&skill.name)) {
                                let file_tok = std::fs::metadata(path)
                                    .ok()
                                    .map(|m| est_tokens_bytes(m.len()))
                                    .unwrap_or(skill.body_tokens);
                                let tok = est_tokens_str(&t.output).max(file_tok).max(skill.body_tokens);
                                matched_skills.push((skill.name.clone(), Some(skill.path.clone()), skill.scope, tok));
                            }
                            continue;
                        }
                        if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
                            let name = path
                                .parent()
                                .and_then(|p| p.file_name())
                                .and_then(|n| n.to_str())
                                .unwrap_or("skill")
                                .to_string();
                            if !matched_skills.iter().any(|(n, _, _, _)| n.eq_ignore_ascii_case(&name)) {
                                let file_tok = std::fs::metadata(path).ok().map(|m| est_tokens_bytes(m.len())).unwrap_or(400);
                                let tok = est_tokens_str(&t.output).max(file_tok);
                                matched_skills.push((name, Some(path.clone()), "external", tok));
                            }
                        }
                    }
                    if !matched_skills.is_empty() {
                        for (name, path, scope, tok) in matched_skills {
                            if let Some(existing) = loaded_skills.iter_mut().find(|l| l.name.eq_ignore_ascii_case(&name)) {
                                existing.via = "read";
                                existing.hits += 1;
                                existing.est_tokens = existing.est_tokens.max(tok);
                            } else {
                                loaded_skills.push(LoadedSkill {
                                    name,
                                    path,
                                    scope,
                                    via: "read",
                                    first_turn: turn_num,
                                    hits: 1,
                                    est_tokens: tok,
                                });
                            }
                        }
                        continue;
                    }

                    // 2. Otherwise attribute to tool output buckets.
                    let out_tok = est_tokens_str(&t.output);
                    let diff_tok: u64 = t
                        .diffs
                        .iter()
                        .map(|d| match d.old.as_deref() {
                            Some(old) => est_tokens_bytes(changed_diff_bytes(old, &d.new) as u64),
                            None => est_tokens_str(&d.new),
                        })
                        .sum();
                    let title_tok = est_tokens_str(&t.title);
                    let (kind, kind_key, tok) = if !t.diffs.is_empty() || t.kind == Kind::Edit {
                        let tok = (out_tok + diff_tok).max(title_tok);
                        if tok > 10_000 {
                            large_edit_count += 1;
                        }
                        (DepletionKind::ToolEdit, 2u8, tok)
                    } else if t.kind == Kind::Read {
                        let mut disk_tok = 0u64;
                        let mut img_disk_tok = 0u64;
                        if out_tok == 0 {
                            for p in &t.locations {
                                if seen_disk_reads.insert(p.clone())
                                    && let Ok(m) = std::fs::metadata(p)
                                {
                                    let est = est_tokens_bytes(m.len()).min(32_000);
                                    disk_tok += est;
                                    if is_image_path(p) {
                                        img_disk_tok += est;
                                    }
                                }
                            }
                        }
                        let tok = out_tok.max(disk_tok).max(title_tok);
                        let targets_image = t.locations.iter().any(|p| is_image_path(p))
                            || (t.locations.is_empty() && title_targets_image(&t.title));
                        if targets_image {
                            image_read_tokens += if out_tok == 0 && t.locations.len() > 1 {
                                img_disk_tok
                            } else {
                                tok
                            };
                        }
                        (DepletionKind::ToolRead, 0u8, tok)
                    } else if t.kind == Kind::Execute {
                        if crate::ztk::is_ztk_command(&t.title)
                            || t.output.contains("A pre-tool hook changed the arguments")
                        {
                            ztk_shell_commands += 1;
                        } else {
                            raw_shell_commands += 1;
                        }
                        (DepletionKind::ToolRun, 1u8, out_tok + title_tok)
                    } else {
                        (DepletionKind::ToolSearch, 3u8, out_tok + title_tok)
                    };

                    match kind {
                        DepletionKind::ToolRead => tool_read_tokens += tok,
                        DepletionKind::ToolRun => tool_run_tokens += tok,
                        DepletionKind::ToolEdit => tool_edit_tokens += tok,
                        DepletionKind::ToolSearch => tool_search_tokens += tok,
                        _ => {}
                    }
                    if tok >= HEAVY_TOOL_OUTPUT_TOKENS {
                        heavy_tool_count += 1;
                    }
                    largest_tool_tokens = largest_tool_tokens.max(tok);

                    if tok > 0 {
                        let verb = tool_verb(t);
                        let target = tool_target(t, verb);
                        let label = match target {
                            Some(tgt) => format!("{verb} · {tgt}"),
                            None => verb.to_string(),
                        };
                        let path = t
                            .diffs
                            .first()
                            .map(|d| d.path.clone())
                            .or_else(|| t.locations.first().cloned());
                        let entry = tool_drains.entry((kind_key, label.clone())).or_insert_with(|| DepletionItem {
                            kind,
                            label,
                            detail: format!("turn #{turn_num}"),
                            est_tokens: 0,
                            path,
                        });
                        entry.est_tokens += tok;
                    }
                }
                Block::Shell(s) => {
                    if s.consumed {
                        conversation_tokens +=
                            est_tokens_str(&s.command) + est_tokens_str(&s.output);
                    }
                }
                _ => {}
            }
        }

        loaded_skills.sort_by(|a, b| b.est_tokens.cmp(&a.est_tokens).then_with(|| a.first_turn.cmp(&b.first_turn)));
        let skills_loaded_tokens: u64 = loaded_skills.iter().map(|s| s.est_tokens).sum();

        // Reconcile measured estimates against the real reported context window.
        let static_sum = instructions_tokens + skills_loaded_tokens + skills_frontmatter_tokens;
        let dynamic_sum = tool_read_tokens + tool_run_tokens + tool_edit_tokens + tool_search_tokens + conversation_tokens;
        let raw_total = static_sum + dynamic_sum;
        let analytics = self.analytics();
        let used_tokens = if used_tokens > 0 {
            used_tokens
        } else {
            analytics
                .timeline
                .last()
                .map(|p| p.total)
                .unwrap_or(0)
                .max(raw_total)
        };
        let mut system_residual_tokens = 0;
        let mut scaled_to_window = false;
        let mut dynamic_scale = 1.0f64;

        if used_tokens > 0 {
            if used_tokens >= raw_total {
                system_residual_tokens = used_tokens - raw_total;
            } else if dynamic_sum > 0 {
                let remaining = used_tokens.saturating_sub(static_sum.min(used_tokens));
                dynamic_scale = remaining as f64 / dynamic_sum as f64;
                tool_read_tokens = ((tool_read_tokens as f64) * dynamic_scale).round() as u64;
                image_read_tokens = ((image_read_tokens as f64) * dynamic_scale).round() as u64;
                tool_run_tokens = ((tool_run_tokens as f64) * dynamic_scale).round() as u64;
                tool_edit_tokens = ((tool_edit_tokens as f64) * dynamic_scale).round() as u64;
                tool_search_tokens = ((tool_search_tokens as f64) * dynamic_scale).round() as u64;
                conversation_tokens = ((conversation_tokens as f64) * dynamic_scale).round() as u64;
                scaled_to_window = true;
            }
        }

        // Build top contributors across all categories.
        let mut contributors: Vec<DepletionItem> = Vec::new();
        if system_residual_tokens >= 1_000 {
            contributors.push(DepletionItem {
                kind: DepletionKind::System,
                label: "System prompt & tool schemas".into(),
                detail: "base prompt + MCP tools".into(),
                est_tokens: system_residual_tokens,
                path: None,
            });
        }
        if skills_frontmatter_tokens >= 250 {
            contributors.push(DepletionItem {
                kind: DepletionKind::Skill,
                label: format!("Skill catalog ({} available)", available_skills.len()),
                detail: "frontmatter every session".into(),
                est_tokens: skills_frontmatter_tokens,
                path: None,
            });
        }
        for s in &loaded_skills {
            if s.est_tokens > 0 {
                contributors.push(DepletionItem {
                    kind: DepletionKind::Skill,
                    label: s.name.clone(),
                    detail: format!("{} · turn #{}", s.via, s.first_turn),
                    est_tokens: s.est_tokens,
                    path: s.path.clone(),
                });
            }
        }
        for doc in &active_instructions {
            if doc.est_tokens > 0 {
                let name = doc
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("instructions")
                    .to_string();
                contributors.push(DepletionItem {
                    kind: DepletionKind::Instruction,
                    label: name,
                    detail: doc.scope.into(),
                    est_tokens: doc.est_tokens,
                    path: Some(doc.path.clone()),
                });
            }
        }
        for mut item in tool_drains.into_values() {
            if scaled_to_window {
                item.est_tokens = ((item.est_tokens as f64) * dynamic_scale).round() as u64;
            }
            if item.est_tokens > 0 {
                contributors.push(item);
            }
        }
        if conversation_tokens >= 500 {
            contributors.push(DepletionItem {
                kind: DepletionKind::Conversation,
                label: "Chat transcript".into(),
                detail: "prompts, replies & thoughts".into(),
                est_tokens: conversation_tokens,
                path: None,
            });
        }
        contributors.sort_by(|a, b| b.est_tokens.cmp(&a.est_tokens).then_with(|| a.label.cmp(&b.label)));
        contributors.truncate(8);

        let completed_turns = (turn_num - 1) as u64;
        let tokens_per_turn = used_tokens.checked_div(completed_turns).unwrap_or(0);

        // Build concise, data-driven workflow observations.
        let mut insights = Vec::new();
        if window_size > 0 && used_tokens.saturating_mul(2) >= window_size {
            let pct = (used_tokens as f64 / window_size as f64) * 100.0;
            insights.push(format!(
                "Context window is {pct:.0}% full ({} / {}) — use Compact & Continue handoff to reset prompt overhead.",
                fmt_audit_tokens(used_tokens),
                fmt_audit_tokens(window_size),
            ));
        }
        if large_edit_count > 0 {
            insights.push(format!(
                "{} large single-file {} (>10K tokens) — use targeted patches or append-only edits to avoid resending full files.",
                large_edit_count,
                if large_edit_count == 1 { "edit" } else { "edits" },
            ));
        }
        if largest_tool_tokens >= 20_000 {
            insights.push(format!(
                "Single tool output reached ~{} tokens ({} heavy {} >= 5K) — hand off to a fresh thread to drop stale bloat.",
                fmt_audit_tokens(largest_tool_tokens),
                heavy_tool_count,
                if heavy_tool_count == 1 { "call" } else { "calls" },
            ));
        }
        if image_read_tokens > 15_000 {
            insights.push(format!(
                "Heavy raw image reads added ~{} tokens — use downscaled attachments instead of reading full-size images.",
                fmt_audit_tokens(image_read_tokens),
            ));
        }
        if available_skills.len() > 15 {
            insights.push(format!(
                "{} available skills add ~{} frontmatter tokens every session (only {} loaded here) — apply a per-project Skill Profile preset to trim session frontmatter overhead.",
                available_skills.len(),
                fmt_audit_tokens(skills_frontmatter_tokens),
                loaded_skills.len(),
            ));
        } else if available_skills.len() == 15 && skills_frontmatter_tokens >= 1_200 {
            insights.push(format!(
                "{} available skills add ~{} frontmatter tokens every session (only {} loaded here).",
                available_skills.len(),
                fmt_audit_tokens(skills_frontmatter_tokens),
                loaded_skills.len(),
            ));
        }
        if let Some(heavy) = analytics.timeline.iter().filter(|p| p.tools >= 10).max_by_key(|p| p.total) {
            insights.push(format!(
                "Turn #{} ran {} tool calls ({} billed prompt tokens) — splitting big tasks lowers repeat context billing.",
                heavy.turn,
                heavy.tools,
                fmt_audit_tokens(heavy.total),
            ));
        }
        let denom = (instructions_tokens + skills_loaded_tokens + skills_frontmatter_tokens + tool_read_tokens + tool_run_tokens + tool_edit_tokens + tool_search_tokens + conversation_tokens + system_residual_tokens).max(1);
        if tool_run_tokens >= 2_500 && raw_shell_commands > 0 && !ztk_active {
            insights.push(format!(
                "Shell output is ~{} ({:.0}% of context) across {} raw {} — enable ztk in Budget or Settings → Agents to compress verbose output.",
                fmt_audit_tokens(tool_run_tokens),
                tool_run_tokens as f64 / denom as f64 * 100.0,
                raw_shell_commands,
                if raw_shell_commands == 1 { "command" } else { "commands" },
            ));
        } else if tool_run_tokens >= 4_000 && tool_run_tokens * 100 / denom >= 20 {
            insights.push(format!(
                "Shell output is ~{} ({:.0}% of context) — pipe verbose test/build logs through tail or quiet flags.",
                fmt_audit_tokens(tool_run_tokens),
                tool_run_tokens as f64 / denom as f64 * 100.0,
            ));
        } else if tool_read_tokens >= 6_000 && tool_read_tokens * 100 / denom >= 25 {
            insights.push(format!(
                "File reads are ~{} ({:.0}% of context) — narrow reads to specific line ranges on large files.",
                fmt_audit_tokens(tool_read_tokens),
                tool_read_tokens as f64 / denom as f64 * 100.0,
            ));
        }
        if instructions_tokens >= 3_000 {
            insights.push(format!(
                "Instruction files add ~{} static tokens on every turn across {} files.",
                fmt_audit_tokens(instructions_tokens),
                active_instructions.len(),
            ));
        }
        if used_tokens >= 20_000 && system_residual_tokens >= 20_000 && system_residual_tokens * 100 / used_tokens >= 30 {
            insights.push(format!(
                "System prompt & MCP tool schemas account for ~{} ({:.0}% of used context).",
                fmt_audit_tokens(system_residual_tokens),
                system_residual_tokens as f64 / used_tokens as f64 * 100.0,
            ));
        }
        insights.truncate(6);

        ContextAudit {
            used_tokens,
            window_size,
            instructions_tokens,
            skills_loaded_tokens,
            skills_frontmatter_tokens,
            tool_read_tokens,
            tool_run_tokens,
            tool_edit_tokens,
            tool_search_tokens,
            conversation_tokens,
            system_residual_tokens,
            scaled_to_window,
            loaded_skills,
            available_skills,
            top_contributors: contributors,
            insights,
            raw_shell_commands,
            ztk_shell_commands,
            large_edit_count,
            heavy_tool_count,
            largest_tool_tokens,
            image_read_tokens,
            tokens_per_turn,
        }
    }
}

/// Byte length of only the inserted and deleted lines between two texts so
/// edit-token estimates reflect the diff hunk rather than the whole file twice.
fn changed_diff_bytes(old: &str, new: &str) -> usize {
    if old == new {
        return 0;
    }
    if old.len().saturating_add(new.len()) > 200_000 {
        return old.len().saturating_add(new.len());
    }
    use similar::ChangeTag;
    similar::TextDiff::from_lines(old, new)
        .iter_all_changes()
        .filter(|c| matches!(c.tag(), ChangeTag::Insert | ChangeTag::Delete))
        .map(|c| c.value().len())
        .sum()
}

/// Lines added and removed between two texts.
pub fn count(old: &str, new: &str) -> (usize, usize) {
    if old == new {
        return (0, 0);
    }
    if old.len().saturating_add(new.len()) > 200_000 {
        return (new.lines().count(), old.lines().count());
    }
    use similar::ChangeTag;
    similar::TextDiff::from_lines(old, new).iter_all_changes().fold((0, 0), |(adds, dels), change| match change.tag() {
        ChangeTag::Insert => (adds + 1, dels),
        ChangeTag::Delete => (adds, dels + 1),
        ChangeTag::Equal => (adds, dels),
    })
}

/// Curated emojis auto-assigned to projects (and shared by all threads in a project).
pub const PROJECT_EMOJIS: &[&str] = &[
    "🚀", "⚡", "🔥", "✨", "🛠️", "📦",
    "🧩", "🌿", "🔮", "🎯", "🧠", "🎨",
    "🌊", "🦊", "🦉", "🐝", "🪐", "💎",
    "🧭", "📌", "🔬", "⚙️", "🌈", "🍀",
];

/// Deterministic default emoji for a project based on its path (`None` for Chats).
pub fn default_project_emoji(path: Option<&Path>) -> String {
    let Some(path) = path else {
        return "💬".to_string();
    };
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in path.to_string_lossy().as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    PROJECT_EMOJIS[(hash as usize) % PROJECT_EMOJIS.len()].to_string()
}

static NEXT_PROJECT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn next_project_id() -> u64 {
    NEXT_PROJECT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub struct Project {
    pub id: u64,
    pub name: String,
    /// `None` for regular chats, which aren't tied to a folder.
    pub path: Option<PathBuf>,
    /// Further folders the project spans, beside its main one.
    pub folders: Vec<PathBuf>,
    /// Emoji shown on every thread belonging to this project.
    pub emoji: String,
    pub threads: Vec<Thread>,
}
impl Project {
    pub fn chats() -> Self {
        Self {
            id: next_project_id(),
            name: "Chats".into(),
            path: None,
            folders: Vec::new(),
            emoji: default_project_emoji(None),
            threads: Vec::new(),
        }
    }
    pub fn open(entry: crate::settings::ProjectEntry) -> Self {
        let emoji = entry.emoji.unwrap_or_else(|| default_project_emoji(Some(&entry.path)));
        Self {
            id: next_project_id(),
            name: entry.name.unwrap_or_else(|| folder_name(&entry.path)),
            path: Some(entry.path),
            folders: entry.folders,
            emoji,
            threads: Vec::new(),
        }
    }
    /// How the project is saved; `None` for chats.
    pub fn entry(&self) -> Option<crate::settings::ProjectEntry> {
        let path = self.path.clone()?;
        let name = (self.name != folder_name(&path)).then(|| self.name.clone());
        let emoji = (self.emoji != default_project_emoji(Some(&path))).then(|| self.emoji.clone());
        Some(crate::settings::ProjectEntry { path, name, folders: self.folders.clone(), emoji })
    }
    /// Every folder the project spans, the main one first.
    pub fn roots(&self) -> Vec<PathBuf> {
        self.path.iter().chain(&self.folders).cloned().collect()
    }
    /// A path as the project sees it: relative to the root it is under, where it is
    /// under one. Paths in an added folder keep that folder's name in front.
    pub fn relative<'a>(&self, path: &'a Path) -> std::borrow::Cow<'a, Path> {
        if let Some(rest) = self.path.as_deref().and_then(|root| path.strip_prefix(root).ok()) {
            return rest.into();
        }
        for folder in &self.folders {
            if let Ok(rest) = path.strip_prefix(folder) {
                return Path::new(&folder_name(folder)).join(rest).into();
            }
        }
        path.into()
    }
}

/// A folder's last component, or the whole path when it has none.
pub fn folder_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// `~/…` for paths under the home directory.
pub fn tilde(path: &Path) -> String {
    match std::env::var_os("HOME").and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// How much of the earlier conversation a handoff carries, in characters.
const BRIEF_BUDGET: usize = 60_000;
const BRIEF_MESSAGE: usize = 4_000;
/// The latest messages matter most to picking up, so they keep more.
const BRIEF_RECENT_MESSAGE: usize = 12_000;
const BRIEF_RECENT_COUNT: usize = 2;
const BRIEF_TOOLS: usize = 12;
const BRIEF_PLAN: usize = 6_000;
const BRIEF_FILES: usize = 10_000;
const BRIEF_FAILURE: usize = 2_000;
const COMPACT_BRIEF_BUDGET: usize = 16_000;
const COMPACT_MESSAGE: usize = 1_500;
const COMPACT_RECENT_MESSAGE: usize = 4_000;
const COMPACT_PLAN: usize = 2_000;
const COMPACT_FILES: usize = 2_000;

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}… [cut]", &text[..end]),
        None => text.to_string(),
    }
}

/// The last `max` characters of `text`, where errors usually are.
fn clip_tail(text: &str, max: usize) -> String {
    let text = text.trim();
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let start = text.char_indices().nth(count - max).map_or(0, |(i, _)| i);
    format!("[cut] …{}", &text[start..])
}

/// The last `max_bytes` UTF-8 bytes of `text`, keeping the result <= `max_bytes`.
fn clip_tail_bytes(text: &str, max_bytes: usize) -> String {
    let text = text.trim();
    if text.len() <= max_bytes {
        return text.to_string();
    }
    const PREFIX: &str = "[cut] …";
    if max_bytes <= PREFIX.len() {
        return String::new();
    }
    let tail_budget = max_bytes - PREFIX.len();
    let mut start = text.len().saturating_sub(tail_budget);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("{PREFIX}{}", &text[start..])
}

const REDACTED: &str = "[redacted]";
/// Prefixes of well-known credential formats.
const TOKEN_PREFIXES: &[&str] = &[
    "sk-", "sk_live_", "sk_test_", "rk_live_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_",
    "github_pat_", "glpat-", "xoxb-", "xoxp-", "xoxa-", "AKIA", "ASIA", "AIza",
];
/// Names whose assigned value is a credential.
const SECRET_KEYS: &[&str] = &[
    "api_key", "apikey", "api-key", "password", "passwd", "secret", "token", "authorization",
    "access_key", "private_key", "credential",
];

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Byte ranges of `line` that hold credentials: well-known token formats,
/// values assigned to secret-sounding names, and bearer tokens.
fn secret_ranges(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let lower = line.to_ascii_lowercase();
    let mut ranges = Vec::new();
    // A run of token characters from `start`.
    let run = |start: usize| start + bytes[start..].iter().take_while(|b| is_token_byte(**b)).count();
    for start in 0..bytes.len() {
        if start > 0 && is_token_byte(bytes[start - 1]) {
            continue;
        }
        if let Some(prefix) = TOKEN_PREFIXES.iter().find(|p| bytes[start..].starts_with(p.as_bytes())) {
            let end = run(start);
            if end - start >= prefix.len() + 12 {
                ranges.push((start, end));
            }
        }
        for scheme in [&b"bearer "[..], &b"basic "[..]] {
            if lower.as_bytes()[start..].starts_with(scheme) {
                let from = start + scheme.len();
                let end = from + bytes[from..].iter().take_while(|b| !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b'`')).count();
                if end - from >= 8 {
                    ranges.push((from, end));
                }
            }
        }
    }
    for key in SECRET_KEYS {
        let mut at = 0;
        while let Some(found) = lower[at..].find(key) {
            let mut i = at + found + key.len();
            at = i;
            // The rest of the name, a closing quote, then `=` or `:`.
            while i < bytes.len() && is_token_byte(bytes[i]) {
                i += 1;
            }
            while i < bytes.len() && matches!(bytes[i], b'"' | b'\'' | b' ' | b'\t') {
                i += 1;
            }
            if i >= bytes.len() || !matches!(bytes[i], b'=' | b':') {
                continue;
            }
            while i < bytes.len() && matches!(bytes[i], b'=' | b':' | b'>' | b' ' | b'\t' | b'"' | b'\'') {
                i += 1;
            }
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'`')
            {
                i += 1;
            }
            let value = &line[start..i];
            // `Authorization: Bearer …` is masked by the scheme rule above.
            if value.eq_ignore_ascii_case("bearer") || value.eq_ignore_ascii_case("basic") {
                continue;
            }
            // References like `${API_KEY}` or `process.env.TOKEN` aren't secrets,
            // nor are counts like `tokens: 12000`.
            let reference = value.starts_with(['$', '{', '<', '[', '('])
                || value.to_ascii_lowercase().contains("env")
                || value.bytes().all(|b| b.is_ascii_digit() || b == b'.');
            if value.len() >= 6 && !reference {
                ranges.push((start, i));
            }
        }
    }
    ranges.sort();
    ranges
}

/// Replace credentials in `text` before it goes to a different provider.
/// Only the values are masked, so the line around them still reads. The
/// complete original remains in the local transcript for the user.
fn redact(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_key = false;
    for line in text.lines() {
        if !in_key && line.contains("-----BEGIN") && line.contains("PRIVATE KEY") {
            in_key = true;
            out.push(format!("{REDACTED} private key"));
        }
        if in_key {
            if line.contains("-----END") {
                in_key = false;
            }
            continue;
        }
        let mut masked = String::with_capacity(line.len());
        let mut last = 0;
        for (start, end) in secret_ranges(line) {
            if start < last {
                last = last.max(end);
                continue;
            }
            masked.push_str(&line[last..start]);
            masked.push_str(REDACTED);
            last = end;
        }
        masked.push_str(&line[last.min(line.len())..]);
        out.push(masked);
    }
    out.join("\n")
}

fn handoff_text(text: &str, max: usize) -> String {
    clip(&redact(text), max)
}

/// Bound oversized tool output before redaction so 50k+ token outputs are
/// never scanned or copied in full into handoff summaries.
fn bounded_redact_tail(text: &str, max: usize) -> String {
    let pre_limit = max.saturating_mul(2).max(4_096);
    if text.len() > pre_limit {
        clip_tail(&redact(&clip_tail(text, pre_limit)), max)
    } else {
        clip_tail(&redact(text), max)
    }
}

fn brief_section(
    out: &mut String,
    heading: &str,
    count: usize,
    lines: impl Iterator<Item = String>,
    budget: usize,
) {
    if count == 0 {
        return;
    }

    out.push_str(&format!("\n\n## {heading}\n"));
    let mut remaining = budget;
    let mut shown = 0;
    for line in lines {
        if line.len() >= remaining {
            break;
        }
        out.push('\n');
        out.push_str(&line);
        remaining -= line.len() + 1;
        shown += 1;
    }
    if shown < count {
        out.push_str(&format!("\n- …and {} more", count - shown));
    }
}

/// Build a bounded handoff digest of the whole thread for an agent that
/// hasn't seen it. Thoughts, permissions, notices, sign-in details, and tool
/// output are left out, except the output of a tool that failed in the last
/// turn.
pub fn brief(blocks: &[Block], plan: &[(Step, String)], from: &str, to: &str) -> String {
    let (from_name, to_name) = (clip(from, 100), clip(to, 100));
    let intro = format!(
        "<handoff>\nThis thread was being worked on by {from_name} and has been handed to you ({to_name}). \
         You didn't see the turns before this, so below is a digest of them. The files on disk \
         are as {from_name} left them; read them again rather than trusting the digest for their contents. \
         Pick up from here; the user's new message follows the digest.\n\n## Conversation\n\n"
    );
    digest(blocks, plan, from, intro, "Files changed in this thread")
}

/// Build a bounded handoff digest for an agent that resumes its own earlier
/// session. `blocks` are only the ones since it left.
pub fn delta_brief(blocks: &[Block], plan: &[(Step, String)], from: &str, to: &str) -> String {
    let (from_name, to_name) = (clip(from, 100), clip(to, 100));
    let intro = format!(
        "<handoff>\nYou ({to_name}) worked on this thread earlier, and your session has been resumed, \
         so you remember your own turns. Other agents took over after you left; {from_name} hands it \
         back to you now. Below is a digest of what happened since you left. The files on disk are \
         as {from_name} left them; read them again rather than trusting the digest or your memory \
         for their contents. Pick up from here; the user's new message follows the digest.\n\n\
         ## Since you left\n\n"
    );
    digest(blocks, plan, from, intro, "Files changed since you left")
}

/// Wrap a note `from` wrote for `to` as the handoff it sends.
pub fn note_brief(note: &str, from: &str, to: &str, resumed: bool) -> String {
    let (from_name, to_name) = (clip(from, 100), clip(to, 100));
    let lead = if resumed {
        format!(
            "You ({to_name}) worked on this thread earlier, and your session has been resumed, so you \
             remember your own turns. {from_name} has had it since and hands it back to you now."
        )
    } else {
        format!("This thread was being worked on by {from_name} and has been handed to you ({to_name}).")
    };
    format!(
        "<handoff>\n{lead} Below is the note {from_name} wrote for you before leaving. The files on disk \
         are as {from_name} left them; read them again rather than trusting the note for their contents. \
         Pick up from here; the user's new message follows the note.\n\n## Note from {from_name}\n\n{}\n</handoff>",
        handoff_text(note, BRIEF_BUDGET - 1_000)
    )
}

/// Structured working-memory snapshot extracted from a thread for handoffs and
/// context compaction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkingMemory {
    pub objective: String,
    pub invariants: Vec<String>,
    pub changed_files: Vec<(PathBuf, usize, usize)>,
    pub diff_summary: String,
    pub last_prove: Option<String>,
    pub plan_progress: Vec<(Step, String)>,
}

const WORKING_MEMORY_DIFF_BYTES: usize = 1_500;
const WORKING_MEMORY_BRIEF_LIMIT: usize = 4_000;
const MAX_COMBINED_DIFF_BYTES: usize = 64 * 1024;

impl WorkingMemory {
    /// Extract structured working memory from transcript `blocks` and `plan`.
    fn from_blocks_and_plan(blocks: &[Block], plan: &[(Step, String)], root: Option<&Path>) -> Self {
        let objective = blocks
            .iter()
            .find_map(|block| match block {
                Block::User(msg) if !msg.text.trim().is_empty() => Some(handoff_text(&msg.text, 500)),
                _ => None,
            })
            .unwrap_or_default();

        let changes = changes_in(blocks);
        let mut changed_files = Vec::with_capacity(changes.len());
        let mut combined_diff = String::new();
        for change in &changes {
            let display_path = root
                .and_then(|r| change.path.strip_prefix(r).ok())
                .map(PathBuf::from)
                .unwrap_or_else(|| change.path.clone());
            changed_files.push((display_path.clone(), change.adds, change.dels));

            if combined_diff.len() < MAX_COMBINED_DIFF_BYTES {
                let rel = display_path.to_string_lossy();
                let old_text = change.old.as_deref().unwrap_or("");
                let remaining = MAX_COMBINED_DIFF_BYTES
                    .saturating_sub(combined_diff.len())
                    .min(8 * 1024);
                if old_text.len() + change.new.len() > 200_000 {
                    let marker = format!(
                        "--- a/{rel}\n+++ b/{rel}\n@@ large diff (+{} -{} lines) truncated @@\n",
                        change.adds, change.dels
                    );
                    combined_diff.push_str(clip(&marker, remaining).as_str());
                } else {
                    let unified = similar::TextDiff::from_lines(old_text, &change.new)
                        .unified_diff()
                        .context_radius(3)
                        .header(&format!("a/{rel}"), &format!("b/{rel}"))
                        .to_string();
                    if unified.len() <= remaining {
                        combined_diff.push_str(&unified);
                    } else {
                        combined_diff.push_str(clip(&unified, remaining).as_str());
                    }
                }
            }
        }

        let diff_summary = if combined_diff.is_empty() {
            String::new()
        } else {
            redact(&crate::codebase_index::summarize_unified_diff(
                &combined_diff,
                WORKING_MEMORY_DIFF_BYTES,
            ))
        };

        let last_prove = blocks.iter().rev().find_map(|block| match block {
            Block::Tool(tool) if tool.kind == Kind::Execute => {
                let status = match tool.status {
                    Status::Done => "passed",
                    Status::Failed => "failed",
                    Status::Running | Status::Pending => "running",
                };
                let title = handoff_text(&tool.title, 160);
                if tool.status == Status::Failed && !tool.output.trim().is_empty() {
                    let tail = bounded_redact_tail(&tool.output, 200);
                    Some(format!("{title} ({status}): {tail}"))
                } else {
                    Some(format!("{title} ({status})"))
                }
            }
            _ => None,
        });

        let plan_progress = plan
            .iter()
            .map(|(step, text)| (*step, handoff_text(text, 200)))
            .collect();

        Self {
            objective,
            invariants: Vec::new(),
            changed_files,
            diff_summary,
            last_prove,
            plan_progress,
        }
    }

    /// Format this working memory snapshot as a bounded, redacted handoff brief.
    pub fn to_handoff_brief(&self) -> String {
        if self.objective.is_empty()
            && self.invariants.is_empty()
            && self.changed_files.is_empty()
            && self.diff_summary.is_empty()
            && self.last_prove.is_none()
            && self.plan_progress.is_empty()
        {
            return String::new();
        }

        let mut out = String::from("## Working Memory");
        if !self.objective.trim().is_empty() {
            out.push_str(&format!("\nObjective: {}", handoff_text(&self.objective, 500)));
        }
        if !self.invariants.is_empty() {
            out.push_str("\nInvariants:");
            for inv in self.invariants.iter().take(8) {
                out.push_str(&format!("\n- {}", handoff_text(inv, 240)));
            }
        }
        if !self.changed_files.is_empty() {
            out.push_str("\nChanged files:");
            for (path, adds, dels) in self.changed_files.iter().take(12) {
                out.push_str(&format!(
                    "\n- {} (+{adds} -{dels})",
                    handoff_text(&path.to_string_lossy(), 200)
                ));
            }
            if self.changed_files.len() > 12 {
                out.push_str(&format!("\n- (+{} others)", self.changed_files.len() - 12));
            }
        }
        if !self.diff_summary.trim().is_empty() {
            out.push_str(&format!(
                "\nDiff summary:\n{}",
                handoff_text(&self.diff_summary, WORKING_MEMORY_DIFF_BYTES)
            ));
        }
        if let Some(prove) = &self.last_prove {
            out.push_str(&format!("\nLast prove: {}", handoff_text(prove, 400)));
        }
        if !self.plan_progress.is_empty() {
            out.push_str("\nPlan progress:");
            for (step, text) in self.plan_progress.iter().take(12) {
                let mark = match step {
                    Step::Done => "[x]",
                    Step::Doing => "[~]",
                    Step::Todo => "[ ]",
                };
                out.push_str(&format!("\n- {mark} {}", handoff_text(text, 200)));
            }
            if self.plan_progress.len() > 12 {
                out.push_str(&format!("\n- (+{} others)", self.plan_progress.len() - 12));
            }
        }
        clip(&out, WORKING_MEMORY_BRIEF_LIMIT)
    }
}

impl Thread {
    /// Extract structured working memory for handoffs and compaction.
    pub fn working_memory(&self, root: Option<&Path>) -> WorkingMemory {
        WorkingMemory::from_blocks_and_plan(&self.blocks, &self.plan, root)
    }

    /// Effective token limit for the context kill switch on this thread, if
    /// context usage has been reported.
    pub fn context_handoff_limit(&self, token_cap: u64) -> Option<(u64, u64, u64)> {
        let (used, window) = self.usage?;
        if used == 0 {
            return None;
        }
        let limit = crate::settings::Settings::context_handoff_limit(token_cap, window);
        Some((used, window, limit))
    }

    /// Compact digest of this thread's conversation and touched files for
    /// carrying work cleanly into a fresh thread.
    pub fn compact_digest(&self, agent_name: &str) -> String {
        let title = handoff_text(&self.title, 200);
        digest_with(
            &self.blocks,
            &self.plan,
            agent_name,
            format!("<handoff>\nContinuing from thread \"{title}\".\n"),
            "Files touched",
            DigestConfig::COMPACT,
        )
    }

    /// Wrap a note written by `agent_name` for continuing in a fresh thread.
    pub fn fresh_note_brief(&self, note: &str, agent_name: &str) -> String {
        let from_name = clip(agent_name, 100);
        let title = handoff_text(&self.title, 200);
        format!(
            "<handoff>\nContinuing from thread \"{title}\", which was being worked on by {from_name}. \
             Below is the handoff note {from_name} wrote before opening this fresh thread. The files on disk \
             are as {from_name} left them; read them again rather than trusting the note for their contents. \
             Pick up from here; the user's new message follows the note.\n\n## Note from {from_name}\n\n{}\n</handoff>",
            handoff_text(note, BRIEF_BUDGET - 1_000)
        )
    }
}

struct DigestConfig {
    total_budget: usize,
    message_limit: usize,
    recent_message_limit: usize,
    plan_budget: usize,
    files_budget: usize,
    dedup_working_memory: bool,
}

impl DigestConfig {
    const STANDARD: Self = Self {
        total_budget: BRIEF_BUDGET,
        message_limit: BRIEF_MESSAGE,
        recent_message_limit: BRIEF_RECENT_MESSAGE,
        plan_budget: BRIEF_PLAN,
        files_budget: BRIEF_FILES,
        dedup_working_memory: false,
    };

    const COMPACT: Self = Self {
        total_budget: COMPACT_BRIEF_BUDGET,
        message_limit: COMPACT_MESSAGE,
        recent_message_limit: COMPACT_RECENT_MESSAGE,
        plan_budget: COMPACT_PLAN,
        files_budget: COMPACT_FILES,
        dedup_working_memory: true,
    };
}

fn digest(blocks: &[Block], plan: &[(Step, String)], from: &str, out: String, files_heading: &str) -> String {
    digest_with(blocks, plan, from, out, files_heading, DigestConfig::STANDARD)
}

fn digest_with(
    blocks: &[Block],
    plan: &[(Step, String)],
    from: &str,
    mut out: String,
    files_heading: &str,
    cfg: DigestConfig,
) -> String {
    let has_handoff_tag = out.starts_with("<handoff>");
    let wm_brief = WorkingMemory::from_blocks_and_plan(blocks, plan, None).to_handoff_brief();
    if !wm_brief.is_empty() {
        if let Some(rest) = out.strip_prefix("<handoff>\n") {
            out = format!("<handoff>\n{wm_brief}\n\n{rest}");
        } else {
            out = format!("{wm_brief}\n\n{out}");
        }
    }
    let mut by: Vec<&str> = vec![from; blocks.len()];
    let mut current = from;
    for (i, block) in blocks.iter().enumerate().rev() {
        if let Block::Handoff { from, .. } = block {
            current = from;
        }
        by[i] = current;
    }
    // The last few messages keep more of their text.
    let recent: Vec<usize> = blocks
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, block)| match block {
            Block::User(_) => true,
            Block::Text(text) => !text.trim().is_empty(),
            _ => false,
        })
        .map(|(i, _)| i)
        .take(BRIEF_RECENT_COUNT)
        .collect();
    let limit = |i: usize| {
        if recent.contains(&i) {
            cfg.recent_message_limit
        } else {
            cfg.message_limit
        }
    };
    let mut entries: Vec<String> = Vec::new();
    let mut tools: Vec<String> = Vec::new();
    let mut more_tools = 0;
    let flush = |entries: &mut Vec<String>, tools: &mut Vec<String>, more: &mut usize| {
        if !tools.is_empty() {
            let mut list = std::mem::take(tools).join("\n");
            if *more > 0 {
                list.push_str(&format!("\n- …and {more} more"));
            }
            entries.push(list);
            *more = 0;
        }
    };
    for (i, block) in blocks.iter().enumerate() {
        match block {
            Block::Tool(t) => {
                if tools.len() < BRIEF_TOOLS {
                    let failed = if t.status == Status::Failed {
                        " (failed)"
                    } else {
                        ""
                    };
                    tools.push(format!(
                        "- {}: {}{failed}",
                        kind_name(t.kind),
                        handoff_text(&t.title, 200)
                    ));
                } else {
                    more_tools += 1;
                }
                continue;
            }
            Block::Thought(_)
            | Block::Permission(_)
            | Block::Notice(_)
            | Block::SignIn { .. }
            | Block::TurnEnded { .. } => continue,
            _ => {}
        }
        flush(&mut entries, &mut tools, &mut more_tools);
        match block {
            Block::User(m) => entries.push(format!(
                "**User:** {}",
                handoff_text(&m.text, limit(i))
            )),
            Block::Text(text) if !text.trim().is_empty() => entries.push(format!(
                "**{}:** {}",
                clip(by[i], 100),
                handoff_text(text, limit(i))
            )),
            Block::Ask(ask) => {
                let answer = match &ask.outcome {
                    Some(AskOutcome::Answered(answers)) => answers
                        .iter()
                        .map(|(q, a)| format!("{q}: {a}"))
                        .collect::<Vec<_>>()
                        .join("; "),
                    Some(AskOutcome::Skipped) => "skipped".into(),
                    Some(AskOutcome::Dismissed) | None => "not answered".into(),
                };
                entries.push(format!(
                    "**{} asked:** {}\n**User answered:** {}",
                    clip(by[i], 100),
                    handoff_text(&ask.message, 500),
                    handoff_text(&answer, 1_000)
                ));
            }
            Block::Handoff { from, to, .. } => entries.push(format!(
                "— handed off from {} to {} —",
                clip(from, 100),
                clip(to, 100)
            )),
            Block::Shell(s) => {
                let exit = s
                    .exit_code
                    .map_or_else(|| "running".into(), |c| format!("exit {c}"));
                let out = bounded_redact_tail(&s.output, 500);
                if out.is_empty() {
                    entries.push(format!(
                        "**Shell (`$ {}`, {exit})**",
                        handoff_text(&s.command, 200)
                    ));
                } else {
                    entries.push(format!(
                        "**Shell (`$ {}`, {exit}):**\n```\n{}\n```",
                        handoff_text(&s.command, 200),
                        out.replace("```", "'''")
                    ));
                }
            }
            _ => {}
        }
    }
    flush(&mut entries, &mut tools, &mut more_tools);
    if entries.is_empty() {
        entries.push("Nothing new was said.".into());
    }
    let changes = changes_in(blocks);
    let include_plan = !plan.is_empty()
        && !(cfg.dedup_working_memory && wm_brief.contains("\nPlan progress:"));
    let include_files = !changes.is_empty()
        && !(cfg.dedup_working_memory && wm_brief.contains("\nChanged files:"));

    // Why the last turn stopped short is the first thing the next agent needs.
    let last_turn = blocks.iter().rposition(|b| matches!(b, Block::User(_))).unwrap_or(0);
    let failure = blocks[last_turn..].iter().rev().find_map(|b| match b {
        Block::Tool(t) if t.status == Status::Failed && !t.output.trim().is_empty() => Some(t),
        _ => None,
    });

    let failure_reserve = if failure.is_some() { BRIEF_FAILURE + 128 } else { 0 };
    let plan_reserve = if include_plan { cfg.plan_budget + 64 } else { 0 };
    let files_reserve = if include_files { cfg.files_budget + 64 } else { 0 };
    let closing_reserve = if has_handoff_tag { 16 } else { 0 };
    let conversation_budget = cfg.total_budget.saturating_sub(
        out.len() + failure_reserve + plan_reserve + files_reserve + closing_reserve + 32,
    );
    let mut total: usize = entries.iter().map(|entry| entry.len() + 2).sum();
    let mut dropped = 0;
    while total > conversation_budget && dropped + 2 < entries.len() {
        dropped += 1;
        total -= entries[dropped].len() + 2;
    }
    if dropped > 0 {
        entries.splice(
            1..=dropped,
            [format!("[{dropped} earlier entries left out]")],
        );
    }
    let entries_text = entries.join("\n\n");
    if cfg.dedup_working_memory && entries_text.len() > conversation_budget {
        if conversation_budget >= 32 {
            out.push_str(&clip_tail_bytes(&entries_text, conversation_budget));
        }
    } else {
        out.push_str(&entries_text);
    }

    if let Some(tool) = failure {
        let title = handoff_text(&tool.title, 200);
        let output = bounded_redact_tail(&tool.output, BRIEF_FAILURE - title.len().min(400) - 64);
        out.push_str(&format!(
            "\n\n## Last failed tool\n\n- {}: {title}\n```\n{}\n```",
            kind_name(tool.kind),
            output.replace("```", "'''")
        ));
    }

    if include_plan {
        let plan_lines = plan.iter().map(|(step, text)| {
            let mark = match step {
                Step::Done => "[x]",
                Step::Doing => "[~]",
                Step::Todo => "[ ]",
            };
            format!("- {mark} {}", handoff_text(text, 300))
        });
        brief_section(&mut out, "Plan", plan.len(), plan_lines, cfg.plan_budget);
    }

    if include_files {
        let files = changes.iter().map(|change| {
            let state = if change.old.is_none() {
                "created"
            } else {
                "edited"
            };
            format!(
                "- {} ({state}, +{} −{})",
                handoff_text(&change.path.to_string_lossy(), 300),
                change.adds,
                change.dels
            )
        });
        brief_section(&mut out, files_heading, changes.len(), files, cfg.files_budget);
    }
    if has_handoff_tag {
        out.push_str("\n</handoff>");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ToolPatch;

    #[test]
    fn last_active_is_the_latest_time_or_now_while_busy() {
        let mut t = Thread::new(1, 0);
        assert_eq!(t.last_active(), None);
        t.mark_active(1_000);
        t.mark_active(5_000);
        t.mark_active(3_000);
        assert_eq!(t.started(), Some(1_000));
        assert_eq!(t.last_active(), Some(5_000));
        t.state = ThreadState::Running;
        assert!(t.last_active().unwrap() > 5_000);
    }

    fn edit(id: &str, status: Status, old: &str, new: &str) -> Event {
        Event::Tool {
            id: id.into(),
            patch: ToolPatch {
                status: Some(status),
                diffs: Some(vec![FileDiff { path: "a.rs".into(), old: Some(old.into()), new: new.into() }]),
                ..Default::default()
            },
        }
    }

    /// What the user has said so far, in order.
    fn said(t: &Thread) -> Vec<&str> {
        t.blocks.iter().filter_map(|b| if let Block::User(m) = b { Some(m.text.as_ref()) } else { None }).collect()
    }

    #[test]
    fn folds_events_into_blocks() {
        let mut t = Thread::new(1, 0);
        t.apply(Event::Text("Hel".into()));
        t.apply(Event::Text("lo".into()));
        t.apply(Event::Tool { id: "1".into(), patch: ToolPatch { title: Some("read".into()), ..Default::default() } });
        t.apply(Event::Tool { id: "1".into(), patch: ToolPatch { status: Some(Status::Done), ..Default::default() } });
        t.apply(Event::Text("Done".into()));
        assert_eq!(t.blocks.len(), 3);
        assert!(matches!(&t.blocks[0], Block::Text(s) if s == "Hello"));
        assert!(matches!(&t.blocks[1], Block::Tool(c) if c.title == "read" && c.status == Status::Done));
    }

    fn listen(t: &mut Thread) -> futures::channel::mpsc::UnboundedReceiver<Command> {
        let (commands, receiver) = futures::channel::mpsc::unbounded();
        t.session = Some(Session {
            generation: 0,
            commands,
            _driver: Task::ready(()),
            _listener: Task::ready(()),
        });
        receiver
    }

    fn ut(m: &str, s: &str) -> Event {
        Event::UserText { message: Some(m.into()), text: s.into() }
    }

    #[test]
    fn replayed_prompts_become_turns() {
        let mut t = Thread::new(1, 0);
        t.importing = true;
        for e in [
            ut("u1", "first question"),
            Event::Text("first answer".into()),
            ut("u2", "second "),
            ut("u2", "question"),
            Event::Text("second answer".into()),
        ] {
            t.apply(e);
        }
        let users: Vec<_> = t
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::User(m) => Some(m.text.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["first question", "second question"]);
        assert!(!t.blocks.iter().any(|b| matches!(b, Block::TurnEnded { .. })));
        assert!(matches!(t.blocks.last(), Some(Block::Text(s)) if s == "second answer"));
    }

    #[test]
    fn replayed_usage_sets_baseline_without_turn_cost() {
        let mut t = Thread::new(1, 0);
        t.importing = true;
        t.apply(Event::Usage { used: 10, size: 100, cost: Some((5.0, "USD".into())) });
        assert_eq!(t.turn_cost, 0.0);
        assert_eq!(t.cost, Some((5.0, "USD".into())));
    }

    #[test]
    fn user_text_outside_import_is_ignored() {
        let mut t = Thread::new(1, 0);
        t.apply(ut("u1", "stray"));
        assert!(t.blocks.is_empty());
    }

    #[test]
    fn import_ready_marks_activity() {
        let mut t = Thread::new(1, 0);
        t.importing = true;
        assert!(t.last_active().is_none());
        t.apply(Event::Ready {
            agent: "Claude Code".into(),
            settings: Vec::new(),
            session: "s".into(),
            history: History::Kept,
            supports_steering: false,
        });
        assert!(!t.importing);
        assert!(t.last_active().is_some());
    }

    #[test]
    fn failed_import_ends_importing_and_frees_the_session() {
        let mut t = Thread::new(1, 0);
        t.session_id = Some("s".into());
        t.importing = true;
        t.apply(Event::Closed(Some(Failure::Other("Session not found".into()))));
        assert!(!t.importing);
        assert_eq!(t.replay_message, None);
        assert_eq!(t.session_id, None, "a blank thread doesn't hold the session");
        assert!(t.state == ThreadState::Failed);
        assert!(t.problem.as_deref().is_some_and(|p| p.contains("Session not found")));
    }

    #[test]
    fn import_cut_off_midway_keeps_the_session() {
        let mut t = Thread::new(1, 0);
        t.session_id = Some("s".into());
        t.importing = true;
        t.apply(ut("u1", "first question"));
        t.apply(Event::Closed(None));
        assert!(!t.importing);
        assert_eq!(t.replay_message, None);
        assert_eq!(t.session_id.as_deref(), Some("s"));
    }

    #[test]
    fn import_ready_settles_replayed_tools() {
        let mut t = Thread::new(1, 0);
        t.importing = true;
        t.apply(ut("u1", "first question"));
        t.apply(Event::Tool { id: "t1".into(), patch: ToolPatch { status: Some(Status::Running), ..Default::default() } });
        t.apply(Event::Ready {
            agent: "Claude Code".into(),
            settings: Vec::new(),
            session: "s".into(),
            history: History::Kept,
            supports_steering: false,
        });
        assert!(matches!(&t.blocks[1], Block::Tool(c) if c.status == Status::Failed), "nothing keeps spinning");
    }

    #[test]
    fn reset_for_import_leaves_no_stale_turn_state() {
        let mut t = Thread::new(1, 0);
        for b in ["one", "two", "three"] {
            t.blocks.push(Block::User(Message::now(b)));
        }
        t.settle(None);
        t.turn_checkpoints.push((2, "tree".into()));
        t.turn_diffs.push(TurnDiffSummary { turn_block: 2, pre_tree: None, post_tree: None, files: Vec::new() });
        t.replay_message = Some("u9".into());
        t.reset_for_import();
        assert!(t.blocks.is_empty());
        assert_eq!(t.turn_start, 0);
        assert_eq!(t.replay_message, None);
        assert!(t.turn_checkpoints.is_empty());
        assert!(t.turn_diffs.is_empty());
        // A replayed tool call before any prompt slices from the turn's start.
        t.importing = true;
        t.apply(Event::Tool { id: "t1".into(), patch: ToolPatch::default() });
        assert_eq!(t.blocks.len(), 1);
    }

    #[test]
    fn chat_only_blocks_are_detected() {
        let mut t = Thread::new(1, 0);
        t.blocks.push(Block::User(Message::now("hi")));
        assert!(!t.has_chat_only_blocks());
        t.blocks.push(Block::Shell(ShellExecution {
            id: 1,
            command: "ls".into(),
            cwd: PathBuf::from("/"),
            output: String::new(),
            exit_code: Some(0),
            running: false,
            attached_to_agent: false,
            consumed: false,
            at: 0,
        }));
        assert!(t.has_chat_only_blocks());
    }

    fn prompts(receiver: &mut futures::channel::mpsc::UnboundedReceiver<Command>) -> Vec<String> {
        std::iter::from_fn(|| receiver.try_recv().ok())
            .filter_map(|command| {
                if let Command::Prompt(prompt) = command {
                    Some(prompt)
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn handoff_rejects_pending_work_and_sends_a_safe_digest_once() {
        let mut t =
            Thread::with_disabled_skills(1, 0, vec![PathBuf::from("/tmp/private/SKILL.md")]);
        t.prompt(
            "make the greeting louder",
            "make the greeting louder".into(),
        );
        t.apply(edit("1", Status::Done, "hi", "HI"));
        t.apply(Event::Thought("secret musing".into()));
        t.apply(Event::Text("Made it louder.".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        t.session_id = Some("old-provider-session".into());
        t.state = ThreadState::Running;
        assert!(!t.hand_off(1, "Claude Code", "Codex", Vec::new()));
        assert_eq!(t.agent, 0);
        t.state = ThreadState::Done;

        assert!(t.hand_off(
            1,
            "Claude Code",
            "Codex",
            vec![("model".into(), "gpt".into())]
        ));
        assert_eq!(
            t.disabled_skills,
            vec![PathBuf::from("/tmp/private/SKILL.md")]
        );
        assert!(t.session.is_none() && t.session_id.is_none());
        assert!(
            matches!(t.blocks.last(), Some(Block::Handoff { from, to, .. }) if from == "Claude Code" && to == "Codex")
        );

        let mut receiver = listen(&mut t);
        t.submit("now add a wave", "now add a wave".into(), false);
        assert!(prompts(&mut receiver).is_empty());
        assert_eq!(t.queued.len(), 1);
        t.apply(Event::Ready {
            agent: "Codex".into(),
            settings: Vec::new(),
            session: "new-provider-session".into(),
            history: History::New,
            supports_steering: false,
        });
        let first = prompts(&mut receiver);
        assert_eq!(first.len(), 1);
        assert!(
            first[0].starts_with("<handoff>") && first[0].ends_with("</handoff>\n\nnow add a wave")
        );
        assert!(first[0].contains("**User:** make the greeting louder"));
        assert!(first[0].contains("**Claude Code:** Made it louder."));
        assert!(first[0].contains("## Files changed in this thread"));
        assert!(!first[0].contains("secret musing"));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        t.submit("thanks", "thanks".into(), false);
        assert_eq!(prompts(&mut receiver), ["thanks"]);
    }

    #[test]
    fn handoff_block_round_trips_through_sqlite_json_shape() {
        let encoded = serde_json::to_string(&Block::Handoff {
            from: "Claude Code".into(),
            to: "Codex".into(),
            at: 42,
            brief: "bounded digest".into(),
            session: Some("s-1".into()),
            picks: vec![("model".into(), "opus".into())],
            delta: true,
            note: false,
        })
        .unwrap();
        let decoded: Block = serde_json::from_str(&encoded).unwrap();
        assert!(
            matches!(decoded, Block::Handoff { from, to, at: 42, brief, session, picks, delta: true, .. }
                if from == "Claude Code" && to == "Codex" && brief == "bounded digest"
                    && session.as_deref() == Some("s-1") && picks == [("model".to_string(), "opus".to_string())])
        );
        // Handoffs saved before sessions were kept still read back.
        let old: Block = serde_json::from_str(
            r#"{"Handoff":{"from":"A","to":"B","at":1,"brief":"b"}}"#,
        )
        .unwrap();
        assert!(matches!(old, Block::Handoff { session: None, delta: false, .. }));
    }

    fn turn(t: &mut Thread, said: &str, reply: &str) {
        t.prompt(said.to_string(), said.into());
        t.apply(Event::Text(reply.into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
    }

    fn ready(t: &mut Thread, session: &str, history: History) {
        t.apply(Event::Ready {
            agent: "agent".into(),
            settings: Vec::new(),
            session: session.into(),
            history,
            supports_steering: false,
        });
    }

    #[test]
    fn handing_back_resumes_the_earlier_session_with_only_what_is_new() {
        let mut t = Thread::new(1, 0);
        let _a = listen(&mut t);
        ready(&mut t, "a-1", History::New);
        turn(&mut t, "first ask", "A did the first part");
        t.picks = vec![("model".into(), "opus".into())];
        assert!(t.hand_off(1, "A", "B", vec![("model".into(), "gpt".into())]));
        assert_eq!(t.picks, [("model".to_string(), "gpt".to_string())]);
        assert!(t.session_id.is_none());

        let _b = listen(&mut t);
        ready(&mut t, "b-1", History::New);
        turn(&mut t, "second ask", "B did the second part");
        assert!(t.hand_off(0, "B", "A", Vec::new()));
        assert_eq!(t.session_id.as_deref(), Some("a-1"));
        assert_eq!(t.picks, [("model".to_string(), "opus".to_string())]);
        let Some(Block::Handoff { brief, delta: true, session, .. }) = t.blocks.last() else {
            panic!("expected a delta handoff");
        };
        assert_eq!(session.as_deref(), Some("b-1"));
        assert!(brief.contains("You (A) worked on this thread earlier"));
        assert!(brief.contains("B did the second part"));
        assert!(!brief.contains("A did the first part"));
    }

    #[test]
    fn a_lost_session_widens_the_catch_up_to_the_whole_thread() {
        let mut t = Thread::new(1, 0);
        let _a = listen(&mut t);
        ready(&mut t, "a-1", History::New);
        turn(&mut t, "first ask", "A did the first part");
        assert!(t.hand_off(1, "A", "B", Vec::new()));
        let _b = listen(&mut t);
        ready(&mut t, "b-1", History::New);
        turn(&mut t, "second ask", "B did the second part");
        assert!(t.hand_off(0, "B", "A", Vec::new()));

        let mut back = listen(&mut t);
        t.submit("carry on", "carry on".into(), false);
        ready(&mut t, "a-2", History::Lost);
        let sent = prompts(&mut back);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("This thread was being worked on by B"));
        assert!(sent[0].contains("A did the first part") && sent[0].contains("B did the second part"));
        assert!(!t.blocks.iter().any(|b| matches!(b, Block::Notice(_))));
    }

    #[test]
    fn undo_restores_the_agent_session_and_choices_until_something_is_said() {
        let mut t = Thread::new(1, 0);
        let _a = listen(&mut t);
        ready(&mut t, "a-1", History::New);
        turn(&mut t, "first ask", "done");
        t.picks = vec![("model".into(), "opus".into())];
        let before = t.blocks.len();
        assert!(t.hand_off(1, "A", "B", Vec::new()));
        t.notice("B needs signing in");
        assert_eq!(t.undoable_hand_off(), Some("A"));
        assert!(t.undo_hand_off(0));
        assert_eq!(t.blocks.len(), before);
        assert_eq!((t.agent, t.session_id.as_deref()), (0, Some("a-1")));
        assert_eq!(t.picks, [("model".to_string(), "opus".to_string())]);
        assert_eq!(t.undoable_hand_off(), None);

        assert!(t.hand_off(1, "A", "B", Vec::new()));
        let _b = listen(&mut t);
        ready(&mut t, "b-1", History::New);
        t.submit("go on", "go on".into(), false);
        assert_eq!(t.undoable_hand_off(), None);
        assert!(!t.undo_hand_off(0));
    }

    #[test]
    fn redaction_masks_only_credential_values() {
        let text = "Use the secret manager for this.\n\
                    export OPENAI_API_KEY=sk-proj-abcdefghijklmnop1234\n\
                    curl -H 'Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload'\n\
                    password: \"hunter2hunter2\"\n\
                    token = process.env.GITHUB_TOKEN\n\
                    tokens: 12000\n\
                    my key is ghp_abcdefghijklmnopqrstuvwxyz0123 ok\n\
                    -----BEGIN RSA PRIVATE KEY-----\nMIIEow\n-----END RSA PRIVATE KEY-----\n\
                    pip install sk-learn";
        let out = redact(text);
        assert!(out.contains("Use the secret manager for this."));
        assert!(out.contains("export OPENAI_API_KEY=[redacted]"));
        assert!(out.contains("Bearer [redacted]"));
        assert!(out.contains("password: \"[redacted]\""));
        assert!(out.contains("token = process.env.GITHUB_TOKEN"));
        assert!(out.contains("tokens: 12000"));
        assert!(out.contains("my key is [redacted] ok"));
        assert!(out.contains("[redacted] private key") && !out.contains("MIIEow"));
        assert!(out.contains("pip install sk-learn"));
        assert!(!out.contains("hunter2") && !out.contains("eyJhbGci") && !out.contains("sk-proj"));
        // Text that isn't ASCII doesn't trip the byte scanning.
        assert_eq!(redact("café — naïve token: ünïcode-válue"), "café — naïve token: [redacted]");
    }

    #[test]
    fn a_pending_switch_holds_follow_ups_for_the_next_agent() {
        let mut t = Thread::new(1, 0);
        let mut a = listen(&mut t);
        ready(&mut t, "a-1", History::New);
        t.submit("start", "start".into(), false);
        assert_eq!(prompts(&mut a), ["start"]);
        t.switch = Some(PendingSwitch {
            agent: 1,
            to: "B".into(),
            fresh_thread: false,
            note: NoteStage::None,
        });
        assert!(!t.switch_due());
        t.submit("for whoever is next", "for whoever is next".into(), false);
        t.apply(Event::Text("A worked".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert!(prompts(&mut a).is_empty(), "the follow-up waits for the switch");
        assert!(t.switch_due());

        assert!(t.hand_off_with(1, "A", "B", Vec::new(), None));
        assert!(t.switch.is_none());
        let mut b = listen(&mut t);
        ready(&mut t, "b-1", History::New);
        let sent = prompts(&mut b);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].starts_with("<handoff>") && sent[0].ends_with("</handoff>\n\nfor whoever is next"));
    }

    #[test]
    fn a_handoff_note_replaces_the_digest() {
        let mut t = Thread::new(1, 0);
        let mut a = listen(&mut t);
        ready(&mut t, "a-1", History::New);
        turn(&mut t, "first ask", "A did the first part");
        let start = t.request_note("B");
        let asked = prompts(&mut a);
        assert!(asked.last().is_some_and(|p| p.contains("Write a handoff note") || p.contains("handoff note")));
        t.apply(Event::Text("Note: the parser is half done; finish src/parse.rs.".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        let note = t.take_note(start).expect("a note");
        assert!(t.hand_off_with(1, "A", "B", Vec::new(), Some(note)));
        let Some(Block::Handoff { brief, note: true, .. }) = t.blocks.last() else {
            panic!("expected a note handoff");
        };
        assert!(brief.contains("## Note from A"));
        assert!(brief.contains("finish src/parse.rs"));
        assert!(!brief.contains("**User:**"), "the note stands in for the digest");
    }

    #[test]
    fn fresh_note_brief_wraps_agent_note_and_queued_follow_up_waits_for_ready() {
        let mut t = Thread::new(1, 0);
        t.title = "Refactor parser".into();
        let mut a = listen(&mut t);
        ready(&mut t, "a-1", History::New);
        turn(&mut t, "first ask", "A did the first part");
        let start = t.request_fresh_note();
        let asked = prompts(&mut a);
        assert!(asked.last().is_some_and(|p| p.contains("fresh session takes over")));
        t.apply(Event::Text("Parser AST lives in src/ast.rs; wire tests next.".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        let note = t.take_note(start).expect("a fresh handoff note");
        let brief = t.fresh_note_brief(&note, "Claude Code");
        assert!(brief.starts_with("<handoff>\nContinuing from thread \"Refactor parser\""));
        assert!(brief.contains("## Note from Claude Code"));
        assert!(brief.contains("Parser AST lives in src/ast.rs"));
        assert!(brief.ends_with("</handoff>"));

        let mut fresh = Thread::new(2, 0);
        let mut fresh_rx = listen(&mut fresh);
        let mut q = QueuedMessage::new("wire tests".into(), "wire tests".into(), false);
        q.prepend_handoff(&brief);
        fresh.queued.push_back(q);
        fresh.submit_queued();
        assert!(prompts(&mut fresh_rx).is_empty(), "queued follow-up waits until fresh session is ready");
        ready(&mut fresh, "a-2", History::New);
        let sent = prompts(&mut fresh_rx);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].starts_with("<handoff>"));
        assert!(sent[0].ends_with("</handoff>\n\nNext task:\nwire tests"));
    }

    #[test]
    fn a_note_turn_that_fails_leaves_no_note() {
        let mut t = Thread::new(1, 0);
        let _a = listen(&mut t);
        ready(&mut t, "a-1", History::New);
        turn(&mut t, "first ask", "done");
        let start = t.request_note("B");
        t.apply(Event::Text("half a no".into()));
        t.apply(Event::TurnEnded(Err(crate::agent::Failure::Other("boom".into()))));
        assert_eq!(t.take_note(start), None);
    }

    fn queue_texts(t: &Thread) -> Vec<String> {
        t.queued.iter().map(|m| m.prompt.clone()).collect()
    }

    #[test]
    fn queued_messages_move_edit_delete_and_steer_by_id() {
        let mut t = Thread::new(1, 0);
        let mut rx = listen(&mut t);
        t.apply(Event::Ready {
            agent: "agent".into(),
            settings: Vec::new(),
            session: "s".into(),
            history: History::New,
            supports_steering: true,
        });
        t.submit("running", "running".into(), false);
        for text in ["one", "two", "three"] {
            t.submit(text, text.into(), false);
        }
        assert_eq!(prompts(&mut rx), ["running"]);
        let id = |t: &Thread, text: &str| t.queued.iter().find(|m| m.prompt == text).unwrap().id;

        // Moving down past the next one, then to the front.
        assert!(t.move_queued(id(&t, "one"), 2));
        assert_eq!(queue_texts(&t), ["two", "one", "three"]);
        assert!(t.move_queued(id(&t, "three"), 0));
        assert_eq!(queue_texts(&t), ["three", "two", "one"]);

        // An edit holds the front message back until it is saved.
        let three = id(&t, "three");
        assert_eq!(t.begin_edit_queued(three).as_deref(), Some("three"));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert!(prompts(&mut rx).is_empty(), "the edited message waits");
        t.finish_edit_queued(three, Some("  three, edited  ".into()));
        assert_eq!(prompts(&mut rx), ["three, edited"]);
        assert_eq!(queue_texts(&t), ["two", "one"]);

        // Deleting and steering while the next turn runs.
        assert!(t.remove_queued(id(&t, "two")));
        assert!(t.steer_queued(id(&t, "one")));
        assert!(t.queued.is_empty());
        assert!(matches!(t.blocks.last(), Some(Block::User(m)) if m.text == "one"));

        // Saving empty text removes the message.
        t.submit("four", "four".into(), false);
        let four = id(&t, "four");
        t.begin_edit_queued(four);
        t.finish_edit_queued(four, Some("   ".into()));
        assert!(t.queued.is_empty());
    }

    #[test]
    fn digest_carries_the_tail_of_the_last_failed_tool() {
        let mut output = "noise\n".repeat(2_000);
        output.push_str("error[E0308]: mismatched types");
        let blocks = vec![
            Block::User(Message::now("run the tests")),
            Block::Tool(ToolCall {
                id: "1".into(),
                title: "cargo test".into(),
                kind: Kind::Execute,
                status: Status::Failed,
                diffs: Vec::new(),
                output,
                locations: Vec::new(),
            }),
            Block::Text("The build failed.".into()),
        ];
        let digest = brief(&blocks, &[], "A", "B");
        assert!(digest.contains("## Last failed tool"));
        assert!(digest.contains("error[E0308]: mismatched types"));
        assert!(digest.len() < 8_000);
    }

    #[test]
    fn handoff_digest_omits_credential_lines_and_tool_output() {
        let blocks = vec![
            Block::User(Message::now("Keep api_key=very-secret private")),
            Block::Tool(ToolCall {
                id: "1".into(),
                title: "read config".into(),
                kind: Kind::Read,
                status: Status::Done,
                diffs: Vec::new(),
                output: "raw tool output with ghp_private".into(),
                locations: Vec::new(),
            }),
        ];
        let digest = brief(&blocks, &[], "Claude Code", "Codex");
        assert!(digest.contains("api_key=[redacted] private"));
        assert!(!digest.contains("very-secret") && !digest.contains("ghp_private"));
    }

    #[test]
    fn handoff_digest_bounds_plan_and_changed_files() {
        let mut thread = Thread::new(1, 0);
        for index in 0..100 {
            thread.apply(Event::Tool {
                id: index.to_string(),
                patch: ToolPatch {
                    status: Some(Status::Done),
                    diffs: Some(vec![FileDiff {
                        path: format!("{index}/{}.rs", "directory".repeat(60)).into(),
                        old: None,
                        new: "content".into(),
                    }]),
                    ..Default::default()
                },
            });
        }
        let plan = vec![(Step::Todo, "Plan item. ".repeat(100)); 100];
        let digest = brief(&thread.blocks, &plan, "Mock A", "Mock B");
        assert!(digest.len() <= BRIEF_BUDGET);
        assert!(digest.contains("## Plan") && digest.contains("## Files changed in this thread"));
        assert_eq!(digest.matches(" more").count(), 3);
        assert!(digest.ends_with("</handoff>"));
    }

    #[test]
    fn a_reused_tool_id_in_a_later_turn_is_a_new_call() {
        let mut t = Thread::new(1, 0);
        let read = |status| Event::Tool { id: "1".into(), patch: ToolPatch { title: Some("read".into()), status: Some(status), ..Default::default() } };
        t.prompt("one", "one".into());
        t.apply(read(Status::Done));
        t.prompt("two", "two".into());
        t.apply(read(Status::Running));
        let tools: Vec<_> = t.blocks.iter().filter_map(|b| if let Block::Tool(c) = b { Some(c.status) } else { None }).collect();
        assert_eq!(tools, [Status::Done, Status::Running]);
    }

    #[test]
    fn files_list_the_latest_first_and_keep_edits() {
        let mut t = Thread::new(1, 0);
        let touch = |id: &str, kind, path: &str| Event::Tool {
            id: id.into(),
            patch: ToolPatch { kind: Some(kind), status: Some(Status::Done), locations: Some(vec![path.into()]), ..Default::default() },
        };
        t.apply(touch("1", Kind::Read, "a.rs"));
        t.apply(edit("2", Status::Done, "x", "y"));
        t.apply(touch("3", Kind::Read, "b.rs"));
        t.apply(touch("4", Kind::Read, "a.rs"));
        let files: Vec<_> = t.files().into_iter().map(|(p, touch)| (p.to_string_lossy().into_owned(), touch)).collect();
        assert_eq!(files, [("a.rs".into(), Touch::Edited), ("b.rs".into(), Touch::Read)]);
    }

    #[test]
    fn changes_span_first_old_to_last_new_and_skip_unfinished_edits() {
        let mut t = Thread::new(1, 0);
        t.apply(edit("1", Status::Done, "a\nb\n", "a\nB\n"));
        t.apply(edit("2", Status::Done, "a\nB\n", "a\nB\nc\n"));
        t.apply(edit("3", Status::Pending, "a\nB\nc\n", ""));
        let changes = t.changes();
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].old.as_deref(), changes[0].new.as_str()), (Some("a\nb\n"), "a\nB\nc\n"));
        assert_eq!((changes[0].adds, changes[0].dels), (2, 1));
    }

    #[test]
    fn questions_gather_picks_and_check_whats_required() {
        use crate::agent::{Pick, Question};
        let pick = |v: &str| Pick { value: v.into(), label: v.to_uppercase(), description: None };
        let question = |field: &str, kind, required| Question { field: field.into(), title: Some(field.into()), prompt: None, kind, required };
        let mut t = Thread::new(1, 0);
        t.state = ThreadState::Running;
        t.apply(Event::Ask { id: 7, message: "?".into(), questions: vec![
            question("one", QuestionKind::Single(vec![pick("a"), pick("b")]), true),
            question("many", QuestionKind::Multi(vec![pick("x"), pick("y")]), false),
            question("n", QuestionKind::Number { integer: true }, false),
        ]});
        assert!(t.state == ThreadState::Waiting && t.awaiting_user());
        let Some(Block::Ask(ask)) = t.blocks.last_mut() else { panic!() };
        assert_eq!(ask.replies(|_| String::new()), Err("one needs an answer".into()));
        ask.toggle("one", "a");
        ask.toggle("one", "b");
        ask.toggle("many", "x");
        ask.toggle("many", "y");
        ask.toggle("many", "x");
        assert_eq!(ask.replies(|_| "two".into()), Err("n needs a whole number".into()));
        let replies = ask.replies(|_| " 2 ".into()).unwrap();
        assert_eq!(replies, [
            ("one".into(), Reply::Text("b".into())),
            ("many".into(), Reply::Picks(vec!["y".into()])),
            ("n".into(), Reply::Integer(2)),
        ]);
        assert_eq!(ask.shown(&replies), [("one".into(), "B".into()), ("many".into(), "Y".into()), ("n".into(), "2".into())]);
        t.apply(Event::TurnEnded(Ok(Stop::Cancelled)));
        assert!(!t.awaiting_user());
        assert!(matches!(&t.blocks[0], Block::Ask(a) if matches!(a.outcome, Some(AskOutcome::Dismissed))));
    }

    #[test]
    fn an_ending_is_summed_up_by_its_last_reply_or_failure() {
        let mut t = Thread::new(1, 0);
        t.state = ThreadState::Running;
        t.apply(Event::Text("## All done\n\nThe **tests** pass.".into()));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert_eq!(t.ending_summary(), "All done The tests pass.");
        t.state = ThreadState::Running;
        t.apply(Event::TurnEnded(Err(Failure::Other("Network gone".into()))));
        assert_eq!(t.ending_summary(), "Network gone");
    }

    #[test]
    fn a_cut_off_turn_can_be_continued() {
        let mut t = Thread::new(1, 0);
        t.state = ThreadState::Running;
        t.settle(Some(now_ms()));
        assert!(t.interrupted());
        t.ready = true;
        t.submit("Continue", "Continue".into(), false);
        assert!(!t.interrupted());
        t.apply(Event::TurnEnded(Ok(Stop::Cancelled)));
        assert!(t.interrupted());
        t.submit("next", "next".into(), false);
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert!(!t.interrupted());
    }

    #[test]
    fn a_closed_connection_fails_a_running_thread() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.state = ThreadState::Running;
        t.apply(Event::Permission { id: 1, tool: "x".into(), title: "Edit".into(), kind: None, answers: Vec::new() });
        t.apply(Event::Closed(None));
        assert!(t.state == ThreadState::Failed && !t.ready && t.problem.is_some());
        assert!(matches!(&t.blocks[0], Block::Permission(p) if p.chosen.is_some()));
    }

    #[test]
    fn a_steer_keeps_the_current_turns_permission_and_tool_call() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.supports_steering = true;
        t.submit("initial", "initial".into(), true);
        t.apply(edit("x", Status::Running, "old", "new"));
        t.apply(Event::Permission { id: 1, tool: "x".into(), title: "Edit".into(), kind: None, answers: Vec::new() });
        t.submit("adjust", "adjust".into(), true);
        assert!(t.pending_steer.is_some());
        t.apply(Event::SteerEnded(Ok(SteerOutcome::Injected)));
        assert!(t.pending_steer.is_none());
        assert!(t.state == ThreadState::Waiting);
        assert!(matches!(&t.blocks[2], Block::Permission(p) if p.chosen.is_none()));
        t.apply(edit("x", Status::Done, "old", "new"));
        assert!(matches!(&t.blocks[1], Block::Tool(call) if call.status == Status::Done));
        assert!(matches!(&t.blocks[3], Block::User(m) if m.text.as_ref() == "adjust"));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert!(t.state == ThreadState::Done);
        assert!(matches!(t.blocks.last(), Some(Block::TurnEnded { .. })));
    }

    #[test]
    fn messages_saved_without_a_time_still_read_back() {
        let old: Block = serde_json::from_str(r#"{"User":"hi"}"#).unwrap();
        assert!(matches!(&old, Block::User(m) if m.text.as_ref() == "hi" && m.at.is_none()));
        let new: Block = serde_json::from_value(serde_json::to_value(Block::User(Message::now("hi"))).unwrap()).unwrap();
        assert!(matches!(&new, Block::User(m) if m.at.is_some()));
    }

    #[test]
    fn a_late_steer_becomes_one_prompt_after_the_running_turn_finishes() {
        for reply_first in [true, false] {
            let mut t = Thread::new(1, 0);
            t.ready = true;
            t.supports_steering = true;
            t.submit("initial", "initial".into(), true);
            t.submit("first", "first".into(), true);
            t.submit("second", "second".into(), false);
            let ended = Event::TurnEnded(Ok(Stop::Finished));
            let fallback = Event::SteerEnded(Ok(SteerOutcome::PromptRequired));
            let (first, second) = if reply_first { (fallback, ended) } else { (ended, fallback) };
            t.apply(first);
            assert_eq!(t.turn_start, 0);
            t.apply(second);
            assert!(t.state == ThreadState::Running);
            assert_eq!(said(&t), ["initial", "first"]);
            assert_eq!(t.queued.len(), 1);
            t.apply(Event::TurnEnded(Ok(Stop::Finished)));
            assert_eq!(said(&t), ["initial", "first", "second"]);
            assert!(t.queued.is_empty());
        }
    }

    #[test]
    fn steer_now_jumps_ahead_without_reordering_the_queued_backlog() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.supports_steering = true;
        t.submit("initial", "initial".into(), false);
        t.submit("queued first", "queued first".into(), false);
        t.submit("queued second", "queued second".into(), false);

        assert!(t.steer_now("urgent", "urgent".into()));
        assert_eq!(said(&t), ["initial", "urgent"]);
        assert_eq!(t.queued.len(), 2);
        assert!(t.pending_steer.is_some());

        t.apply(Event::SteerEnded(Ok(SteerOutcome::Injected)));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert_eq!(said(&t), ["initial", "urgent", "queued first"]);
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert_eq!(
            said(&t),
            ["initial", "urgent", "queued first", "queued second"]
        );
    }

    #[test]
    fn steer_now_rejects_idle_or_pending_threads_without_mutating_the_queue() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.supports_steering = true;
        assert!(!t.steer_now("idle", "idle".into()));
        assert!(t.blocks.is_empty() && t.queued.is_empty());

        t.submit("initial", "initial".into(), false);
        assert!(t.steer_now("first", "first".into()));
        assert!(!t.steer_now("second", "second".into()));
        assert_eq!(said(&t), ["initial", "first"]);
        assert!(t.queued.is_empty());
    }

    #[test]
    fn a_follow_up_queues_when_the_agent_does_not_support_steering() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.submit("initial", "initial".into(), false);
        t.submit("follow-up", "follow-up".into(), true);
        assert!(t.pending_steer.is_none());
        assert_eq!(t.queued.len(), 1);
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert_eq!(said(&t), ["initial", "follow-up"]);
        assert!(matches!(&t.blocks[1], Block::TurnEnded { .. }), "the first turn closes before the follow-up starts");
    }

    #[test]
    fn queue_steer_waits_for_ready_and_steers_ahead_of_ordinary_queue() {
        let mut t = Thread::new(1, 0);
        let mut rx = listen(&mut t);
        t.submit("initial", "initial".into(), false);
        assert_eq!(prompts(&mut rx), ["initial"]);
        assert!(!t.ready);

        t.submit("queued later", "queued later".into(), false);
        t.queue_steer("urgent steer", "urgent steer".into());
        assert_eq!(queue_texts(&t), ["urgent steer", "queued later"]);
        assert!(t.pending_steer.is_none());

        t.apply(Event::Ready {
            agent: "agent".into(),
            settings: Vec::new(),
            session: "s".into(),
            history: History::New,
            supports_steering: true,
        });
        assert!(t.pending_steer.is_some());
        assert_eq!(said(&t), ["initial", "urgent steer"]);
        assert_eq!(queue_texts(&t), ["queued later"]);
        assert!(matches!(rx.try_recv(), Ok(Command::Steer(s)) if s == "urgent steer"));
    }

    #[test]
    fn interrupt_now_and_interrupt_queued_cancel_turn_and_dispatch_immediately() {
        let mut t = Thread::new(1, 0);
        let mut rx = listen(&mut t);
        ready(&mut t, "s-no-steer", History::New);
        assert!(!t.supports_steering);

        t.submit("initial", "initial".into(), false);
        assert_eq!(prompts(&mut rx), ["initial"]);
        t.submit("queued one", "queued one".into(), false);
        t.submit("queued two", "queued two".into(), false);
        assert!(t.can_interrupt_now());

        assert!(t.interrupt_now("urgent replacement", "urgent replacement".into()));
        assert!(matches!(rx.try_recv(), Ok(Command::Cancel)));
        assert_eq!(queue_texts(&t), ["urgent replacement", "queued one", "queued two"]);

        t.apply(Event::TurnEnded(Ok(Stop::Cancelled)));
        assert_eq!(prompts(&mut rx), ["urgent replacement"]);
        assert!(t.state == ThreadState::Running);
        assert_eq!(queue_texts(&t), ["queued one", "queued two"]);

        let two_id = t.queued.iter().find(|m| m.prompt == "queued two").unwrap().id;
        t.begin_edit_queued(two_id);
        assert!(t.interrupt_queued(two_id));
        assert!(matches!(rx.try_recv(), Ok(Command::Cancel)));
        assert_eq!(queue_texts(&t), ["queued two", "queued one"]);
        assert!(!t.queued[0].editing);

        t.apply(Event::TurnEnded(Ok(Stop::Cancelled)));
        assert_eq!(prompts(&mut rx), ["queued two"]);
        assert_eq!(queue_texts(&t), ["queued one"]);
    }

    #[test]
    fn a_signed_out_agent_leaves_how_to_sign_in() {
        let signed_out = || Failure::SignedOut { agent: "Claude Code".into(), command: Some("claude auth login".into()) };
        let mut t = Thread::new(0, 0);
        t.submit("hi", "hi".into(), false);
        t.apply(Event::TurnEnded(Err(signed_out())));
        assert!(matches!(&t.blocks[1], Block::SignIn { agent, command: Some(_) } if agent == "Claude Code"));
        assert!(t.state == ThreadState::Failed && matches!(t.blocks.last(), Some(Block::TurnEnded { .. })));
        // Refused before the session opened: the same help, rather than a bare problem.
        let mut t = Thread::new(0, 0);
        t.apply(Event::Closed(Some(signed_out())));
        assert!(matches!(t.blocks.last(), Some(Block::SignIn { .. })) && t.problem.is_none());
    }

    #[test]
    fn analytics_tracks_cache_hit_output_timeline_and_top_spikes() {
        use crate::agent::ToolPatch;
        let mut t = Thread::new(1, 0);
        t.ready = true;

        // Turn 1: two read_file calls on plugin.json + another file
        t.submit("inspect plugin", "inspect plugin".into(), false);
        t.apply(Event::Tool {
            id: "r1".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                status: Some(Status::Done),
                locations: Some(vec![PathBuf::from("src/plugin.json")]),
                ..Default::default()
            },
        });
        t.apply(Event::Tool {
            id: "r2".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                status: Some(Status::Done),
                locations: Some(vec![PathBuf::from("src/other.json")]),
                ..Default::default()
            },
        });
        t.apply(Event::TurnUsage(TurnUsage {
            tokens: Tokens { input: 2_000, output: 1_500, cache_read: 8_000, cache_write: 10_000 },
            models: Vec::new(),
        }));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));

        // Turn 2: mixed tools (read + edit), high cache hit (91.6%)
        t.submit("update app", "update app".into(), false);
        t.apply(Event::Tool {
            id: "r3".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                status: Some(Status::Done),
                locations: Some(vec![PathBuf::from("app.js")]),
                ..Default::default()
            },
        });
        t.apply(Event::Tool {
            id: "e1".into(),
            patch: ToolPatch {
                kind: Some(Kind::Edit),
                status: Some(Status::Done),
                diffs: Some(vec![FileDiff { path: PathBuf::from("app.js"), old: Some("a".into()), new: "b".into() }]),
                ..Default::default()
            },
        });
        t.apply(Event::TurnUsage(TurnUsage {
            tokens: Tokens { input: 840, output: 3_000, cache_read: 91_600, cache_write: 7_560 },
            models: Vec::new(),
        }));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));

        let a = t.analytics();
        assert_eq!(a.turn_count, 2);
        assert_eq!(a.tool_count, 4);
        assert_eq!(a.output_tokens, 4_500);
        assert!(a.has_token_breakdown);
        assert!((a.cache_hit_pct.unwrap() - 91.6).abs() < 0.05);
        assert_eq!(a.timeline.len(), 2);
        assert_eq!(a.timeline[0].total, 20_000);
        assert_eq!(a.timeline[0].cached, 8_000);
        assert_eq!(a.timeline[1].total, 100_000);
        assert_eq!(a.timeline[1].cached, 91_600);
        assert!(a.spikes_by_tokens);
        assert_eq!(a.top_spikes.len(), 2);
        // Turn 1 spike = 2_000 + 10_000 + 1_500 = 13_500
        // Turn 2 spike = 840 + 7_560 + 3_000 = 11_400
        assert_eq!(a.top_spikes[0].turn, 1);
        assert_eq!(a.top_spikes[0].tokens, 13_500);
        assert_eq!(a.top_spikes[0].summary, "read_file plugin.json +1");
        assert_eq!(a.top_spikes[1].turn, 2);
        assert_eq!(a.top_spikes[1].tokens, 11_400);
        assert_eq!(a.top_spikes[1].summary, "2 tools · read_file · app.js");
    }

    #[test]
    fn analytics_falls_back_to_tool_counts_when_turns_lack_tokens() {
        use crate::agent::ToolPatch;
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.submit("fix", "fix".into(), false);
        t.apply(Event::Tool {
            id: "w1".into(),
            patch: ToolPatch {
                kind: Some(Kind::Edit),
                status: Some(Status::Done),
                diffs: Some(vec![FileDiff { path: PathBuf::from("plugin.json"), old: None, new: "{}".into() }]),
                ..Default::default()
            },
        });
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));

        let a = t.analytics();
        assert_eq!(a.turn_count, 1);
        assert_eq!(a.tool_count, 1);
        assert!(!a.has_token_breakdown);
        assert!(a.cache_hit_pct.is_none());
        assert!(!a.spikes_by_tokens);
        assert_eq!(a.top_spikes.len(), 1);
        assert_eq!(a.top_spikes[0].summary, "write_file plugin.json");
        assert_eq!(a.top_spikes[0].tools, 1);
    }

    #[test]
    fn context_audit_cache_reuses_plain_renders_and_invalidates_all_inputs() {
        use crate::agent::ToolPatch;

        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.submit("inspect", "inspect".into(), false);
        t.apply(Event::Tool {
            id: "read-1".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                output: Some("one".into()),
                ..Default::default()
            },
        });

        let instructions = vec![InstructionDoc {
            path: PathBuf::from("AGENTS.md"),
            scope: "project",
            bytes: 16,
            est_tokens: 4,
        }];
        let skills = vec![SkillDoc {
            name: "review".into(),
            description: "Review code".into(),
            path: PathBuf::from("/tmp/review/SKILL.md"),
            dir: PathBuf::from("/tmp/review"),
            scope: "project",
            frontmatter_tokens: 5,
            body_tokens: 20,
        }];

        let first = t.context_audit("Claude", &instructions, &skills, false);
        let scrolled = t.context_audit("Claude", &instructions, &skills, false);
        assert!(
            Rc::ptr_eq(&first, &scrolled),
            "plain renders must reuse the warmed audit"
        );

        t.apply(Event::Title("A clearer title".into()));
        let retitled = t.context_audit("Claude", &instructions, &skills, false);
        assert!(
            Rc::ptr_eq(&first, &retitled),
            "metadata-only events must preserve a warm audit"
        );

        // An in-place patch has the same block count, but changes audit input.
        t.apply(Event::Tool {
            id: "read-1".into(),
            patch: ToolPatch {
                output: Some("two".into()),
                ..Default::default()
            },
        });
        let patched = t.context_audit("Claude", &instructions, &skills, false);
        assert!(!Rc::ptr_eq(&first, &patched));

        t.apply(Event::Usage {
            used: 99,
            size: 100,
            cost: None,
        });
        let usage = t.context_audit("Claude", &instructions, &skills, false);
        assert!(!Rc::ptr_eq(&patched, &usage));
        assert_eq!(usage.used_tokens, 99);

        let renamed_agent = t.context_audit("Codex", &instructions, &skills, false);
        assert!(!Rc::ptr_eq(&usage, &renamed_agent));
        let ztk_changed = t.context_audit("Codex", &instructions, &skills, true);
        assert!(!Rc::ptr_eq(&renamed_agent, &ztk_changed));

        let mut changed_catalog = skills.clone();
        changed_catalog[0].frontmatter_tokens = 6;
        let catalog_changed = t.context_audit("Codex", &instructions, &changed_catalog, true);
        assert!(!Rc::ptr_eq(&ztk_changed, &catalog_changed));
    }

    #[test]
    fn context_audit_tracks_loaded_skills_depletion_and_skips_zero_tail_turn() {
        use crate::agent::ToolPatch;
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.usage = Some((60_000, 200_000));

        // Turn 1: mentions $frontend-design and reads a skill + noisy shell output
        t.submit("Use $frontend-design to check build", "Use $frontend-design to check build".into(), false);
        t.apply(Event::Tool {
            id: "s1".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                status: Some(Status::Done),
                locations: Some(vec![PathBuf::from("/tmp/skills/ui-animations/SKILL.md")]),
                output: Some("x".repeat(8_000)),
                ..Default::default()
            },
        });
        t.apply(Event::Tool {
            id: "cmd1".into(),
            patch: ToolPatch {
                kind: Some(Kind::Execute),
                title: Some("cargo test".into()),
                status: Some(Status::Done),
                output: Some("y".repeat(40_000)),
                ..Default::default()
            },
        });
        t.apply(Event::TurnUsage(TurnUsage {
            tokens: Tokens { input: 2_000, output: 1_000, cache_read: 50_000, cache_write: 8_000 },
            models: Vec::new(),
        }));
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));

        // Turn 2: active/unreported turn with 0 tokens should NOT plunge timeline to 0
        t.submit("next", "next".into(), false);

        let analytics = t.analytics();
        assert_eq!(analytics.turn_count, 2);
        assert_eq!(analytics.timeline.len(), 1, "zero-token active turn must not drop timeline to 0");
        assert_eq!(analytics.timeline[0].turn, 1);

        let instructions = vec![
            InstructionDoc { path: PathBuf::from("CLAUDE.md"), scope: "project", bytes: 4_000, est_tokens: 1_000 },
            InstructionDoc { path: PathBuf::from("/home/.codex/AGENTS.md"), scope: "global · Codex", bytes: 8_000, est_tokens: 2_000 },
        ];
        let skills = vec![
            SkillDoc {
                name: "frontend-design".into(),
                description: "Design polished web UIs".into(),
                path: PathBuf::from("/tmp/skills/frontend-design/SKILL.md"),
                dir: PathBuf::from("/tmp/skills/frontend-design"),
                scope: "global · Claude",
                frontmatter_tokens: 40,
                body_tokens: 1_500,
            },
            SkillDoc {
                name: "ui-animations".into(),
                description: "Motion principles".into(),
                path: PathBuf::from("/tmp/skills/ui-animations/SKILL.md"),
                dir: PathBuf::from("/tmp/skills/ui-animations"),
                scope: "global · Agents",
                frontmatter_tokens: 30,
                body_tokens: 1_200,
            },
        ];

        let audit = t.context_audit("Claude Code", &instructions, &skills, false);
        assert_eq!(audit.instructions_tokens, 1_000, "only project + Claude instructions count for Claude Code");
        assert_eq!(audit.available_skills.len(), 2);
        assert_eq!(audit.loaded_skills.len(), 2);
        assert!(audit.loaded_skills.iter().any(|s| s.name == "ui-animations" && s.via == "read" && s.est_tokens == 2_000));
        assert!(audit.loaded_skills.iter().any(|s| s.name == "frontend-design" && s.via == "invoked" && s.est_tokens == 1_500));
        assert_eq!(audit.tool_run_tokens, 10_003);
        assert_eq!(audit.raw_shell_commands, 1);
        assert_eq!(audit.ztk_shell_commands, 0);
        assert!(audit.insights.iter().any(|note| note.contains("enable ztk")));
        assert!(audit.system_residual_tokens > 40_000, "residual captures system prompt & tool schemas");
        assert!(audit.top_contributors.iter().any(|c| c.kind == DepletionKind::ToolRun && c.label.contains("cargo test")));

        let md = audit.to_markdown("Test Thread", "Claude Code", &analytics, &instructions, None, None);
        assert!(md.contains("Context & Token Audit — Test Thread"));
        assert!(md.contains("ui-animations"));
        assert!(md.contains("CLAUDE.md"));
        assert!(!md.contains(".codex/AGENTS.md"));
    }

    #[test]
    fn context_audit_detects_skills_loaded_via_execute_cat() {
        use crate::agent::ToolPatch;
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.submit("debug", "debug".into(), false);
        t.apply(Event::Tool {
            id: "exec-1".into(),
            patch: ToolPatch {
                kind: Some(Kind::Execute),
                title: Some("ztk run --raw cat /Users/TT/.codex/skills/evidence-first-debugging/SKILL.md /Users/TT/.agents/skills/security-review/SKILL.md".into()),
                status: Some(Status::Done),
                ..Default::default()
            },
        });
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));

        let skills = vec![
            SkillDoc {
                name: "evidence-first-debugging".into(),
                description: "Debug from evidence".into(),
                path: PathBuf::from("/Users/TT/.agents/skills/evidence-first-debugging/SKILL.md"),
                dir: PathBuf::from("/Users/TT/.agents/skills/evidence-first-debugging"),
                scope: "global · Agents",
                frontmatter_tokens: 20,
                body_tokens: 900,
            },
            SkillDoc {
                name: "security-review".into(),
                description: "Security checks".into(),
                path: PathBuf::from("/Users/TT/.agents/skills/security-review/SKILL.md"),
                dir: PathBuf::from("/Users/TT/.agents/skills/security-review"),
                scope: "global · Agents",
                frontmatter_tokens: 20,
                body_tokens: 700,
            },
        ];

        let audit = t.context_audit("Codex", &[], &skills, true);
        assert_eq!(audit.loaded_skills.len(), 2);
        assert!(audit.loaded_skills.iter().any(|s| s.name == "evidence-first-debugging" && s.via == "read"));
        assert!(audit.loaded_skills.iter().any(|s| s.name == "security-review" && s.via == "read"));
    }

    #[test]
    fn context_audit_tracks_waste_metrics_insights_and_efficiency_markdown() {
        use crate::agent::ToolPatch;

        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.usage = Some((120_000, 200_000));

        // Before any turn completes, tokens_per_turn must be 0.
        let before = t.context_audit("Claude Code", &[], &[], false);
        assert_eq!(before.tokens_per_turn, 0);

        // Turn 1: one small edit (<=10K), one large edit (>10K), image reads across extensions,
        // one non-image read, and raw + ztk shell commands.
        t.submit("edit and inspect images", "edit and inspect images".into(), false);
        t.apply(Event::Tool {
            id: "edit-small".into(),
            patch: ToolPatch {
                kind: Some(Kind::Edit),
                status: Some(Status::Done),
                diffs: Some(vec![FileDiff {
                    path: PathBuf::from("src/small.rs"),
                    old: Some("a".repeat(200)),
                    new: "b".repeat(200),
                }]),
                ..Default::default()
            },
        });
        t.apply(Event::Tool {
            id: "edit-large".into(),
            patch: ToolPatch {
                kind: Some(Kind::Edit),
                status: Some(Status::Done),
                diffs: Some(vec![FileDiff {
                    path: PathBuf::from("src/big.rs"),
                    old: None,
                    new: "x".repeat(44_000),
                }]),
                ..Default::default()
            },
        });
        let img_file = std::env::temp_dir().join(format!("chat-audit-img-{}.PNG", std::process::id()));
        std::fs::write(&img_file, vec![0u8; 40_000]).unwrap();
        t.apply(Event::Tool {
            id: "read-img-disk".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                status: Some(Status::Done),
                locations: Some(vec![img_file.clone()]),
                ..Default::default()
            },
        });
        t.apply(Event::Tool {
            id: "read-img-out".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                status: Some(Status::Done),
                locations: Some(vec![PathBuf::from("assets/banner.webp")]),
                output: Some("w".repeat(24_000)),
                ..Default::default()
            },
        });
        t.apply(Event::Tool {
            id: "read-code".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                status: Some(Status::Done),
                locations: Some(vec![PathBuf::from("src/lib.rs")]),
                output: Some("r".repeat(8_000)),
                ..Default::default()
            },
        });
        t.apply(Event::Tool {
            id: "cmd-raw".into(),
            patch: ToolPatch {
                kind: Some(Kind::Execute),
                title: Some("cargo test".into()),
                status: Some(Status::Done),
                output: Some("ok".into()),
                ..Default::default()
            },
        });
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));

        // Turn 2: two ztk-wrapped shell commands + an incomplete Turn 3 that shouldn't dilute completed turns.
        t.submit("run compressed checks", "run compressed checks".into(), false);
        for id in ["cmd-ztk-1", "cmd-ztk-2"] {
            t.apply(Event::Tool {
                id: id.into(),
                patch: ToolPatch {
                    kind: Some(Kind::Execute),
                    title: Some("ztk run cargo test".into()),
                    status: Some(Status::Done),
                    output: Some("ok".into()),
                    ..Default::default()
                },
            });
        }
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        t.submit("pending turn", "pending turn".into(), false);

        let skills: Vec<SkillDoc> = (0..16)
            .map(|i| SkillDoc {
                name: format!("skill-{i}"),
                description: "desc".into(),
                path: PathBuf::from(format!("/tmp/s{i}/SKILL.md")),
                dir: PathBuf::from(format!("/tmp/s{i}")),
                scope: "global · Agents",
                frontmatter_tokens: 50,
                body_tokens: 400,
            })
            .collect();

        let audit = t.context_audit("Claude Code", &[], &skills, true);
        let _ = std::fs::remove_file(&img_file);

        assert_eq!(audit.large_edit_count, 1);
        assert_eq!(audit.image_read_tokens, 16_000);
        assert_eq!(audit.tokens_per_turn, 60_000);
        assert_eq!(audit.raw_shell_commands, 1);
        assert_eq!(audit.ztk_shell_commands, 2);

        assert!(audit.insights.iter().any(|s| s.contains("Compact & Continue")));
        assert!(audit.insights.iter().any(|s| s.contains("large single-file") && s.contains("targeted patches")));
        assert!(audit.insights.iter().any(|s| s.contains("raw image reads") && s.contains("downscaled attachments")));
        assert!(audit.insights.iter().any(|s| s.contains("Skill Profile")));

        let analytics = t.analytics();
        let md = audit.to_markdown("Waste Test", "Claude Code", &analytics, &[], None, None);
        assert!(md.contains("## Token Efficiency & Waste"));
        assert!(md.contains("**Tokens per turn:** ~60.0K"));
        assert!(md.contains("**Large-file edits (>10K):** 1"));
        assert!(md.contains("**Image read tokens:** ~16.0K"));
        assert!(md.contains("1 raw / 2 ztk (67% ztk)"));
    }

    #[test]
    fn context_audit_compaction_insight_triggers_at_exactly_half_window() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.usage = Some((99_999, 200_000));
        let below = t.context_audit("Claude Code", &[], &[], true);
        assert!(!below.insights.iter().any(|s| s.contains("Compact & Continue")));

        t.apply(Event::Usage { used: 100_000, size: 200_000, cost: None });
        let at_half = t.context_audit("Claude Code", &[], &[], true);
        assert!(at_half.insights.iter().any(|s| s.contains("Compact & Continue")));

        // Recognize remaining image formats (.jpg, .jpeg, .gif, .tiff) case-insensitively.
        for ext in ["jpg", "JPEG", "gif", "tiff"] {
            assert!(is_image_path(Path::new(&format!("shot.{ext}"))));
        }
        assert!(!is_image_path(Path::new("src/main.rs")));
    }

    #[test]
    fn changes_cache_hits_on_same_revision_and_invalidates_on_mutation() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.apply(Event::Tool {
            id: "t1".into(),
            patch: crate::agent::ToolPatch {
                title: Some("Edit a.rs".into()),
                kind: Some(crate::agent::Kind::Edit),
                status: Some(crate::agent::Status::Done),
                diffs: Some(vec![crate::agent::FileDiff {
                    path: PathBuf::from("a.rs"),
                    old: Some("one\n".into()),
                    new: "one\ntwo\n".into(),
                }]),
                ..Default::default()
            },
        });

        let first = t.changes();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].adds, 1);
        assert!(t.changes_cache.borrow().is_some());

        // Repeated read hits cache with same transcript_revision.
        let second = t.changes();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].adds, 1);

        // Mutating via apply increments transcript_revision and invalidates cache.
        t.apply(Event::Tool {
            id: "t2".into(),
            patch: crate::agent::ToolPatch {
                title: Some("Edit a.rs again".into()),
                kind: Some(crate::agent::Kind::Edit),
                status: Some(crate::agent::Status::Done),
                diffs: Some(vec![crate::agent::FileDiff {
                    path: PathBuf::from("a.rs"),
                    old: Some("one\ntwo\n".into()),
                    new: "one\ntwo\nthree\n".into(),
                }]),
                ..Default::default()
            },
        });

        let updated = t.changes();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].adds, 2);
    }

    #[test]
    fn side_badge_counts_uses_cached_fields_without_computing_audit() {
        let mut t = Thread::new(1, 0);
        assert_eq!(t.side_badge_counts(), (0, None));

        t.usage = Some((50_000, 200_000));
        assert_eq!(t.side_badge_counts(), (0, Some(25)));
        assert!(t.audit_cache.borrow().is_none(), "side_badge_counts must not populate audit_cache");
    }

    #[test]
    fn working_memory_extracts_objective_diffs_prove_and_plan() {
        let mut t = Thread::new(1, 0);
        assert!(t.turn_checkpoints.is_empty());

        t.blocks.push(Block::User(Message::now("Fix auth token refresh in src/auth.rs")));
        t.apply(Event::Tool {
            id: "edit-1".into(),
            patch: ToolPatch {
                title: Some("Edit src/auth.rs".into()),
                kind: Some(Kind::Edit),
                status: Some(Status::Done),
                diffs: Some(vec![FileDiff {
                    path: PathBuf::from("/repo/src/auth.rs"),
                    old: Some("fn refresh() {\n    old_call();\n}\n".into()),
                    new: "fn refresh() {\n    new_call();\n}\n".into(),
                }]),
                ..Default::default()
            },
        });
        t.apply(Event::Tool {
            id: "test-1".into(),
            patch: ToolPatch {
                title: Some("cargo test auth".into()),
                kind: Some(Kind::Execute),
                status: Some(Status::Done),
                ..Default::default()
            },
        });
        t.plan = vec![
            (Step::Done, "Inspect token refresh".into()),
            (Step::Doing, "Update refresh logic".into()),
        ];

        let wm = t.working_memory(Some(Path::new("/repo")));
        assert_eq!(wm.objective, "Fix auth token refresh in src/auth.rs");
        assert_eq!(wm.changed_files, vec![(PathBuf::from("src/auth.rs"), 1, 1)]);
        assert!(wm.diff_summary.contains("src/auth.rs"));
        assert!(wm.diff_summary.contains("new_call"));
        assert_eq!(wm.last_prove.as_deref(), Some("cargo test auth (passed)"));
        assert_eq!(wm.plan_progress.len(), 2);

        let handoff = wm.to_handoff_brief();
        assert!(handoff.contains("## Working Memory"));
        assert!(handoff.contains("Objective: Fix auth token refresh in src/auth.rs"));
        assert!(handoff.contains("src/auth.rs (+1 -1)"));
        assert!(handoff.contains("Last prove: cargo test auth (passed)"));
        assert!(handoff.contains("[x] Inspect token refresh"));

        let compacted = t.compact_digest("Claude");
        assert!(compacted.contains("## Working Memory"));
        assert!(compacted.contains("Objective: Fix auth token refresh in src/auth.rs"));
    }

    #[test]
    fn working_memory_redacts_secrets_in_brief_and_diffs() {
        let mut t = Thread::new(1, 0);
        t.blocks.push(Block::User(Message::now("Rotate api_key=super-secret-value")));
        t.apply(Event::Tool {
            id: "edit-1".into(),
            patch: ToolPatch {
                title: Some("Edit .env".into()),
                kind: Some(Kind::Edit),
                status: Some(Status::Done),
                diffs: Some(vec![FileDiff {
                    path: PathBuf::from(".env"),
                    old: Some("TOKEN=old\n".into()),
                    new: "TOKEN=ghp_verysecret123456\n".into(),
                }]),
                ..Default::default()
            },
        });

        let wm = t.working_memory(None);
        assert!(!wm.objective.contains("super-secret-value"));
        assert!(!wm.diff_summary.contains("ghp_verysecret123456"));

        let manual = WorkingMemory {
            objective: "Use api_key=manual-secret".into(),
            invariants: vec!["Never expose ghp_anothersecret".into()],
            changed_files: vec![(PathBuf::from("src/lib.rs"), 2, 1)],
            diff_summary: "added token=inline-secret-token".into(),
            last_prove: Some("cargo test (failed): api_key=leaked-in-log".into()),
            plan_progress: vec![(Step::Todo, "Remove api_key=plan-secret".into())],
        };
        let brief = manual.to_handoff_brief();
        assert!(!brief.contains("manual-secret"));
        assert!(!brief.contains("ghp_anothersecret"));
        assert!(!brief.contains("inline-secret-token"));
        assert!(!brief.contains("leaked-in-log"));
        assert!(!brief.contains("plan-secret"));
        assert!(brief.contains(REDACTED));
    }

    #[test]
    fn sanitize_agent_title_rejects_handoff_tags_and_extracts_next_task() {
        use super::sanitize_agent_title;

        assert_eq!(
            sanitize_agent_title("<handoff-checkpoint nonce=\"bc75f5bd3574da50f75d09e2763b3eb7f7b3\">"),
            None
        );
        assert_eq!(sanitize_agent_title("<handoff>"), None);
        assert_eq!(sanitize_agent_title("Continuing from thread \"Old\"."), None);
        assert_eq!(
            sanitize_agent_title(
                "<handoff>\n## Working Memory\nObjective: Old\n</handoff>\n\nRemove stale build outputs"
            ),
            Some("Remove stale build outputs".into())
        );
        assert_eq!(
            sanitize_agent_title(
                "Continuing from thread \"Old\".\n\nNext task:\nClean up dead code\nextra detail"
            ),
            Some("Clean up dead code".into())
        );
        assert_eq!(
            sanitize_agent_title("A clearer title"),
            Some("A clearer title".into())
        );

        let mut t = Thread::new(1, 0);
        t.title = "Remove stale build outputs".into();
        t.apply(Event::Title(
            "<handoff-checkpoint nonce=\"bc75f5bd3574da50f75d09e2763b3eb7f7b3\">".into(),
        ));
        assert_eq!(t.title.as_ref(), "Remove stale build outputs");
    }

    #[test]
    fn turn_timer_excludes_permission_and_question_wait_intervals() {
        let mut t = Thread::new(1, 0);
        t.turn_began = Some(1_000);
        t.state = ThreadState::Running;

        // 4s of active work before entering permission wait at t = 5_000.
        assert_eq!(t.active_turn_worked_ms_at(5_000), Some(4_000));
        t.blocks.push(Block::Permission(Permission {
            id: 1,
            title: "Edit src/main.rs".into(),
            answers: vec![Answer {
                id: "allow".into(),
                name: "Allow".into(),
                allow: true,
            }],
            chosen: None,
            tool: "tool-1".into(),
        }));
        t.begin_user_wait_at(5_000);

        // User takes 60s to click Allow: live timer stays frozen at 4_000ms.
        assert_eq!(t.active_turn_worked_ms_at(35_000), Some(4_000));
        assert_eq!(t.active_turn_worked_ms_at(65_000), Some(4_000));

        if let Block::Permission(p) = &mut t.blocks[0] {
            p.chosen = Some("Allow".into());
        }
        t.resume_from_wait_at(65_000);
        assert!(t.state == ThreadState::Running);

        // 6s more active work until turn ends at t = 71_000 -> total worked = 10_000ms.
        assert_eq!(t.active_turn_worked_ms_at(71_000), Some(10_000));
        t.record_turn("finished", 71_000);
        t.stamp_turn_at(71_000);

        assert!(matches!(
            t.blocks.last(),
            Some(Block::TurnEnded {
                at: 71_000,
                worked_ms: 10_000
            })
        ));
        assert_eq!(t.finished.len(), 1);
        assert_eq!(t.finished[0].ended_at - t.finished[0].started_at, 10_000);
    }

    #[test]
    fn context_audit_tracks_heavy_tool_outputs_and_truncates_huge_handoff_digests() {
        let mut t = Thread::new(1, 0);
        t.usage = Some((120_000, 258_000));
        t.submit("inspect large log", "inspect large log".into(), false);

        // Small tool call (< 5K tokens) should not increment heavy_tool_count.
        t.apply(Event::Tool {
            id: "small".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                status: Some(Status::Done),
                title: Some("Read small.txt".into()),
                output: Some("ok\n".repeat(100)),
                ..Default::default()
            },
        });
        // Heavy tool call (20_000 chars = 5_000 tokens).
        t.apply(Event::Tool {
            id: "medium-heavy".into(),
            patch: ToolPatch {
                kind: Some(Kind::Execute),
                status: Some(Status::Done),
                title: Some("cargo test".into()),
                output: Some("x".repeat(20_000)),
                ..Default::default()
            },
        });
        // Massive 50K+ token failed tool output + massive diff.
        let massive_output = format!("{}TAIL_MARKER", "Z".repeat(220_000));
        t.apply(Event::Tool {
            id: "huge-fail".into(),
            patch: ToolPatch {
                kind: Some(Kind::Execute),
                status: Some(Status::Failed),
                title: Some("run huge dump".into()),
                output: Some(massive_output),
                ..Default::default()
            },
        });
        t.apply(Event::Tool {
            id: "huge-diff".into(),
            patch: ToolPatch {
                kind: Some(Kind::Edit),
                status: Some(Status::Done),
                diffs: Some(vec![FileDiff {
                    path: PathBuf::from("src/generated.rs"),
                    old: Some("a\n".repeat(60_000)),
                    new: "b\n".repeat(60_000),
                }]),
                ..Default::default()
            },
        });

        let audit = t.context_audit("Claude Code", &[], &[], false);
        assert_eq!(audit.heavy_tool_count, 3);
        assert!(audit.largest_tool_tokens >= 55_000);
        assert!(
            audit
                .insights
                .iter()
                .any(|i| i.contains("Single tool output reached") && i.contains("hand off")),
            "expected bloat insight, got: {:?}",
            audit.insights
        );

        let digest = t.compact_digest("Claude Code");
        assert!(digest.len() <= COMPACT_BRIEF_BUDGET);
        assert!(digest.starts_with("<handoff>\n"));
        assert!(digest.ends_with("\n</handoff>"));
        assert!(digest.contains("TAIL_MARKER"));
        assert!(!digest.contains(&"Z".repeat(5_000)));
        assert!(digest.contains("src/generated.rs"));
    }

    #[test]
    fn compact_digest_bounds_size_avoids_duplicate_sections_and_balances_handoff_tags() {
        let mut t = Thread::new(1, 0);
        t.title = "Tighten compact digest".into();
        for i in 0..20 {
            let msg = format!("Turn {i}: {}", "detail ".repeat(400));
            t.submit(msg.clone(), msg, false);
            t.apply(Event::Text(format!("Reply {i}: {}", "analysis ".repeat(400))));
            t.apply(Event::Tool {
                id: format!("edit-{i}"),
                patch: ToolPatch {
                    kind: Some(Kind::Edit),
                    status: Some(Status::Done),
                    title: Some(format!("Edit src/file_{i}.rs")),
                    diffs: Some(vec![FileDiff {
                        path: PathBuf::from(format!("src/file_{i}.rs")),
                        old: Some("old\n".into()),
                        new: "new\n".into(),
                    }]),
                    ..Default::default()
                },
            });
        }
        t.plan = vec![
            (Step::Done, "Inspect digest builder".into()),
            (Step::Doing, "Deduplicate plan and files".into()),
        ];

        let compacted = t.compact_digest("Claude Code");
        assert!(compacted.len() <= COMPACT_BRIEF_BUDGET);
        assert!(compacted.starts_with("<handoff>\n"));
        assert!(compacted.ends_with("\n</handoff>"));
        assert_eq!(compacted.matches("<handoff>").count(), 1);
        assert_eq!(compacted.matches("</handoff>").count(), 1);
        assert!(compacted.contains("## Working Memory"));
        assert!(compacted.contains("Changed files:"));
        assert!(compacted.contains("Plan progress:"));
        assert!(!compacted.contains("## Plan"));
        assert!(!compacted.contains("## Files touched"));

        // Direct digest without `<handoff>` wrapper must not emit an unmatched closing tag.
        let untagged = digest(
            &t.blocks,
            &t.plan,
            "Claude Code",
            "Plain intro.\n".into(),
            "Files touched",
        );
        assert!(!untagged.contains("<handoff>"));
        assert!(!untagged.contains("</handoff>"));
    }

    #[test]
    fn turn_usage_invalidates_audit_cache() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.submit("check", "check".into(), false);

        let first = t.context_audit("Claude", &[], &[], false);
        assert!(t.audit_cache.borrow().is_some());

        t.apply(Event::TurnUsage(TurnUsage {
            tokens: Tokens {
                input: 100,
                output: 50,
                cache_read: 900,
                cache_write: 0,
            },
            models: Vec::new(),
        }));
        assert!(t.audit_cache.borrow().is_none(), "TurnUsage must invalidate audit_cache");

        let after = t.context_audit("Claude", &[], &[], false);
        assert!(!Rc::ptr_eq(&first, &after));
    }

    #[test]
    fn permission_blocked_plan_reports_denied_and_sanitize_strips_shell_output() {
        let perm = Permission {
            id: 1,
            title: "Edit file".into(),
            answers: vec![Answer { id: "allow".into(), name: "Allow".into(), allow: true }],
            chosen: Some("Blocked (Plan)".into()),
            tool: "t1".into(),
        };
        assert_eq!(perm.allowed(), Some(false));

        let mut record = TurnRecord::default();
        tally(&[Block::Permission(perm)], &mut record);
        assert_eq!(record.denied, 1);
        assert_eq!(record.allowed, 0);

        assert_eq!(
            sanitize_agent_title("<shell_output command=\"ls\" exit_code=\"0\">\nREADME.md\n</shell_output>\nFix build"),
            Some("Fix build".into())
        );
        assert_eq!(
            sanitize_agent_title("<shell_output command=\"ls\">\n</shell_output>"),
            None
        );
    }

    #[test]
    fn shell_execution_is_non_blank_and_tracks_unconsumed_outputs() {
        let mut t = Thread::new(1, 0);
        assert!(t.is_blank());

        t.blocks.push(Block::Shell(ShellExecution {
            id: 1,
            command: "echo hi".into(),
            cwd: PathBuf::from("/tmp"),
            output: "hi\n".into(),
            exit_code: Some(0),
            running: false,
            attached_to_agent: true,
            consumed: false,
            at: 100,
        }));
        t.blocks.push(Block::Shell(ShellExecution {
            id: 2,
            command: "sleep 1".into(),
            cwd: PathBuf::from("/tmp"),
            output: String::new(),
            exit_code: None,
            running: true,
            attached_to_agent: true,
            consumed: false,
            at: 200,
        }));
        t.blocks.push(Block::Shell(ShellExecution {
            id: 3,
            command: "pwd".into(),
            cwd: PathBuf::from("/tmp"),
            output: "/tmp\n".into(),
            exit_code: Some(0),
            running: false,
            attached_to_agent: false,
            consumed: false,
            at: 300,
        }));

        assert!(!t.is_blank());
        let unconsumed = t.unconsumed_shell_outputs();
        assert_eq!(unconsumed.len(), 1);
        assert_eq!(unconsumed[0].id, 1);

        t.mark_shell_outputs_consumed();
        assert!(t.unconsumed_shell_outputs().is_empty());
        assert!(matches!(&t.blocks[0], Block::Shell(s) if s.consumed));
        assert!(matches!(&t.blocks[1], Block::Shell(s) if !s.consumed && s.running));
    }

    #[test]
    fn diff_summary_truncate_to_turn_and_fork_snapshot_behave_cleanly() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.title = "Main thread".into();
        t.work_mode = WorkMode::Plan;
        t.picks = vec![("model".into(), "sonnet".into())];
        t.worktrees.insert(PathBuf::from("/repo"), PathBuf::from("/repo"));

        // Turn 0 (explicit timestamps)
        t.blocks.push(Block::User(Message { text: "first turn".into(), at: Some(1_000) }));
        t.blocks.push(Block::Tool(ToolCall {
            id: "e0".into(),
            title: "Edit a.rs".into(),
            kind: Kind::Edit,
            status: Status::Done,
            diffs: vec![FileDiff {
                path: PathBuf::from("a.rs"),
                old: Some("old\n".into()),
                new: "old\nnew\n".into(),
            }],
            output: String::new(),
            locations: Vec::new(),
        }));
        t.blocks.push(Block::Text("First reply.".into()));
        t.blocks.push(Block::TurnEnded { at: 2_000, worked_ms: 1_000 });
        t.turn_history.push(TurnRecord {
            started_at: 1_000,
            ended_at: 2_000,
            adds: 1,
            files: 1,
            stop: "finished",
            ..Default::default()
        });
        t.turn_checkpoints.push((0, "aaaa".into()));

        // Turn 1 (zero timestamp on Message, falls back to TurnEnded at 2_000)
        let turn1_idx = t.blocks.len();
        t.blocks.push(Block::User(Message { text: "second turn".into(), at: Some(0) }));
        t.blocks.push(Block::Tool(ToolCall {
            id: "e1".into(),
            title: "Running tool".into(),
            kind: Kind::Edit,
            status: Status::Running,
            diffs: Vec::new(),
            output: String::new(),
            locations: Vec::new(),
        }));
        t.blocks.push(Block::Permission(Permission {
            id: 9,
            title: "Allow?".into(),
            answers: Vec::new(),
            chosen: None,
            tool: "e1".into(),
        }));
        t.blocks.push(Block::TurnEnded { at: 4_000, worked_ms: 1_500 });
        t.turn_history.push(TurnRecord {
            started_at: 2_500,
            ended_at: 4_000,
            stop: "finished",
            ..Default::default()
        });
        t.turn_checkpoints.push((turn1_idx, "bbbb".into()));
        t.turn_diffs.push(TurnDiffSummary {
            turn_block: turn1_idx,
            pre_tree: Some("bbbb".into()),
            post_tree: Some("cccc".into()),
            files: vec![TurnFileStat { path: PathBuf::from("b.rs"), adds: 3, dels: 1 }],
        });
        t.session_id = Some("sess-1".into());

        // Turn bounds & diff summary fallback
        assert_eq!(t.turn_bounds(0), Some((0, turn1_idx)));
        assert_eq!(t.turn_bounds(1), None);
        let fallback = t.diff_summary_for_turn(0).unwrap();
        assert_eq!(fallback.files, vec![TurnFileStat { path: PathBuf::from("a.rs"), adds: 1, dels: 0 }]);
        let recorded = t.diff_summary_for_turn(turn1_idx).unwrap();
        assert_eq!(recorded.pre_tree.as_deref(), Some("bbbb"));

        // Fork snapshot at Turn 0 leaves parent untouched and settles/cleans state.
        let fork0 = t.fork_snapshot(0, 42, "Forked".into(), "Claude").unwrap();
        assert_eq!(fork0.id, 42);
        assert_eq!(fork0.title.as_ref(), "Forked");
        assert_eq!(fork0.blocks.len(), turn1_idx);
        assert_eq!(fork0.work_mode, WorkMode::Plan);
        assert_eq!(fork0.turn_checkpoints, vec![(0, "aaaa".into())]);
        assert!(fork0.turn_diffs.is_empty());
        assert_eq!(fork0.turn_history.len(), 1);
        assert!(fork0.session_id.is_none());
        assert!(fork0.pending_fork_context.as_deref().is_some_and(|c| c.contains("first turn")));

        // Fork at Turn 1 settles running tools and unanswered permissions without mutating parent.
        let fork1 = t.fork_snapshot(turn1_idx, 43, "Fork 1".into(), "Claude").unwrap();
        assert!(matches!(&fork1.blocks[turn1_idx + 1], Block::Tool(tc) if tc.status == Status::Failed));
        assert!(matches!(&fork1.blocks[turn1_idx + 2], Block::Permission(p) if p.chosen.as_deref() == Some("Dismissed")));

        // Truncate to Turn 1 reverts Turn 1 cleanly while keeping Turn 0.
        let reverted = t.truncate_to_turn(turn1_idx).unwrap();
        assert_eq!(reverted, "second turn");
        assert_eq!(t.blocks.len(), turn1_idx);
        assert_eq!(t.turn_checkpoints, vec![(0, "aaaa".into())]);
        assert!(t.turn_diffs.is_empty());
        assert_eq!(t.turn_history.len(), 1);
        assert_eq!(t.turn_history[0].ended_at, 2_000);
        assert!(t.session_id.is_none());
        assert!(t.state == ThreadState::Idle);
        assert!(t.pending_fork_context.as_deref().is_some_and(|c| c.contains("first turn")));

        // Unloaded guard
        t.unloaded = true;
        assert!(t.truncate_to_turn(0).is_none());
        assert!(t.fork_snapshot(0, 99, "X".into(), "Claude").is_none());
        t.unloaded = false;

        // Truncating to Turn 0 clears blocks, turn_history, and pending_fork_context.
        assert_eq!(t.truncate_to_turn(0).as_deref(), Some("first turn"));
        assert!(t.blocks.is_empty());
        assert!(t.turn_history.is_empty());
        assert!(t.pending_fork_context.is_none());
    }

    #[test]
    fn tool_kind_is_scoped_to_current_turn() {
        let mut t = Thread::new(1, 0);
        t.ready = true;
        t.submit("read file", "read file".into(), false);
        t.apply(Event::Tool {
            id: "1".into(),
            patch: ToolPatch {
                kind: Some(Kind::Read),
                status: Some(Status::Done),
                ..Default::default()
            },
        });
        t.apply(Event::TurnEnded(Ok(Stop::Finished)));
        assert_eq!(t.tool_kind("1"), Some(Kind::Read));

        // New turn reuses tool_call_id "1": prior turn's Read must not leak before Tool arrives.
        t.submit("edit file", "edit file".into(), false);
        assert_eq!(t.tool_kind("1"), None);

        t.apply(Event::Tool {
            id: "1".into(),
            patch: ToolPatch {
                kind: Some(Kind::Edit),
                status: Some(Status::Running),
                ..Default::default()
            },
        });
        assert_eq!(t.tool_kind("1"), Some(Kind::Edit));
    }
}

