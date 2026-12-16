//! Threads on disk, in one SQLite database under the settings folder, so they
//! come back after a restart. The live connection isn't saved; a thread keeps
//! its agent's session id and reopens that session when next shown.
//!
//! At startup only what the thread list needs is read: titles, states, times.
//! A thread's blocks are read when it's opened, and dropped again once it has
//! been put away for a while. Saving writes each thread's details and only the
//! blocks that changed since the last save, in one transaction, off the main
//! thread. What was said each way is also kept in a full-text index, for
//! searching threads by what's in them.
use crate::{
    agent::{LimitStatus, RateLimit, Step},
    missions::{self, Mission},
    model::{
        AuditHistorySummary, Block, ContextAuditSnapshot, Project, Thread, ThreadState,
        TurnDiffSummary, TurnRecord, WorkMode,
    },
    settings::{self, AgentSpec},
};
use rusqlite::{Connection, params};

mod migrations;
use serde::{Deserialize, Serialize};
use std::{
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// A block's row in the text index: its thread's id, shifted, plus its place.
/// Rows are found and replaced by this, without scanning the index.
const SEQ_BITS: i64 = 24;
fn text_row(thread: i64, seq: i64) -> i64 {
    (thread << SEQ_BITS) | seq
}

/// The database, open for the main thread's reads, with a second connection
/// that saves run on.
pub struct Store {
    path: PathBuf,
    read: Connection,
    writer: Arc<Mutex<Connection>>,
    /// The id the next saved thread gets.
    next_id: i64,
    /// Usage limit readings since the last save, and the last of each written,
    /// so only changes are kept.
    limits: Vec<LimitRow>,
    last_limits: std::collections::HashMap<(String, String), LimitRow>,
}

/// One reading of a usage limit.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitRow {
    /// Unix ms.
    pub at: i64,
    pub agent: String,
    pub window: String,
    pub status: String,
    pub used: Option<f64>,
    /// Unix seconds.
    pub resets_at: Option<i64>,
}

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
    Ok(conn)
}

/// Where a project's threads are filed.
fn project_key(project: &Project) -> String {
    project.path.as_deref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

fn hash(body: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    body.hash(&mut h);
    h.finish()
}

/// The text a block adds to the index: what was said each way, leaving out
/// tool output and the agent's private reasoning.
fn said(block: &Block) -> Option<&str> {
    match block {
        Block::User(m) => Some(&m.text),
        Block::Text(t) => Some(t),
        Block::Shell(s) => Some(&s.command),
        _ => None,
    }
}

impl Store {
    /// The database in the settings folder, made and filled from the old
    /// thread files the first time.
    pub fn open() -> Option<Store> {
        let dir = settings::dir()?;
        match Store::open_in(&dir) {
            Ok(store) => Some(store),
            Err(e) => {
                eprintln!("chat: can't open the thread database in {}: {e}", dir.display());
                None
            }
        }
    }

    fn open_in(dir: &Path) -> rusqlite::Result<Store> {
        std::fs::create_dir_all(dir).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let path = dir.join("chat.db");
        let mut writer = connect(&path)?;
        let mut imported = Vec::new();
        migrations::run(&mut writer, migrations::MIGRATIONS, |name, tx| {
            // The first database is filled from the old thread files.
            if name == migrations::MIGRATIONS[0].0 {
                imported = import_json(tx, &dir.join("threads"))?;
            }
            if name.ends_with("_backfill_turns") {
                backfill_turns(tx)?;
            }
            Ok(())
        })?;
        // Kept, renamed, in case anything went wrong; not read again.
        for file in imported {
            let _ = std::fs::rename(&file, file.with_extension("json.old"));
        }
        writer.execute_batch(
            "CREATE TABLE IF NOT EXISTS project_memory (
                project_root TEXT NOT NULL,
                kind TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (project_root, kind, key)
            );",
        )?;
        // Past any thread a turn still names, so a new thread doesn't take a deleted one's turns.
        let next_id = writer.query_row(
            "SELECT max(coalesce((SELECT max(id) FROM threads), 0), coalesce((SELECT max(thread) FROM turns), 0)) + 1",
            [],
            |r| r.get(0),
        )?;
        Ok(Store {
            read: connect(&path)?,
            writer: Arc::new(Mutex::new(writer)),
            path,
            next_id,
            limits: Vec::new(),
            last_limits: Default::default(),
        })
    }

    /// The project's saved threads, numbered from `next_id`, without their
    /// blocks. A thread cut off by quitting mid-turn is read whole and put
    /// to rest, so it doesn't show as still working.
    pub fn load(&self, project: &Project, agents: &[AgentSpec], default_agent: usize, next_id: &mut usize) -> Vec<Thread> {
        let rows = self.read_threads(&project_key(project));
        let rows = match rows {
            Ok(rows) => rows,
            Err(e) => {
                eprintln!("chat: can't read threads: {e}");
                return Vec::new();
            }
        };
        rows.into_iter()
            .map(|row| {
                *next_id += 1;
                let mut thread = Thread::new(*next_id, agents.iter().position(|a| a.name == row.agent).unwrap_or(default_agent));
                thread.stored = Some(row.id);
                thread.unloaded = true;
                thread.title = row.title.into();
                thread.state = row.state;
                thread.unread = row.unread;
                thread.session_id = row.session;
                thread.picks = row.picks;
                thread.worktrees = row.worktrees;
                thread.plan = row.plan;
                thread.usage = row.usage;
                thread.cost = row.cost;
                thread.turn_began = row.turn_began;
                thread.created_at = row.created_at;
                thread.active_at = row.active_at;
                thread.pinned_at = row.pinned_at;
                thread.cwd = row.cwd.map(PathBuf::from);
                thread.disabled_skills = row.disabled_skills;
                thread.work_mode = row.work_mode;
                thread.turn_checkpoints = row.turn_checkpoints;
                thread.turn_diffs = row.turn_diffs;
                thread.pending_fork_context = row.pending_fork_context;
                if thread.state.busy() {
                    self.load_blocks(&mut thread);
                    thread.settle(Some(row.saved_at));
                }
                thread
            })
            .collect()
    }

    fn read_threads(&self, project: &str) -> rusqlite::Result<Vec<ThreadRow>> {
        let mut query = self.read.prepare_cached(
            "SELECT t.id, title, agent, state, unread, session, picks, worktrees, plan, usage, cost,
                    turn_began, created_at, active_at, disabled_skills, pinned_at, saved_at,
                    work_mode, turn_checkpoints, turn_diffs, pending_fork_context, cwd
             FROM threads t JOIN projects p ON p.id = t.project
             WHERE p.path = ?1 ORDER BY t.position",
        )?;
        let rows = query.query_map([project], |r| {
            let json = |i: usize| r.get::<_, Option<String>>(i);
            let work_mode = match r.get::<_, Option<String>>(17)?.as_deref() {
                Some("plan") => WorkMode::Plan,
                _ => WorkMode::Build,
            };
            Ok(ThreadRow {
                id: r.get(0)?,
                title: r.get(1)?,
                agent: r.get(2)?,
                state: parse(json(3)?).unwrap_or(ThreadState::Idle),
                unread: r.get(4)?,
                session: r.get(5)?,
                picks: parse(json(6)?).unwrap_or_default(),
                worktrees: parse(json(7)?).unwrap_or_default(),
                plan: parse(json(8)?).unwrap_or_default(),
                usage: parse(json(9)?),
                cost: parse(json(10)?),
                turn_began: r.get(11)?,
                created_at: r.get(12)?,
                active_at: r.get(13)?,
                disabled_skills: parse(json(14)?).unwrap_or_default(),
                pinned_at: r.get(15)?,
                saved_at: r.get(16)?,
                work_mode,
                turn_checkpoints: parse(json(18)?).unwrap_or_default(),
                turn_diffs: parse(json(19)?).unwrap_or_default(),
                pending_fork_context: r.get(20)?,
                cwd: r.get(21)?,
            })
        })?;
        rows.collect()
    }

    /// Read a saved thread's blocks back in, if they aren't already.
    pub fn load_blocks(&self, thread: &mut Thread) {
        let Some(id) = thread.stored.filter(|_| thread.unloaded) else { return };
        let read = || -> rusqlite::Result<Vec<String>> {
            let mut query = self.read.prepare_cached("SELECT body FROM blocks WHERE thread = ?1 ORDER BY seq")?;
            let rows = query.query_map([id], |r| r.get::<_, String>(0))?;
            rows.collect()
        };
        let bodies = match read() {
            Ok(bodies) => bodies,
            Err(e) => {
                // Left unloaded: a save won't write over what couldn't be read.
                eprintln!("chat: can't read thread {id}: {e}");
                return;
            }
        };
        thread.saved = bodies.iter().map(|b| hash(b)).collect();
        let mut all_parsed = true;
        thread.blocks = bodies
            .iter()
            // A block this build can't read takes its place as a notice; it's
            // written back as that, the rest of the thread still readable.
            .map(|b| {
                serde_json::from_str(b).unwrap_or_else(|_| {
                    all_parsed = false;
                    Block::Notice("Part of this thread couldn't be read.".into())
                })
            })
            .collect();
        thread.turn_history = self.read_thread_turns(id).unwrap_or_else(|e| {
            eprintln!("chat: can't read turns for thread {id}: {e}");
            Vec::new()
        });
        thread.unloaded = false;
        thread.invalidate_context_audit();
        thread.saved_revision = all_parsed.then_some(thread.transcript_revision());
    }

    fn read_thread_turns(&self, thread_id: i64) -> rusqlite::Result<Vec<TurnRecord>> {
        use crate::agent::Tokens;
        let mut turns = Vec::new();
        let mut ids: std::collections::HashMap<i64, usize> = Default::default();
        {
            let mut q = self.read.prepare_cached(
                "SELECT id, started_at, ended_at, input, output, cache_read, cache_write,
                        cost, currency, adds, dels, files, allowed, denied, stop, rebuilt
                 FROM turns WHERE thread = ?1 ORDER BY started_at, id",
            )?;
            let mut rows = q.query([thread_id])?;
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                let stop_str: String = r.get(14)?;
                let stop = match stop_str.as_str() {
                    "cancelled" => "cancelled",
                    "refused" => "refused",
                    "limit" => "limit",
                    "failed" => "failed",
                    "interrupted" => "interrupted",
                    _ => "finished",
                };
                ids.insert(id, turns.len());
                turns.push(TurnRecord {
                    started_at: r.get(1)?,
                    ended_at: r.get(2)?,
                    tokens: Tokens {
                        input: r.get::<_, i64>(3)?.max(0) as u64,
                        output: r.get::<_, i64>(4)?.max(0) as u64,
                        cache_read: r.get::<_, i64>(5)?.max(0) as u64,
                        cache_write: r.get::<_, i64>(6)?.max(0) as u64,
                    },
                    models: Vec::new(),
                    cost: r.get(7)?,
                    currency: r.get(8)?,
                    tools: Vec::new(),
                    adds: r.get::<_, i64>(9)?.max(0) as u64,
                    dels: r.get::<_, i64>(10)?.max(0) as u64,
                    files: r.get::<_, i64>(11)?.max(0) as u64,
                    allowed: r.get(12)?,
                    denied: r.get(13)?,
                    stop,
                    rebuilt: r.get(15)?,
                    context_used: None,
                });
            }
        }
        if !ids.is_empty() {
            let mut q = self.read.prepare_cached(
                "SELECT tt.turn, tt.kind, tt.calls, tt.denied
                 FROM turn_tools tt JOIN turns t ON t.id = tt.turn
                 WHERE t.thread = ?1",
            )?;
            let mut rows = q.query([thread_id])?;
            while let Some(r) = rows.next()? {
                let turn_id: i64 = r.get(0)?;
                if let Some(&idx) = ids.get(&turn_id) {
                    turns[idx].tools.push((r.get(1)?, r.get(2)?, r.get(3)?));
                }
            }
            for t in &mut turns {
                t.tools.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            }
        }
        Ok(turns)
    }

    /// What a save has to write for these projects, worked out on the main
    /// thread: every thread's details, and the blocks that changed since the
    /// last save. The threads are marked saved as of now.
    pub fn plan(&mut self, projects: &mut [Project], agents: &[AgentSpec]) -> Plan {
        let now = crate::model::now_ms();
        let projects = projects
            .iter_mut()
            .map(|project| {
                let key = project_key(project);
                let threads = project
                    .threads
                    .iter_mut()
                    .filter(|t| !t.is_blank())
                    .enumerate()
                    .map(|(position, t)| {
                        let id = *t.stored.get_or_insert_with(|| {
                            self.next_id += 1;
                            self.next_id - 1
                        });
                        let blocks = (!t.unloaded).then(|| changed_blocks(t));
                        let trim_turns = (!t.unloaded && std::mem::take(&mut t.turns_trimmed)).then(|| {
                            t.turn_history
                                .iter()
                                .map(|r| (r.started_at, r.ended_at))
                                .collect()
                        });
                        ThreadPlan {
                            id,
                            position: position as i64,
                            title: t.title.to_string(),
                            agent: agents.get(t.agent).map_or("", |a| a.name.as_str()).to_string(),
                            state: json(&t.state),
                            unread: t.unread,
                            session: t.session_id.clone(),
                            picks: json(&t.current_picks()),
                            worktrees: json(&t.worktrees),
                            plan: json(&t.plan),
                            usage: t.usage.map(|u| json(&u)),
                            cost: t.cost.as_ref().map(json),
                            turn_began: t.turn_began,
                            created_at: t.created_at,
                            active_at: t.active_at,
                            pinned_at: t.pinned_at,
                            cwd: t.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
                            disabled_skills: json(&t.disabled_skills),
                            work_mode: match t.work_mode {
                                WorkMode::Build => "build",
                                WorkMode::Plan => "plan",
                            },
                            turn_checkpoints: json(&t.turn_checkpoints),
                            turn_diffs: json(&t.turn_diffs),
                            pending_fork_context: t.pending_fork_context.clone(),
                            trim_turns,
                            blocks,
                            turns: std::mem::take(&mut t.finished),
                            audit: t.latest_audit.take(),
                        }
                    })
                    .collect();
                ProjectPlan { key, threads }
            })
            .collect();
        Plan { saved_at: now, projects, limits: std::mem::take(&mut self.limits) }
    }

    /// Keep an agent's usage limit readings for the next save, those that changed.
    pub fn note_limits(&mut self, agent: &str, limits: &[RateLimit]) {
        let at = crate::model::now_ms();
        for limit in limits {
            let row = LimitRow {
                at,
                agent: agent.to_string(),
                window: limit.window.clone(),
                status: match limit.status {
                    LimitStatus::Allowed => "allowed",
                    LimitStatus::Warning => "warning",
                    LimitStatus::Rejected => "rejected",
                }
                .into(),
                used: limit.used.map(|u| (u * 10.).round() / 10.),
                resets_at: limit.resets_at,
            };
            let key = (row.agent.clone(), row.window.clone());
            let same = self.last_limits.get(&key).is_some_and(|l| (&l.status, l.used, l.resets_at) == (&row.status, row.used, row.resets_at));
            if !same {
                self.last_limits.insert(key, row.clone());
                self.limits.push(row);
            }
        }
    }

    /// The connection saves are written on, to hand to a background thread.
    pub fn writer(&self) -> Arc<Mutex<Connection>> {
        self.writer.clone()
    }

    /// Where the database is, for a search to open its own connection.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Recent missions, newest first: enough for the one under way and the streak.
    pub fn load_missions(&self) -> Vec<Mission> {
        read_missions(&self.read).unwrap_or_else(|e| {
            eprintln!("chat: couldn't read missions: {e}");
            Vec::new()
        })
    }

    /// Aggregate token-depletion and loaded-skill stats across audited threads.
    pub fn audit_summary(&self) -> AuditHistorySummary {
        read_audit_summary(&self.read).unwrap_or_else(|e| {
            eprintln!("chat: couldn't read context audits: {e}");
            AuditHistorySummary::default()
        })
    }

    /// Insert or update a verified memory entry for `root`.
    pub fn save_project_memory(&self, root: &Path, kind: &str, key: &str, value: &str) -> rusqlite::Result<()> {
        let project_root = root.to_string_lossy();
        let updated_at = crate::model::now_ms();
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.execute(
            "INSERT INTO project_memory (project_root, kind, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(project_root, kind, key) DO UPDATE SET
                 value = excluded.value,
                 updated_at = excluded.updated_at",
            params![project_root.as_ref(), kind, key, value, updated_at],
        )?;
        Ok(())
    }

    /// Load up to `limit` most recently updated memory entries for `root` as `(kind, key, value)`.
    pub fn load_project_memory(&self, root: &Path, limit: usize) -> rusqlite::Result<Vec<(String, String, String)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let project_root = root.to_string_lossy();
        let mut stmt = self.read.prepare_cached(
            "SELECT kind, key, value
             FROM project_memory
             WHERE project_root = ?1
             ORDER BY updated_at DESC, kind ASC, key ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![project_root.as_ref(), limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        rows.collect()
    }

    /// Delete a specific memory entry for `root`.
    pub fn delete_project_memory(&self, root: &Path, kind: &str, key: &str) -> rusqlite::Result<()> {
        let project_root = root.to_string_lossy();
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.execute(
            "DELETE FROM project_memory WHERE project_root = ?1 AND kind = ?2 AND key = ?3",
            params![project_root.as_ref(), kind, key],
        )?;
        Ok(())
    }
}

fn read_audit_summary(conn: &Connection) -> rusqlite::Result<AuditHistorySummary> {
    let mut summary = AuditHistorySummary::default();
    let (count, sum_used, sum_sys, sum_inst, sum_tools): (i64, i64, i64, i64, i64) = conn.query_row(
        "SELECT count(*),
                coalesce(sum(used_tokens), 0),
                coalesce(sum(system_tokens), 0),
                coalesce(sum(instructions_tokens), 0),
                coalesce(sum(tool_output_tokens), 0)
         FROM context_audits",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    if count <= 0 {
        return Ok(summary);
    }
    let n = count as u64;
    summary.audited_threads = count as usize;
    summary.avg_used_tokens = (sum_used.max(0) as u64) / n;
    summary.avg_system_tokens = (sum_sys.max(0) as u64) / n;
    summary.avg_instructions_tokens = (sum_inst.max(0) as u64) / n;
    summary.avg_tool_output_tokens = (sum_tools.max(0) as u64) / n;

    let mut skill_counts: std::collections::HashMap<String, usize> = Default::default();
    let mut q = conn.prepare_cached("SELECT loaded_skills FROM context_audits")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let raw: String = r.get(0)?;
        if let Ok(names) = serde_json::from_str::<Vec<String>>(&raw) {
            for name in names {
                *skill_counts.entry(name).or_insert(0) += 1;
            }
        }
    }
    let mut top: Vec<(String, usize)> = skill_counts.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top.truncate(8);
    summary.top_skills = top;
    Ok(summary)
}

/// Missions read back, at most; a streak longer than this is counted as this.
const MISSIONS_READ: i64 = 500;

fn read_missions(conn: &Connection) -> rusqlite::Result<Vec<Mission>> {
    let mut query = conn.prepare(
        "SELECT id, pin, phase, wait_turns, turns_left, tries, guess, solved, created_at, ended_at
         FROM missions WHERE kind = 'pin' ORDER BY id DESC LIMIT ?1",
    )?;
    let rows = query.query_map([MISSIONS_READ], |r| {
        Ok(missions::Saved {
            id: r.get(0)?,
            pin: r.get(1)?,
            phase: r.get(2)?,
            wait_turns: r.get(3)?,
            turns_left: r.get(4)?,
            tries: r.get(5)?,
            guess: r.get(6)?,
            solved: r.get(7)?,
            created_at: r.get(8)?,
            ended_at: r.get(9)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        // Rows this build can't make sense of are left out.
        out.extend(Mission::from_saved(row?));
    }
    Ok(out)
}

/// Write `mission` as it stands, over what was there.
pub fn write_mission(conn: &Mutex<Connection>, mission: &Mission) -> rusqlite::Result<()> {
    let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
    let m = mission.row();
    conn.execute(
        "INSERT OR REPLACE INTO missions (id, kind, pin, phase, wait_turns, turns_left, tries, guess, solved, created_at, ended_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![m.id, m.kind, m.pin, m.phase, m.wait_turns, m.turns_left, m.tries, m.guess, m.solved, m.created_at, m.ended_at],
    )?;
    Ok(())
}

/// The blocks of `thread` that differ from what was last saved, and how many
/// there are now; the saved hashes move up to match.
fn changed_blocks(thread: &mut Thread) -> BlockChanges {
    let rev = thread.transcript_revision();
    if thread.saved_revision == Some(rev) && thread.saved.len() == thread.blocks.len() {
        return BlockChanges {
            len: thread.blocks.len() as i64,
            writes: Vec::new(),
        };
    }
    let mut writes = Vec::new();
    let mut saved = Vec::with_capacity(thread.blocks.len());
    for (seq, block) in thread.blocks.iter().enumerate() {
        let Ok(body) = serde_json::to_string(block) else { continue };
        let h = hash(&body);
        if thread.saved.get(seq) != Some(&h) {
            writes.push(BlockWrite { seq: seq as i64, text: said(block).map(str::to_string), body });
        }
        saved.push(h);
    }
    thread.saved = saved;
    thread.saved_revision = Some(rev);
    BlockChanges { len: thread.blocks.len() as i64, writes }
}

fn json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn parse<T: for<'de> Deserialize<'de>>(text: Option<String>) -> Option<T> {
    serde_json::from_str(&text?).ok()
}

struct ThreadRow {
    id: i64,
    title: String,
    agent: String,
    state: ThreadState,
    unread: bool,
    session: Option<String>,
    picks: Vec<(String, String)>,
    worktrees: std::collections::BTreeMap<PathBuf, PathBuf>,
    plan: Vec<(Step, String)>,
    usage: Option<(u64, u64)>,
    cost: Option<(f64, String)>,
    turn_began: Option<i64>,
    created_at: Option<i64>,
    active_at: Option<i64>,
    pinned_at: Option<i64>,
    cwd: Option<String>,
    disabled_skills: Vec<PathBuf>,
    saved_at: i64,
    work_mode: WorkMode,
    turn_checkpoints: Vec<(usize, String)>,
    turn_diffs: Vec<TurnDiffSummary>,
    pending_fork_context: Option<String>,
}

/// Everything one save writes. Plain data, so it can cross to the thread that
/// writes it.
pub struct Plan {
    saved_at: i64,
    projects: Vec<ProjectPlan>,
    limits: Vec<LimitRow>,
}
impl Plan {
    /// The threads this save writes no blocks for: what they hold is already
    /// saved, so they can be let go of without waiting on the write.
    pub fn untouched(&self) -> std::collections::HashSet<i64> {
        self.projects
            .iter()
            .flat_map(|p| &p.threads)
            .filter(|t| t.blocks.as_ref().is_some_and(|b| b.writes.is_empty()))
            .map(|t| t.id)
            .collect()
    }
}
struct ProjectPlan {
    key: String,
    threads: Vec<ThreadPlan>,
}
struct ThreadPlan {
    id: i64,
    position: i64,
    title: String,
    agent: String,
    state: String,
    unread: bool,
    session: Option<String>,
    picks: String,
    worktrees: String,
    plan: String,
    usage: Option<String>,
    cost: Option<String>,
    turn_began: Option<i64>,
    created_at: Option<i64>,
    active_at: Option<i64>,
    pinned_at: Option<i64>,
    cwd: Option<String>,
    disabled_skills: String,
    work_mode: &'static str,
    turn_checkpoints: String,
    turn_diffs: String,
    pending_fork_context: Option<String>,
    trim_turns: Option<Vec<(i64, i64)>>,
    /// `None` for a thread whose blocks aren't read in: they stay as they are.
    blocks: Option<BlockChanges>,
    /// Turns finished since the last save.
    turns: Vec<TurnRecord>,
    /// Context depletion & loaded-skills snapshot for this thread, if computed.
    audit: Option<ContextAuditSnapshot>,
}
struct BlockChanges {
    /// How many blocks the thread has; saved ones past this go.
    len: i64,
    writes: Vec<BlockWrite>,
}
struct BlockWrite {
    seq: i64,
    body: String,
    /// What it adds to the text index, if anything.
    text: Option<String>,
}

/// Write a save's plan, all of it or none. Threads of these projects that
/// aren't in it any more go, with their blocks.
pub fn write(conn: &Mutex<Connection>, plan: &Plan) -> rusqlite::Result<()> {
    let mut conn = conn.lock().unwrap_or_else(|e| e.into_inner());
    let tx = conn.transaction()?;
    for project in &plan.projects {
        tx.execute("INSERT INTO projects (path) VALUES (?1) ON CONFLICT(path) DO NOTHING", [&project.key])?;
        let project_id: i64 = tx.query_row("SELECT id FROM projects WHERE path = ?1", [&project.key], |r| r.get(0))?;
        // Gone from the list: forget them.
        let keep: std::collections::HashSet<i64> = project.threads.iter().map(|t| t.id).collect();
        let stored: Vec<i64> = {
            let mut query = tx.prepare_cached("SELECT id FROM threads WHERE project = ?1")?;
            let rows = query.query_map([project_id], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in stored.into_iter().filter(|id| !keep.contains(id)) {
            tx.execute("DELETE FROM block_text WHERE rowid BETWEEN ?1 AND ?2", [text_row(id, 0), text_row(id + 1, 0) - 1])?;
            tx.execute("DELETE FROM threads WHERE id = ?1", [id])?;
        }
        for t in &project.threads {
            write_thread(&tx, project_id, t, plan.saved_at)?;
            write_thread_skill_snapshot(&tx, t)?;
            write_thread_pinned(&tx, t)?;
            write_thread_cwd(&tx, t)?;
            write_thread_opencode_state(&tx, t)?;
            if let Some(kept_turns) = &t.trim_turns {
                trim_thread_turns(&tx, t.id, kept_turns)?;
            }
            for turn in &t.turns {
                write_turn(&tx, t.id, &project.key, &t.agent, turn)?;
            }
            if let Some(audit) = &t.audit {
                write_context_audit(&tx, t.id, &project.key, &t.agent, plan.saved_at, audit)?;
            }
        }
    }
    for l in &plan.limits {
        tx.prepare_cached("INSERT INTO limits (at, agent, window, status, used, resets_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?
            .execute(params![l.at, l.agent, l.window, l.status, l.used, l.resets_at])?;
    }
    tx.commit()
}

fn write_turn(tx: &rusqlite::Transaction, thread: i64, project: &str, agent: &str, t: &TurnRecord) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO turns (thread, project, agent, started_at, ended_at, input, output, cache_read, cache_write,
                            cost, currency, adds, dels, files, allowed, denied, stop, rebuilt)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
    )?
    .execute(params![
        thread, project, agent, t.started_at, t.ended_at, t.tokens.input as i64, t.tokens.output as i64,
        t.tokens.cache_read as i64, t.tokens.cache_write as i64, t.cost, t.currency, t.adds as i64, t.dels as i64,
        t.files as i64, t.allowed, t.denied, t.stop, t.rebuilt
    ])?;
    let turn = tx.last_insert_rowid();
    for (model, n) in &t.models {
        tx.prepare_cached(
            "INSERT INTO turn_models (turn, model, input, output, cache_read, cache_write) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT DO UPDATE SET input = input + excluded.input, output = output + excluded.output,
                cache_read = cache_read + excluded.cache_read, cache_write = cache_write + excluded.cache_write",
        )?
        .execute(params![turn, model, n.input as i64, n.output as i64, n.cache_read as i64, n.cache_write as i64])?;
    }
    for (kind, calls, denied) in &t.tools {
        tx.prepare_cached("INSERT OR REPLACE INTO turn_tools (turn, kind, calls, denied) VALUES (?1, ?2, ?3, ?4)")?
            .execute(params![turn, kind, calls, denied])?;
    }
    Ok(())
}

fn write_context_audit(
    tx: &rusqlite::Transaction,
    thread: i64,
    project: &str,
    agent: &str,
    updated_at: i64,
    a: &ContextAuditSnapshot,
) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT OR REPLACE INTO context_audits (
             thread, project, agent, updated_at, used_tokens, window_size,
             instructions_tokens, skills_tokens, tool_output_tokens,
             conversation_tokens, system_tokens, loaded_skills,
             available_skills, frontmatter_tokens, top_contributors
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
    )?
    .execute(params![
        thread,
        project,
        agent,
        updated_at,
        a.used_tokens as i64,
        a.window_size as i64,
        a.instructions_tokens as i64,
        a.skills_tokens as i64,
        a.tool_output_tokens as i64,
        a.conversation_tokens as i64,
        a.system_tokens as i64,
        json(&a.loaded_skills),
        a.available_skills as i64,
        a.frontmatter_tokens as i64,
        json(&a.top_contributors),
    ])?;
    Ok(())
}

/// Rebuild the turns of threads saved before turns were counted, from their
/// blocks: a turn runs from a message sent to its `TurnEnded`, which says when
/// it ended and how long the agent worked. Tokens weren't kept, so there are
/// none; the thread's cost, less what turns already counted, is shared out by
/// time worked. Turns from when a thread's live counting began are left be.
fn backfill_turns(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    let live: std::collections::HashMap<i64, (i64, f64)> = {
        let mut q = tx.prepare("SELECT thread, min(started_at), sum(cost) FROM turns WHERE thread IS NOT NULL GROUP BY thread")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let threads: Vec<(i64, String, String, Option<String>)> = {
        let mut q = tx.prepare("SELECT t.id, p.path, t.agent, t.cost FROM threads t JOIN projects p ON p.id = t.project")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (id, project, agent, cost) in threads {
        let blocks: Vec<Block> = {
            let mut q = tx.prepare_cached("SELECT body FROM blocks WHERE thread = ?1 ORDER BY seq")?;
            let rows = q.query_map([id], |r| r.get::<_, String>(0))?;
            rows.filter_map(|b| b.ok().and_then(|b| serde_json::from_str(&b).ok())).collect()
        };
        let (live_from, live_cost) = live.get(&id).copied().map_or((i64::MAX, 0.), |(from, cost)| (from, cost));
        let mut turns = Vec::new();
        let mut start = 0;
        for (i, block) in blocks.iter().enumerate() {
            let Block::TurnEnded { at, worked_ms } = block else { continue };
            let turn = &blocks[start..i];
            start = i + 1;
            let sent = turn.iter().find_map(|b| match b {
                Block::User(m) => Some(m.at),
                _ => None,
            });
            // Only a turn something was sent for, and one not counted live.
            let Some(sent) = sent else { continue };
            if *at >= live_from {
                continue;
            }
            let began = if *worked_ms > 0 { at - *worked_ms as i64 } else { sent.unwrap_or(*at) };
            let mut record = TurnRecord { started_at: began, ended_at: *at, stop: "finished", rebuilt: true, ..Default::default() };
            crate::model::tally(turn, &mut record);
            turns.push(record);
        }
        if turns.is_empty() {
            continue;
        }
        let (amount, currency) = parse::<(f64, String)>(cost).map_or((0., None), |(a, c)| (a, Some(c)));
        let left = (amount - live_cost).max(0.);
        let worked: i64 = turns.iter().map(|t| t.ended_at - t.started_at).sum();
        let n = turns.len() as f64;
        for t in &mut turns {
            t.cost = if worked > 0 { left * (t.ended_at - t.started_at) as f64 / worked as f64 } else { left / n };
            t.currency = currency.clone();
            write_turn(tx, id, &project, &agent, t)?;
        }
    }
    Ok(())
}

/// Every turn and limit reading kept, for the dashboard, with the titles of
/// the threads they belong to. Opens its own connection, to run off the main thread.
pub fn history(db: &Path) -> rusqlite::Result<crate::stats::History> {
    use crate::{agent::Tokens, stats::{History, Turn}};
    let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut turns: Vec<Turn> = Vec::new();
    let mut ids: std::collections::HashMap<i64, usize> = Default::default();
    {
        let mut q = conn.prepare(
            "SELECT id, thread, project, started_at, ended_at, input, output, cache_read, cache_write, cost, currency,
                    adds, dels, files, allowed, denied, rebuilt
             FROM turns ORDER BY started_at",
        )?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            ids.insert(r.get(0)?, turns.len());
            turns.push(Turn {
                thread: r.get(1)?,
                project: r.get(2)?,
                started_at: r.get(3)?,
                ended_at: r.get(4)?,
                tokens: Tokens {
                    input: r.get::<_, i64>(5)? as u64,
                    output: r.get::<_, i64>(6)? as u64,
                    cache_read: r.get::<_, i64>(7)? as u64,
                    cache_write: r.get::<_, i64>(8)? as u64,
                },
                cost: r.get(9)?,
                currency: r.get(10)?,
                adds: r.get::<_, i64>(11)? as u64,
                dels: r.get::<_, i64>(12)? as u64,
                files: r.get::<_, i64>(13)? as u64,
                allowed: r.get(14)?,
                denied: r.get(15)?,
                rebuilt: r.get(16)?,
                models: Vec::new(),
                tools: Vec::new(),
            });
        }
    }
    {
        let mut q = conn.prepare("SELECT turn, model, input, output, cache_read, cache_write FROM turn_models")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            if let Some(&i) = ids.get(&r.get::<_, i64>(0)?) {
                let n = |k: usize| r.get::<_, i64>(k).map(|v| v as u64);
                turns[i].models.push((r.get(1)?, Tokens { input: n(2)?, output: n(3)?, cache_read: n(4)?, cache_write: n(5)? }));
            }
        }
    }
    {
        let mut q = conn.prepare("SELECT turn, kind, calls, denied FROM turn_tools")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            if let Some(&i) = ids.get(&r.get::<_, i64>(0)?) {
                turns[i].tools.push((r.get(1)?, r.get(2)?, r.get(3)?));
            }
        }
    }
    let limits = {
        let mut q = conn.prepare("SELECT at, agent, window, status, used, resets_at FROM limits ORDER BY at")?;
        let rows = q.query_map([], |r| {
            Ok(LimitRow { at: r.get(0)?, agent: r.get(1)?, window: r.get(2)?, status: r.get(3)?, used: r.get(4)?, resets_at: r.get(5)? })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let titles = {
        let mut q = conn.prepare("SELECT id, title FROM threads")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    Ok(History { turns, limits, titles })
}

fn write_thread(tx: &rusqlite::Transaction, project: i64, t: &ThreadPlan, saved_at: i64) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO threads (id, project, position, title, agent, state, unread, session, picks, worktrees,
                              plan, usage, cost, turn_began, created_at, active_at, saved_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
         ON CONFLICT(id) DO UPDATE SET
            project = excluded.project, position = excluded.position, title = excluded.title,
            agent = excluded.agent, state = excluded.state, unread = excluded.unread,
            session = excluded.session, picks = excluded.picks, worktrees = excluded.worktrees,
            plan = excluded.plan, usage = excluded.usage, cost = excluded.cost,
            turn_began = excluded.turn_began, created_at = excluded.created_at,
            active_at = excluded.active_at, saved_at = excluded.saved_at",
    )?
    .execute(params![
        t.id, project, t.position, t.title, t.agent, t.state, t.unread, t.session, t.picks, t.worktrees,
        t.plan, t.usage, t.cost, t.turn_began, t.created_at, t.active_at, saved_at
    ])?;
    let Some(blocks) = &t.blocks else { return Ok(()) };
    for block in &blocks.writes {
        tx.prepare_cached("INSERT OR REPLACE INTO blocks (thread, seq, body) VALUES (?1, ?2, ?3)")?
            .execute(params![t.id, block.seq, block.body])?;
        let row = text_row(t.id, block.seq);
        tx.prepare_cached("DELETE FROM block_text WHERE rowid = ?1")?.execute([row])?;
        if let Some(text) = &block.text {
            tx.prepare_cached("INSERT INTO block_text (rowid, text) VALUES (?1, ?2)")?.execute(params![row, text])?;
        }
    }
    tx.prepare_cached("DELETE FROM blocks WHERE thread = ?1 AND seq >= ?2")?.execute([t.id, blocks.len])?;
    tx.prepare_cached("DELETE FROM block_text WHERE rowid BETWEEN ?1 AND ?2")?
        .execute([text_row(t.id, blocks.len), text_row(t.id + 1, 0) - 1])?;
    Ok(())
}

/// The immutable policy snapshot was added after the original thread schema.
/// It is deliberately separate from `write_thread`, which migration one calls
/// while importing legacy JSON before this column exists.
fn write_thread_skill_snapshot(tx: &rusqlite::Transaction, t: &ThreadPlan) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE threads SET disabled_skills = ?1 WHERE id = ?2",
        params![t.disabled_skills, t.id],
    )?;
    Ok(())
}

/// Pin state was also added after the original thread schema, so it is written
/// separately from `write_thread` to keep legacy JSON migration safe.
fn write_thread_pinned(tx: &rusqlite::Transaction, t: &ThreadPlan) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE threads SET pinned_at = ?1 WHERE id = ?2",
        params![t.pinned_at, t.id],
    )?;
    Ok(())
}

/// The thread's own folder was added after the original schema too.
fn write_thread_cwd(tx: &rusqlite::Transaction, t: &ThreadPlan) -> rusqlite::Result<()> {
    tx.execute("UPDATE threads SET cwd = ?1 WHERE id = ?2", params![t.cwd, t.id])?;
    Ok(())
}

/// Work mode and per-turn revert/diff metadata added after the original schema.
/// Kept separate from `write_thread` so legacy JSON migration remains safe.
fn write_thread_opencode_state(tx: &rusqlite::Transaction, t: &ThreadPlan) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE threads SET work_mode = ?1, turn_checkpoints = ?2, turn_diffs = ?3, pending_fork_context = ?4 WHERE id = ?5",
        params![t.work_mode, t.turn_checkpoints, t.turn_diffs, t.pending_fork_context, t.id],
    )?;
    Ok(())
}

fn trim_thread_turns(
    tx: &rusqlite::Transaction,
    thread_id: i64,
    kept: &[(i64, i64)],
) -> rusqlite::Result<()> {
    if kept.is_empty() {
        tx.execute("DELETE FROM turns WHERE thread = ?1", [thread_id])?;
        return Ok(());
    }
    let existing: Vec<(i64, i64, i64)> = {
        let mut q = tx.prepare_cached(
            "SELECT id, started_at, ended_at FROM turns WHERE thread = ?1 ORDER BY id",
        )?;
        let rows = q.query_map([thread_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut remaining = kept.to_vec();
    for (row_id, started_at, ended_at) in existing {
        if let Some(pos) = remaining
            .iter()
            .position(|&(s, e)| s == started_at && e == ended_at)
        {
            remaining.remove(pos);
        } else {
            tx.prepare_cached("DELETE FROM turns WHERE id = ?1")?
                .execute([row_id])?;
        }
    }
    Ok(())
}

/// The saved text of `project`'s threads that holds `needle`, ignoring case,
/// as (thread id, block, text), in order. Opens its own connection, so it can
/// run off the main thread while saves go on.
pub fn search(db: &Path, project: &str, needle: &str) -> rusqlite::Result<Vec<(i64, usize, String)>> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // Three characters or more are looked up by trigram; shorter ones can't
    // be, so LIKE reads through the index's text instead.
    let (filter, arg) = if needle.chars().count() >= 3 {
        ("block_text MATCH ?2", format!("\"{}\"", needle.replace('"', "\"\"")))
    } else {
        let escaped = needle.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        ("text LIKE ?2 ESCAPE '\\'", format!("%{escaped}%"))
    };
    let sql = format!(
        "SELECT b.rowid, b.text FROM block_text b
         JOIN threads t ON t.id = (b.rowid >> {SEQ_BITS})
         JOIN projects p ON p.id = t.project
         WHERE p.path = ?1 AND {filter}
         ORDER BY b.rowid"
    );
    let mut query = conn.prepare(&sql)?;
    let rows = query.query_map(params![project, arg], |r| {
        let row: i64 = r.get(0)?;
        Ok((row >> SEQ_BITS, (row & ((1 << SEQ_BITS) - 1)) as usize, r.get::<_, String>(1)?))
    })?;
    rows.collect()
}

/// The search key for a project, as `search` takes it.
pub fn search_key(project: &Project) -> String {
    project_key(project)
}

// ── The old thread files ────────────────────────────────────────────────────
//
// Before the database, each project's threads were one JSON file under
// `threads/`. They're read in once, when the database is made.

#[derive(Deserialize)]
struct SavedProject {
    path: Option<PathBuf>,
    #[serde(default)]
    saved_at: Option<i64>,
    threads: Vec<SavedThread>,
}

#[derive(Deserialize)]
struct SavedThread {
    title: String,
    agent: String,
    state: ThreadState,
    #[serde(default)]
    unread: bool,
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    picks: Vec<(String, String)>,
    #[serde(default)]
    worktrees: std::collections::BTreeMap<PathBuf, PathBuf>,
    blocks: Vec<Block>,
    #[serde(default)]
    plan: Vec<(Step, String)>,
    #[serde(default)]
    usage: Option<(u64, u64)>,
    #[serde(default)]
    cost: Option<(f64, String)>,
    #[serde(default)]
    turn_began: Option<i64>,
    #[serde(default)]
    created_at: Option<i64>,
    #[serde(default)]
    active_at: Option<i64>,
}

/// Read every old thread file in `dir` into the database. Says which files
/// went in; one that can't be read is left where it is.
fn import_json(tx: &rusqlite::Transaction, dir: &Path) -> rusqlite::Result<Vec<PathBuf>> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Ok(Vec::new()) };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    let mut imported = Vec::new();
    let mut next_id: i64 = 1;
    for file in files {
        let Some(saved) = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<SavedProject>(&b).ok()) else {
            eprintln!("chat: left {} as it is: it couldn't be read", file.display());
            continue;
        };
        let key = saved.path.as_deref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        tx.execute("INSERT INTO projects (path) VALUES (?1) ON CONFLICT(path) DO NOTHING", [&key])?;
        let project: i64 = tx.query_row("SELECT id FROM projects WHERE path = ?1", [&key], |r| r.get(0))?;
        let saved_at = saved.saved_at.unwrap_or(0);
        for (position, s) in saved.threads.into_iter().enumerate() {
            let id = next_id;
            next_id += 1;
            let writes = s
                .blocks
                .iter()
                .enumerate()
                .map(|(seq, b)| BlockWrite { seq: seq as i64, body: json(b), text: said(b).map(str::to_string) })
                .collect();
            let plan = ThreadPlan {
                id,
                position: position as i64,
                title: s.title,
                agent: s.agent,
                state: json(&s.state),
                unread: s.unread,
                session: s.session,
                picks: json(&s.picks),
                worktrees: json(&s.worktrees),
                plan: json(&s.plan),
                usage: s.usage.map(|u| json(&u)),
                cost: s.cost.as_ref().map(json),
                turn_began: s.turn_began,
                created_at: s.created_at,
                active_at: s.active_at,
                pinned_at: None,
                cwd: None,
                disabled_skills: "[]".into(),
                work_mode: "build",
                turn_checkpoints: "[]".into(),
                turn_diffs: "[]".into(),
                pending_fork_context: None,
                trim_turns: None,
                blocks: Some(BlockChanges { len: s.blocks.len() as i64, writes }),
                turns: Vec::new(),
                audit: None,
            };
            write_thread(tx, project, &plan, saved_at)?;
        }
        imported.push(file);
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent::Event, model::Message};

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("chat-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn save(store: &mut Store, projects: &mut [Project], agents: &[AgentSpec]) {
        let plan = store.plan(projects, agents);
        write(&store.writer(), &plan).unwrap();
    }

    #[test]
    fn missions_survive_a_round_trip() {
        let dir = temp("missions");
        let store = Store::open_in(&dir).unwrap();
        let mut done = Mission::new(1, 9, 10);
        done.phase = missions::Phase::Recall { tries: 0 };
        let pin = done.pin.clone();
        done.submit(&pin, 20);
        let mut open = Mission::new(2, 3, 30);
        open.phase = missions::Phase::Recall { tries: 1 };
        write_mission(&store.writer(), &done).unwrap();
        write_mission(&store.writer(), &open).unwrap();
        // Writing again replaces it.
        write_mission(&store.writer(), &open).unwrap();
        let again = Store::open_in(&dir).unwrap();
        assert_eq!(again.load_missions(), vec![open, done]);
    }

    #[test]
    fn thread_cwd_round_trips() {
        let dir = temp("thread-cwd");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut project = Project::chats();
        for (id, cwd) in [(1, Some(PathBuf::from("/r/app"))), (2, None)] {
            let mut t = Thread::new(id, 0);
            t.cwd = cwd;
            t.blocks.push(Block::User(Message::now("hi")));
            project.threads.push(t);
        }
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);
        let store = Store::open_in(&dir).unwrap();
        let mut next = 0;
        let threads = store.load(&projects[0], &agents, 0, &mut next);
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].cwd, Some(PathBuf::from("/r/app")));
        assert_eq!(threads[1].cwd, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn threads_survive_a_round_trip_and_load_when_opened() {
        let dir = temp("round-trip");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut project = Project::chats();
        let mut thread =
            Thread::with_disabled_skills(1, 1, vec![PathBuf::from("/skills/one/SKILL.md")]);
        thread.title = "Add a greeting".into();
        thread.blocks.push(Block::User(Message::now("add a greeting")));
        thread.apply(Event::Text("Done.".into()));
        thread.session_id = Some("s-1".into());
        thread.picks = vec![("model".into(), "small".into())];
        thread.mark_active(1_000);
        project.threads.push(thread);
        project.threads.push(Thread::new(2, 0));
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);

        let store = Store::open_in(&dir).unwrap();
        let mut next = 0;
        let mut threads = store.load(&projects[0], &agents, 0, &mut next);
        assert_eq!(threads.len(), 1, "empty threads aren't saved");
        let t = &mut threads[0];
        assert!(t.unloaded && t.blocks.is_empty(), "blocks wait until it's opened");
        assert!(!t.is_blank(), "and it isn't taken for a new thread meanwhile");
        assert_eq!((t.title.as_ref(), t.agent, t.created_at), ("Add a greeting", 1, Some(1_000)));
        assert_eq!(t.session_id.as_deref(), Some("s-1"));
        assert_eq!(t.picks, [("model".to_string(), "small".to_string())]);
        assert_eq!(
            t.disabled_skills,
            [PathBuf::from("/skills/one/SKILL.md")],
            "the SQLite row preserves this thread's policy snapshot"
        );
        let before_hydration = t.context_audit("", &[], &[], false);
        store.load_blocks(t);
        let hydrated = t.context_audit("", &[], &[], false);
        assert!(
            !std::rc::Rc::ptr_eq(&before_hydration, &hydrated),
            "loading saved blocks must invalidate an audit warmed before hydration"
        );
        assert!(!t.unloaded);
        assert!(matches!(&t.blocks[0], Block::User(m) if m.at.is_some()), "a message keeps its time");
        assert!(matches!(&t.blocks[1], Block::Text(x) if x == "Done."));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_turn_cut_off_by_quitting_comes_back_stopped() {
        let dir = temp("cut-off");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut thread = Thread::new(1, 0);
        thread.blocks.push(Block::User(Message::now("go")));
        thread.state = ThreadState::Running;
        thread.turn_began = Some(crate::model::now_ms() - 5_000);
        let mut project = Project::chats();
        project.threads.push(thread);
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);

        let mut next = 0;
        let threads = Store::open_in(&dir).unwrap().load(&projects[0], &agents, 0, &mut next);
        let t = &threads[0];
        assert!(t.state == ThreadState::Idle && !t.unloaded, "read whole to be put to rest");
        assert!(
            matches!(t.blocks.last(), Some(Block::TurnEnded { worked_ms, .. }) if (5_000..60_000).contains(worked_ms)),
            "a cut-off turn says how long it ran, up to the last save"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn saves_write_only_what_changed() {
        let dir = temp("changes");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut thread = Thread::new(1, 0);
        thread.blocks.push(Block::User(Message::now("one")));
        thread.blocks.push(Block::Text("two".into()));
        let mut project = Project::chats();
        project.threads.push(thread);
        let mut projects = [project];
        let writes = |plan: &Plan| plan.projects[0].threads[0].blocks.as_ref().map(|b| b.writes.iter().map(|w| w.seq).collect::<Vec<_>>());
        let plan = store.plan(&mut projects, &agents);
        assert_eq!(writes(&plan), Some(vec![0, 1]));
        write(&store.writer(), &plan).unwrap();
        // A chunk streams into the last block.
        projects[0].threads[0].apply(Event::Text(" and more".into()));
        let plan = store.plan(&mut projects, &agents);
        assert_eq!(writes(&plan), Some(vec![1]), "only the block that grew");
        write(&store.writer(), &plan).unwrap();
        assert_eq!(writes(&store.plan(&mut projects, &agents)), Some(vec![]), "nothing new, nothing written");

        let mut next = 0;
        let mut threads = store.load(&projects[0], &agents, 0, &mut next);
        store.load_blocks(&mut threads[0]);
        assert!(matches!(&threads[0].blocks[1], Block::Text(t) if t == "two and more"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn searches_what_was_said() {
        let dir = temp("search");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut a = Thread::new(1, 0);
        a.blocks.push(Block::User(Message::now("Where is the Lighthouse?")));
        a.blocks.push(Block::Thought("lighthouse, privately".into()));
        a.blocks.push(Block::Text("Past the lighthouse.".into()));
        let mut b = Thread::new(2, 0);
        b.blocks.push(Block::Text("nothing here".into()));
        let mut project = Project::chats();
        project.threads.extend([a, b]);
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);
        let id = projects[0].threads[0].stored.unwrap();
        let db = store.path().to_path_buf();
        let found = |q: &str| search(&db, "", q).unwrap().into_iter().map(|(t, seq, _)| (t, seq)).collect::<Vec<_>>();
        assert_eq!(found("LIGHTHOUSE"), [(id, 0), (id, 2)], "ignoring case, leaving out thoughts");
        assert_eq!(found("ou"), [(id, 0), (id, 2)], "shorter than a trigram still finds");
        assert!(found("\"quoted\" 100%_").is_empty());
        assert!(search(store.path(), "/elsewhere", "lighthouse").unwrap().is_empty(), "only the project's threads");

        // A thread gone from the list goes from the index too.
        projects[0].threads.remove(0);
        save(&mut store, &mut projects, &agents);
        assert!(found("lighthouse").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn finished_turns_and_limit_changes_are_kept_for_the_dashboard() {
        use crate::agent::{LimitStatus, RateLimit, Tokens};
        let dir = temp("turns");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut thread = Thread::new(1, 0);
        thread.title = "Count tokens".into();
        thread.blocks.push(Block::User(Message::now("go")));
        let tokens = Tokens { input: 10, output: 20, cache_read: 300, cache_write: 40 };
        thread.finished.push(crate::model::TurnRecord {
            started_at: 1_000,
            ended_at: 61_000,
            tokens,
            models: vec![("claude-opus-5-5".into(), tokens)],
            cost: 0.5,
            currency: Some("USD".into()),
            tools: vec![("Edit".into(), 3, 1)],
            adds: 12,
            dels: 4,
            files: 2,
            allowed: 2,
            denied: 1,
            stop: "finished",
            rebuilt: false,
            context_used: None,
        });
        let mut project = Project::chats();
        project.threads.push(thread);
        let mut projects = [project];
        let limit = |used| RateLimit { window: "seven_day".into(), status: LimitStatus::Allowed, used: Some(used), resets_at: Some(9) };
        store.note_limits("Claude", &[limit(40.)]);
        store.note_limits("Claude", &[limit(40.)]);
        store.note_limits("Claude", &[limit(41.)]);
        save(&mut store, &mut projects, &agents);
        assert!(projects[0].threads[0].finished.is_empty(), "written once");
        save(&mut store, &mut projects, &agents);

        let h = history(store.path()).unwrap();
        assert_eq!(h.turns.len(), 1);
        let t = &h.turns[0];
        assert_eq!((t.thread, t.project.as_str(), t.tokens, t.cost), (projects[0].threads[0].stored, "", tokens, 0.5));
        assert_eq!(t.models, vec![("claude-opus-5-5".to_string(), tokens)]);
        assert_eq!(t.tools, vec![("Edit".to_string(), 3, 1)]);
        assert_eq!((t.adds, t.dels, t.files, t.allowed, t.denied), (12, 4, 2, 2, 1));
        assert_eq!(h.limits.iter().map(|l| l.used).collect::<Vec<_>>(), [Some(40.), Some(41.)], "only changes");
        assert_eq!(h.titles.get(&t.thread.unwrap()).map(String::as_str), Some("Count tokens"));

        // A deleted thread's id isn't handed out again: its turns would follow.
        projects[0].threads.clear();
        save(&mut store, &mut projects, &agents);
        let store = Store::open_in(&dir).unwrap();
        assert!(store.next_id > t.thread.unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn turns_are_rebuilt_from_threads_saved_before_they_were_counted() {
        use crate::agent::{Answer, FileDiff, Kind, Status};
        use crate::model::{Permission, ToolCall};
        let dir = temp("backfill");
        std::fs::create_dir_all(&dir).unwrap();
        // A database from before the backfill: every migration up to it.
        let before: Vec<_> = migrations::MIGRATIONS.iter().copied().filter(|(n, _)| !n.ends_with("_backfill_turns")).collect();
        let mut conn = connect(&dir.join("chat.db")).unwrap();
        migrations::run(&mut conn, &before, |_, _| Ok(())).unwrap();
        let tool = |id: &str, kind, diffs| {
            Block::Tool(ToolCall { id: id.into(), title: String::new(), kind, status: Status::Done, diffs, output: String::new(), locations: Vec::new() })
        };
        let answers = vec![Answer { id: "y".into(), name: "Allow".into(), allow: true }, Answer { id: "n".into(), name: "Reject".into(), allow: false }];
        let blocks = vec![
            Block::User(Message { text: "one".into(), at: Some(1_000) }),
            tool("r", Kind::Read, Vec::new()),
            tool("e", Kind::Edit, vec![FileDiff { path: "a.rs".into(), old: Some("a\n".into()), new: "a\nb\nc\n".into() }]),
            Block::Permission(Permission { id: 1, title: "Edit".into(), answers: answers.clone(), chosen: Some("Allow".into()), tool: String::new() }),
            Block::TurnEnded { at: 31_000, worked_ms: 30_000 },
            Block::User(Message { text: "two".into(), at: Some(100_000) }),
            Block::Permission(Permission { id: 2, title: "Run".into(), answers, chosen: Some("Reject".into()), tool: String::new() }),
            Block::TurnEnded { at: 190_000, worked_ms: 90_000 },
            // Counted live already: left be.
            Block::User(Message { text: "three".into(), at: Some(500_000) }),
            Block::TurnEnded { at: 560_000, worked_ms: 60_000 },
        ];
        {
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO projects (path) VALUES ('/p')", []).unwrap();
            tx.execute(
                "INSERT INTO threads (id, project, position, title, agent, state, unread, picks, worktrees, plan, cost, saved_at)
                 VALUES (7, 1, 0, 'Old', 'Claude', '\"Done\"', 0, '[]', '{}', '[]', '[3.0,\"USD\"]', 0)",
                [],
            )
            .unwrap();
            for (seq, b) in blocks.iter().enumerate() {
                tx.execute("INSERT INTO blocks (thread, seq, body) VALUES (7, ?1, ?2)", params![seq as i64, json(b)]).unwrap();
            }
            tx.execute(
                "INSERT INTO turns (thread, project, agent, started_at, ended_at, input, output, cache_read, cache_write, cost, adds, dels, files, allowed, denied, stop)
                 VALUES (7, '/p', 'Claude', 500000, 560000, 5, 5, 0, 0, 1.0, 0, 0, 0, 0, 0, 'finished')",
                [],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        drop(conn);

        let store = Store::open_in(&dir).unwrap();
        let h = history(store.path()).unwrap();
        assert_eq!(h.turns.len(), 3, "two rebuilt, beside the one counted live");
        let (a, b) = (&h.turns[0], &h.turns[1]);
        assert!(a.rebuilt && b.rebuilt && !h.turns[2].rebuilt);
        assert_eq!((a.started_at, a.ended_at, b.started_at), (1_000, 31_000, 100_000));
        assert_eq!(a.tools, vec![("Edit".to_string(), 1, 0), ("Read".to_string(), 1, 0)]);
        assert_eq!((a.adds, a.dels, a.files, a.allowed), (2, 0, 1, 1));
        assert_eq!((b.denied, b.tools.len()), (1, 0), "a denial that can't say its tool counts only as a denial");
        // The $2 not counted live, shared 30s to 90s.
        assert!((a.cost - 0.5).abs() < 1e-9 && (b.cost - 1.5).abs() < 1e-9, "{} {}", a.cost, b.cost);
        assert_eq!(a.currency.as_deref(), Some("USD"));
        assert_eq!(a.tokens.total(), 0);
        drop(store);
        let again = Store::open_in(&dir).unwrap();
        assert_eq!(history(again.path()).unwrap().turns.len(), 3, "rebuilt once");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn old_thread_files_are_read_in_once() {
        let dir = temp("import");
        let agents = AgentSpec::defaults();
        std::fs::create_dir_all(dir.join("threads")).unwrap();
        let old = serde_json::json!({
            "path": null, "saved_at": 50_000,
            "threads": [{
                "title": "Old", "agent": "Codex", "state": "Idle", "created_at": 1_000, "active_at": 7_000,
                "blocks": [
                    {"User": {"text": "hi there", "at": 1_000}},
                    {"TurnEnded": {"at": 7_000, "worked_ms": 6_000}},
                ],
            }],
        });
        std::fs::write(dir.join("threads/chats.json"), serde_json::to_vec(&old).unwrap()).unwrap();
        std::fs::write(dir.join("threads/broken.json"), b"{ not json").unwrap();

        let store = Store::open_in(&dir).unwrap();
        let mut next = 0;
        let mut threads = store.load(&Project::chats(), &agents, 0, &mut next);
        assert_eq!(threads.len(), 1);
        assert_eq!((threads[0].title.as_ref(), threads[0].agent, threads[0].active_at), ("Old", 1, Some(7_000)));
        store.load_blocks(&mut threads[0]);
        assert_eq!(threads[0].blocks.len(), 2);
        assert_eq!(search(store.path(), "", "there").unwrap().len(), 1, "imported text is searchable");
        assert!(dir.join("threads/chats.json.old").exists() && !dir.join("threads/chats.json").exists());
        assert!(dir.join("threads/broken.json").exists(), "a file that can't be read is left alone");
        drop(store);

        // Opening again doesn't read anything in twice.
        let store = Store::open_in(&dir).unwrap();
        assert_eq!(store.load(&Project::chats(), &agents, 0, &mut next).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn load_blocks_restores_thread_turn_history() {
        let dir = temp("turn-history");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut project = Project::chats();
        let mut thread = Thread::new(1, 0);
        thread.ready = true;
        thread.submit("check stats", "check stats".into(), false);
        thread.apply(crate::agent::Event::TurnUsage(crate::agent::TurnUsage {
            tokens: crate::agent::Tokens { input: 1_000, output: 500, cache_read: 9_000, cache_write: 0 },
            models: Vec::new(),
        }));
        thread.apply(crate::agent::Event::TurnEnded(Ok(crate::agent::Stop::Finished)));
        project.threads.push(thread);

        let mut projects = vec![project];
        let plan = store.plan(&mut projects, &agents);
        write(&store.writer(), &plan).unwrap();
        drop(store);

        let store = Store::open_in(&dir).unwrap();
        let mut next = 0;
        let mut threads = store.load(&Project::chats(), &agents, 0, &mut next);
        assert_eq!(threads.len(), 1);
        store.load_blocks(&mut threads[0]);
        assert_eq!(threads[0].turn_history.len(), 1);
        let analytics = threads[0].analytics();
        assert_eq!(analytics.turn_count, 1);
        assert_eq!(analytics.output_tokens, 500);
        assert!((analytics.cache_hit_pct.unwrap() - 90.0).abs() < 0.05);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn context_audits_persist_and_aggregate_across_threads() {
        let dir = temp("context-audits");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut project = Project::chats();
        let mut t1 = Thread::new(1, 0);
        t1.blocks.push(Block::User(Message::now("hi")));
        t1.latest_audit = Some(ContextAuditSnapshot {
            used_tokens: 80_000,
            window_size: 200_000,
            instructions_tokens: 2_000,
            skills_tokens: 4_000,
            tool_output_tokens: 30_000,
            conversation_tokens: 4_000,
            system_tokens: 40_000,
            loaded_skills: vec!["ui-animations".into(), "emil-design-eng".into()],
            available_skills: 50,
            frontmatter_tokens: 2_500,
            top_contributors: Vec::new(),
        });
        let mut t2 = Thread::new(2, 0);
        t2.blocks.push(Block::User(Message::now("yo")));
        t2.latest_audit = Some(ContextAuditSnapshot {
            used_tokens: 40_000,
            window_size: 200_000,
            instructions_tokens: 2_000,
            skills_tokens: 1_500,
            tool_output_tokens: 10_000,
            conversation_tokens: 2_500,
            system_tokens: 24_000,
            loaded_skills: vec!["ui-animations".into()],
            available_skills: 50,
            frontmatter_tokens: 2_500,
            top_contributors: Vec::new(),
        });
        project.threads.push(t1);
        project.threads.push(t2);
        let mut projects = vec![project];
        let plan = store.plan(&mut projects, &agents);
        write(&store.writer(), &plan).unwrap();

        let summary = store.audit_summary();
        assert_eq!(summary.audited_threads, 2);
        assert_eq!(summary.avg_used_tokens, 60_000);
        assert_eq!(summary.avg_system_tokens, 32_000);
        assert_eq!(summary.avg_instructions_tokens, 2_000);
        assert_eq!(summary.avg_tool_output_tokens, 20_000);
        assert_eq!(summary.top_skills[0], ("ui-animations".to_string(), 2));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn project_memory_saves_loads_updates_and_deletes() {
        let dir = temp("project-memory");
        let store = Store::open_in(&dir).unwrap();
        let repo_a = dir.join("repo-a");
        let repo_b = dir.join("repo-b");

        store.save_project_memory(&repo_a, "command", "test", "cargo test --lib").unwrap();
        store.save_project_memory(&repo_a, "fact", "ui", "Uses GPUI").unwrap();
        store.save_project_memory(&repo_b, "fact", "ui", "Other repo").unwrap();

        let loaded = store.load_project_memory(&repo_a, 10).unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains(&("command".into(), "test".into(), "cargo test --lib".into())));
        assert!(loaded.contains(&("fact".into(), "ui".into(), "Uses GPUI".into())));

        // Updating an existing (project_root, kind, key) overwrites its value without duplicating rows.
        store.save_project_memory(&repo_a, "command", "test", "cargo test --workspace").unwrap();
        let updated = store.load_project_memory(&repo_a, 10).unwrap();
        assert_eq!(updated.len(), 2);
        assert!(updated.contains(&("command".into(), "test".into(), "cargo test --workspace".into())));

        // Respects limit and leaves other projects untouched.
        assert_eq!(store.load_project_memory(&repo_a, 1).unwrap().len(), 1);
        assert_eq!(store.load_project_memory(&repo_a, 0).unwrap().len(), 0);
        assert_eq!(store.load_project_memory(&repo_b, 10).unwrap().len(), 1);

        // Delete removes only the targeted key.
        store.delete_project_memory(&repo_a, "command", "test").unwrap();
        let after_delete = store.load_project_memory(&repo_a, 10).unwrap();
        assert_eq!(after_delete, vec![("fact".into(), "ui".into(), "Uses GPUI".into())]);
        assert_eq!(store.load_project_memory(&repo_b, 10).unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn opencode_mode_checkpoints_diffs_shell_fts_and_revert_truncation_persist() {
        use crate::model::{ShellExecution, TurnDiffSummary, TurnFileStat};

        let dir = temp("opencode-state");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut project = Project::chats();

        let mut thread = Thread::new(1, 0);
        thread.title = "OpenCode persistence".into();
        thread.work_mode = WorkMode::Plan;
        thread.blocks.push(Block::User(Message { text: "first turn".into(), at: Some(1_000) }));
        thread.blocks.push(Block::Text("First answer.".into()));
        thread.blocks.push(Block::TurnEnded { at: 2_000, worked_ms: 1_000 });
        thread.blocks.push(Block::Shell(ShellExecution {
            id: 7,
            command: "cargo check --workspace".into(),
            cwd: PathBuf::from("/repo"),
            output: "ok".into(),
            exit_code: Some(0),
            running: false,
            attached_to_agent: true,
            consumed: false,
            at: 2_500,
        }));
        let turn1_idx = thread.blocks.len();
        thread.blocks.push(Block::User(Message { text: "second turn revertible".into(), at: Some(3_000) }));
        thread.blocks.push(Block::Text("Second answer to drop.".into()));
        thread.blocks.push(Block::TurnEnded { at: 4_000, worked_ms: 1_000 });

        thread.turn_checkpoints = vec![(0, "tree-0".into()), (turn1_idx, "tree-1".into())];
        thread.turn_diffs = vec![
            TurnDiffSummary {
                turn_block: 0,
                pre_tree: Some("tree-0".into()),
                post_tree: Some("tree-0-post".into()),
                files: vec![TurnFileStat { path: PathBuf::from("src/lib.rs"), adds: 5, dels: 2 }],
            },
            TurnDiffSummary {
                turn_block: turn1_idx,
                pre_tree: Some("tree-1".into()),
                post_tree: Some("tree-1-post".into()),
                files: vec![TurnFileStat { path: PathBuf::from("src/other.rs"), adds: 1, dels: 0 }],
            },
        ];
        thread.pending_fork_context = Some("initial fork context".into());
        let rec0 = TurnRecord { started_at: 1_000, ended_at: 2_000, stop: "finished", ..Default::default() };
        let rec1 = TurnRecord { started_at: 3_000, ended_at: 4_000, stop: "finished", ..Default::default() };
        thread.turn_history = vec![rec0.clone(), rec1.clone()];
        thread.finished = vec![rec0, rec1];

        project.threads.push(thread);
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);

        // Reload and verify work_mode, checkpoints, turn_diffs, pending_fork_context, and FTS searchability of Block::Shell.
        let mut reloaded_store = Store::open_in(&dir).unwrap();
        let mut next = 0;
        let mut loaded = reloaded_store.load(&projects[0], &agents, 0, &mut next);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].work_mode, WorkMode::Plan);
        assert_eq!(loaded[0].turn_checkpoints.len(), 2);
        assert_eq!(loaded[0].turn_diffs.len(), 2);
        assert_eq!(loaded[0].turn_diffs[0].files[0].adds, 5);
        assert_eq!(loaded[0].pending_fork_context.as_deref(), Some("initial fork context"));

        let shell_hits = search(reloaded_store.path(), "", "cargo check").unwrap();
        assert_eq!(shell_hits.len(), 1);
        assert_eq!(shell_hits[0].1, 3);
        assert!(!search(reloaded_store.path(), "", "Second answer to drop").unwrap().is_empty());

        // Load blocks, truncate to turn1_idx, and save again: truncated blocks, FTS entries, and stale turns rows must be removed.
        reloaded_store.load_blocks(&mut loaded[0]);
        assert_eq!(loaded[0].turn_history.len(), 2);
        assert_eq!(loaded[0].truncate_to_turn(turn1_idx).as_deref(), Some("second turn revertible"));
        let expected_fork_ctx = loaded[0].pending_fork_context.clone();
        assert!(expected_fork_ctx.as_deref().is_some_and(|c| c.contains("first turn")));
        let mut projects_after = [Project {
            id: crate::model::next_project_id(),
            name: "Chats".into(),
            path: None,
            folders: Vec::new(),
            emoji: String::new(),
            threads: loaded,
        }];
        save(&mut reloaded_store, &mut projects_after, &agents);

        assert!(search(reloaded_store.path(), "", "Second answer to drop").unwrap().is_empty());
        assert!(search(reloaded_store.path(), "", "second turn revertible").unwrap().is_empty());
        assert_eq!(search(reloaded_store.path(), "", "cargo check").unwrap().len(), 1);

        let final_store = Store::open_in(&dir).unwrap();
        let mut next2 = 0;
        let mut final_threads = final_store.load(&projects_after[0], &agents, 0, &mut next2);
        assert_eq!(final_threads[0].turn_checkpoints, vec![(0, "tree-0".into())]);
        assert_eq!(final_threads[0].turn_diffs.len(), 1);
        assert_eq!(final_threads[0].pending_fork_context, expected_fork_ctx);
        final_store.load_blocks(&mut final_threads[0]);
        assert_eq!(final_threads[0].blocks.len(), turn1_idx);
        assert_eq!(final_threads[0].turn_history.len(), 1);
        assert_eq!(final_threads[0].turn_history[0].started_at, 1_000);
        assert_eq!(history(final_store.path()).unwrap().turns.len(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }
}
