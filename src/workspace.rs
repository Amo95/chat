//! The window's state: which project and thread are showing, the open tabs and
//! the panels around them. Views live in the submodules.
mod activity_cards;
mod ask;
mod chat;
mod commands;
mod composer_keys;
mod composer_motion;
mod composer_view;
mod context_meter;
mod dashboard;
mod dev_servers;
mod effort;
mod file_kind;
mod find;
mod handoff;
mod launcher;
mod live_activity;
mod chrome;
mod sidebar;
mod title_tabs;
mod md;
mod media;
mod mentions;
mod missions;
mod notifications;
mod panes;
mod particle_text;
mod points;
mod prototype;
mod quick_composer;
mod remote;
mod reveal;
mod retro_mac;
mod preferences;
mod scrollbar;
use scrollbar::SlimScrollableElement;
mod search;
mod select;
mod self_update;
mod send_morph;
mod side;
mod skill_usage;
mod snow;
mod stars;
mod symbols;
mod tab_motion;
mod lsp;
mod servers;
mod git_panel;
mod history;
mod ink_field;
mod syntax;
mod terminal;
mod transcript;
mod usage;
pub use terminal::init_terminal_keys;
mod ui;
#[cfg(test)]
mod e2e;

use crate::{
    agent::{self, Command, Event, Role, Setting},
    store,
    menu::{self as popover, Menu},
    model::{AuditHistorySummary, Block, InstructionDoc, Project, Session, SkillDoc, Thread, ThreadState, tilde},
    settings::{ActivityMode, FollowUpMode, Settings, ThreadSort},
    theme::{Palette, mono, palette},
};
use futures::StreamExt;
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{input::InputState, resizable::ResizableState};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

actions!(
    chat,
    [
        Quit,
        ToggleThreads,
        ToggleSide,
        NewThread,
        AddProject,
        CloseTab,
        NextTab,
        PreviousTab,
        Submit,
        SteerNow,
        SaveQueuedEdit,
        CancelQueuedEdit,
        SmartNewline,
        NumberLines,
        OutdentList,
        MovePointUp,
        MovePointDown,
        SelectComposerVisualUp,
        SelectComposerVisualDown,
        ShowContext,
        ShowChanges,
        ShowFiles,
        ShowBudget,
        ShowSkills,
        ShowCompanions,
        OpenTerminal,
        ToggleTerminal,
        OpenPreferences,
        AddToChat,
        GoToDefinition,
        FindReferences,
        GoBack,
        GoForward,
        AskUp,
        AskDown,
        AskNext,
        AskPrevious,
        AskPick,
        AskSubmit,
        AskSkip,
        FindInThread,
        FindNext,
        FindPrevious,
        CloseFind,
        FindInFiles,
        CloseFileFind,
        OpenFound,
        FoundUp,
        FoundDown,
        OpenLauncher,
        OpenQuickComposer,
        QuickComposerSubmit,
        QuickComposerSubmitBackground,
        QuickComposerDismiss,
        QuickComposerPickerUp,
        QuickComposerPickerDown,
        QuickComposerPickerAccept,
        OpenThemePicker,
        CloseLauncher,
        LauncherUp,
        LauncherDown,
        LauncherPick,
        OpenPrototypes,
        ToggleSnow,
        ToggleShootingStars,
        ToggleSplitPane,
        NewTerminalSession,
        NewWorktreeThread,
        ToggleWorkMode,
        ToggleMonospaceUi,
        RevertTurn,
        ForkTurn,
        OpenDevServers,
        StartAllDevServers,
        StopAllDevServers,
        PurgeDeadContext,
        RunShadowVerifier,
        RunScoutToSurgeon,
        StartWorktreeRace,
    ]
);

struct WorktreeRaceState {
    project: usize,
    origin_thread_id: usize,
    root: PathBuf,
    goal: String,
    thread_a_id: usize,
    thread_b_id: usize,
    wt_a: PathBuf,
    wt_b: PathBuf,
    done_a: bool,
    done_b: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TabKind {
    Chat,
    File(PathBuf),
    Diff(PathBuf),
    /// One side of a file's change, from the Git panel: staged (HEAD → index) or not.
    GitDiff(PathBuf, bool),
    /// A repository's native commit graph, by its root.
    Commits(PathBuf),
    /// A shell, by the folder it started in: default session 0 per project folder.
    Terminal(PathBuf),
    /// An additional named/numbered shell session in a folder or worktree.
    TerminalSession {
        id: usize,
        cwd: PathBuf,
    },
    /// A one-purpose terminal that runs an agent's login command directly.
    LoginTerminal {
        id: usize,
        cwd: PathBuf,
        label: String,
    },
    /// A language server's log, by its name and root.
    ServerLog(String, PathBuf),
    /// A project dev server's log, by its root folder.
    DevServerLog(PathBuf),
    Prototype(PathBuf),
}

pub struct Tab {
    pub id: usize,
    pub kind: TabKind,
    /// Held at the start of the strip beside the chat, and not closed with the rest.
    pub pinned: bool,
}
impl Tab {
    /// The chat always stays; a pinned tab stays until it's unpinned.
    pub fn fixed(&self) -> bool {
        self.pinned || self.kind == TabKind::Chat
    }
}

/// The right panel's pages.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Context,
    Changes,
    Files,
    Budget,
    Skills,
    Companions,
}
impl Side {
    pub const ALL: [Side; 6] = [
        Side::Context,
        Side::Changes,
        Side::Files,
        Side::Budget,
        Side::Skills,
        Side::Companions,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Side::Context => "Context",
            Side::Changes => "Changes",
            Side::Files => "Files",
            Side::Budget => "Budget",
            Side::Skills => "Skills",
            Side::Companions => "Repos",
        }
    }
}

/// What a project had showing when you left it, put back when you return. Its
/// terminals are kept here too, so their shells go on running in the background.
struct ProjectView {
    tabs: Vec<Tab>,
    active: usize,
    expanded: HashSet<PathBuf>,
    terminals: Terminals,
    /// The thread that was showing, by id: indexes shift as threads are added.
    thread: Option<usize>,
    /// The folder picked on the Changes page.
    git_repo: Option<PathBuf>,
}

/// The stable key for a terminal view. Normal terminals are shared per folder
/// (session 0) or keyed by `(id, cwd)` for additional sessions; login
/// terminals are always new, short-lived PTYs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum TerminalKey {
    Folder(PathBuf),
    Session(usize, PathBuf),
    Login(usize),
}

/// Shells by stable terminal key, or why one couldn't start.
type Terminals = HashMap<TerminalKey, Result<Entity<terminal::TerminalView>, SharedString>>;

/// A file or folder in the Files page.
#[derive(Clone, PartialEq)]
pub struct Entry {
    pub name: SharedString,
    pub path: PathBuf,
    pub dir: bool,
    /// Git ignores it, or a folder it's in: shown faded.
    pub ignored: bool,
}

#[derive(Clone)]
struct FileMention {
    token: String,
    label: String,
    /// What the agent receives in the mention's place: a path, or a snippet.
    sent: String,
    /// A one-line reference kept in the transcript's chip.
    reference: String,
    /// The icon drawn in the chip, by kind of file.
    icon: SharedString,
}

/// An image attached to the composer's strip above the prompt, referenced by
/// 1-based cardinality (`Image 1`, `Image 2`, …).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ImageAttachment {
    path: PathBuf,
    label: String,
}

/// A thread's live composer and its chip metadata. Keeping the input entity
/// intact preserves its selection, scroll offset, and edit history while the
/// user moves among threads or projects.
struct Draft {
    composer: Entity<InputState>,
    composer_visual_x: Option<(Entity<InputState>, usize, Pixels)>,
    mentions: Rc<RefCell<Vec<FileMention>>>,
    images: Vec<ImageAttachment>,
}

/// Folders that are never worth walking into.
const SKIPPED: &[&str] = &[".git", ".DS_Store", "node_modules", "target"];
/// Agent processes kept running at once. Past this, the least recently shown
/// idle thread's agent is stopped; its session reopens when it is shown again.
const LIVE_SESSIONS: usize = 4;
/// The tab strip's terminal button, where the folder picker opens.
const TERMINAL_BUTTON: &str = "open-terminal";
/// A reveal is eligible only for its first short entrance, even if its element
/// is temporarily unmounted while the user changes tabs or threads.
const ENTRANCE_WINDOW: Duration = Duration::from_millis(180);
/// Files larger than this aren't opened in a tab.
const MAX_FILE: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) struct MotionAction {
    id: u64,
    opened_at: Instant,
}

impl MotionAction {
    pub(super) fn active(self) -> bool {
        self.opened_at.elapsed() < ENTRANCE_WINDOW
    }

    pub(super) fn id(self) -> u64 {
        self.id
    }

    pub(super) fn started_at(self) -> Instant {
        self.opened_at
    }
}

#[cfg(test)]
mod motion_action_tests {
    use super::{ENTRANCE_WINDOW, MotionAction};
    use std::time::Instant;

    #[test]
    fn expired_action_is_static_after_a_remount() {
        let action = MotionAction {
            id: 7,
            opened_at: Instant::now() - ENTRANCE_WINDOW,
        };

        assert!(!action.active());
        assert_eq!(action.id(), 7);
    }
}

struct RunningShell {
    thread_id: usize,
    child: std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

struct PendingCheckpoint {
    generation: u64,
    shown: SharedString,
}

struct DeferredCheckpoint {
    thread_id: usize,
    generation: u64,
    root: PathBuf,
    shown: String,
    text: String,
}

pub struct Workspace {
    focus: FocusHandle,
    /// Whether the window has focus: a thread that finishes while it doesn't
    /// hasn't been seen, even if it's the one showing.
    window_active: bool,
    settings: Settings,
    projects: Vec<Project>,
    /// Folder projects hidden from the sidebar during this run. They stay in
    /// memory so running sessions and their saved threads are undisturbed; the
    /// next settings save simply leaves them out of the configured rail.
    hidden_projects: HashSet<PathBuf>,
    project: usize,
    thread: usize,
    next_thread: usize,
    session_generation: u64,
    /// The chat tab is always first and can't be closed.
    tabs: Vec<Tab>,
    active: usize,
    next_tab: usize,
    next_terminal_id: usize,
    next_login_terminal: usize,
    split_tab: Option<TabKind>,
    center_split_panels: Entity<ResizableState>,
    /// The tab strip's scroll, and the tab it last brought into view (by id),
    /// so a newly active tab scrolls in once without fighting the wheel after.
    tabs_scroll: ScrollHandle,
    tab_in_view: std::cell::Cell<Option<usize>>,
    tab_motion: RefCell<tab_motion::TabMotion<usize, title_tabs::TabGhost>>,
    side: Side,
    threads_open: bool,
    threads_exiting: bool,
    threads_exit_generation: u64,
    side_open: bool,
    side_exiting: bool,
    side_exit_generation: u64,
    /// Active panel width-collapse/expand transitions.
    threads_motion: Option<MotionAction>,
    side_motion: Option<MotionAction>,
    threads_width: Pixels,
    side_width: Pixels,
    /// Projects whose folder rows are expanded to show nested threads in the sidebar.
    expanded_projects: HashSet<u64>,
    /// Whether the sidebar's Pinned threads section is expanded.
    pinned_open: bool,
    /// Active thread hygiene filter in the unified sidebar.
    sidebar_filter: sidebar::SidebarThreadFilter,
    /// Whether the sidebar's Projects section is expanded.
    projects_open: bool,
    /// Active open animation for the Projects section.
    projects_motion: Option<MotionAction>,
    /// Projects section closing transition `(motion, generation)`.
    projects_closing: Option<(MotionAction, u64)>,
    projects_exit_generation: u64,
    /// Whether the inline Activity panel at the bottom of the sidebar is expanded.
    activity_panel_open: bool,
    /// Scroll handle for the inline Activity list when more than 4 items are shown.
    activity_scroll: ScrollHandle,
    /// Active open animations per project ID.
    folder_motions: HashMap<u64, MotionAction>,
    /// Project folders currently animating shut `(motion, generation)`.
    closing_projects: HashMap<u64, (MotionAction, u64)>,
    folder_exit_generation: u64,
    /// Projects whose nested thread list is expanded past the initial 5-thread cap.
    expanded_project_threads: HashSet<u64>,
    /// Active open animations for `Show more` per project ID.
    project_threads_motions: HashMap<u64, MotionAction>,
    /// Projects whose extra threads are currently animating shut `(motion, generation)`.
    closing_project_threads: HashMap<u64, (MotionAction, u64)>,
    project_threads_exit_generation: u64,
    /// Last painted window bounds of each visible project row or collapsed folder icon.
    project_bounds: Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>,
    /// Project index currently open in the collapsed folder strip flyout, and whether pinned by click.
    rail_flyout: Option<(usize, bool)>,
    /// Whether the pointer is currently inside the collapsed folder flyout card.
    rail_flyout_hovered: bool,
    /// Recently dismissed rail flyout `(project_idx, at)` so clicking its trigger closes cleanly.
    rail_flyout_dismissed: Option<(usize, Instant)>,
    /// Brief cooldown after selecting a thread so stray hover recalculations do not re-open the flyout.
    rail_flyout_suppressed_until: Option<Instant>,
    /// Full-size lightbox preview for an attached composer or chat image `(path, label)`.
    preview_image: Option<(PathBuf, SharedString)>,
    /// Folders open in the Files page.
    expanded: HashSet<PathBuf>,
    /// Folder listings, read when a folder is opened and again whenever git
    /// looks (the watcher, the window coming forward), for those showing.
    listings: HashMap<PathBuf, Vec<Entry>>,
    /// Bumped per re-read of the listings, so a slow one can't undo a newer one.
    listings_revision: u64,
    /// The lines of each file open in a tab, or why it couldn't be shown.
    files: HashMap<PathBuf, Result<Rc<FileView>, SharedString>>,
    /// Open images and videos, shown as pictures rather than lines.
    media: HashMap<PathBuf, media::Media>,
    /// Where each open file is scrolled, so a link can jump to a line.
    file_scroll: HashMap<PathBuf, UniformListScrollHandle>,
    /// Each open file's changes since HEAD and blame, read in the background.
    file_git: HashMap<PathBuf, Rc<crate::git::FileInfo>>,
    /// The row last clicked in each file or diff pane, where its blame shows.
    cursor_line: HashMap<panes::LineSource, usize>,
    /// Blame for each diff pane's two sides, read in the background.
    diff_blame: RefCell<HashMap<panes::LineSource, panes::DiffBlame>>,
    /// Each repository's commit graph, by root, once its tab has been opened.
    histories: HashMap<PathBuf, history::History>,
    /// Finds commits in the commit graph.
    history_search: Entity<InputState>,
    /// File views show who last changed the cursor's line.
    show_blame: bool,
    /// Lines a link jumped to, lit briefly so the eye finds them.
    flash: Option<Flash>,
    /// Whether the inline task checklist card above the chat composer is expanded.
    chat_plan_open: bool,
    /// The project's shells, by the folder each started in.
    terminals: Terminals,
    /// Tab id active right before opening a terminal via `ToggleTerminal`.
    pre_terminal_tab: Option<usize>,
    /// Projects not showing, by index, as they were left.
    views: HashMap<usize, ProjectView>,
    thread_search: Entity<InputState>,
    launcher: launcher::Launcher,
    quick_composer: quick_composer::QuickComposerController,
    prototypes: prototype::PrototypeState,
    own_repo: Option<PathBuf>,
    update_status: self_update::UpdateStatus,
    building_focus: FocusHandle,
    /// The find bar over the transcript (⌘ F), and whether it's showing.
    thread_find: Entity<InputState>,
    thread_find_open: bool,
    /// The search box atop the Files page (⌘ ⇧ O), and whether it's showing.
    file_find: Entity<InputState>,
    file_find_open: bool,
    /// The file picked among those found, and the list's scroll.
    file_find_selected: usize,
    file_find_scroll: ScrollHandle,
    /// What the last content search found, once it's done.
    thread_hits: Option<search::Results>,
    /// The search under way: for which project and query.
    thread_searching: Option<(usize, String, Task<()>)>,
    composer: Entity<InputState>,
    /// Desired x across repeated Shift-Up/Down presses. It survives short
    /// wrapped rows and is discarded when the active selection head changes.
    composer_visual_x: Option<(Entity<InputState>, usize, Pixels)>,
    /// Dropped files displayed as basename chips in the composer. Their paths
    /// are substituted only in the prompt sent to the agent.
    file_mentions: Rc<RefCell<Vec<FileMention>>>,
    /// Attached images shown as numbered thumbnail tiles above the prompt.
    composer_images: Vec<ImageAttachment>,
    /// The composer send button's morph between renders.
    send_morph: RefCell<send_morph::Morph>,
    /// Composer surface glide from empty-thread slot to bottom dock.
    composer_motion: composer_motion::ComposerMotion,
    command_index: usize,
    command_scroll: ScrollHandle,
    thread_scroll: ScrollHandle,
    project_scroll: ScrollHandle,
    rail_project_scroll: ScrollHandle,
    /// The right panel's page (context or files) and the Git changes list.
    side_scroll: ScrollHandle,
    git_changes_scroll: ScrollHandle,
    commands_dismissed: bool,
    transcript: transcript::TranscriptScroll,
    /// The shared rows currently bound to the virtual list.
    transcript_bound_rows: RefCell<Option<Rc<Vec<chat::TranscriptRow>>>>,
    /// Cached immutable transcript rows, prompt rail previews, and block lookup.
    transcript_plan: RefCell<chat::TranscriptPlanCache>,
    /// Fold disclosure changes are local UI state, outside a thread's revision.
    transcript_summary_revision: Cell<u64>,
    #[cfg(test)]
    transcript_probe: Rc<RefCell<transcript::TranscriptRenderProbe>>,
    /// Keep the transcript pinned to its end as output streams in. Scrolling up
    /// lets go; scrolling back to the end, sending, or switching threads takes hold again.
    follow: bool,
    /// While a press is down in the transcript (on its scrollbar, say), where the
    /// view sat when it began. New output waits to pin until it lifts.
    holding_transcript: Option<Pixels>,
    smooth_scroll_generation: u64,
    thread_panels: Entity<ResizableState>,
    side_panels: Entity<ResizableState>,
    popup: Option<Entity<Menu>>,
    popup_position: Point<Pixels>,
    /// The pointer action that opened this menu, if any. A fresh id prevents a
    /// newly opened menu from inheriting an earlier action's settled animation.
    popup_motion: Option<MotionAction>,
    /// Monotonic identity for pointer-initiated surface entrances.
    next_motion_action: u64,
    /// The popover's corner that sits at `popup_position`: menus low in the window open upward.
    popup_corner: Corner,
    popup_anchor: Option<&'static str>,
    /// The trigger whose menu a mouse-down just closed, so its click doesn't reopen it.
    dismissed: Option<(&'static str, Instant)>,
    /// Where each popover trigger was last painted.
    anchors: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    prefs_open: bool,
    prefs_exiting: bool,
    prefs_motion: bool,
    prefs_exit_generation: u64,
    prefs_focus: FocusHandle,
    /// The settings page showing, the search across them, and the page's scroll.
    prefs_section: preferences::Section,
    prefs_search: Entity<InputState>,
    pref_agent_name: Entity<InputState>,
    pref_agent_command: Entity<InputState>,
    pref_agent_args: Entity<InputState>,
    prefs_page_scroll: ScrollHandle,
    /// Installed font families, listed once when a font menu first opens.
    font_names: Rc<std::cell::OnceCell<Vec<String>>>,
    /// Instruction files found for each project (by folder; `None` for chats).
    instructions: HashMap<Option<PathBuf>, Vec<InstructionDoc>>,
    /// Skills (`SKILL.md`) discovered for each project + global skill folders.
    skills: HashMap<Option<PathBuf>, Vec<SkillDoc>>,
    /// Whether the full available-skills catalog is expanded in the Skills tab.
    skills_expanded: bool,
    /// Optional, on-demand paired Codex probe. It never uses catalog estimates.
    skill_measurement: skill_usage::MeasurementState,
    /// Exact inputs that produced `skill_measurement`; results never cross this boundary.
    skill_measurement_key: Option<skill_usage::MeasurementKey>,
    /// Owning the probe lets any key change cancel an in-flight comparison.
    skill_measurement_task: Option<Task<()>>,
    /// Bumped for every run and settings change so stale background probes cannot publish.
    skill_measurement_generation: u64,
    /// When the user last copied a context audit report, for brief visual confirmation.
    audit_copied_at: Option<Instant>,
    /// Cross-thread context audit baseline loaded from SQLite.
    audit_history: AuditHistorySummary,
    /// Local `ztk` shell compression binary & hook status.
    ztk_status: crate::ztk::ZtkStatus,
    /// Last hook sync error when toggling `ztk`, if any.
    ztk_error: Option<String>,
    /// Local Revisit UI & Animation Library MCP server status.
    revisit_status: crate::revisit::RevisitStatus,
    /// Tool calls opened to show their full command and output, by thread and block.
    open_tools: HashSet<(usize, usize)>,
    /// Pointer-opened tool details get a one-shot reveal; keyboard disclosure is instant.
    tool_detail_motion: HashMap<(usize, usize), MotionAction>,
    /// Finished turns whose folded activity is shown, by thread and the turn's closing block.
    open_summaries: HashSet<(usize, usize)>,
    /// Work boards whose columns show every card instead of the first few.
    open_boards: HashSet<(usize, usize)>,
    /// Settled Ask cards expanded to show the full question & answer, by (thread, ask.id).
    open_asks: HashSet<(usize, u64)>,
    /// Handoff dividers opened to show what was sent, by (thread, block index).
    open_handoffs: HashSet<(usize, usize)>,
    /// The queued message being edited in place: its thread, its id, and the editor.
    queue_edit: Option<(usize, u64, Entity<InputState>)>,
    /// Pointer-opened activity runs get a one-shot reveal; keyboard disclosure is instant.
    summary_detail_motion: HashMap<(usize, usize), MotionAction>,
    /// Scroll and edge fades for the live activity group's bounded window.
    live_activity: live_activity::LiveActivityScroll,
    /// Per-turn git tree checkpoints keyed by `(thread_id, block_idx)`.
    turn_checkpoints: HashMap<(usize, usize), String>,
    next_shell_id: u64,
    running_shells: HashMap<u64, RunningShell>,
    pending_checkpoints: HashMap<usize, PendingCheckpoint>,
    next_checkpoint_generation: u64,
    reverting_restores: HashMap<u64, PathBuf>,
    next_revert_id: u64,
    deferred_checkpoints: Vec<DeferredCheckpoint>,
    /// Active in-pane find state for `File`, `Diff`, and `GitDiff` tabs.
    pane_find: Option<find::PaneFindState>,
    dev_servers: crate::dev_server::DevServerManager,
    dev_detect_cache: RefCell<HashMap<PathBuf, Option<crate::dev_server::ProjectRunConfig>>>,
    dev_servers_open: bool,
    dev_poll_running: bool,
    dev_config_editing: Option<PathBuf>,
    dev_port_input: Entity<InputState>,
    dev_cmd_input: Entity<InputState>,
    dev_log_scroll: HashMap<PathBuf, UniformListScrollHandle>,
    /// Threads with a running agent, least recently shown first.
    live: Vec<usize>,
    /// Busy live threads whose project folders changed mid-turn and should
    /// reconnect once their current turn completes.
    pending_roots_reconnect: HashSet<usize>,
    /// Live in-app notification toast cards for background threads.
    toasts: Vec<notifications::InAppToast>,
    next_toast_seq: u64,
    /// A save is already scheduled.
    saving: bool,
    /// Where threads are saved; `None` when the database couldn't be opened,
    /// and nothing is.
    store: Option<store::Store>,
    git_snapshots: HashMap<PathBuf, Result<crate::git::Snapshot, String>>,
    git_diffs: HashMap<(PathBuf, bool), Result<crate::git::Diff, String>>,
    git_refreshing: bool,
    /// Something changed during a refresh: read again once it lands.
    git_queued: bool,
    git_watch: Option<crate::git_watch::Watcher>,
    git_busy: bool,
    /// The latest parsed update from a streamed `git push --progress`.
    git_push_progress: Option<(PathBuf, crate::git::PushProgress)>,
    git_revision: usize,
    git_errors: HashMap<PathBuf, String>,
    /// Worktrees picked in the Changes page, by thread and project folder. They
    /// win over what the thread's agent reported until it reports again.
    git_picks: HashMap<(Option<usize>, PathBuf), PathBuf>,
    commit_message: Entity<InputState>,
    clear_commit_message: Option<String>,
    /// An undone commit's message, to put back in an empty commit box.
    restore_commit_message: Option<String>,
    /// Which Git operation is running, so its button can say so.
    git_running: Option<GitRunning>,
    /// The stash a first click on Drop armed; a second click drops it.
    stash_drop_armed: Option<usize>,
    /// The unused thread whose destructive sidebar action needs a second click.
    thread_delete_armed: Option<usize>,
    /// The repository the Changes page shows, when a project spans several folders.
    git_repo: Option<PathBuf>,
    /// Text selected in the transcript.
    selection: select::Shared,
    /// Lines selected in a file or diff pane.
    line_selection: Option<panes::LineSelection>,
    /// Text selected in a file or diff pane, and which pane it is in.
    code_text: select::Shared,
    code_text_source: Option<panes::LineSource>,
    /// The word clicked in a file or diff pane, marked wherever it appears there.
    symbol: Option<symbols::SymbolMark>,
    /// Language servers for the files open in tabs.
    servers: lsp::Servers,
    /// The reasoning effort slider is showing.
    effort_open: bool,
    /// Whether the current effort popover was opened by the pointer.
    effort_motion: Option<MotionAction>,
    /// The usage widget is open while this redraws it.
    usage_tick: Option<Task<()>>,
    /// Whether the current usage widget was opened by the pointer.
    usage_motion: Option<MotionAction>,
    /// Antigravity account snapshots refreshed on boot, turn end, focus, poll, or manual refresh.
    antigravity_usage: Vec<usage::AntigravityUsage>,
    /// Periodic background task keeping the closed footer's Gemini quota current.
    antigravity_usage_poll: Option<Task<()>>,
    /// The dashboard, while it shows in place of the threads and tabs.
    dashboard: Option<dashboard::Dashboard>,
    /// Cached activity stats for the compact sidebar heatmap.
    sidebar_stats: Option<Rc<crate::stats::Stats>>,
    /// Anchored screen position captured when the effort popover opens so it never shifts.
    effort_anchor: Option<Point<Pixels>>,
    /// Live spring & drag state for the canvas-painted effort slider element.
    effort_slider: effort::SliderState,
    /// The project being renamed, and the field its new name is typed in.
    renaming: Option<usize>,
    rename_input: Entity<InputState>,
    /// The thread currently being renamed inline `(project_idx, thread_idx)`.
    renaming_thread: Option<(usize, usize)>,
    thread_rename_input: Entity<InputState>,
    /// Project emoji picker popover: `(project_idx, screen_position)`.
    emoji_picker: Option<(usize, Point<Pixels>)>,
    emoji_input: Entity<InputState>,
    /// The text fields of questions still waiting, by thread, question set and field.
    ask_inputs: HashMap<(usize, u64, String), Entity<InputState>>,
    /// Why a set of questions couldn't be sent yet, by thread and question set.
    ask_errors: HashMap<(usize, u64), String>,
    /// The waiting question card takes keys through this.
    ask_focus: FocusHandle,
    /// Where the keys are in that card: thread, question set, question, choice.
    ask_cursor: Option<(usize, u64, usize, usize)>,
    /// A question just arrived on the showing thread; the next frame moves the keys to it.
    focus_ask: bool,
    rename_position: Point<Pixels>,
    /// The thread the displayed composer belongs to. Other thread editors stay
    /// live in `drafts`, rather than being copied through `set_value`.
    draft_owner: Option<usize>,
    /// The thread requested while the displayed editor still belongs to
    /// `draft_owner`. Keeping these separate makes rapid A -> B -> C switches
    /// save A exactly once rather than filing it under B.
    pending_draft_owner: Option<usize>,
    /// A deleted selected thread owned the displayed editor. The next thread
    /// gets a fresh entity rather than that editor's undo history.
    replace_deleted_draft: bool,
    drafts: HashMap<usize, Draft>,
    /// Observers are attached only while their editor is on screen. This
    /// avoids inactive drafts changing the visible command or mention menus.
    composer_subscriptions: Vec<Subscription>,
    snow_typing_pulse: u64,
    snow_typing_u: Option<f32>,
    restore_draft: bool,
    focus_draft: bool,
    /// Seed text queued for a freshly auto-handed-off thread's composer.
    pending_handoff_seed: Option<(usize, String)>,
    /// Zero-token shadow verifier results keyed by `thread.id`.
    shadow_results: HashMap<usize, crate::shadow_verifier::ShadowVerifyResult>,
    /// Monotonic generation per `thread.id` to discard stale shadow verifier results.
    shadow_gen: HashMap<usize, u64>,
    /// Pre-flight context computed on submit when opening a fresh session.
    pending_surgical_preflight: HashMap<usize, String>,
    /// Active Scout-to-Surgeon pipeline keyed by `thread_id` -> `original_goal`.
    pending_surgeon: HashMap<usize, String>,
    /// Active Worktree A/B Race state.
    pending_race: Option<WorktreeRaceState>,
    /// A project's commit message and thread search, kept while it isn't showing.
    project_inputs: HashMap<usize, (String, String)>,
    restore_project_inputs: bool,
    /// Files and symbols to mention with `@`, for the current project.
    mention_index: Option<Rc<mentions::Index>>,
    mention_indexing: bool,
    mention_selected: usize,
    mention_scroll: ScrollHandle,
    mention_dismissed: bool,
    /// Code views scrolled sideways, by view: their line numbers stay put.
    sideways: Rc<RefCell<HashMap<SharedString, panes::Sideways>>>,
    /// The commit box was resized and the new height isn't saved yet; it is
    /// when the drag ends.
    commit_height_unsaved: bool,
    /// While a project is dragged in the sidebar: which one, and the gap it
    /// would drop into, counted as the index of the project below that gap.
    drop_slot: Option<(usize, usize)>,
    /// The usage limits each agent (by index) last reported, by window. They
    /// belong to the account, so any of the agent's threads updates them.
    limits: HashMap<usize, HashMap<String, agent::RateLimit>>,
    /// Best-effort local/live authentication state per configured agent index.
    agent_auth: Vec<agent::AuthStatus>,
    /// Other apps a file can be opened in, found once at startup.
    editors: Rc<crate::editors::Editors>,
    /// The mission in the mailbox and the streak; for the app, not a project.
    missions: crate::missions::Missions,
    /// What the mission card shows beyond the mission itself.
    mission_ui: missions::MissionUi,
    /// Phones paired to reach this Mac, and the ones connected.
    remote: remote::RemoteState,
    _quit: Option<Subscription>,
}

/// A Git operation in progress, as far as the commit box cares.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GitRunning {
    Commit,
    Push,
    Pull,
    Undo,
    Stash,
    Branch,
    Other,
}

impl Workspace {
    pub(super) fn next_motion_action(&mut self) -> MotionAction {
        self.next_motion_action += 1;
        MotionAction {
            id: self.next_motion_action,
            opened_at: Instant::now(),
        }
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let thread_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search threads…"));
        let launcher = launcher::Launcher::new(window, cx);
        let file_mentions = Rc::new(RefCell::new(Vec::new()));
        let composer_mentions = file_mentions.clone();
        let composer = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .auto_grow(2, 12)
                .placeholder("Ask for a change, or how something works…")
        });
        composer.update(cx, |input, _| {
            input.lsp.document_color_provider = Some(Rc::new(chat::FileMentionColors::new(composer_mentions)));
        });
        cx.observe(&thread_search, |s, _, cx| {
            s.search_threads(cx);
            cx.notify();
        })
        .detach();
        let thread_find = cx.new(|cx| InputState::new(window, cx).placeholder("Find in thread"));
        cx.subscribe(&thread_find, |s, _, e: &gpui_component::input::InputEvent, cx| {
            if let gpui_component::input::InputEvent::Change = e {
                s.sync_thread_find(true, cx);
            }
        })
        .detach();
        let file_find = cx.new(|cx| InputState::new(window, cx).placeholder("Go to file…"));
        cx.subscribe(&file_find, |s, _, e: &gpui_component::input::InputEvent, cx| {
            if let gpui_component::input::InputEvent::Change = e {
                s.file_query_changed(cx);
            }
        })
        .detach();
        let prefs_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings…"));
        cx.observe(&prefs_search, |_, _, cx| cx.notify()).detach();
        let pref_agent_name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. Antigravity")
                .validate(|value, _| !value.contains(['\r', '\n']))
        });
        let pref_agent_command = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. agy or npx")
                .validate(|value, _| !value.contains(['\r', '\n']))
        });
        let pref_agent_args = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. acp or -y @pkg/acp")
                .validate(|value, _| !value.contains(['\r', '\n']))
        });
        for input in [&pref_agent_name, &pref_agent_command, &pref_agent_args] {
            cx.subscribe_in(
                input,
                window,
                |s, _, event: &gpui_component::input::InputEvent, window, cx| match event {
                    gpui_component::input::InputEvent::Change => cx.notify(),
                    gpui_component::input::InputEvent::PressEnter { secondary: false } => {
                        cx.stop_propagation();
                        s.add_custom_agent(window, cx);
                    }
                    _ => {}
                },
            )
            .detach();
        }
        let rename_input = cx.new(|cx| InputState::new(window, cx).placeholder("Project name"));
        let dev_port_input = cx.new(|cx| InputState::new(window, cx).placeholder("none"));
        let dev_cmd_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. npm run dev")
                .validate(|v, _| !v.contains(['\r', '\n']))
        });
        cx.subscribe_in(&rename_input, window, |s, _, e: &gpui_component::input::InputEvent, window, cx| {
            if let gpui_component::input::InputEvent::PressEnter { .. } = e {
                s.finish_rename(true, window, cx);
            }
        })
        .detach();
        let thread_rename_input = cx.new(|cx| InputState::new(window, cx).placeholder("Thread name"));
        cx.subscribe_in(&thread_rename_input, window, |s, _, e: &gpui_component::input::InputEvent, window, cx| {
            if let gpui_component::input::InputEvent::PressEnter { .. } = e {
                s.finish_rename_thread(true, window, cx);
            }
        })
        .detach();
        let emoji_input = cx.new(|cx| InputState::new(window, cx).placeholder("Custom emoji…"));
        cx.subscribe_in(&emoji_input, window, |s, _, e: &gpui_component::input::InputEvent, window, cx| {
            if let gpui_component::input::InputEvent::PressEnter { .. } = e {
                if let Some((proj_idx, _)) = s.emoji_picker {
                    let val = s.emoji_input.read(cx).value().trim().to_string();
                    if !val.is_empty() {
                        s.set_project_emoji(proj_idx, val, window, cx);
                    }
                }
            }
        })
        .detach();
        let settings = Settings::load();
        let revisit_status = crate::revisit::detect(None, settings.revisit_ui_script.as_deref());
        let commit_message = git_panel::commit_input(settings.commit_box_height.is_some(), window, cx);
        let mut chats = Project::chats();
        if let Some(emoji) = settings.chats_emoji.as_ref().filter(|e| !e.trim().is_empty()) {
            chats.emoji = emoji.clone();
        }
        let mut projects = vec![chats];
        projects.extend(settings.projects.iter().filter(|p| p.path.is_dir()).cloned().map(Project::open));
        let mut next_thread = 0;
        let store = store::Store::open();
        if let Some(store) = &store {
            for project in &mut projects {
                project.threads = store.load(project, &settings.agents, settings.agent, &mut next_thread);
            }
        }
        let history_search = cx.new(|cx| InputState::new(window, cx).placeholder("Find commits"));
        cx.subscribe(&history_search, |s, _, e: &gpui_component::input::InputEvent, cx| match e {
            gpui_component::input::InputEvent::Change => cx.notify(),
            gpui_component::input::InputEvent::PressEnter { secondary } => s.next_commit_match(*secondary, cx),
            _ => {}
        })
        .detach();

        let max_shell_id = projects
            .iter()
            .flat_map(|p| p.threads.iter())
            .flat_map(|t| t.blocks.iter())
            .filter_map(|b| match b {
                Block::Shell(s) => Some(s.id),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let initial_project = projects.len().min(2) - 1;
        let initial_project_id = projects[initial_project].id;
        let mut workspace = Self {
            focus: cx.focus_handle(),
            // Open on the first real project when there is one.
            project: initial_project,
            settings,
            projects,
            hidden_projects: HashSet::new(),
            thread: 0,
            next_thread,
            session_generation: 0,
            tabs: vec![Tab { id: 0, kind: TabKind::Chat, pinned: false }],
            active: 0,
            next_tab: 1,
            next_terminal_id: 1,
            next_login_terminal: 0,
            split_tab: None,
            center_split_panels: cx.new(|_| ResizableState::default()),
            side: Side::Context,
            threads_open: true,
            threads_exiting: false,
            threads_exit_generation: 0,
            side_open: true,
            side_exiting: false,
            side_exit_generation: 0,
            threads_motion: None,
            side_motion: None,
            threads_width: px(268.),
            side_width: px(300.),
            expanded_projects: HashSet::from([initial_project_id]),
            pinned_open: false,
            sidebar_filter: sidebar::SidebarThreadFilter::All,
            projects_open: true,
            projects_motion: None,
            projects_closing: None,
            projects_exit_generation: 0,
            activity_panel_open: true,
            activity_scroll: ScrollHandle::new(),
            folder_motions: HashMap::new(),
            closing_projects: HashMap::new(),
            folder_exit_generation: 0,
            expanded_project_threads: HashSet::new(),
            project_threads_motions: HashMap::new(),
            closing_project_threads: HashMap::new(),
            project_threads_exit_generation: 0,
            project_bounds: Rc::new(RefCell::new(HashMap::new())),
            rail_flyout: None,
            rail_flyout_hovered: false,
            rail_flyout_dismissed: None,
            rail_flyout_suppressed_until: None,
            preview_image: None,
            expanded: HashSet::new(),
            listings: HashMap::new(),
            listings_revision: 0,
            files: HashMap::new(),
            media: HashMap::new(),
            file_scroll: HashMap::new(),
            file_git: HashMap::new(),
            cursor_line: HashMap::new(),
            diff_blame: RefCell::new(HashMap::new()),
            histories: HashMap::new(),
            history_search,
            show_blame: true,
            flash: None,
            chat_plan_open: true,
            terminals: HashMap::new(),
            pre_terminal_tab: None,
            views: HashMap::new(),
            thread_search,
            launcher,
            prototypes: prototype::PrototypeState::default(),
            quick_composer: quick_composer::QuickComposerController::default(),
            own_repo: None,
            update_status: self_update::UpdateStatus::default(),
            building_focus: cx.focus_handle(),
            thread_find,
            thread_find_open: false,
            file_find,
            file_find_open: false,
            file_find_selected: 0,
            file_find_scroll: ScrollHandle::new(),
            thread_hits: None,
            thread_searching: None,
            composer,
            composer_visual_x: None,
            file_mentions,
            composer_images: Vec::new(),
            send_morph: Default::default(),
            composer_motion: Default::default(),
            command_index: 0,
            tabs_scroll: ScrollHandle::new(),
            tab_in_view: std::cell::Cell::new(None),
            tab_motion: RefCell::default(),
            command_scroll: ScrollHandle::new(),
            thread_scroll: ScrollHandle::new(),
            project_scroll: ScrollHandle::new(),
            rail_project_scroll: ScrollHandle::new(),
            side_scroll: ScrollHandle::new(),
            git_changes_scroll: ScrollHandle::new(),
            commands_dismissed: false,
            transcript: transcript::TranscriptScroll::new(),
            transcript_bound_rows: RefCell::default(),
            transcript_plan: RefCell::default(),
            transcript_summary_revision: Cell::new(0),
            #[cfg(test)]
            transcript_probe: Rc::default(),
            turn_checkpoints: HashMap::new(),
            next_shell_id: max_shell_id.saturating_add(1),
            running_shells: HashMap::new(),
            pending_checkpoints: HashMap::new(),
            next_checkpoint_generation: 0,
            reverting_restores: HashMap::new(),
            next_revert_id: 0,
            deferred_checkpoints: Vec::new(),
            pane_find: None,
            dev_servers: crate::dev_server::DevServerManager::default(),
            dev_detect_cache: RefCell::new(HashMap::new()),
            dev_servers_open: false,
            dev_poll_running: false,
            dev_config_editing: None,
            dev_port_input,
            dev_cmd_input,
            dev_log_scroll: HashMap::new(),
            follow: true,
            holding_transcript: None,
            smooth_scroll_generation: 0,
            thread_panels: cx.new(|_| ResizableState::default()),
            side_panels: cx.new(|_| ResizableState::default()),
            popup: None,
            popup_position: Point::default(),
            popup_motion: None,
            next_motion_action: 0,
            popup_corner: Corner::TopLeft,
            popup_anchor: None,
            dismissed: None,
            anchors: Rc::default(),
            prefs_open: false,
            prefs_exiting: false,
            prefs_motion: false,
            prefs_exit_generation: 0,
            prefs_focus: cx.focus_handle(),
            prefs_section: Default::default(),
            prefs_search,
            pref_agent_name,
            pref_agent_command,
            pref_agent_args,
            prefs_page_scroll: ScrollHandle::new(),
            font_names: Rc::default(),
            instructions: HashMap::new(),
            skills: HashMap::new(),
            skills_expanded: false,
            skill_measurement: Default::default(),
            skill_measurement_key: None,
            skill_measurement_task: None,
            skill_measurement_generation: 0,
            audit_copied_at: None,
            audit_history: store.as_ref().map(|s| s.audit_summary()).unwrap_or_default(),
            ztk_status: crate::ztk::detect(None),
            ztk_error: None,
            revisit_status,
            open_tools: HashSet::new(),
            tool_detail_motion: HashMap::new(),
            open_summaries: HashSet::new(),
            open_boards: HashSet::new(),
            open_asks: HashSet::new(),
            open_handoffs: HashSet::new(),
            queue_edit: None,
            summary_detail_motion: HashMap::new(),
            live_activity: Default::default(),
            live: Vec::new(),
            pending_roots_reconnect: HashSet::new(),
            saving: false,
            git_snapshots: HashMap::new(),
            git_diffs: HashMap::new(),
            git_refreshing: false,
            git_queued: false,
            git_watch: None,
            git_busy: false,
            git_push_progress: None,
            git_revision: 0,
            git_errors: HashMap::new(),
            git_picks: HashMap::new(),
            commit_message,
            clear_commit_message: None,
            restore_commit_message: None,
            git_running: None,
            stash_drop_armed: None,
            thread_delete_armed: None,
            git_repo: None,
            selection: Rc::default(),
            line_selection: None,
            code_text: Rc::default(),
            code_text_source: None,
            symbol: None,
            servers: lsp::Servers::default(),
            effort_open: false,
            effort_motion: None,
            usage_tick: None,
            usage_motion: None,
            antigravity_usage: Vec::new(),
            antigravity_usage_poll: None,
            dashboard: None,
            sidebar_stats: None,
            effort_anchor: None,
            effort_slider: effort::SliderState::default(),
            renaming: None,
            rename_input,
            renaming_thread: None,
            thread_rename_input,
            emoji_picker: None,
            emoji_input,
            ask_inputs: HashMap::new(),
            ask_errors: HashMap::new(),
            ask_focus: cx.focus_handle(),
            ask_cursor: None,
            focus_ask: false,
            rename_position: Point::default(),
            draft_owner: None,
            pending_draft_owner: None,
            replace_deleted_draft: false,
            drafts: HashMap::new(),
            composer_subscriptions: Vec::new(),
            snow_typing_pulse: 0,
            snow_typing_u: None,
            restore_draft: false,
            focus_draft: false,
            pending_handoff_seed: None,
            shadow_results: HashMap::new(),
            shadow_gen: HashMap::new(),
            pending_surgical_preflight: HashMap::new(),
            pending_surgeon: HashMap::new(),
            pending_race: None,
            project_inputs: HashMap::new(),
            restore_project_inputs: false,
            mention_index: None,
            mention_indexing: false,
            mention_selected: 0,
            mention_scroll: ScrollHandle::new(),
            mention_dismissed: false,
            sideways: Rc::default(),
            drop_slot: None,
            limits: HashMap::new(),
            agent_auth: Vec::new(),
            commit_height_unsaved: false,
            window_active: window.is_window_active(),
            editors: Rc::default(),
            missions: crate::missions::Missions::from_saved(store.as_ref().map(|s| s.load_missions()).unwrap_or_default()),
            mission_ui: missions::MissionUi::new(cx),
            toasts: Vec::new(),
            next_toast_seq: 0,
            remote: remote::RemoteState::new(),
            store,
            _quit: None,
        };
        cx.spawn(async move |this, cx| {
            let (editors, codex_limits) = cx
                .background_executor()
                .spawn(async { (crate::editors::load(), agent::latest_codex_rate_limits()) })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.editors = Rc::new(editors);
                if !codex_limits.is_empty() {
                    let codex_agents: Vec<usize> = s
                        .settings
                        .agents
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| a.uses_codex_adapter())
                        .map(|(i, _)| i)
                        .collect();
                    for idx in codex_agents {
                        s.record_limits(idx, &codex_limits);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        workspace.refresh_sidebar_stats(cx);
        // Whatever hasn't been written yet is written on the way out.
        workspace._quit = Some(cx.on_app_quit(|s, _| {
            s.kill_all_running_shells();
            s.dev_servers.stop_all();
            s.save_now();
            s.lsp_shutdown();
            async {}
        }));
        crate::theme::set_fonts(
            workspace.settings.ui_font.as_deref(),
            workspace.settings.mono_font.as_deref(),
            workspace.settings.ui_font_size,
            workspace.settings.mono_font_size,
            cx,
        );
        crate::theme::set_monospace_ui(workspace.settings.monospace_ui, cx);
        crate::theme::set_glass_pref(workspace.settings.glass != Some(false));
        crate::theme::set_theme(
            workspace.settings.appearance_mode,
            workspace.settings.theme_preset,
            workspace.settings.light_theme_preset,
            window,
            cx,
        );
        syntax::set_indentation(
            workspace.settings.tab_width.unwrap_or(syntax::DEFAULT_TAB_WIDTH),
            workspace.settings.indent_guides.unwrap_or(true),
        );
        // Before any agent starts, so each one is offered the worktree tool.
        workspace.listen_for_worktrees(window, cx);
        // Reopen where things were left: the project's latest thread.
        if workspace.current_project().threads.is_empty() {
            workspace.start_thread(cx);
        } else {
            let first = workspace.first_listed();
            workspace.select_thread(first, cx);
        }
        workspace.refresh_agent_auth();
        workspace.start_git_watch(window, cx);
        workspace.start_prototype_pin_listener(window, cx);
        workspace.listen_for_notification_clicks(window, cx);
        workspace.start_handoff_listener(window, cx);
        workspace.remote_init(cx);
        workspace.find_own_repo(cx);
        cx.observe_window_activation(window, |s, window, cx| {
            s.window_active = window.is_window_active();
            if s.window_active {
                s.refresh_agent_auth();
                s.refresh_stale_antigravity_usage(cx);
            }
            // Coming back to the window is seeing the thread on show.
            if s.window_active {
                s.reconcile_visible_thread_seen(cx);
                cx.notify();
            }
        })
        .detach();
        workspace.observe_composer(cx);
        workspace.composer.update(cx, |s, cx| s.focus(window, cx));
        workspace
    }

    fn current_project(&self) -> &Project {
        &self.projects[self.project]
    }

    /// Return the current thread's active worktree checkout roots if recorded in
    /// `thread.worktrees`, otherwise fall back to `self.current_project().roots()`.
    pub(super) fn active_roots(&self) -> Vec<PathBuf> {
        let roots = self.current_project().roots();
        let worktrees = self.current_thread().map(|t| &t.worktrees);
        resolve_active_roots(roots, worktrees)
    }

    fn project_visible(&self, index: usize) -> bool {
        self.projects.get(index).is_some_and(|project| {
            project
                .path
                .as_ref()
                .is_none_or(|path| !self.hidden_projects.contains(path))
        })
    }

    fn visible_project_indices(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.projects.len()).filter(|&index| self.project_visible(index))
    }
    fn current_thread(&self) -> Option<&Thread> {
        self.current_project().threads.get(self.thread)
    }
    fn current_thread_mut(&mut self) -> Option<&mut Thread> {
        let thread = self.projects[self.project].threads.get_mut(self.thread)?;
        // Callers receive direct access to persisted transcript state. Treat it
        // as a conservative mutation boundary so hydration and test fixtures
        // cannot leave the render plan stale.
        thread.invalidate_transcript();
        Some(thread)
    }
    /// The setting of the current thread that plays `role`, if its agent offers one.
    fn setting(&self, role: Role) -> Option<&Setting> {
        self.current_thread()?.settings.iter().find(|s| s.role == role)
    }
    fn agent_name(&self, thread: &Thread) -> &str {
        self.settings.agents.get(thread.agent).map_or("Agent", |a| a.name.as_str())
    }

    // ── Projects and threads ────────────────────────────────────────────────

    fn select_project(&mut self, index: usize, cx: &mut Context<Self>) {
        // Notifications, dashboard rows, and other global routes may point at
        // a project removed from the rail while one of its sessions was still
        // active. Opening it is an intentional reveal, never an invisible
        // selection; persist that reveal for the next launch as well.
        let path = self
            .projects
            .get(index)
            .and_then(|project| project.path.clone());
        let revealed = path.is_some_and(|path| self.hidden_projects.remove(&path));
        if revealed {
            if let Some(path) = self
                .projects
                .get(index)
                .and_then(|project| project.path.as_ref())
            {
                self.settings
                    .removed_projects
                    .retain(|entry| &entry.path != path);
            }
            self.save_projects_logged();
        }
        self.close_dashboard(cx);
        if let Some(project_id) = self.projects.get(index).map(|p| p.id) {
            let was_open = self.expanded_projects.contains(&project_id);
            self.closing_projects.remove(&project_id);
            self.expanded_projects.insert(project_id);
            if !was_open && !crate::motion::reduced() {
                let action = self.next_motion_action();
                self.folder_motions.insert(project_id, action);
            }
        }
        if self.project == index {
            cx.notify();
            return;
        }
        // A measurement belongs to one project's agent configuration. Do not
        // leave a spinning/result card behind when the user changes project.
        self.reset_skill_measurement();
        // Tabs, the file tree and the terminal belong to the project that was
        // showing: put them away as they are, and bring back the new one's.
        let leaving = ProjectView {
            tabs: std::mem::take(&mut self.tabs),
            active: self.active,
            expanded: std::mem::take(&mut self.expanded),
            terminals: std::mem::take(&mut self.terminals),
            thread: self.current_thread().map(|t| t.id),
            git_repo: self.git_repo.take(),
        };
        self.views.insert(self.project, leaving);
        let inputs = (self.commit_message.read(cx).value().to_string(), self.thread_search.read(cx).value().to_string());
        self.project_inputs.insert(self.project, inputs);
        self.restore_project_inputs = true;
        self.project = index;
        let back = self.views.remove(&index);
        let thread = back.as_ref().and_then(|v| v.thread);
        match back {
            Some(view) => {
                self.tabs = view.tabs;
                self.expanded = view.expanded;
                self.terminals = view.terminals;
                self.git_repo = view.git_repo;
                self.active = view.active.min(self.tabs.len().saturating_sub(1));
            }
            None => {
                self.tabs = vec![Tab { id: self.next_tab, kind: TabKind::Chat, pinned: false }];
                self.next_tab += 1;
                self.active = 0;
            }
        }
        self.split_tab = None;
        self.pane_find = None;
        let threads = &self.projects[index].threads;
        match thread.and_then(|id| threads.iter().position(|t| t.id == id)) {
            Some(at) => {
                // Back to the same thread and the same tab.
                let active = self.active;
                self.select_thread(at, cx);
                self.active = active;
                self.focus_terminal(cx);
            }
            None if threads.is_empty() => self.start_thread(cx),
            None => self.select_thread(self.first_listed(), cx),
        }
        self.refresh_git(cx);
        self.refresh_dev_ports(cx);
    }
    /// Make a composer for a thread that has never been opened. Its metadata
    /// belongs to this entity alone, so chips cannot cross thread boundaries.
    fn new_draft(window: &mut Window, cx: &mut Context<Self>) -> Draft {
        let mentions = Rc::new(RefCell::new(Vec::new()));
        let colors = mentions.clone();
        let composer = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .auto_grow(2, 12)
                .placeholder("Ask for a change, or how something works…")
        });
        composer.update(cx, |input, _| {
            input.lsp.document_color_provider = Some(Rc::new(chat::FileMentionColors::new(colors)));
        });
        Draft {
            composer,
            composer_visual_x: None,
            mentions,
            images: Vec::new(),
        }
    }

    /// Keep the active input entity itself, not just its text. In particular,
    /// this preserves the input component's caret, selection, scroll and
    /// undo/redo history for a thread left in the middle of an edit.
    fn stash_draft(&mut self) {
        let Some(owner) = self.draft_owner else { return };
        self.composer_subscriptions.clear();
        self.drafts.insert(
            owner,
            Draft {
                composer: self.composer.clone(),
                composer_visual_x: self.composer_visual_x.clone(),
                mentions: self.file_mentions.clone(),
                images: std::mem::take(&mut self.composer_images),
            },
        );
    }

    /// Attach the small set of view-level listeners only to the editor being
    /// rendered. Inactive drafts retain their own input state but cannot cause
    /// a menu or repaint for the thread currently on screen.
    fn observe_composer(&mut self, cx: &mut Context<Self>) {
        let composer = self.composer.clone();
        self.composer_subscriptions
            .push(cx.observe(&composer, |_, _, cx| cx.notify()));
        self.composer_subscriptions.push(cx.subscribe(
            &composer,
            |s, input, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) && s.snow_on() {
                    s.snow_typing_pulse = s.snow_typing_pulse.wrapping_add(1);
                    let col = input.read(cx).cursor_position().character as f32;
                    s.snow_typing_u = Some((0.08 + (col / 64.0).min(0.84)).clamp(0.08, 0.92));
                }
            },
        ));
        self.observe_command_draft(cx);
        self.observe_mention_draft(cx);
        self.observe_composer_visual_selection(cx);
    }

    /// Swap in the selected thread's live draft. This runs from render because
    /// `InputState::new` needs a window for a first-time thread.
    fn restore_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(owner) = self.pending_draft_owner.take() else {
            return;
        };
        let was_focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        let draft = self
            .drafts
            .remove(&owner)
            .unwrap_or_else(|| Self::new_draft(window, cx));
        self.composer = draft.composer;
        self.composer_visual_x = draft.composer_visual_x;
        self.file_mentions = draft.mentions;
        self.composer_images = draft.images;
        self.draft_owner = Some(owner);
        self.replace_deleted_draft = false;
        self.composer_subscriptions.clear();
        self.observe_composer(cx);
        let requested_focus = std::mem::take(&mut self.focus_draft);
        if was_focused || requested_focus {
            self.composer
                .update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// User actions can arrive after thread selection but before the next
    /// frame. Route them to the requested thread's editor rather than using
    /// the still-displayed draft from the thread just left.
    fn activate_pending_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.restore_draft) {
            self.restore_draft(window, cx);
        }
    }

    /// Look through the threads' contents for the search query, off the main
    /// thread, once typing pauses.
    fn search_threads(&mut self, cx: &mut Context<Self>) {
        let query = self.thread_search.read(cx).value().trim().to_string();
        let project = self.project;
        if query.is_empty() {
            self.thread_hits = None;
            self.thread_searching = None;
            return;
        }
        // The input also notifies on cursor moves and focus.
        let same = |p: usize, q: &str| p == project && q == query;
        if self.thread_hits.as_ref().is_some_and(|r| same(r.project, &r.query))
            || self.thread_searching.as_ref().is_some_and(|(p, q, _)| same(*p, q))
        {
            return;
        }
        let Some(project_id) = self.projects.get(project).map(|p| p.id) else {
            return;
        };
        let task = cx.spawn({
            let query = query.clone();
            async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                // Threads read in are searched as they are, saved or not; the
                // rest through the database's index.
                let Ok(Some((mut docs, db, ids))) = this.update(cx, |s, _| {
                    let p = s.projects.iter().find(|p| p.id == project_id)?;
                    let docs: Vec<search::Doc> = p.threads.iter().filter(|t| !t.unloaded).map(search::doc).collect();
                    let ids: HashMap<i64, usize> = p.threads.iter().filter(|t| t.unloaded).filter_map(|t| Some((t.stored?, t.id))).collect();
                    let db = s.store.as_ref().map(|st| (st.path().to_path_buf(), store::search_key(p)));
                    Some((docs, db, ids))
                }) else {
                    return;
                };
                let hits = cx.background_executor().spawn({
                    let query = query.clone();
                    async move {
                        if let Some((path, key)) = db {
                            let rows = store::search(&path, &key, &query).unwrap_or_else(|e| {
                                eprintln!("chat: couldn't search threads: {e}");
                                Vec::new()
                            });
                            let mut by_thread: Vec<(usize, Vec<(usize, String)>)> = Vec::new();
                            for (stored, seq, text) in rows {
                                let Some(&id) = ids.get(&stored) else { continue };
                                match by_thread.last_mut() {
                                    Some((last, texts)) if *last == id => texts.push((seq, text)),
                                    _ => by_thread.push((id, vec![(seq, text)])),
                                }
                            }
                            docs.extend(by_thread.into_iter().map(|(id, texts)| search::doc_from(id, texts)));
                        }
                        search::run(&docs, &query)
                    }
                });
                let hits = hits.await;
                let _ = this.update(cx, |s, cx| {
                    if let Some(project) = s.projects.iter().position(|p| p.id == project_id) {
                        s.thread_hits = Some(search::Results { project, query, hits });
                    }
                    s.thread_searching = None;
                    cx.notify();
                });
            }
        });
        self.thread_searching = Some((project, query, task));
    }

    pub(super) fn toggle_pinned_section(&mut self, cx: &mut Context<Self>) {
        self.pinned_open = !self.pinned_open;
        cx.notify();
    }

    pub(super) fn toggle_activity_panel(&mut self, cx: &mut Context<Self>) {
        self.activity_panel_open = !self.activity_panel_open;
        cx.notify();
    }

    pub(super) fn toggle_projects_section(&mut self, cx: &mut Context<Self>) {
        if self.projects_open {
            self.projects_open = false;
            if !crate::motion::reduced() {
                self.projects_exit_generation = self.projects_exit_generation.wrapping_add(1);
                let generation = self.projects_exit_generation;
                let action = self.next_motion_action();
                self.projects_closing = Some((action, generation));
                let weak = cx.weak_entity();
                let dur = crate::motion::Surface::Accordion.duration(false) + Duration::from_millis(20);
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(dur).await;
                    let _ = weak.update(cx, |s, cx| {
                        if s.projects_closing.is_some_and(|(_, g)| g == generation) {
                            s.projects_closing = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            } else {
                self.projects_closing = None;
            }
        } else {
            self.projects_closing = None;
            self.projects_open = true;
            if !crate::motion::reduced() {
                let action = self.next_motion_action();
                self.projects_motion = Some(action);
            }
        }
        cx.notify();
    }

    pub(super) fn pinned_thread_count(&self) -> usize {
        self.projects
            .iter()
            .flat_map(|p| &p.threads)
            .filter(|t| t.is_pinned())
            .count()
    }

    pub(super) fn toggle_pin_thread(&mut self, proj_idx: usize, thread_idx: usize, cx: &mut Context<Self>) {
        let already_pinned = self
            .projects
            .get(proj_idx)
            .and_then(|p| p.threads.get(thread_idx))
            .is_some_and(|t| t.pinned_at.is_some());
        if !already_pinned && self.pinned_thread_count() >= 5 {
            return;
        }
        let Some(thread) = self.projects.get_mut(proj_idx).and_then(|p| p.threads.get_mut(thread_idx)) else {
            return;
        };
        if thread.pinned_at.is_some() {
            thread.pinned_at = None;
        } else {
            thread.pinned_at = Some(crate::model::now_ms());
            self.pinned_open = true;
        }
        self.save_soon(cx);
        cx.notify();
    }

    pub(super) fn toggle_all_project_folders(&mut self, cx: &mut Context<Self>) {
        let visible_ids: Vec<u64> = self
            .visible_project_indices()
            .map(|i| self.projects[i].id)
            .collect();
        let any_expanded = visible_ids.iter().any(|id| self.expanded_projects.contains(id));
        if any_expanded {
            self.expanded_projects.clear();
            self.closing_projects.clear();
        } else {
            self.projects_closing = None;
            self.projects_open = true;
            self.closing_projects.clear();
            self.expanded_projects.extend(visible_ids);
        }
        cx.notify();
    }

    pub(super) fn toggle_project_folder(&mut self, proj_idx: usize, cx: &mut Context<Self>) {
        let Some(project_id) = self.projects.get(proj_idx).map(|p| p.id) else {
            return;
        };
        if self.expanded_projects.remove(&project_id) {
            if !crate::motion::reduced() {
                self.folder_exit_generation = self.folder_exit_generation.wrapping_add(1);
                let generation = self.folder_exit_generation;
                let action = self.next_motion_action();
                self.closing_projects.insert(project_id, (action, generation));
                let weak = cx.weak_entity();
                let dur = crate::motion::Surface::Accordion.duration(false) + Duration::from_millis(20);
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(dur).await;
                    let _ = weak.update(cx, |s, cx| {
                        if s.closing_projects.get(&project_id).is_some_and(|&(_, g)| g == generation) {
                            s.closing_projects.remove(&project_id);
                            cx.notify();
                        }
                    });
                })
                .detach();
            } else {
                self.closing_projects.remove(&project_id);
            }
        } else {
            self.closing_projects.remove(&project_id);
            self.expanded_projects.insert(project_id);
            if !crate::motion::reduced() {
                let action = self.next_motion_action();
                self.folder_motions.insert(project_id, action);
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_project_threads(&mut self, proj_idx: usize, cx: &mut Context<Self>) {
        let Some(project_id) = self.projects.get(proj_idx).map(|p| p.id) else {
            return;
        };
        if self.expanded_project_threads.remove(&project_id) {
            if !crate::motion::reduced() {
                self.project_threads_exit_generation =
                    self.project_threads_exit_generation.wrapping_add(1);
                let generation = self.project_threads_exit_generation;
                let action = self.next_motion_action();
                self.closing_project_threads
                    .insert(project_id, (action, generation));
                let weak = cx.weak_entity();
                let dur = crate::motion::Surface::Accordion.duration(false)
                    + Duration::from_millis(20);
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(dur).await;
                    let _ = weak.update(cx, |s, cx| {
                        if s.closing_project_threads
                            .get(&project_id)
                            .is_some_and(|&(_, g)| g == generation)
                        {
                            s.closing_project_threads.remove(&project_id);
                            cx.notify();
                        }
                    });
                })
                .detach();
            } else {
                self.closing_project_threads.remove(&project_id);
            }
        } else {
            self.closing_project_threads.remove(&project_id);
            self.expanded_project_threads.insert(project_id);
            if !crate::motion::reduced() {
                let action = self.next_motion_action();
                self.project_threads_motions.insert(project_id, action);
            }
        }
        cx.notify();
    }

    fn select_thread(&mut self, index: usize, cx: &mut Context<Self>) {
        self.close_dashboard(cx);
        self.rail_flyout = None;
        self.rail_flyout_hovered = false;
        self.rail_flyout_suppressed_until = Some(Instant::now() + Duration::from_millis(350));
        if self.thread != index {
            self.reset_skill_measurement();
        }
        let id = self.current_project().threads.get(index).map(|t| t.id);
        if id != self.pending_draft_owner.or(self.draft_owner) {
            if self.draft_owner.is_none() {
                if self.replace_deleted_draft {
                    self.pending_draft_owner = id;
                    self.restore_draft = true;
                } else {
                    self.draft_owner = id;
                }
            } else {
                if !self.restore_draft {
                    self.stash_draft();
                }
                self.pending_draft_owner = id;
                self.restore_draft = true;
            }
        }
        self.thread = index;
        // A saved thread's blocks are read in when it's first shown.
        if let (Some(store), Some(t)) = (&self.store, self.projects[self.project].threads.get_mut(index)) {
            store.load_blocks(t);
            let max_id = t
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Shell(s) => Some(s.id),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            self.next_shell_id = self.next_shell_id.max(max_id.saturating_add(1));
        }
        {
            let mut selection = self.selection.borrow_mut();
            selection.clear();
            selection.flash = None;
        }
        self.active = 0;
        self.follow = true;
        self.transcript.scroll_to_bottom();
        if let Some(t) = self.current_thread_mut() {
            t.unread = false;
            crate::notify::withdraw(t.id);
        }
        if let Some(id) = self.current_thread().map(|t| t.id) {
            self.dismiss_toast_silent(id);
        }
        if let Some(t) = self.current_thread() {
            let id = t.id;
            if t.session.is_none() && t.problem.is_none() {
                self.connect(self.project, index, cx);
            }
            // Most recently shown goes last.
            if let Some(at) = self.live.iter().position(|l| *l == id) {
                self.live.remove(at);
                self.live.push(id);
            }
        }
        cx.notify();
    }
    /// Put a fresh thread at the top of the current project and connect its agent,
    /// so its models are there to pick from before the first message.
    fn start_thread(&mut self, cx: &mut Context<Self>) {
        let disabled_skills = self.projects[self.project]
            .path
            .as_deref()
            .map(|path| self.settings.disabled_skills_for(path))
            .unwrap_or_default();
        // An untouched thread is reusable only when it was created with the
        // current agent and skill-policy snapshot. A policy change needs a
        // genuinely new thread rather than silently resuming old behavior.
        let index = self.prepare_fresh_thread(
            self.project,
            self.settings.agent,
            disabled_skills,
            None,
            true,
            cx,
        );
        self.select_thread(index, cx);
    }

    fn apply_thread_picks(thread: &mut Thread, picks: Vec<(String, String)>) {
        if thread.settings.is_empty() {
            thread.picks = picks;
            return;
        }
        for (id, value) in &picks {
            let Some(setting) = thread.settings.iter_mut().find(|s| s.id == *id) else {
                continue;
            };
            if setting.current != *value && setting.choices.iter().any(|c| c.id == *value) {
                setting.current = value.clone();
                thread.send(Command::Set {
                    setting: id.clone(),
                    choice: value.clone(),
                });
            }
        }
        if thread.session.is_none() {
            thread.picks = picks;
        }
    }

    fn prepare_fresh_thread(
        &mut self,
        project: usize,
        agent: usize,
        disabled_skills: Vec<PathBuf>,
        picks: Option<Vec<(String, String)>>,
        was_current: bool,
        cx: &mut Context<Self>,
    ) -> usize {
        let reusable = self.projects[project].threads.iter().position(|thread| {
            thread.is_blank()
                && !thread.importing
                && thread.agent == agent
                && thread.disabled_skills == disabled_skills
                && self.pending_draft_owner != Some(thread.id)
                && self
                    .drafts
                    .get(&thread.id)
                    .is_none_or(|draft| {
                        draft.composer.read(cx).value().trim().is_empty() && draft.images.is_empty()
                    })
                && self.pending_handoff_seed.as_ref().is_none_or(|(id, _)| *id != thread.id)
                && (self.draft_owner != Some(thread.id)
                    || (self.composer.read(cx).value().trim().is_empty()
                        && self.composer_images.is_empty()))
        });

        if let Some(blank) = reusable {
            if let Some(picks) = picks {
                let thread = &mut self.projects[project].threads[blank];
                Self::apply_thread_picks(thread, picks);
            }
            blank
        } else {
            self.next_thread += 1;
            let mut thread = Thread::with_disabled_skills(self.next_thread, agent, disabled_skills);
            if let Some(picks) = picks {
                thread.picks = picks;
            }
            self.projects[project].threads.insert(0, thread);
            if self.project == project && !was_current {
                self.thread += 1;
            }
            0
        }
    }
    fn new_thread(&mut self, _: &NewThread, window: &mut Window, cx: &mut Context<Self>) {
        self.start_thread(cx);
        self.focus_draft = true;
        if !self.restore_draft {
            self.composer.update(cx, |s, cx| s.focus(window, cx));
        }
    }

    pub(super) fn new_thread_in_project(&mut self, proj_idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project_id) = self.projects.get(proj_idx).map(|p| p.id) else {
            return;
        };
        if self.project != proj_idx {
            self.select_project(proj_idx, cx);
        }
        self.expanded_projects.insert(project_id);
        self.closing_projects.remove(&project_id);
        self.new_thread(&NewThread, window, cx);
    }

    fn build_handoff_digest(&self, thread: &Thread) -> String {
        self.build_fresh_handoff_brief(thread, None)
    }

    fn build_fresh_handoff_brief(&self, thread: &Thread, note: Option<&str>) -> String {
        let agent_name = self
            .settings
            .agents
            .get(thread.agent)
            .map_or("Agent", |spec| spec.name.as_str());
        match note {
            Some(note) => thread.fresh_note_brief(note, agent_name),
            None => thread.compact_digest(agent_name),
        }
    }

    fn record_context_limit_notice(thread: &mut Thread, used: u64, window: u64) {
        let fmt = |n: u64| {
            if n >= 1_000_000 {
                format!("{:.1}M", n as f64 / 1_000_000.0)
            } else if n >= 1_000 {
                format!("{:.0}K", n as f64 / 1_000.0)
            } else {
                n.to_string()
            }
        };
        let detail = if window > 0 {
            format!("{} / {} tokens", fmt(used), fmt(window))
        } else {
            format!("{} tokens", fmt(used))
        };
        thread.pinned_at = None;
        thread.blocks.push(Block::Notice(format!(
            "Context limit reached ({detail}). Handed off to a fresh thread."
        )));
    }

    fn maybe_auto_handoff(&mut self, id: usize, cx: &mut Context<Self>) {
        if !self.settings.auto_handoff_enabled() {
            return;
        }
        let token_cap = self.settings.effective_auto_handoff_tokens();
        let Some((digest, used, window, agent, disabled_skills, picks)) =
            self.current_thread().and_then(|thread| {
                if thread.id != id
                    || thread.state != ThreadState::Done
                    || !thread.queued.is_empty()
                    || thread.blocks.is_empty()
                    || thread.unloaded
                    || !thread.can_hand_off()
                {
                    return None;
                }
                let (used, window, limit) = thread.context_handoff_limit(token_cap)?;
                (used >= limit).then(|| {
                    (
                        self.build_handoff_digest(thread),
                        used,
                        window,
                        thread.agent,
                        thread.disabled_skills.clone(),
                        thread.current_picks(),
                    )
                })
            })
        else {
            return;
        };
        if let Some(thread) = self.current_thread_mut() {
            Self::record_context_limit_notice(thread, used, window);
        }
        let fresh_index = self.prepare_fresh_thread(
            self.project,
            agent,
            disabled_skills,
            Some(picks),
            true,
            cx,
        );
        self.select_thread(fresh_index, cx);
        self.focus_draft = true;
        if let Some(fresh_id) = self.current_thread().map(|t| t.id) {
            self.pending_handoff_seed = Some((fresh_id, digest));
        }
    }

    /// Start a fresh thread seeded with a compact digest of the current thread
    /// so follow-up work drops stale context window overhead.
    pub(super) fn compact_and_continue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_fresh_handoff(false, window, cx);
    }

    /// Hand off the current thread into a fresh thread anytime (before the
    /// context limit is reached), optionally asking the current agent to write
    /// a handoff note first.
    pub(super) fn request_fresh_handoff(
        &mut self,
        note: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_id = self.current_thread().map(|t| t.id);
        self.request_fresh_handoff_with(note, cx);
        if self.current_thread().map(|t| t.id) != prev_id {
            self.activate_pending_draft(window, cx);
        }
    }

    pub(super) fn request_fresh_handoff_with(&mut self, note: bool, cx: &mut Context<Self>) {
        self.refresh_agent_auth();
        let Some(thread) = self.current_thread() else {
            return;
        };
        if thread.blocks.is_empty() || thread.unloaded {
            return;
        }
        let agent = thread.agent;
        if note && self.agent_auth(agent) == agent::AuthStatus::SignedOut {
            return;
        }
        let to = self
            .settings
            .agents
            .get(agent)
            .map_or_else(|| "Agent".to_string(), |spec| spec.name.clone());
        let (project, index) = (self.project, self.thread);
        if !note && thread.can_hand_off() {
            self.hand_off_to_fresh_thread_now(project, index, None, false, cx);
            return;
        }
        let needs_session = thread.session.is_none();
        let thread = &mut self.projects[project].threads[index];
        thread.switch = Some(crate::model::PendingSwitch {
            agent,
            to,
            fresh_thread: true,
            note: if note {
                crate::model::NoteStage::Wanted
            } else {
                crate::model::NoteStage::None
            },
        });
        if note && thread.can_hand_off() {
            if needs_session {
                self.connect(project, index, cx);
            }
            self.advance_switch(project, index, cx);
        }
        cx.notify();
    }

    fn hand_off_to_fresh_thread_now(
        &mut self,
        project: usize,
        index: usize,
        note: Option<String>,
        had_note: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.projects.get(project).and_then(|p| p.threads.get(index)) else {
            return;
        };
        if source.blocks.is_empty() || source.unloaded {
            return;
        }
        let source_id = source.id;
        let agent = source.agent;
        let disabled_skills = source.disabled_skills.clone();
        let picks = source.current_picks();
        let brief = self.build_fresh_handoff_brief(source, note.as_deref());
        let was_current = self.project == project && self.thread == index;

        let mut queued = {
            let source = &mut self.projects[project].threads[index];
            source.switch = None;
            source.notice(if had_note {
                "Handed off to a fresh thread with a note."
            } else {
                "Handed off to a fresh thread."
            });
            std::mem::take(&mut source.queued)
        };

        let fresh_index = self.prepare_fresh_thread(
            project,
            agent,
            disabled_skills,
            Some(picks),
            was_current,
            cx,
        );
        let fresh_id = self.projects[project].threads[fresh_index].id;

        if was_current {
            self.select_thread(fresh_index, cx);
            self.focus_draft = true;
        } else if self.projects[project].threads[fresh_index].session.is_none() && !queued.is_empty() {
            self.connect(project, fresh_index, cx);
        }

        if let Some(draft) = self.drafts.remove(&source_id)
            && (!draft.composer.read(cx).value().trim().is_empty() || !draft.images.is_empty())
        {
            self.drafts.insert(fresh_id, draft);
        }

        if let Some(first) = queued.front_mut() {
            first.prepend_handoff(&brief);
            let title = first.shown.lines().next().unwrap_or_default().to_string();
            let fresh = &mut self.projects[project].threads[fresh_index];
            if !title.is_empty() {
                fresh.title = title.into();
            }
            fresh.queued = queued;
            fresh.submit_queued();
        } else {
            self.pending_handoff_seed = Some((fresh_id, brief));
        }

        self.save_soon(cx);
        cx.notify();
    }

    fn seed_composer_prompt(
        &mut self,
        prompt: String,
        needs_fresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if needs_fresh && self.current_thread().is_none_or(|t| !t.is_blank()) {
            self.start_thread(cx);
        }
        self.focus_draft = true;
        self.activate_pending_draft(window, cx);
        self.composer.update(cx, |s, cx| {
            s.set_value(prompt, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Launch a P-Stack workflow phase, seeding the composer with its bounded
    /// prompt and query-ranked or diff context.
    pub(super) fn start_pstack_phase(
        &mut self,
        phase: crate::pstack::PStackPhase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_path = self.current_project().path.clone();
        let composer_text = self.composer.read(cx).value().trim().to_string();
        let task_hint = (!composer_text.is_empty()).then_some(composer_text.as_str());
        let prompt = phase.prompt_for_project(project_path.as_deref(), None, task_hint);
        let needs_fresh = matches!(
            phase,
            crate::pstack::PStackPhase::Plan | crate::pstack::PStackPhase::Polish
        );
        self.seed_composer_prompt(prompt, needs_fresh, window, cx);
    }

    /// Evaluate the current project and seed a fresh thread to generate initial
    /// `.codebase-indexer/docs/` files.
    pub(super) fn index_codebase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.seed_codebase_prompt(false, true, window, cx);
    }

    /// Evaluate the current project and seed a fresh thread to incrementally
    /// update `.codebase-indexer/docs/` for recent changes.
    pub(super) fn update_codebase_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.seed_codebase_prompt(true, true, window, cx);
    }

    /// Evaluate the current project and seed the current session to incrementally
    /// update `.codebase-indexer/docs/` for recent changes.
    pub(super) fn update_codebase_index_in_current_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.seed_codebase_prompt(true, false, window, cx);
    }

    fn seed_codebase_prompt(
        &mut self,
        update: bool,
        new_thread: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.current_project().path.clone() else {
            return;
        };
        if (new_thread && self.current_thread().is_none_or(|t| !t.is_blank()))
            || self.current_thread().is_none()
        {
            self.start_thread(cx);
        }
        let target_thread = self.current_thread().map(|t| t.id);
        cx.spawn_in(window, async move |this, cx| {
            let prompt = cx
                .background_executor()
                .spawn(async move {
                    let report = crate::codebase_index::evaluate_project(&root);
                    if update {
                        crate::codebase_index::update_prompt(&root, &report)
                    } else {
                        crate::codebase_index::index_prompt(&root, &report)
                    }
                })
                .await;
            let _ = this.update_in(cx, |s, window, cx| {
                if s.current_thread().is_some_and(|t| Some(t.id) == target_thread) {
                    s.seed_composer_prompt(prompt, false, window, cx);
                }
            });
        })
        .detach();
    }

    fn can_delete_unused_thread(&self, id: usize, cx: &App) -> bool {
        let Some(thread) = self.current_project().threads.iter().find(|thread| thread.id == id) else {
            return false;
        };
        thread.is_blank()
            && !thread.is_active()
            && thread.queued.is_empty()
            && self
                .drafts
                .get(&id)
                .is_none_or(|draft| draft.composer.read(cx).value().trim().is_empty() && draft.images.is_empty())
            && (self.draft_owner != Some(id)
                || (self.composer.read(cx).value().trim().is_empty() && self.composer_images.is_empty()))
    }

    fn delete_unused_thread(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_delete_unused_thread(id, cx) {
            self.thread_delete_armed = None;
            cx.notify();
            return;
        }
        if self.thread_delete_armed != Some(id) {
            self.thread_delete_armed = Some(id);
            cx.notify();
            return;
        }
        let Some(index) = self.current_project().threads.iter().position(|thread| thread.id == id) else { return };
        let selected = self.current_thread().map(|thread| thread.id);
        self.projects[self.project].threads.remove(index);
        self.drafts.remove(&id);
        self.live.retain(|live| *live != id);
        self.kill_thread_shells(id);
        self.pending_checkpoints.remove(&id);
        self.deferred_checkpoints.retain(|d| d.thread_id != id);
        self.turn_checkpoints.retain(|(tid, _), _| *tid != id);
        self.shadow_results.remove(&id);
        self.shadow_gen.remove(&id);
        self.pending_surgical_preflight.remove(&id);
        self.pending_surgeon.remove(&id);
        let race_finished = if let Some(race) = self.pending_race.as_mut() {
            if race.thread_a_id == id {
                race.done_a = true;
            }
            if race.thread_b_id == id {
                race.done_b = true;
            }
            race.done_a && race.done_b
        } else {
            false
        };
        if race_finished && let Some(race) = self.pending_race.take() {
            self.finish_worktree_race(race, cx);
        }
        if self.queue_edit.as_ref().is_some_and(|(thread, _, _)| *thread == id) {
            self.queue_edit = None;
        }
        if self.draft_owner == Some(id) {
            self.composer_subscriptions.clear();
            self.draft_owner = None;
            self.pending_draft_owner = None;
            self.composer_visual_x = None;
            self.file_mentions.borrow_mut().clear();
            self.composer_images.clear();
            self.replace_deleted_draft = true;
        } else if self.pending_draft_owner == Some(id) {
            // The rendered editor still belongs to another thread. Keep it;
            // only cancel the request to swap in the now-deleted draft.
            self.pending_draft_owner = None;
            self.restore_draft = false;
        }
        self.thread_delete_armed = None;
        self.clear_thread_attention(id);
        if self.projects[self.project].threads.is_empty() {
            self.thread = 0;
            self.draft_owner = None;
            self.pending_draft_owner = None;
            // The removed composer can retain native focus until the next
            // frame. Put it back on the workspace so Cmd-N reaches us.
            self.focus.focus(window);
        } else if selected == Some(id) {
            self.select_thread(index.min(self.projects[self.project].threads.len() - 1), cx);
        } else if let Some(selected) = selected
            && let Some(index) = self.projects[self.project].threads.iter().position(|thread| thread.id == selected)
        {
            self.thread = index;
        }
        self.save_soon(cx);
        cx.notify();
    }
    fn add_project(&mut self, _: &AddProject, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = this.update(cx, |s, cx| {
                for path in paths {
                    s.add_project_path(path, cx);
                }
                s.save_projects_logged();
                s.find_own_repo(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn add_project_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        match self
            .projects
            .iter()
            .position(|project| project.path.as_deref() == Some(&path))
        {
            Some(existing) => {
                self.hidden_projects.remove(&path);
                self.settings
                    .removed_projects
                    .retain(|entry| entry.path != path);
                self.select_project(existing, cx);
            }
            None => {
                let entry = self
                    .settings
                    .removed_projects
                    .iter()
                    .position(|entry| entry.path == path)
                    .map(|index| self.settings.removed_projects.remove(index))
                    .unwrap_or(crate::settings::ProjectEntry {
                        path,
                        name: None,
                        folders: Vec::new(),
                        emoji: None,
                    });
                let mut project = Project::open(entry);
                // A folder added after a restart reloads its history from the
                // store; a same-run re-add takes the existing branch above.
                if let Some(store) = &self.store {
                    project.threads = store.load(
                        &project,
                        &self.settings.agents,
                        self.settings.agent,
                        &mut self.next_thread,
                    );
                }
                self.projects.push(project);
                self.select_project(self.projects.len() - 1, cx);
            }
        }
    }
    /// Change this project's default for threads created from now on. Existing
    /// threads keep their persisted snapshot and therefore never change agent
    /// behavior under the user's feet.
    pub fn set_skill_disabled_for_future(
        &mut self,
        path: &Path,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(project) = self.current_project().path.clone() else {
            return Err("Skills can only be configured for a project folder.".into());
        };
        let before = self.settings.project_disabled_skills.clone();
        self.settings.set_skill_disabled(&project, path, disabled);
        if let Err(error) = self.settings.save() {
            self.settings.project_disabled_skills = before;
            return Err(format!("Couldn't save the skill setting: {error}"));
        }
        cx.notify();
        Ok(())
    }

    /// The current project's sorted, canonical future-thread exclusions.
    pub fn disabled_project_skills(&self) -> &[PathBuf] {
        let Some(project) = self.current_project().path.as_deref() else {
            return &[];
        };
        let project = std::fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
        self.settings
            .project_disabled_skills
            .get(&project)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Write the project list back to settings: paths, names and folders.
    fn save_projects(&mut self) -> anyhow::Result<()> {
        // Keep unreadable/missing entries that could not be opened into a
        // live project, while omitting projects explicitly removed from the
        // sidebar. This avoids a harmless sidebar edit deleting configuration
        // the app cannot currently inspect.
        let live_paths: HashSet<&PathBuf> = self
            .projects
            .iter()
            .filter_map(|project| project.path.as_ref())
            .collect();
        let mut entries: Vec<_> = self
            .projects
            .iter()
            .enumerate()
            .filter(|(index, _)| self.project_visible(*index))
            .filter_map(|(_, project)| project.entry())
            .collect();
        entries.extend(
            self.settings
                .projects
                .iter()
                .filter(|entry| {
                    !live_paths.contains(&entry.path) && !self.hidden_projects.contains(&entry.path)
                })
                .cloned(),
        );
        let default_chats_emoji = crate::model::default_project_emoji(None);
        let chats_emoji = self
            .projects
            .first()
            .filter(|p| p.path.is_none() && p.emoji != default_chats_emoji)
            .map(|p| p.emoji.clone());
        let previous = std::mem::replace(&mut self.settings.projects, entries);
        let previous_chats_emoji = std::mem::replace(&mut self.settings.chats_emoji, chats_emoji);
        if let Err(error) = self.settings.save() {
            self.settings.projects = previous;
            self.settings.chats_emoji = previous_chats_emoji;
            return Err(error);
        }
        Ok(())
    }

    fn save_projects_logged(&mut self) {
        if let Err(error) = self.save_projects() {
            eprintln!("chat: couldn't save sidebar projects: {error}");
        }
    }

    /// Hide a folder project from the sidebar without closing its sessions or
    /// deleting its local history. Re-adding the same folder in this run
    /// reveals this exact object; after a restart the store reloads it.
    fn remove_project(&mut self, project: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.projects.get(project).and_then(Project::entry) else {
            return;
        };
        let path = entry.path.clone();
        if self.project == project {
            self.select_project(0, cx);
        }
        self.hidden_projects.insert(path);
        let removed_before = self.settings.removed_projects.clone();
        self.settings
            .removed_projects
            .retain(|saved| saved.path != entry.path);
        self.settings.removed_projects.push(entry.clone());
        if let Err(error) = self.save_projects() {
            self.hidden_projects.remove(&entry.path);
            self.settings.removed_projects = removed_before;
            eprintln!("chat: couldn't remove project from sidebar: {error}");
        }
        self.find_own_repo(cx);
        cx.notify();
    }
    /// Toggle a companion repository folder on `project` (add if absent, remove if linked).
    pub(super) fn toggle_companion_folder(
        &mut self,
        project: usize,
        folder: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.projects.get(project) else {
            return;
        };
        let Some(primary) = p.path.as_deref() else {
            return;
        };
        if same_folder(primary, &folder) {
            return;
        }
        if let Some(existing) = p.folders.iter().find(|f| same_folder(f, &folder)).cloned() {
            self.remove_folder(project, &existing, cx);
            return;
        }
        if p.folders.len() >= crate::companion::MAX_COMPANION_REPOS {
            return;
        }
        self.projects[project].folders.push(folder.clone());
        if project == self.project {
            self.reset_skill_measurement();
        }
        self.save_projects_logged();
        self.warm_companion_repo(folder.clone(), cx);
        if project == self.project {
            self.refresh_git_for_roots(vec![folder], cx);
        }
        self.sync_project_sessions_for_roots(project, cx);
        cx.notify();
    }

    /// Add folders to a project. Its agents are told about them from their next session on.
    fn add_folders(&mut self, project: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects.get(project).is_none_or(|p| p.path.is_none()) {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add to project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = this.update(cx, |s, cx| {
                let Some(p) = s.projects.get_mut(project) else {
                    return;
                };
                let mut added = Vec::new();
                for path in paths {
                    if p.folders.len() >= crate::companion::MAX_COMPANION_REPOS {
                        break;
                    }
                    if !p.roots().iter().any(|r| same_folder(r, &path)) {
                        p.folders.push(path.clone());
                        added.push(path);
                    }
                }
                if added.is_empty() {
                    return;
                }
                if project == s.project {
                    s.reset_skill_measurement();
                }
                s.save_projects_logged();
                for folder in &added {
                    s.warm_companion_repo(folder.clone(), cx);
                }
                if project == s.project {
                    s.refresh_git_for_roots(added, cx);
                }
                s.sync_project_sessions_for_roots(project, cx);
                cx.notify();
            });
        })
        .detach();
    }
    fn remove_folder(&mut self, project: usize, folder: &Path, cx: &mut Context<Self>) {
        let Some(p) = self.projects.get_mut(project) else {
            return;
        };
        p.folders.retain(|f| !same_folder(f, folder));
        if project == self.project {
            self.reset_skill_measurement();
        }
        if self.git_repo.as_deref().is_some_and(|r| same_folder(r, folder)) {
            self.git_repo = None;
        }
        self.save_projects_logged();
        if project == self.project {
            self.refresh_git(cx);
        }
        self.sync_project_sessions_for_roots(project, cx);
        cx.notify();
    }

    /// Warm a companion repository's L0/doc cache off the UI thread (deduplicated).
    pub(super) fn warm_companion_repo(&self, folder: PathBuf, cx: &mut Context<Self>) {
        static IN_FLIGHT: std::sync::OnceLock<std::sync::Mutex<HashSet<PathBuf>>> =
            std::sync::OnceLock::new();
        let should_spawn = {
            let mut in_flight = IN_FLIGHT
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            in_flight.insert(folder.clone())
        };
        if !should_spawn {
            return;
        }
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_executor()
                .spawn(async move {
                    crate::companion::warm_companion_sync(&folder);
                    folder
                })
                .await;
            {
                let mut in_flight = IN_FLIGHT
                    .get_or_init(Default::default)
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                in_flight.remove(&done);
            }
            if crate::companion::cached_status_nonblocking(&done).is_some() {
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }

    /// Hot-sync live agent sessions when a project's linked companion folders change.
    fn sync_project_sessions_for_roots(&mut self, project: usize, cx: &mut Context<Self>) {
        let Some(p) = self.projects.get(project) else {
            return;
        };
        let mut to_reconnect = Vec::new();
        for (thread_idx, t) in p.threads.iter().enumerate() {
            if t.session.is_some() {
                if t.is_active() {
                    self.pending_roots_reconnect.insert(t.id);
                } else {
                    self.pending_roots_reconnect.remove(&t.id);
                    to_reconnect.push(thread_idx);
                }
            }
        }
        for thread_idx in to_reconnect {
            self.connect(project, thread_idx, cx);
        }
    }

    fn headless_index_agent_spec(&self) -> Option<crate::settings::AgentSpec> {
        self.current_thread()
            .and_then(|t| self.settings.agents.get(t.agent))
            .filter(|s| !matches!(s.auth_status(), crate::agent::AuthStatus::SignedOut))
            .or_else(|| {
                self.settings
                    .agents
                    .get(self.settings.agent)
                    .filter(|s| !matches!(s.auth_status(), crate::agent::AuthStatus::SignedOut))
            })
            .or_else(|| {
                self.settings
                    .agents
                    .iter()
                    .find(|s| !matches!(s.auth_status(), crate::agent::AuthStatus::SignedOut))
            })
            .or_else(|| self.settings.agents.first())
            .cloned()
    }

    /// Trigger headless background doc indexing for a companion repository without
    /// opening a visible chat thread or touching the composer.
    pub(super) fn index_companion_docs_headless(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if crate::companion::is_indexing_docs(&folder) {
            return;
        }
        let Some(spec) = self.headless_index_agent_spec() else {
            return;
        };
        let update_only = matches!(
            crate::companion::cached_status_nonblocking(&folder).map(|s| s.state),
            Some(
                crate::companion::CompanionReadyState::DocsFresh { .. }
                    | crate::companion::CompanionReadyState::DocsStale { .. }
            )
        );
        crate::companion::set_indexing_docs(&folder, true);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    crate::companion::run_headless_doc_index(spec, folder, update_only).await
                })
                .await;
            if let Err(err) = result {
                eprintln!("chat: companion doc indexing failed: {err}");
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Trigger headless background doc indexing for the current primary project
    /// into `.codebase-indexer/docs/` without opening a foreground thread.
    pub(super) fn index_primary_docs_headless(&mut self, update_only: bool, cx: &mut Context<Self>) {
        let Some(root) = self.current_project().path.clone() else {
            return;
        };
        if crate::companion::is_indexing_docs(&root) {
            return;
        }
        let Some(spec) = self.headless_index_agent_spec() else {
            return;
        };
        crate::companion::set_indexing_docs(&root, true);
        cx.notify();
        let root_for_cache = root.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    crate::companion::run_headless_primary_doc_index(spec, root, update_only).await
                })
                .await;
            if let Err(err) = result {
                eprintln!("chat: primary doc indexing failed: {err}");
            }
            side::invalidate_codebase_index_ui_cache(&root_for_cache);
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
    /// Move a project to another place in the sidebar. Chats stay first.
    fn move_project(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let len = self.projects.len();
        if from == to || from == 0 || to == 0 || from >= len || to >= len {
            return;
        }
        let project = self.projects.remove(from);
        self.projects.insert(to, project);
        // Everything kept by project index follows its project.
        let moved = |i: usize| match i {
            i if i == from => to,
            i if from < to && i > from && i <= to => i - 1,
            i if from > to && i >= to && i < from => i + 1,
            i => i,
        };
        self.project = moved(self.project);
        self.renaming = self.renaming.map(moved);
        self.rail_flyout = self.rail_flyout.map(|(idx, pinned)| (moved(idx), pinned));
        self.rail_flyout_dismissed = self.rail_flyout_dismissed.map(|(idx, at)| (moved(idx), at));
        if let Some(hits) = &mut self.thread_hits {
            hits.project = moved(hits.project);
        }
        if let Some((proj, _, _)) = &mut self.thread_searching {
            *proj = moved(*proj);
        }
        self.renaming_thread = self.renaming_thread.map(|(proj, thread)| (moved(proj), thread));
        self.emoji_picker = self.emoji_picker.map(|(proj, pos)| (moved(proj), pos));
        self.views = std::mem::take(&mut self.views).into_iter().map(|(k, v)| (moved(k), v)).collect();
        self.project_inputs = std::mem::take(&mut self.project_inputs).into_iter().map(|(k, v)| (moved(k), v)).collect();
        self.save_projects_logged();
        cx.notify();
    }
    /// Show the rename field over the project, at `position`.
    fn start_rename(&mut self, project: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.projects.get(project).filter(|p| p.path.is_some()).map(|p| p.name.clone()) else {
            return;
        };
        self.renaming = Some(project);
        self.rename_position = position;
        self.rename_input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        // Typing replaces the old name, as in a Finder rename.
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        cx.notify();
    }
    /// Keep the typed name (an empty one goes back to the folder's), or drop it.
    fn finish_rename(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.renaming.take() else {
            return;
        };
        if keep && let Some(project) = self.projects.get_mut(index) {
            let name = self.rename_input.read(cx).value().trim().to_string();
            project.name = match (&project.path, name.is_empty()) {
                (Some(path), true) => crate::model::folder_name(path),
                _ => name,
            };
            self.save_projects_logged();
        }
        self.composer.update(cx, |c, cx| c.focus(window, cx));
        cx.notify();
    }

    /// Start renaming a thread inline in the sidebar.
    pub(super) fn start_rename_thread(
        &mut self,
        proj_idx: usize,
        thread_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(title) = self
            .projects
            .get(proj_idx)
            .and_then(|p| p.threads.get(thread_idx))
            .map(|t| t.title.clone())
        else {
            return;
        };
        self.renaming_thread = Some((proj_idx, thread_idx));
        self.thread_rename_input.update(cx, |input, cx| {
            input.set_value(title, window, cx);
            input.focus(window, cx);
        });
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        cx.notify();
    }

    /// Commit or cancel the inline thread rename.
    pub(super) fn finish_rename_thread(
        &mut self,
        keep: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((proj_idx, thread_idx)) = self.renaming_thread.take() else {
            return;
        };
        if keep && let Some(thread) = self.projects.get_mut(proj_idx).and_then(|p| p.threads.get_mut(thread_idx)) {
            let name = self.thread_rename_input.read(cx).value().trim().to_string();
            if !name.is_empty() {
                thread.title = name.into();
                self.save_soon(cx);
            }
        }
        self.composer.update(cx, |c, cx| c.focus(window, cx));
        cx.notify();
    }

    pub(super) fn refresh_sidebar_stats(&self, cx: &mut Context<Self>) {
        let Some(db) = self.store.as_ref().map(|s| s.path().to_path_buf()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let read = cx.background_executor().spawn(async move { crate::store::history(&db) }).await;
            if let Ok(history) = read {
                let _ = this.update(cx, |s, cx| {
                    s.sidebar_stats = Some(Rc::new(crate::stats::Stats::compute(
                        &history,
                        crate::stats::Range::Month,
                        chrono::Local::now(),
                    )));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Open the project emoji picker at `position`.
    pub(super) fn open_emoji_picker(
        &mut self,
        proj_idx: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = self.projects.get(proj_idx).map(|p| p.emoji.clone()) else {
            return;
        };
        self.emoji_picker = Some((proj_idx, position));
        self.emoji_input.update(cx, |input, cx| {
            input.set_value(current, window, cx);
            input.focus(window, cx);
        });
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        cx.notify();
    }

    /// Update the project's emoji (used by all threads in the project) and save.
    pub(super) fn set_project_emoji(
        &mut self,
        proj_idx: usize,
        emoji: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = emoji.trim().to_string();
        if !trimmed.is_empty()
            && let Some(project) = self.projects.get_mut(proj_idx)
        {
            project.emoji = trimmed;
            self.save_projects_logged();
        }
        self.close_emoji_picker(window, cx);
    }

    pub(super) fn close_emoji_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.emoji_picker.take().is_some() {
            self.composer.update(cx, |c, cx| c.focus(window, cx));
            cx.notify();
        }
    }

    /// Start the thread's agent and fold its events into the thread as they arrive.
    fn connect(&mut self, project: usize, thread: usize, cx: &mut Context<Self>) {
        let base_cwd = self.projects[project].path.clone().unwrap_or_else(Settings::scratch);
        let extra = self.projects[project].folders.clone();
        let roots = self.projects[project].roots();
        let project_path = self.projects[project].path.as_deref();
        let mut disabled_mcp_servers: Vec<String> = Vec::new();
        if let Some(p) = project_path {
            let key = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            for map in [
                &self.settings.disabled_mcp_servers,
                &self.settings.project_disabled_mcps,
            ] {
                if let Some(list) = map.get(&key).or_else(|| map.get(p)) {
                    for server_id in list {
                        if !disabled_mcp_servers.contains(server_id) {
                            disabled_mcp_servers.push(server_id.clone());
                        }
                    }
                }
            }
        }
        let revisit_ui = self.settings.revisit_ui_enabled()
            && self
                .settings
                .is_mcp_enabled_for(project_path, crate::revisit::SERVER_NAME);
        let allow_git_push_pr = self.settings.allow_git_push_pr_for_project(project_path);
        let t = &mut self.projects[project].threads[thread];
        // An imported thread runs in the folder Claude Code used.
        let cwd = t.cwd.clone().unwrap_or_else(|| t.worktrees.get(&base_cwd).cloned().unwrap_or(base_cwd));
        let Some(spec) = self.settings.agents.get(t.agent).cloned() else {
            return;
        };
        let id = t.id;
        let active_roots = resolve_active_roots(roots, Some(&t.worktrees));
        // An import replays the whole session, so each attempt starts from nothing.
        if t.importing {
            t.reset_for_import();
            self.turn_checkpoints.retain(|(tid, _), _| *tid != id);
        }
        self.session_generation = self.session_generation.wrapping_add(1);
        let generation = self.session_generation;
        // Capture the latest choices before clearing the controls for reconnect.
        t.picks = t.current_picks();
        let tool = crate::worktree_tool::socket().map(|s| crate::worktree_tool::args(s, t.id, &active_roots));
        let (commands, mut events, run) = agent::connect(
            spec,
            cwd,
            extra,
            t.session_id.clone(),
            t.picks.clone(),
            tool,
            agent::LaunchOptions {
                ztk_compression: self.settings.ztk_compression,
                revisit_ui,
                revisit_ui_script: self.settings.revisit_ui_script.clone(),
                allow_git_push_pr,
                codebase_indexer: self.settings.codebase_indexer_enabled(),
                disabled_skills: t.disabled_skills.clone(),
                mcp_proxy: self.settings.mcp_proxy,
                disabled_mcp_servers,
                disable_spill_firewall: !self.settings.spill_firewall,
                replay_history: t.importing,
                ..Default::default()
            },
        );
        let driver = cx.background_executor().spawn(run);
        let listener = cx.spawn(async move |this, cx| {
            const COALESCE_WINDOW: Duration = Duration::from_millis(16);
            let mut pending: Option<Event> = None;

            loop {
                let next = if pending.is_some() {
                    let timer = std::pin::pin!(cx.background_executor().timer(COALESCE_WINDOW));
                    let recv = std::pin::pin!(events.next());
                    match futures::future::select(recv, timer).await {
                        futures::future::Either::Left((ev, _)) => Some(ev),
                        futures::future::Either::Right(_) => None,
                    }
                } else {
                    Some(events.next().await)
                };

                match next {
                    None => {
                        if let Some(ev) = pending.take()
                            && this.update(cx, |s, cx| s.on_event(id, generation, ev, cx)).is_err()
                        {
                            break;
                        }
                    }
                    Some(None) => {
                        if let Some(ev) = pending.take() {
                            let _ = this.update(cx, |s, cx| s.on_event(id, generation, ev, cx));
                        }
                        break;
                    }
                    Some(Some(first)) => {
                        let mut current = Some(first);
                        while let Some(ev) = current.take() {
                            match (&mut pending, ev) {
                                (Some(Event::Text(buf)), Event::Text(more)) => buf.push_str(&more),
                                (Some(Event::Thought(buf)), Event::Thought(more)) => buf.push_str(&more),
                                (None, ev @ (Event::Text(_) | Event::Thought(_))) => {
                                    pending = Some(ev);
                                }
                                (_, ev) => {
                                    if let Some(flushed) = pending.take()
                                        && this
                                            .update(cx, |s, cx| s.on_event(id, generation, flushed, cx))
                                            .is_err()
                                    {
                                        return;
                                    }
                                    if matches!(ev, Event::Text(_) | Event::Thought(_)) {
                                        pending = Some(ev);
                                    } else if this
                                        .update(cx, |s, cx| s.on_event(id, generation, ev, cx))
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                            if pending.is_some()
                                && let Ok(queued) = events.try_recv()
                            {
                                current = Some(queued);
                            }
                        }
                    }
                }
            }
        });
        t.ready = false;
        t.supports_steering = false;
        t.problem = None;
        if t.state == ThreadState::Failed && t.is_blank() {
            t.state = ThreadState::Idle;
        }
        t.settings.clear();
        t.session = Some(Session {
            generation,
            commands,
            _driver: driver,
            _listener: listener,
        });
        Self::sync_thread_work_mode(t);
        self.live.retain(|l| *l != id);
        self.live.push(id);
        self.stop_idle_agents();
    }

    /// Take reports from agents' tools as they come.
    fn listen_for_worktrees(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (tx, mut reports) = futures::channel::mpsc::unbounded();
        if crate::worktree_tool::listen(move |report, reply| {
            let _ = tx.unbounded_send((report, reply));
        })
        .is_err()
        {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            while let Some((report, reply)) = reports.next().await {
                let handled = this.update_in(cx, |s, window, cx| match report {
                    crate::worktree_tool::Message::Worktree(report) => s.on_worktree(report, cx),
                    crate::worktree_tool::Message::Title { thread, title } => {
                        s.on_title(thread, title, cx)
                    }
                    crate::worktree_tool::Message::Prototype { thread, call } => {
                        let result = s.on_prototype_call(thread, call, window, cx);
                        if let Some(reply) = reply {
                            let _ = reply.send(result);
                        }
                    }
                    crate::worktree_tool::Message::RefreshRepo { folder } => {
                        s.refresh_git_for_roots(vec![folder], cx);
                    }
                });
                if handled.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
    /// Bring up the thread whose notification was clicked.
    fn listen_for_notification_clicks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut clicks) = crate::notify::init() else { return };
        cx.spawn_in(window, async move |this, cx| {
            while let Some(id) = clicks.next().await {
                if this.update_in(cx, |s, window, cx| s.reveal_thread(id, window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }
    fn reveal_thread(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.projects.iter().enumerate().find_map(|(p, project)| {
            project.threads.iter().position(|t| t.id == id).map(|t| (p, t))
        });
        let Some((project, thread)) = found else { return };
        cx.activate(true);
        window.activate_window();
        self.select_project(project, cx);
        self.select_thread(thread, cx);
    }
    /// A thread's agent says which worktree it works in for a project folder.
    fn on_worktree(&mut self, report: crate::worktree_tool::Report, cx: &mut Context<Self>) {
        let Some(thread) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == report.thread) else {
            return;
        };
        match report.worktree {
            Some(tree) => thread.worktrees.insert(report.folder.clone(), tree),
            None => thread.worktrees.remove(&report.folder),
        };
        // The agent's word is newer than a pick made before it.
        self.git_picks.remove(&(Some(report.thread), report.folder));
        self.save_soon(cx);
        self.refresh_git(cx);
        cx.notify();
    }
    /// A thread's agent renamed it.
    fn on_title(&mut self, id: usize, title: String, cx: &mut Context<Self>) {
        let Some(thread) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) else {
            return;
        };
        thread.title = title.into();
        self.save_soon(cx);
        cx.notify();
    }
    /// Keep at most `LIVE_SESSIONS` agents running, stopping the ones shown
    /// longest ago. A thread mid-turn, or the one on screen, is never stopped.
    fn stop_idle_agents(&mut self) {
        let showing = self.current_thread().map(|t| t.id);
        while self.live.len() > LIVE_SESSIONS {
            let threads = self.projects.iter_mut().flat_map(|p| &mut p.threads);
            let mut threads: HashMap<usize, &mut Thread> = threads.map(|t| (t.id, t)).collect();
            let victim = self.live.iter().position(|id| {
                Some(*id) != showing && threads.get(id).is_none_or(|t| !t.is_active())
            });
            let Some(at) = victim else { break };
            let id = self.live.remove(at);
            if let Some(t) = threads.get_mut(&id) {
                if !t.settings.is_empty() {
                    t.picks = t.current_picks();
                }
                // Dropping the session kills the process; nothing is reported back.
                t.session = None;
                t.ready = false;
                t.supports_steering = false;
                t.settings.clear();
            }
        }
    }

    /// Drop idle live sessions so a changed agent-level preference applies at
    /// once on the next turn (and reconnects the visible thread if idle).
    pub(super) fn reconnect_idle_sessions(&mut self, cx: &mut Context<Self>) {
        let mut dropped = Vec::new();
        for p in &mut self.projects {
            for t in &mut p.threads {
                if t.session.is_some() && !t.is_active() {
                    if !t.settings.is_empty() {
                        t.picks = t.current_picks();
                    }
                    t.session = None;
                    t.ready = false;
                    t.supports_steering = false;
                    t.settings.clear();
                    dropped.push(t.id);
                }
            }
        }
        self.live.retain(|id| !dropped.contains(id));
        if self
            .current_thread()
            .is_some_and(|t| t.session.is_none() && t.problem.is_none())
        {
            self.connect(self.project, self.thread, cx);
        }
    }

    // ── Saving ──────────────────────────────────────────────────────────────

    /// Write threads to disk shortly; a burst of streamed chunks costs one write.
    fn save_soon(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.saving, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(800)).await;
            let Ok(Some((writer, plan))) = this.update(cx, |s, _| {
                s.saving = false;
                s.save_plan()
            }) else {
                return;
            };
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = store::write(&writer, &plan) {
                        eprintln!("chat: couldn't save threads: {e}");
                    }
                })
                .await;
            let _ = this.update(cx, |s, _| {
                if let Some(store) = &s.store {
                    s.audit_history = store.audit_summary();
                }
            });
        })
        .detach();
    }
    /// What to write now, with the connection to write it on. Threads put
    /// away a while are let go of here, once what they hold is in the plan.
    fn save_plan(&mut self) -> Option<(std::sync::Arc<std::sync::Mutex<rusqlite::Connection>>, store::Plan)> {
        // Snapshot context audits for loaded threads so token drains and loaded
        // skills are persisted for later workflow analysis.
        for project in &mut self.projects {
            let root = project.path.clone();
            let inst = self.instructions.entry(root.clone()).or_insert_with(|| instruction_files(root.as_deref()));
            let skills = self.skills.entry(root.clone()).or_insert_with(|| discover_skills(root.as_deref()));
            for t in &mut project.threads {
                if t.unloaded || t.is_blank() {
                    continue;
                }
                if t.usage.is_some() || !t.turn_history.is_empty() || !t.blocks.is_empty() {
                    let agent_name = self.settings.agents.get(t.agent).map_or("", |a| a.name.as_str());
                    let ztk_active = ztk_active_in(&self.settings, &self.ztk_status, t.agent);
                    t.latest_audit = Some(t.context_audit(agent_name, inst, skills, ztk_active).snapshot());
                }
            }
        }
        let store = self.store.as_mut()?;
        let plan = store.plan(&mut self.projects, &self.settings.agents);
        let writer = store.writer();
        self.unload_put_away(&plan.untouched());
        Some((writer, plan))
    }
    fn save_now(&mut self) {
        if let Some((writer, plan)) = self.save_plan()
            && let Err(e) = store::write(&writer, &plan)
        {
            eprintln!("chat: couldn't save threads: {e}");
        }
    }
    /// Let go of the blocks of saved threads nobody's looking at: not on
    /// show, not the one a project goes back to, with no agent running. Only
    /// those with nothing new to write, so a read can't race the write. They're
    /// read back in when next opened.
    fn record_limits(&mut self, agent_idx: usize, limits: &[agent::RateLimit]) {
        if let Some(store) = &mut self.store {
            store.note_limits(
                self.settings.agents.get(agent_idx).map_or("", |a| a.name.as_str()),
                limits,
            );
        }
        let known = self.limits.entry(agent_idx).or_default();
        for limit in limits {
            known.insert(limit.window.clone(), limit.clone());
        }
    }

    fn unload_put_away(&mut self, saved: &HashSet<i64>) {
        let showing = self.current_thread().map(|t| t.id);
        let kept: HashSet<usize> = self.views.values().filter_map(|v| v.thread).chain(showing).collect();
        for t in self.projects.iter_mut().flat_map(|p| &mut p.threads) {
            if t.stored.is_some_and(|id| saved.contains(&id)) && !t.unloaded && t.session.is_none() && !t.is_active() && !kept.contains(&t.id) {
                t.blocks = Vec::new();
                t.saved = Vec::new();
                t.turn_history = Vec::new();
                t.unloaded = true;
                t.invalidate_context_audit();
            }
        }
    }
    fn on_event(&mut self, id: usize, generation: u64, event: Event, cx: &mut Context<Self>) {
        let seen = self.is_thread_seen(id);
        let current = self.current_thread().is_some_and(|t| t.id == id);
        let Some(thread) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) else {
            return;
        };
        // A replaced adapter can still have an event queued for this thread.
        if thread
            .session
            .as_ref()
            .is_none_or(|session| session.generation != generation)
        {
            return;
        }
        let agent_index = thread.agent;
        match &event {
            Event::Ready { .. } => {
                if let Some(slot) = self.agent_auth.get_mut(agent_index) {
                    *slot = agent::AuthStatus::SignedIn;
                }
            }
            Event::Closed(Some(agent::Failure::SignedOut { .. })) => {
                if let Some(slot) = self.agent_auth.get_mut(agent_index) {
                    *slot = agent::AuthStatus::SignedOut;
                }
            }
            _ => {}
        }
        // A connection that fails before it opens usually means the agent isn't installed or signed in.
        let failed_to_open = matches!(&event, Event::Closed(Some(_))) && !thread.ready;
        let is_codex_turn_end = matches!(&event, Event::TurnEnded(_))
            && self
                .settings
                .agents
                .get(agent_index)
                .is_some_and(|a| a.uses_codex_adapter());
        let antigravity_turn_end = matches!(&event, Event::TurnEnded(_))
            .then(|| self.settings.agents.get(agent_index))
            .flatten()
            .filter(|a| a.uses_antigravity_adapter())
            .cloned();
        if let Event::RateLimit(limits) = &event {
            if let Some(store) = &mut self.store {
                store.note_limits(self.settings.agents.get(agent_index).map_or("", |a| a.name.as_str()), limits);
            }
            let known = self.limits.entry(agent_index).or_default();
            for limit in limits {
                known.insert(limit.window.clone(), limit.clone());
            }
        }
        if is_codex_turn_end {
            cx.spawn(async move |this, cx| {
                let limits = cx
                    .background_executor()
                    .spawn(async { agent::latest_codex_rate_limits() })
                    .await;
                if limits.is_empty() {
                    return;
                }
                let _ = this.update(cx, |s, cx| {
                    s.record_limits(agent_index, &limits);
                    cx.notify();
                });
            })
            .detach();
        }
        let auto_approve_read_only = self.settings.auto_approve_read_only_enabled();
        let was_busy = thread.state.busy();
        let is_ready = matches!(&event, Event::Ready { .. });
        let finished_turn_block = matches!(&event, Event::TurnEnded(_))
            .then(|| thread.active_turn_start())
            .flatten();
        let auto_answered = if let Event::Permission { id, tool, title, kind, answers } = &event {
            let tool_kind = (*kind).or_else(|| thread.tool_kind(tool));
            let blocked_in_plan = thread.work_mode == crate::model::WorkMode::Plan
                && !tool_kind.is_some_and(crate::agent::Kind::is_read_only);
            if blocked_in_plan {
                let deny = answers.iter().find(|a| !a.allow);
                let (perm_id, deny_id, deny_name) = (
                    *id,
                    deny.map(|a| a.id.clone()),
                    deny.map(|a| a.name.clone())
                        .unwrap_or_else(|| "Blocked (Plan)".into()),
                );
                thread.blocks.push(Block::Permission(crate::model::Permission {
                    id: perm_id,
                    title: title.clone(),
                    answers: answers.clone(),
                    chosen: Some(deny_name),
                    tool: tool.clone(),
                }));
                thread.blocks.push(Block::Notice(
                    "Blocked mutating tool in Plan mode (press Tab for Build).".into(),
                ));
                thread.invalidate_transcript();
                thread.send(Command::Answer { id: perm_id, answer: deny_id });
                true
            } else {
                let should_auto = thread.allow_all_permissions
                    || (auto_approve_read_only
                        && tool_kind.is_some_and(crate::agent::Kind::is_read_only));
                if should_auto
                    && let Some(allow) = answers.iter().find(|a| a.allow)
                {
                    let (perm_id, allow_id, allow_name) = (*id, allow.id.clone(), allow.name.clone());
                    thread.blocks.push(Block::Permission(crate::model::Permission {
                        id: perm_id,
                        title: title.clone(),
                        answers: answers.clone(),
                        chosen: Some(allow_name),
                        tool: tool.clone(),
                    }));
                    thread.invalidate_transcript();
                    thread.send(Command::Answer { id: perm_id, answer: Some(allow_id) });
                    true
                } else {
                    false
                }
            }
        } else {
            false
        };
        if current && matches!(event, Event::Ask { .. }) {
            self.focus_ask = true;
        }
        let asking = if auto_answered {
            None
        } else {
            match &event {
                Event::Permission { title, .. } => Some((
                    crate::settings::NotificationKind::Attention,
                    format!("Needs permission: {title}"),
                )),
                Event::Ask { message, questions, .. } => Some((
                    crate::settings::NotificationKind::Attention,
                    Some(message.as_str())
                        .filter(|m| !m.trim().is_empty())
                        .or_else(|| {
                            questions
                                .first()
                                .and_then(|q| q.prompt.as_deref().or(q.title.as_deref()))
                        })
                        .map_or("Has a question for you".into(), |m| format!("Asks: {m}")),
                )),
                _ => None,
            }
        };
        if !auto_answered {
            thread.apply(event);
        }
        if is_ready {
            Self::sync_thread_work_mode(thread);
        }
        let next_queued_turn_block = finished_turn_block.and_then(|finished_tb| {
            thread
                .active_turn_start()
                .filter(|next_tb| *next_tb != finished_tb)
        });
        // A turn that finishes out of sight waits to be read.
        let ended = was_busy && matches!(thread.state, ThreadState::Done | ThreadState::Failed);
        if ended && !seen {
            thread.unread = true;
        }
        // A finished/failed turn or a question/permission for the user triggers its channel.
        let note = asking
            .or_else(|| {
                ended.then(|| {
                    let kind = if thread.state == ThreadState::Failed {
                        crate::settings::NotificationKind::Error
                    } else {
                        crate::settings::NotificationKind::Done
                    };
                    (kind, thread.ending_summary())
                })
            })
            .map(|(kind, body)| (kind, thread.title.to_string(), body));
        if let Some((kind, title, body)) = note {
            let project_name = self
                .projects
                .iter()
                .find(|p| p.threads.iter().any(|t| t.id == id))
                .map_or(String::new(), |p| p.name.clone());
            self.dispatch_notification(id, kind, title, &project_name, body, seen, cx);
        }
        // A mission waiting on turns counts this one; an empty mailbox may get one.
        if ended {
            self.mission_turn_ended(cx);
        }
        if let Some(spec) = antigravity_turn_end {
            self.refresh_antigravity_usage_for(spec, cx);
        }
        if let Some(turn_block) = finished_turn_block {
            let turn_meta = self
                .projects
                .iter()
                .flat_map(|p| &p.threads)
                .find(|t| t.id == id)
                .map(|t| {
                    let pre_sha = self
                        .turn_checkpoints
                        .get(&(id, turn_block))
                        .cloned()
                        .or_else(|| {
                            t.turn_checkpoints
                                .iter()
                                .rev()
                                .find(|(idx, _)| *idx == turn_block)
                                .map(|(_, sha)| sha.clone())
                        });
                    (pre_sha, t.worktrees.clone())
                });
            if let Some((pre_sha, worktrees)) = turn_meta
                && let Some(root) = self
                    .projects
                    .iter()
                    .find(|p| p.threads.iter().any(|t| t.id == id))
                    .and_then(|p| resolve_active_roots(p.roots(), Some(&worktrees)).into_iter().next())
            {
                cx.spawn(async move |this, cx| {
                    let computed = cx
                        .background_executor()
                        .spawn(async move {
                            let post_sha = crate::git::create_tree_checkpoint(&root).ok()?;
                            let files = if let Some(pre) = &pre_sha {
                                crate::git::diff_tree_numstat(&root, pre, &post_sha)
                                    .unwrap_or_default()
                                    .into_iter()
                                    .map(|(path, adds, dels)| crate::model::TurnFileStat {
                                        path,
                                        adds,
                                        dels,
                                    })
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            Some((pre_sha, post_sha, files))
                        })
                        .await;
                    let Some((pre_sha, post_sha, files)) = computed else {
                        return;
                    };
                    let _ = this.update(cx, |s, cx| {
                        let Some(t) = s
                            .projects
                            .iter_mut()
                            .flat_map(|p| &mut p.threads)
                            .find(|t| t.id == id)
                        else {
                            return;
                        };
                        let mut changed = false;
                        let mut verify_files: Option<Vec<PathBuf>> = None;
                        if pre_sha.is_some()
                            && matches!(t.blocks.get(turn_block), Some(Block::User(_)))
                        {
                            let total_edits: u64 = files.iter().map(|f| f.adds + f.dels).sum();
                            if s.settings.shadow_verifier
                                && total_edits > 0
                                && t.state == ThreadState::Done
                            {
                                verify_files = Some(files.iter().map(|f| f.path.clone()).collect());
                            }
                            let summary = crate::model::TurnDiffSummary {
                                turn_block,
                                pre_tree: pre_sha,
                                post_tree: Some(post_sha.clone()),
                                files,
                            };
                            if let Some(slot) =
                                t.turn_diffs.iter_mut().find(|d| d.turn_block == turn_block)
                            {
                                *slot = summary;
                            } else {
                                t.turn_diffs.push(summary);
                            }
                            t.invalidate_transcript();
                            changed = true;
                        }
                        if let Some(next_tb) = next_queued_turn_block
                            && matches!(t.blocks.get(next_tb), Some(Block::User(_)))
                            && !s.turn_checkpoints.contains_key(&(id, next_tb))
                        {
                            s.turn_checkpoints.insert((id, next_tb), post_sha.clone());
                            t.turn_checkpoints.push((next_tb, post_sha));
                            changed = true;
                        }
                        if changed {
                            s.save_soon(cx);
                            cx.notify();
                        }
                        if let Some(touched) = verify_files {
                            s.run_shadow_verifier_for_thread(id, touched, cx);
                        }
                    });
                })
                .detach();
            }
        }
        let token_cap = self.settings.effective_auto_handoff_tokens();
        let Some(thread) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) else {
            return;
        };
        if thread.is_pinned()
            && thread
                .context_handoff_limit(token_cap)
                .is_some_and(|(used, _, limit)| used >= limit)
        {
            thread.pinned_at = None;
        }
        if failed_to_open && let Some(problem) = &mut thread.problem {
            let name = self.settings.agents.get(thread.agent).map_or("the agent", |a| a.name.as_str());
            problem.push_str(&format!("\nCheck that {name} is installed and signed in, then send your message again."));
        }
        if ended {
            let succeeded = thread.state == ThreadState::Done;
            self.handle_pipeline_turn_done(id, succeeded, cx);
        }
        let Some(thread) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) else {
            return;
        };
        if thread.switch_due()
            && let Some((project, index)) = self.projects.iter().enumerate().find_map(|(p, project)| {
                project.threads.iter().position(|t| t.id == id).map(|i| (p, i))
            })
        {
            self.advance_switch(project, index, cx);
        } else if ended && current {
            self.maybe_auto_handoff(id, cx);
        }
        if self.pending_roots_reconnect.contains(&id)
            && let Some((project, index)) = self.projects.iter().enumerate().find_map(|(p, project)| {
                project.threads.iter().position(|t| t.id == id).map(|i| (p, i))
            })
            && !self.projects[project].threads[index].is_active()
        {
            self.pending_roots_reconnect.remove(&id);
            if self.projects[project].threads[index]
                .session
                .as_ref()
                .is_some_and(|s| s.generation == generation)
            {
                self.connect(project, index, cx);
            }
        }
        // Follow new output only while pinned, so scrolling back to read isn't
        // undone by the next chunk, nor by a drag on the scrollbar.
        if current && self.follow && self.holding_transcript.is_none() {
            self.transcript.scroll_to_bottom();
        }
        self.save_soon(cx);
        cx.notify();
    }
    pub(super) fn refresh_agent_auth(&mut self) {
        self.agent_auth = self.settings.agents.iter().map(crate::settings::AgentSpec::auth_status).collect();
    }

    pub(super) fn agent_auth(&self, index: usize) -> agent::AuthStatus {
        self.agent_auth
            .get(index)
            .copied()
            .unwrap_or(agent::AuthStatus::Unknown)
    }

    /// Set the default and switch the current blank thread to that agent.
    fn set_agent(&mut self, agent: usize, cx: &mut Context<Self>) {
        self.refresh_agent_auth();
        if self.agent_auth(agent) == agent::AuthStatus::SignedOut {
            return;
        }
        self.settings.agent = agent;
        let _ = self.settings.save();
        let (project, index) = (self.project, self.thread);
        let replace_agent = self
            .current_thread()
            .is_some_and(|thread| thread.blocks.is_empty() && thread.agent != agent);
        if replace_agent {
            self.reset_skill_measurement();
        }
        if replace_agent && let Some(thread) = self.current_thread_mut() {
            thread.agent = agent;
            // Drop all session state owned by the previous agent so its session id
            // and model/effort picks never bleed into the newly selected provider.
            thread.session_id = None;
            thread.settings.clear();
            thread.picks.clear();
            thread.defaults.clear();
            thread.commands.clear();
            thread.usage = None;
            thread.cost = None;
            thread.invalidate_context_audit();
            self.connect(project, index, cx);
        }
        cx.notify();
    }

    /// Hand a started thread to another agent at once. The divider it leaves
    /// offers Undo until the next message is sent, so there is no dialog.
    /// During a turn the switch waits for the turn to end.
    fn request_agent_switch(&mut self, agent: usize, _window: &mut Window, cx: &mut Context<Self>) {
        self.request_agent_switch_with(agent, false, cx);
    }

    /// Like `request_agent_switch`; with `note`, the current agent first
    /// writes a note for the next one, which goes in place of the digest.
    fn request_agent_switch_with(&mut self, agent: usize, note: bool, cx: &mut Context<Self>) {
        self.refresh_agent_auth();
        let Some(thread) = self.current_thread() else {
            return;
        };
        if thread.blocks.is_empty() {
            self.set_agent(agent, cx);
            return;
        }
        if thread.unloaded
            || thread.agent == agent
            || self.agent_auth(agent) == agent::AuthStatus::SignedOut
        {
            return;
        }
        let Some(to) = self.settings.agents.get(agent).map(|spec| spec.name.clone()) else {
            return;
        };
        let (project, index) = (self.project, self.thread);
        if !note && thread.can_hand_off() {
            self.hand_off_now(project, index, agent, None, cx);
            return;
        }
        // Wait for the running turn, or ask for the note first.
        let needs_session = thread.session.is_none();
        let thread = &mut self.projects[project].threads[index];
        thread.switch = Some(crate::model::PendingSwitch {
            agent,
            to,
            fresh_thread: false,
            note: if note { crate::model::NoteStage::Wanted } else { crate::model::NoteStage::None },
        });
        if note && thread.can_hand_off() {
            if needs_session {
                self.connect(project, index, cx);
            }
            self.advance_switch(project, index, cx);
        }
        cx.notify();
    }

    /// Drop the current thread's pending switch. A note already being
    /// written finishes as an ordinary turn.
    fn cancel_agent_switch(&mut self, cx: &mut Context<Self>) {
        if let Some(thread) = self.current_thread_mut()
            && thread.switch.take().is_some()
        {
            thread.submit_queued();
            cx.notify();
        }
    }

    /// Take a pending switch one step on, once the turn it waits for is over:
    /// ask for the note, or hand off.
    fn advance_switch(&mut self, project: usize, index: usize, cx: &mut Context<Self>) {
        let thread = &mut self.projects[project].threads[index];
        if !thread.switch_due() {
            return;
        }
        let Some(switch) = thread.switch.as_mut() else { return };
        match switch.note {
            crate::model::NoteStage::Wanted => {
                let start = if switch.fresh_thread {
                    thread.request_fresh_note()
                } else {
                    let to = switch.to.clone();
                    thread.request_note(&to)
                };
                if let Some(switch) = thread.switch.as_mut() {
                    switch.note = crate::model::NoteStage::Writing(start);
                }
            }
            stage => {
                let (agent, to, fresh_thread) = (switch.agent, switch.to.clone(), switch.fresh_thread);
                let note = match stage {
                    crate::model::NoteStage::Writing(start) => thread.take_note(start),
                    _ => None,
                };
                let had_note = note.is_some();
                thread.switch = None;
                if fresh_thread {
                    self.hand_off_to_fresh_thread_now(project, index, note, had_note, cx);
                } else {
                    // The agent list may have changed since the switch was asked for.
                    let same = self.settings.agents.get(agent).is_some_and(|spec| spec.name == to);
                    if same && self.agent_auth(agent) != agent::AuthStatus::SignedOut {
                        self.hand_off_now(project, index, agent, note, cx);
                    } else {
                        self.projects[project].threads[index].submit_queued();
                    }
                }
            }
        }
        self.save_soon(cx);
        cx.notify();
    }

    fn hand_off_now(&mut self, project: usize, index: usize, agent: usize, note: Option<String>, cx: &mut Context<Self>) {
        let thread = &self.projects[project].threads[index];
        let leaving_picks = thread.current_picks();
        let Some(from) = self.settings.agents.get(thread.agent).map(|spec| spec.name.clone()) else {
            return;
        };
        let Some(target) = self.settings.agents.get(agent).map(|spec| spec.name.clone()) else {
            return;
        };
        if !leaving_picks.is_empty() {
            self.settings.agent_picks.insert(from.clone(), leaving_picks);
        }
        let picks = self.settings.agent_picks.get(&target).cloned().unwrap_or_default();
        let thread = &mut self.projects[project].threads[index];
        if thread.hand_off_with(agent, &from, &target, picks, note) {
            let _ = self.settings.save();
            self.reset_skill_measurement();
            self.connect(project, index, cx);
            self.save_soon(cx);
            cx.notify();
        }
    }

    /// Give the current thread back to the agent it was just handed from,
    /// with the session it left, while nothing has been said since.
    fn undo_agent_switch(&mut self, cx: &mut Context<Self>) {
        let Some(from) = self.current_thread().and_then(Thread::undoable_hand_off) else {
            return;
        };
        let Some(agent) = self.settings.agents.iter().position(|spec| spec.name == from) else {
            return;
        };
        let (project, index) = (self.project, self.thread);
        let thread = &mut self.projects[project].threads[index];
        if thread.undo_hand_off(agent) {
            self.reset_skill_measurement();
            self.connect(project, index, cx);
            self.save_soon(cx);
            cx.notify();
        }
    }
    /// Edit a queued message in place. It is held back from sending meanwhile.
    fn edit_queued(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.close_queued_edit(false, false, window, cx);
        let Some(thread) = self.current_thread_mut() else { return };
        let thread_id = thread.id;
        let Some(text) = thread.begin_edit_queued(id) else { return };
        let editor = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .auto_grow(1, 8)
                .default_value(text)
        });
        let watched = editor.clone();
        cx.subscribe_in(
            &editor,
            window,
            move |s, _, event: &gpui_component::input::InputEvent, window, cx| {
                if matches!(event, gpui_component::input::InputEvent::Blur)
                    && s.queue_edit
                        .as_ref()
                        .is_some_and(|(_, editing_id, active)| *editing_id == id && *active == watched)
                {
                    s.close_queued_edit(false, false, window, cx);
                }
            },
        )
        .detach();
        editor.update(cx, |input, cx| input.focus(window, cx));
        self.queue_edit = Some((thread_id, id, editor));
        cx.notify();
    }

    /// Close the queued-message editor, keeping its text when `save`.
    fn finish_queued_edit(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_queued_edit(save, true, window, cx);
    }

    fn close_queued_edit(
        &mut self,
        save: bool,
        focus_composer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((thread, id, editor)) = self.queue_edit.take() else { return };
        let text = save.then(|| editor.read(cx).value().to_string());
        if let Some(t) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == thread) {
            t.finish_edit_queued(id, text);
        }
        if focus_composer {
            self.composer.update(cx, |input, cx| input.focus(window, cx));
        }
        self.save_soon(cx);
        cx.notify();
    }

    fn remove_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.queue_edit.as_ref().is_some_and(|(_, editing, _)| *editing == id) {
            self.queue_edit = None;
        }
        if let Some(thread) = self.current_thread_mut() {
            thread.remove_queued(id);
        }
        cx.notify();
    }

    /// Move a queued message by `offset` places, or to the front with `None`.
    fn shift_queued(&mut self, id: u64, offset: Option<isize>, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread_mut() else { return };
        let Some(from) = thread.queued.iter().position(|m| m.id == id) else { return };
        let to = match offset {
            None => 0,
            Some(offset) if offset > 0 => from + offset as usize + 1,
            Some(offset) => from.saturating_sub(offset.unsigned_abs()),
        };
        thread.move_queued(id, to);
        cx.notify();
    }

    /// Drop a dragged queued message onto another one: it takes that place.
    fn drop_queued(&mut self, id: u64, onto: u64, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread_mut() else { return };
        let position = |id| thread.queued.iter().position(|m| m.id == id);
        let (Some(from), Some(target)) = (position(id), position(onto)) else { return };
        thread.move_queued(id, if from < target { target + 1 } else { target });
        cx.notify();
    }

    fn steer_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some((thread_id, editing_id, _)) = self.queue_edit.take()
            && editing_id != id
            && let Some(t) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == thread_id)
        {
            t.finish_edit_queued(editing_id, None);
        }
        if let Some(thread) = self.current_thread_mut()
            && thread.steer_queued(id)
        {
            self.follow = true;
            self.transcript.scroll_to_bottom();
            self.save_soon(cx);
            cx.notify();
        }
    }

    fn interrupt_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some((thread_id, editing_id, _)) = self.queue_edit.take()
            && editing_id != id
            && let Some(t) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == thread_id)
        {
            t.finish_edit_queued(editing_id, None);
        }
        if let Some(thread) = self.current_thread_mut()
            && thread.interrupt_queued(id)
        {
            self.follow = true;
            self.transcript.scroll_to_bottom();
            self.save_soon(cx);
            cx.notify();
        }
    }

    /// Change a session setting (model, effort, mode) on the live session.
    fn set_setting(&mut self, setting: String, choice: String, cx: &mut Context<Self>) {
        // A paired probe must not publish after the selected model/effort has changed.
        self.reset_skill_measurement();
        let mut remembered = None;
        if let Some(thread) = self.current_thread_mut() {
            // Show the pick at once; the agent's reply settles what it really is.
            if let Some(s) = thread.settings.iter_mut().find(|s| s.id == setting) {
                s.current = choice.clone();
            }
            thread.send(Command::Set { setting, choice });
            remembered = Some((thread.agent, thread.current_picks()));
        }
        // Remember the pick for this agent, for the next thread handed to it.
        if let Some((agent, picks)) = remembered
            && !picks.is_empty()
            && let Some(name) = self.settings.agents.get(agent).map(|spec| spec.name.clone())
        {
            self.settings.agent_picks.insert(name, picks);
            let _ = self.settings.save();
        }
        self.save_soon(cx);
        cx.notify();
    }
    fn answer(&mut self, id: u64, answer: Option<(String, String)>, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread_mut() else {
            return;
        };
        for block in &mut thread.blocks {
            if let Block::Permission(p) = block
                && p.id == id
            {
                p.chosen = Some(answer.as_ref().map_or("Dismissed".into(), |(_, name)| name.clone()));
            }
        }
        thread.invalidate_transcript();
        thread.send(Command::Answer { id, answer: answer.map(|(id, _)| id) });
        thread.resume_from_wait();
        let cleared = (!thread.awaiting_user()).then_some(thread.id);
        if let Some(tid) = cleared {
            self.clear_thread_attention(tid);
        }
        cx.notify();
    }

    /// Enable Allow all for the active thread and approve every pending permission card.
    pub(super) fn allow_all_for_thread(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread_mut() else {
            return;
        };
        if thread.work_mode == crate::model::WorkMode::Plan {
            let pending_ro: HashMap<u64, bool> = thread
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Permission(p) if p.chosen.is_none() => Some((
                        p.id,
                        thread
                            .tool_kind(&p.tool)
                            .is_some_and(crate::agent::Kind::is_read_only),
                    )),
                    _ => None,
                })
                .collect();
            let mut responses = Vec::new();
            let mut blocked_any = false;
            for block in &mut thread.blocks {
                if let Block::Permission(p) = block
                    && p.chosen.is_none()
                {
                    let read_only = pending_ro.get(&p.id).copied().unwrap_or(false);
                    if read_only && let Some(allow) = p.answers.iter().find(|a| a.allow) {
                        p.chosen = Some(allow.name.clone());
                        responses.push((p.id, Some(allow.id.clone())));
                    } else {
                        let deny = p.answers.iter().find(|a| !a.allow);
                        p.chosen = Some(
                            deny.map(|a| a.name.clone())
                                .unwrap_or_else(|| "Blocked (Plan)".into()),
                        );
                        responses.push((p.id, deny.map(|a| a.id.clone())));
                        blocked_any = true;
                    }
                }
            }
            for (id, answer) in responses {
                thread.send(Command::Answer { id, answer });
            }
            if blocked_any {
                thread.blocks.push(Block::Notice(
                    "Blocked mutating tool in Plan mode (press Tab for Build).".into(),
                ));
            }
            thread.invalidate_transcript();
            thread.resume_from_wait();
            let cleared = (!thread.awaiting_user()).then_some(thread.id);
            if let Some(tid) = cleared {
                self.clear_thread_attention(tid);
            }
            cx.notify();
            return;
        }
        thread.allow_all_permissions = true;
        let mut to_send = Vec::new();
        for block in &mut thread.blocks {
            if let Block::Permission(p) = block
                && p.chosen.is_none()
                && let Some(allow) = p.answers.iter().find(|a| a.allow)
            {
                p.chosen = Some(allow.name.clone());
                to_send.push((p.id, allow.id.clone()));
            }
        }
        for (id, answer_id) in to_send {
            thread.send(Command::Answer { id, answer: Some(answer_id) });
        }
        thread.invalidate_transcript();
        thread.resume_from_wait();
        let cleared = (!thread.awaiting_user()).then_some(thread.id);
        if let Some(tid) = cleared {
            self.clear_thread_attention(tid);
        }
        cx.notify();
    }

    /// Turn off Allow all for the active thread so future prompts ask again.
    pub(super) fn disable_allow_all_for_thread(&mut self, cx: &mut Context<Self>) {
        if let Some(thread) = self.current_thread_mut() {
            thread.allow_all_permissions = false;
            cx.notify();
        }
    }

    /// Answer the earliest pending permission card via keyboard shortcut (`Enter`/`Y` or `N`/`Esc`).
    fn answer_first_permission(&mut self, allow: bool, cx: &mut Context<Self>) {
        let Some(pending) = self
            .current_thread()
            .and_then(Thread::first_pending_permission)
        else {
            return;
        };
        let id = pending.id;
        let choice = if allow {
            pending
                .answers
                .iter()
                .find(|a| a.allow)
                .map(|a| (a.id.clone(), a.name.clone()))
        } else {
            pending
                .answers
                .iter()
                .find(|a| !a.allow)
                .map(|a| (a.id.clone(), a.name.clone()))
        };
        if allow && choice.is_none() {
            return;
        }
        self.answer(id, choice, cx);
    }
    /// Pick or unpick one choice of a question the agent asked.
    fn pick(&mut self, ask: u64, field: String, value: String, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread_mut() else { return };
        let id = thread.id;
        for block in &mut thread.blocks {
            if let Block::Ask(a) = block
                && a.id == ask
                && a.outcome.is_none()
            {
                a.toggle(&field, &value);
            }
        }
        self.ask_errors.remove(&(id, ask));
        cx.notify();
    }
    /// Send the answers to a set of questions, or with `skip`, decline them.
    fn reply(&mut self, ask: u64, skip: bool, cx: &mut Context<Self>) {
        let Some(id) = self.current_thread().map(|t| t.id) else { return };
        let typed: HashMap<String, String> = self
            .ask_inputs
            .iter()
            .filter(|((t, a, _), _)| *t == id && *a == ask)
            .map(|((_, _, field), input)| (field.clone(), input.read(cx).value().to_string()))
            .collect();
        let Some(thread) = self.current_thread_mut() else { return };
        let Some(a) = thread.blocks.iter_mut().find_map(|b| match b {
            Block::Ask(a) if a.id == ask && a.outcome.is_none() => Some(a),
            _ => None,
        }) else {
            return;
        };
        let replies = if skip {
            None
        } else {
            match a.replies(|field| typed.get(field).cloned().unwrap_or_default()) {
                Ok(replies) => Some(replies),
                Err(error) => {
                    self.ask_errors.insert((id, ask), error);
                    cx.notify();
                    return;
                }
            }
        };
        a.outcome = Some(match &replies {
            Some(replies) => crate::model::AskOutcome::Answered(a.shown(replies)),
            None => crate::model::AskOutcome::Skipped,
        });
        thread.send(Command::Reply { id: ask, replies });
        thread.resume_from_wait();
        if !thread.awaiting_user() {
            self.clear_thread_attention(id);
        }
        self.ask_errors.remove(&(id, ask));
        self.ask_inputs.retain(|(t, a, _), _| !(*t == id && *a == ask));
        self.save_soon(cx);
        cx.notify();
    }
    /// The showing thread's first unanswered set of questions, which takes keys.
    fn waiting_ask(&self) -> Option<(usize, &crate::model::Ask)> {
        let thread = self.current_thread()?;
        thread.blocks.iter().find_map(|b| match b {
            Block::Ask(a) if a.outcome.is_none() => Some((thread.id, a)),
            _ => None,
        })
    }
    /// Where the keys are in the waiting card, made to fit it: question and choice.
    fn ask_position(&self) -> Option<(usize, u64, usize, usize)> {
        let (thread, ask) = self.waiting_ask()?;
        if ask.questions.is_empty() {
            return None;
        }
        let (question, choice) = match self.ask_cursor {
            Some((t, a, q, c)) if t == thread && a == ask.id && q < ask.questions.len() => (q, c),
            _ => (0, 0),
        };
        let choice = choice.min(choice_count(&ask.questions[question].kind).saturating_sub(1));
        Some((thread, ask.id, question, choice))
    }
    /// Put the cursor on the question it's at: its picked choice, or its first,
    /// or for a typed answer, its input.
    fn ask_cursor_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, question, _)) = self.ask_position() else { return };
        let Some((_, ask)) = self.waiting_ask() else { return };
        let q = &ask.questions[question];
        let picked = ask.picks.get(&q.field).and_then(|p| p.first()).cloned();
        let values = choice_values(&q.kind);
        let choice = picked.and_then(|p| values.iter().position(|v| *v == p)).unwrap_or(0);
        let field = q.field.clone();
        self.ask_cursor = Some((thread, id, question, choice));
        self.focus_ask_cursor(&field, window, cx);
    }
    /// Give the keys to the cursor's question: its input when it's typed, else the card.
    fn focus_ask_cursor(&mut self, field: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, _, _)) = self.ask_cursor else { return };
        match self.ask_inputs.get(&(thread, id, field.to_string())) {
            Some(input) => input.update(cx, |i, cx| i.focus(window, cx)),
            None => self.ask_focus.focus(window),
        }
        cx.notify();
    }
    /// The question whose input has the keys, if one does.
    fn ask_input_focused(&self, window: &Window, cx: &App) -> Option<usize> {
        let (thread, ask) = self.waiting_ask()?;
        ask.questions.iter().position(|q| {
            self.ask_inputs.get(&(thread, ask.id, q.field.clone())).is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window))
        })
    }
    /// Arrows: the next or previous choice, on into the questions around it.
    fn ask_step(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Arrows inside a typed answer stay the input's.
        if !self.ask_focus.is_focused(window) {
            cx.propagate();
            return;
        }
        let Some((thread, id, question, choice)) = self.ask_position() else { return };
        let Some((_, ask)) = self.waiting_ask() else { return };
        // Every place the cursor can be, in order: each choice, and each input.
        let places: Vec<(usize, usize)> = ask
            .questions
            .iter()
            .enumerate()
            .flat_map(|(q, question)| (0..choice_count(&question.kind).max(1)).map(move |c| (q, c)))
            .collect();
        let at = places.iter().position(|p| *p == (question, choice)).unwrap_or(0);
        let to = if down { (at + 1).min(places.len() - 1) } else { at.saturating_sub(1) };
        let (question, choice) = places[to];
        let field = ask.questions[question].field.clone();
        self.ask_cursor = Some((thread, id, question, choice));
        self.focus_ask_cursor(&field, window, cx);
    }
    /// Tab: the next or previous question.
    fn ask_jump(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, question, _)) = self.ask_position() else { return };
        let count = self.waiting_ask().map_or(0, |(_, a)| a.questions.len());
        let question = self.ask_input_focused(window, cx).unwrap_or(question);
        let next = if forward { (question + 1) % count } else { (question + count - 1) % count };
        self.ask_cursor = Some((thread, id, next, 0));
        self.ask_cursor_start(window, cx);
    }
    /// Space or Enter: pick the choice under the cursor.
    fn ask_pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ask_focus.is_focused(window) {
            cx.propagate();
            return;
        }
        let Some((_, id, question, choice)) = self.ask_position() else { return };
        let Some((_, ask)) = self.waiting_ask() else { return };
        let q = &ask.questions[question];
        let Some(value) = choice_values(&q.kind).get(choice).cloned() else { return };
        let field = q.field.clone();
        self.pick(id, field, value, cx);
    }
    /// ⌘ Enter or Escape: send the answers, or skip; then back to the composer.
    fn ask_finish(&mut self, skip: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, id, _, _)) = self.ask_position() else { return };
        self.reply(id, skip, cx);
        if self.waiting_ask().is_none_or(|(_, a)| a.id != id) {
            self.ask_cursor = None;
            match self.waiting_ask().map(|(t, a)| (t, a.id)) {
                Some((thread, next)) => {
                    self.ask_cursor = Some((thread, next, 0, 0));
                    self.ask_cursor_start(window, cx);
                }
                None => self.composer.update(cx, |c, cx| c.focus(window, cx)),
            }
        }
    }
    /// Give each text field of the showing thread's waiting questions an input,
    /// and let go of those whose questions are settled.
    fn prepare_ask_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread() else { return };
        let id = thread.id;
        let mut wanted = Vec::new();
        for block in &thread.blocks {
            if let Block::Ask(a) = block
                && a.outcome.is_none()
            {
                for q in &a.questions {
                    if matches!(q.kind, agent::QuestionKind::Text | agent::QuestionKind::Number { .. }) {
                        wanted.push((a.id, q.field.clone(), q.prompt.clone()));
                    }
                }
            }
        }
        self.ask_inputs.retain(|(t, a, f), _| *t != id || wanted.iter().any(|(w, g, _)| w == a && g == f));
        for (ask, field, prompt) in wanted {
            let key = (id, ask, field);
            if self.ask_inputs.contains_key(&key) {
                continue;
            }
            let placeholder = prompt.unwrap_or_else(|| "Type an answer…".into());
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            cx.subscribe_in(&input, window, move |s, _, e: &gpui_component::input::InputEvent, window, cx| {
                if let gpui_component::input::InputEvent::PressEnter { .. } = e {
                    s.reply(ask, false, cx);
                    if s.waiting_ask().is_none_or(|(_, a)| a.id != ask) {
                        s.ask_cursor = None;
                        s.composer.update(cx, |c, cx| c.focus(window, cx));
                    }
                }
            })
            .detach();
            self.ask_inputs.insert(key, input);
        }
    }
    fn kill_process_and_group(proc: &mut std::process::Child) {
        #[cfg(unix)]
        {
            let pid = proc.id();
            if pid > 0 && pid <= i32::MAX as u32 {
                unsafe extern "C" {
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                unsafe {
                    let _ = kill(-(pid as i32), 9);
                }
            }
        }
        let _ = proc.kill();
    }

    fn kill_child_process(
        child: &std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>>,
    ) {
        if let Ok(mut guard) = child.lock()
            && let Some(proc) = guard.as_mut()
        {
            Self::kill_process_and_group(proc);
        }
    }

    fn cancel_running_shells_for_thread(&mut self, thread_id: usize, cx: &mut Context<Self>) {
        self.kill_thread_shells(thread_id);
        if let Some(t) = self
            .projects
            .iter_mut()
            .flat_map(|p| &mut p.threads)
            .find(|t| t.id == thread_id)
        {
            let mut stopped_shell = false;
            for block in &mut t.blocks {
                if let Block::Shell(exec) = block
                    && exec.running
                {
                    exec.running = false;
                    stopped_shell = true;
                }
            }
            if stopped_shell {
                t.invalidate_transcript();
                self.save_soon(cx);
            }
        }
        cx.notify();
    }

    fn kill_thread_shells(&mut self, thread_id: usize) {
        let ids: Vec<u64> = self
            .running_shells
            .iter()
            .filter(|(_, s)| s.thread_id == thread_id)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(shell) = self.running_shells.remove(&id) {
                shell
                    .cancelled
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                Self::kill_child_process(&shell.child);
            }
        }
    }

    fn kill_all_running_shells(&mut self) {
        for (_, shell) in self.running_shells.drain() {
            shell
                .cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
            Self::kill_child_process(&shell.child);
        }
    }

    fn sync_thread_work_mode(thread: &mut Thread) {
        let is_plan = thread.work_mode == crate::model::WorkMode::Plan;
        thread.send(Command::SetPlanMode(is_plan));
        let Some(mode_idx) = thread
            .settings
            .iter()
            .position(|s| s.role == crate::agent::Role::Mode)
        else {
            return;
        };
        let setting_id = thread.settings[mode_idx].id.clone();
        let current = thread.settings[mode_idx].current.clone();
        let plan_choice_id = thread.settings[mode_idx]
            .choices
            .iter()
            .find(|c| {
                c.id.eq_ignore_ascii_case("plan") || c.name.eq_ignore_ascii_case("plan")
            })
            .map(|c| c.id.clone());
        let target_id = if is_plan {
            let is_already_plan = plan_choice_id.as_deref() == Some(current.as_str())
                || current.eq_ignore_ascii_case("plan");
            if !is_already_plan && !current.is_empty() {
                thread.build_mode_choice = Some(current.clone());
            }
            plan_choice_id
        } else {
            let saved = thread.build_mode_choice.take();
            saved
                .filter(|id| {
                    thread.settings[mode_idx]
                        .choices
                        .iter()
                        .any(|c| c.id == *id)
                })
                .or_else(|| {
                    thread.settings[mode_idx]
                        .choices
                        .iter()
                        .find(|c| {
                            !c.id.eq_ignore_ascii_case("plan")
                                && !c.name.eq_ignore_ascii_case("plan")
                        })
                        .map(|c| c.id.clone())
                })
        };
        if let Some(choice) = target_id
            && current != choice
        {
            thread.settings[mode_idx].current = choice.clone();
            thread.send(Command::Set {
                setting: setting_id,
                choice,
            });
        }
    }

    pub(super) fn toggle_work_mode(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread_mut() else {
            return;
        };
        thread.work_mode = match thread.work_mode {
            crate::model::WorkMode::Build => crate::model::WorkMode::Plan,
            crate::model::WorkMode::Plan => crate::model::WorkMode::Build,
        };
        Self::sync_thread_work_mode(thread);
        self.save_soon(cx);
        cx.notify();
    }

    fn format_unconsumed_shell_outputs(thread: &Thread) -> String {
        let outputs = thread.unconsumed_shell_outputs();
        if outputs.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        for (idx, exec) in outputs.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            let code = exec
                .exit_code
                .map_or_else(|| "none".to_string(), |c| c.to_string());
            let cmd_escaped = exec.command.replace('"', "&quot;");
            out.push_str(&format!(
                "<shell_output command=\"{cmd_escaped}\" exit_code=\"{code}\">\n{}\n</shell_output>",
                exec.output.trim_end()
            ));
        }
        out
    }

    pub(super) fn submit_shell_command(
        &mut self,
        raw_text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cmd_str) = composer_keys::extract_shell_command(&raw_text)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            self.composer.update(cx, |input, cx| input.focus(window, cx));
            return;
        };
        let cwd = self.active_roots().into_iter().next().unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
        });
        let shell_id = self.next_shell_id;
        self.next_shell_id = self.next_shell_id.saturating_add(1);
        let Some(thread) = self.current_thread_mut() else {
            return;
        };
        let thread_id = thread.id;
        thread.blocks.push(Block::Shell(crate::model::ShellExecution {
            id: shell_id,
            command: cmd_str.clone(),
            cwd: cwd.clone(),
            output: String::new(),
            exit_code: None,
            running: true,
            attached_to_agent: true,
            consumed: false,
            at: crate::model::now_ms(),
        }));
        self.composer.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        prune_file_mentions(&mut self.file_mentions.borrow_mut());
        self.composer_images.clear();
        self.active = 0;
        self.follow = true;
        self.transcript.scroll_to_bottom();
        self.save_soon(cx);
        cx.notify();

        let child_slot: std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.running_shells.insert(
            shell_id,
            RunningShell {
                thread_id,
                child: child_slot.clone(),
                cancelled: cancelled.clone(),
            },
        );

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    run_bounded_shell_command(&cmd_str, &cwd, &child_slot, &cancelled)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.running_shells.remove(&shell_id);
                if let Some(t) = s
                    .projects
                    .iter_mut()
                    .flat_map(|p| &mut p.threads)
                    .find(|t| t.id == thread_id)
                {
                    let (output, exit_code) = result;
                    for block in &mut t.blocks {
                        if let Block::Shell(exec) = block
                            && exec.id == shell_id
                        {
                            exec.output = output;
                            exec.exit_code = exit_code;
                            exec.running = false;
                            break;
                        }
                    }
                    t.invalidate_transcript();
                    s.save_soon(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn revert_to_turn(
        &mut self,
        turn_block: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project;
        let thread_idx = self.thread;
        if let (Some(store), Some(t)) = (
            &self.store,
            self.projects[project].threads.get_mut(thread_idx),
        ) && t.unloaded
        {
            store.load_blocks(t);
        }
        let Some(t) = self.projects[project].threads.get(thread_idx) else {
            return;
        };
        if t.state.busy() || !matches!(t.blocks.get(turn_block), Some(Block::User(_))) {
            return;
        }
        let thread_id = t.id;
        self.shadow_results.remove(&thread_id);
        let gen_entry = self.shadow_gen.entry(thread_id).or_insert(0);
        *gen_entry = gen_entry.wrapping_add(1);
        let pre_sha = self
            .turn_checkpoints
            .get(&(thread_id, turn_block))
            .cloned()
            .or_else(|| {
                t.turn_checkpoints
                    .iter()
                    .rev()
                    .find(|(idx, _)| *idx == turn_block)
                    .map(|(_, sha)| sha.clone())
            });
        let root = self.active_roots().into_iter().next();

        let shell_ids_to_kill: Vec<u64> = self
            .running_shells
            .iter()
            .filter(|(_, s)| s.thread_id == thread_id)
            .map(|(id, _)| *id)
            .collect();
        for sid in shell_ids_to_kill {
            let truncated_away = self.projects[project].threads[thread_idx].blocks[turn_block..]
                .iter()
                .any(|b| matches!(b, Block::Shell(exec) if exec.id == sid));
            if truncated_away && let Some(shell) = self.running_shells.remove(&sid) {
                shell
                    .cancelled
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                Self::kill_child_process(&shell.child);
            }
        }

        let Some(thread) = self.projects[project].threads.get_mut(thread_idx) else {
            return;
        };
        let Some(prompt_text) = thread.truncate_to_turn(turn_block) else {
            return;
        };
        thread.session = None;
        self.live.retain(|&live_id| live_id != thread_id);
        self.turn_checkpoints
            .retain(|(tid, idx), _| *tid != thread_id || *idx < turn_block);
        take_matching_handoff_seed(&mut self.pending_handoff_seed, thread_id);

        self.composer.update(cx, |input, cx| {
            input.set_value(prompt_text, window, cx);
            input.focus(window, cx);
        });

        if let (Some(pre_sha), Some(root)) = (pre_sha, root) {
            self.next_revert_id = self.next_revert_id.wrapping_add(1);
            let revert_id = self.next_revert_id;
            self.reverting_restores.insert(revert_id, root.clone());
            cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        crate::git::restore_tree_checkpoint_clean(&root, &pre_sha)
                    })
                    .await;
                let _ = this.update(cx, |s, cx| {
                    s.reverting_restores.remove(&revert_id);
                    if let Err(err) = res
                        && let Some(t) = s
                            .projects
                            .iter_mut()
                            .flat_map(|p| &mut p.threads)
                            .find(|t| t.id == thread_id)
                    {
                        t.blocks.push(Block::Notice(
                            format!("Git revert warning: {err}").into(),
                        ));
                        t.invalidate_transcript();
                    }
                    let mut remaining = Vec::new();
                    let mut ready = Vec::new();
                    for item in s.deferred_checkpoints.drain(..) {
                        let busy = s
                            .reverting_restores
                            .values()
                            .any(|r| r == &item.root || same_folder(r, &item.root));
                        if busy {
                            remaining.push(item);
                        } else {
                            ready.push(item);
                        }
                    }
                    s.deferred_checkpoints = remaining;
                    for item in ready {
                        if s.pending_checkpoints
                            .get(&item.thread_id)
                            .is_some_and(|p| p.generation == item.generation)
                        {
                            s.spawn_pre_turn_checkpoint(
                                item.thread_id,
                                item.generation,
                                item.root,
                                item.shown,
                                item.text,
                                cx,
                            );
                        }
                    }
                    s.refresh_git(cx);
                    s.refresh_listings(cx);
                    s.save_soon(cx);
                    cx.notify();
                });
            })
            .detach();
        } else if let Some(thread) = self.projects[project].threads.get_mut(thread_idx) {
            thread.blocks.push(Block::Notice(
                "Messages reverted; no git checkpoint was recorded for this turn.".into(),
            ));
            thread.invalidate_transcript();
        }
        self.save_soon(cx);
        cx.notify();
    }

    pub(super) fn fork_from_turn(
        &mut self,
        turn_block: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project;
        let thread_idx = self.thread;
        if let (Some(store), Some(t)) = (
            &self.store,
            self.projects[project].threads.get_mut(thread_idx),
        ) && t.unloaded
        {
            store.load_blocks(t);
        }
        let Some(source) = self.projects[project].threads.get(thread_idx) else {
            return;
        };
        let agent_name = self
            .settings
            .agents
            .get(source.agent)
            .map_or("Assistant", |a| a.name.as_str());
        let new_id = self.next_thread + 1;
        let base_title = source.title.trim();
        let fork_title: SharedString = if base_title.is_empty() {
            "Forked thread".into()
        } else {
            format!("{base_title} (fork)").into()
        };
        let Some(forked) = source.fork_snapshot(turn_block, new_id, fork_title, agent_name) else {
            return;
        };
        self.next_thread = new_id;
        for (idx, sha) in &forked.turn_checkpoints {
            self.turn_checkpoints.insert((forked.id, *idx), sha.clone());
        }
        let max_shell = forked
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Shell(s) => Some(s.id),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        self.next_shell_id = self.next_shell_id.max(max_shell.saturating_add(1));
        self.projects[project].threads.insert(0, forked);
        self.select_thread(0, cx);
        self.active = 0;
        self.composer.update(cx, |input, cx| input.focus(window, cx));
        self.save_soon(cx);
        cx.notify();
    }

    pub(super) fn open_turn_diff(&mut self, turn_block: usize, cx: &mut Context<Self>) {
        self.open_turn_diff_panel(cx);
        let root = self.active_roots().into_iter().next();
        let first_path = self
            .current_thread()
            .and_then(|t| t.diff_summary_for_turn(turn_block))
            .and_then(|s| s.files.into_iter().next())
            .map(|f| {
                if f.path.is_absolute() {
                    f.path
                } else if let Some(root) = &root {
                    root.join(f.path)
                } else {
                    f.path
                }
            });
        if let Some(abs_path) = first_path {
            let dirty_unstaged = self
                .git_snapshots
                .values()
                .filter_map(|r| r.as_ref().ok())
                .any(|s| {
                    s.entries.iter().any(|e| {
                        let p = s.root.join(&e.path);
                        (p == abs_path || same_folder(&p, &abs_path)) && e.unstaged()
                    })
                });
            let kind = if dirty_unstaged {
                TabKind::GitDiff(abs_path, false)
            } else {
                TabKind::Diff(abs_path)
            };
            self.open(kind, cx);
        }
    }

    fn attach_pending_thread_context(thread: &mut Thread, text: String) -> String {
        let mut prefix = String::new();
        if let Some(fork_ctx) = thread.pending_fork_context.take()
            && !fork_ctx.trim().is_empty()
        {
            prefix.push_str(&fork_ctx);
            prefix.push_str("\n\n");
        }
        let shell_ctx = Self::format_unconsumed_shell_outputs(thread);
        if !shell_ctx.is_empty() {
            prefix.push_str(&shell_ctx);
            prefix.push_str("\n\n");
            thread.mark_shell_outputs_consumed();
        }
        if prefix.is_empty() {
            text
        } else {
            format!("{prefix}{text}")
        }
    }

    fn spawn_pre_turn_checkpoint(
        &mut self,
        thread_id: usize,
        generation: u64,
        root: PathBuf,
        shown: String,
        text: String,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let sha = cx
                .background_executor()
                .spawn(async move { crate::git::create_tree_checkpoint(&root) })
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(pending) = s.pending_checkpoints.get(&thread_id) else {
                    return;
                };
                if pending.generation != generation {
                    return;
                }
                s.pending_checkpoints.remove(&thread_id);
                let Some(t) = s
                    .projects
                    .iter_mut()
                    .flat_map(|p| &mut p.threads)
                    .find(|t| t.id == thread_id)
                else {
                    return;
                };
                let held_queued = std::mem::take(&mut t.queued);
                t.state = ThreadState::Idle;
                let block_idx = t.blocks.len();
                if let Ok(sha) = sha {
                    s.turn_checkpoints.insert((thread_id, block_idx), sha.clone());
                    t.turn_checkpoints.push((block_idx, sha));
                }
                let final_text = Self::attach_pending_thread_context(t, text);
                t.submit(shown, final_text, false);
                t.queued.extend(held_queued);
                s.save_soon(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(thread) = self.current_thread() {
            let thread_id = thread.id;
            thread.send(Command::Cancel);
            self.kill_thread_shells(thread_id);
            self.deferred_checkpoints.retain(|d| d.thread_id != thread_id);
            if let Some(pending) = self.pending_checkpoints.remove(&thread_id)
                && let Some(t) = self.current_thread_mut()
            {
                t.blocks.push(Block::User(crate::model::Message::now(pending.shown)));
                t.notice("Stopped");
                t.state = ThreadState::Idle;
                self.save_soon(cx);
            }
            if let Some(t) = self.current_thread_mut() {
                let mut changed = false;
                let mut dismissed_ids = Vec::new();
                for block in &mut t.blocks {
                    match block {
                        Block::Permission(p) if p.chosen.is_none() => {
                            p.chosen = Some("Dismissed".into());
                            dismissed_ids.push(p.id);
                            changed = true;
                        }
                        Block::Shell(exec) if exec.running => {
                            exec.running = false;
                            changed = true;
                        }
                        _ => {}
                    }
                }
                for perm_id in dismissed_ids {
                    t.send(Command::Answer { id: perm_id, answer: None });
                }
                let clear_attention = if changed {
                    t.resume_from_wait();
                    t.invalidate_transcript();
                    !t.awaiting_user()
                } else {
                    false
                };
                if changed {
                    if clear_attention {
                        self.clear_thread_attention(thread_id);
                    }
                    self.save_soon(cx);
                }
            }
        }
        cx.notify();
    }
    /// Send the composer's text. Desktop's primary action queues active turns;
    /// explicit steering has its own action so it cannot happen by accident.
    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_composer(false, window, cx);
    }

    fn steer_now(&mut self, _: &SteerNow, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_composer(true, window, cx);
    }

    fn submit_composer(&mut self, steer_now: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_queued_edit(false, false, window, cx);
        self.activate_pending_draft(window, cx);
        let draft = self.composer.read(cx).value();
        if composer_keys::is_shell_input(&draft) {
            self.submit_shell_command(draft.to_string(), window, cx);
            return;
        }
        let mentions = self.file_mentions.borrow();
        let title = chat::replace_file_mentions(draft.trim(), &mentions, chat::Mentions::Names);
        let shown = chat::replace_file_mentions(draft.trim(), &mentions, chat::Mentions::Chips);
        let text = chat::replace_file_mentions(draft.trim(), &mentions, chat::Mentions::Paths);
        drop(mentions);
        let images = self.composer_images.clone();
        let (project, index) = (self.project, self.thread);
        let Some(thread) = self.current_thread() else {
            return;
        };
        // Command-Enter sends normally when no turn is running.
        let steer_now = steer_now && thread.state.busy();
        // Pressing Enter on an empty composer while a permission card waits approves it.
        if !steer_now
            && text.is_empty()
            && images.is_empty()
            && thread.first_pending_permission().is_some()
        {
            self.answer_first_permission(true, cx);
            return;
        }
        // Nothing typed on a cut-off thread: pick it back up.
        let (title, shown, text) = if !steer_now && text.is_empty() && images.is_empty() && thread.interrupted() {
            (title, "Continue".to_string(), "Continue where you left off.".to_string())
        } else {
            chat::format_submitted_message(&title, &shown, &text, &images)
        };
        if text.is_empty() {
            self.composer.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        let trimmed_cmd = text.trim();
        if !steer_now && trimmed_cmd == "/purge" {
            self.clear_composer_after_command(window, cx);
            self.purge_dead_context(cx);
            return;
        }
        if !steer_now
            && let Some(goal) = trimmed_cmd
                .strip_prefix("/scout ")
                .map(str::trim)
                .filter(|g| !g.is_empty())
        {
            let goal = goal.to_string();
            self.clear_composer_after_command(window, cx);
            self.start_scout_to_surgeon(goal, cx);
            return;
        }
        if !steer_now
            && let Some(goal) = trimmed_cmd
                .strip_prefix("/race ")
                .map(str::trim)
                .filter(|g| !g.is_empty())
        {
            let goal = goal.to_string();
            self.clear_composer_after_command(window, cx);
            self.start_worktree_race(goal, cx);
            return;
        }
        let text = crate::canvas::expand_command(&text).unwrap_or(text);
        let token_cap = self.settings.effective_auto_handoff_tokens();
        let handoff = (!steer_now && self.settings.auto_handoff_enabled())
            .then(|| {
                if thread.blocks.is_empty() || thread.unloaded || !thread.can_hand_off() {
                    return None;
                }
                let (used, win_size, limit) = thread.context_handoff_limit(token_cap)?;
                (used >= limit).then(|| {
                    (
                        self.build_handoff_digest(thread),
                        used,
                        win_size,
                        thread.agent,
                        thread.disabled_skills.clone(),
                        thread.current_picks(),
                    )
                })
            })
            .flatten();
        let (project, index, text) =
            if let Some((digest, used, win_size, agent, disabled_skills, picks)) = handoff {
                if let Some(thread) = self.current_thread_mut() {
                    Self::record_context_limit_notice(thread, used, win_size);
                }
                let fresh_index = self.prepare_fresh_thread(
                    project,
                    agent,
                    disabled_skills,
                    Some(picks),
                    true,
                    cx,
                );
                self.select_thread(fresh_index, cx);
                self.activate_pending_draft(window, cx);
                let combined = format!("{digest}\n\nNext task:\n{text}");
                (self.project, self.thread, combined)
            } else if let Some(current_id) = self.current_thread().map(|t| t.id)
                && let Some(digest) =
                    take_matching_handoff_seed(&mut self.pending_handoff_seed, current_id)
                && !digest.trim().is_empty()
            {
                (project, index, format!("{digest}\n\nNext task:\n{text}"))
            } else {
                (project, index, text)
            };
        let thread = &self.projects[project].threads[index];
        let preflight_block = if !cfg!(test) && !steer_now && self.settings.surgical_preflight {
            let roots = self.projects[project].roots();
            resolve_active_roots(roots, Some(&thread.worktrees))
                .into_iter()
                .next()
                .and_then(|root| {
                    let lsp_diags = self.servers.error_diagnostics_for_root(&root);
                    let dev_crash = self
                        .dev_servers
                        .live_crashes
                        .get(&root)
                        .map(|c| c.trace_excerpt.as_str());
                    crate::context_pack::surgical_preflight(
                        &root,
                        &text,
                        &lsp_diags,
                        dev_crash,
                    )
                })
        } else {
            None
        };
        let (thread_id, session_open) = (thread.id, thread.session.is_some());
        self.shadow_results.remove(&thread_id);
        let gen_entry = self.shadow_gen.entry(thread_id).or_insert(0);
        *gen_entry = gen_entry.wrapping_add(1);
        let text = if let Some(preflight) = preflight_block {
            if session_open {
                format!("{preflight}\n\n{text}")
            } else {
                self.pending_surgical_preflight.insert(thread_id, preflight);
                text
            }
        } else {
            text
        };
        let thread = &self.projects[project].threads[index];
        if thread.blocks.is_empty() && thread.problem.is_none() {
            let from = self.anchors.borrow().get("composer-box").copied();
            self.composer_motion.capture(from);
        }
        if thread.session.is_none() {
            self.connect(project, index, cx);
        }
        let text = if let Some(preflight) = self.pending_surgical_preflight.remove(&thread_id) {
            format!("{preflight}\n\n{text}")
        } else {
            text
        };
        let thread = &mut self.projects[project].threads[index];
        if !steer_now && !thread.blocks.iter().any(|b| matches!(b, Block::User(_))) {
            thread.title = title.lines().next().unwrap_or_default().to_string().into();
        }
        let thread_id = thread.id;
        let should_checkpoint_before_prompt = !steer_now && !thread.state.busy();
        let root_for_checkpoint = if should_checkpoint_before_prompt {
            let roots = self.projects[project].roots();
            resolve_active_roots(roots, Some(&self.projects[project].threads[index].worktrees))
                .into_iter()
                .next()
        } else {
            None
        };
        if let Some(root) = root_for_checkpoint {
            self.next_checkpoint_generation = self.next_checkpoint_generation.wrapping_add(1);
            let generation = self.next_checkpoint_generation;
            self.pending_checkpoints.insert(
                thread_id,
                PendingCheckpoint {
                    generation,
                    shown: shown.clone().into(),
                },
            );
            let thread = &mut self.projects[project].threads[index];
            thread.state = ThreadState::Running;
            thread.problem = None;
            thread.invalidate_transcript();
            let restore_busy = self
                .reverting_restores
                .values()
                .any(|r| r == &root || same_folder(r, &root));
            if restore_busy {
                self.deferred_checkpoints.push(DeferredCheckpoint {
                    thread_id,
                    generation,
                    root,
                    shown,
                    text,
                });
            } else {
                self.spawn_pre_turn_checkpoint(thread_id, generation, root, shown, text, cx);
            }
        } else {
            let thread = &mut self.projects[project].threads[index];
            let final_text = Self::attach_pending_thread_context(thread, text);
            if steer_now {
                if thread.can_steer_now() {
                    let _ = thread.steer_now(shown, final_text);
                } else if thread.can_interrupt_now() {
                    let _ = thread.interrupt_now(shown, final_text);
                } else {
                    thread.queue_steer(shown, final_text);
                }
            } else {
                thread.submit(shown, final_text, false);
            }
        }
        // `set_value` retains input history; cap mention metadata to the 32 most
        // recent entries so long threads stay bounded while preserving recent undo.
        self.composer.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        prune_file_mentions(&mut self.file_mentions.borrow_mut());
        self.composer_images.clear();
        self.active = 0;
        self.follow = true;
        self.transcript.scroll_to_bottom();
        self.save_soon(cx);
        cx.notify();
    }

    fn clear_composer_after_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        prune_file_mentions(&mut self.file_mentions.borrow_mut());
        self.composer_images.clear();
        cx.notify();
    }

    pub(super) fn run_shadow_verifier(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread() else {
            return;
        };
        let thread_id = thread.id;
        let touched = thread
            .turn_diffs
            .last()
            .map(|d| d.files.iter().map(|f| f.path.clone()).collect())
            .unwrap_or_default();
        self.run_shadow_verifier_for_thread(thread_id, touched, cx);
    }

    fn run_shadow_verifier_for_thread(
        &mut self,
        thread_id: usize,
        touched_files: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self
            .projects
            .iter()
            .find_map(|p| {
                p.threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .and_then(|t| resolve_active_roots(p.roots(), Some(&t.worktrees)).into_iter().next())
            })
        else {
            return;
        };
        let lsp_errors = self.servers.error_lines_for_root(&root);
        let dev_crash = self
            .dev_servers
            .live_crashes
            .get(&root)
            .map(|c| c.trace_excerpt.clone());
        let generation = {
            let entry = self.shadow_gen.entry(thread_id).or_insert(0);
            *entry = entry.wrapping_add(1);
            *entry
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    crate::shadow_verifier::verify_project_sync(
                        &root,
                        &touched_files,
                        &lsp_errors,
                        dev_crash.as_deref(),
                    )
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.shadow_gen.get(&thread_id).copied() == Some(generation) {
                    s.shadow_results.insert(thread_id, result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn apply_shadow_fix(
        &mut self,
        repair_prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if repair_prompt.trim().is_empty() {
            return;
        }
        let (project, index) = (self.project, self.thread);
        let Some(thread_id) = self
            .projects
            .get(project)
            .and_then(|p| p.threads.get(index))
            .map(|t| t.id)
        else {
            return;
        };
        self.shadow_results.remove(&thread_id);
        let gen_entry = self.shadow_gen.entry(thread_id).or_insert(0);
        *gen_entry = gen_entry.wrapping_add(1);
        self.send_prompt_on_thread(project, index, "Auto-Fix".to_string(), repair_prompt, cx);
        self.composer.update(cx, |input, cx| input.focus(window, cx));
    }

    pub(super) fn purge_dead_context(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread() else {
            return;
        };
        if thread.state.busy() {
            if let Some(t) = self.current_thread_mut() {
                t.blocks.push(Block::Notice(
                    "Wait for the current turn to finish before running /purge.".to_string(),
                ));
                t.invalidate_transcript();
            }
            cx.notify();
            return;
        }
        let project = self.project;
        let root = resolve_active_roots(self.current_project().roots(), Some(&thread.worktrees))
            .into_iter()
            .next();
        let lsp_errors = root
            .as_deref()
            .map(|r| self.servers.error_lines_for_root(r))
            .unwrap_or_default();
        let thread_id = thread.id;
        let agent = thread.agent;
        let last_user = thread.blocks.iter().rev().find_map(|b| match b {
            Block::User(msg) if !msg.text.trim().is_empty() => Some(msg.clone()),
            _ => None,
        });
        let last_reply = thread.blocks.iter().rev().find_map(|b| match b {
            Block::Text(text) if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        });
        let plan = thread.plan.clone();
        let disabled_skills = thread.disabled_skills.clone();
        let picks = thread.current_picks();
        cx.spawn(async move |this, cx| {
            let brief = cx
                .background_executor()
                .spawn(async move {
                    let mut snapshot = Thread::new(thread_id, agent);
                    if let Some(msg) = last_user {
                        snapshot.blocks.push(Block::User(msg));
                    }
                    if let Some(reply) = last_reply {
                        snapshot.blocks.push(Block::Text(reply));
                    }
                    snapshot.plan = plan;
                    crate::context_gc::build_clean_handoff_brief(
                        &snapshot,
                        root.as_deref(),
                        &lsp_errors,
                    )
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.projects.get(project).is_none() {
                    return;
                }
                let fresh_index = s.prepare_fresh_thread(
                    project,
                    agent,
                    disabled_skills,
                    Some(picks),
                    true,
                    cx,
                );
                s.select_thread(fresh_index, cx);
                if let Some(fresh) = s
                    .projects
                    .get_mut(project)
                    .and_then(|p| p.threads.get_mut(fresh_index))
                {
                    fresh
                        .blocks
                        .push(Block::Notice("Purged dead context into a clean session".to_string()));
                    if !brief.trim().is_empty() {
                        fresh.pending_fork_context = Some(brief);
                    }
                    fresh.invalidate_transcript();
                }
                s.save_soon(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn send_prompt_on_thread(
        &mut self,
        project: usize,
        index: usize,
        shown: String,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self
            .projects
            .get(project)
            .and_then(|p| p.threads.get(index))
        else {
            return;
        };
        let thread_id = thread.id;
        self.shadow_results.remove(&thread_id);
        let gen_entry = self.shadow_gen.entry(thread_id).or_insert(0);
        *gen_entry = gen_entry.wrapping_add(1);
        if thread.session.is_none() {
            self.connect(project, index, cx);
        }
        let text = if let Some(preflight) = self.pending_surgical_preflight.remove(&thread_id) {
            format!("{preflight}\n\n{text}")
        } else {
            text
        };
        let Some(thread) = self
            .projects
            .get_mut(project)
            .and_then(|p| p.threads.get_mut(index))
        else {
            return;
        };
        if !thread.blocks.iter().any(|b| matches!(b, Block::User(_))) {
            thread.title = shown.lines().next().unwrap_or_default().to_string().into();
        }
        let should_checkpoint_before_prompt = !thread.state.busy();
        let root_for_checkpoint = if should_checkpoint_before_prompt {
            let roots = self.projects[project].roots();
            resolve_active_roots(roots, Some(&self.projects[project].threads[index].worktrees))
                .into_iter()
                .next()
        } else {
            None
        };
        if let Some(root) = root_for_checkpoint {
            self.next_checkpoint_generation = self.next_checkpoint_generation.wrapping_add(1);
            let generation = self.next_checkpoint_generation;
            self.pending_checkpoints.insert(
                thread_id,
                PendingCheckpoint {
                    generation,
                    shown: shown.clone().into(),
                },
            );
            let thread = &mut self.projects[project].threads[index];
            thread.state = ThreadState::Running;
            thread.problem = None;
            thread.invalidate_transcript();
            let restore_busy = self
                .reverting_restores
                .values()
                .any(|r| r == &root || same_folder(r, &root));
            if restore_busy {
                self.deferred_checkpoints.push(DeferredCheckpoint {
                    thread_id,
                    generation,
                    root,
                    shown,
                    text,
                });
            } else {
                self.spawn_pre_turn_checkpoint(thread_id, generation, root, shown, text, cx);
            }
        } else {
            let thread = &mut self.projects[project].threads[index];
            let final_text = Self::attach_pending_thread_context(thread, text);
            thread.submit(shown, final_text, false);
        }
        self.active = 0;
        self.follow = true;
        self.transcript.scroll_to_bottom();
        self.save_soon(cx);
        cx.notify();
    }

    fn start_scout_to_surgeon(&mut self, goal: String, cx: &mut Context<Self>) {
        let (project, index) = (self.project, self.thread);
        let Some(thread) = self.current_thread() else {
            return;
        };
        if thread.state.busy() {
            if let Some(t) = self.current_thread_mut() {
                t.blocks.push(Block::Notice(
                    "Wait for the current turn to finish before running /scout.".to_string(),
                ));
                t.invalidate_transcript();
            }
            cx.notify();
            return;
        }
        let thread_id = thread.id;
        let root = resolve_active_roots(self.current_project().roots(), Some(&thread.worktrees))
            .into_iter()
            .next();
        let scout_prompt = crate::pipeline::build_scout_prompt(&goal, root.as_deref());
        self.pending_surgeon.insert(thread_id, goal.clone());
        self.send_prompt_on_thread(project, index, format!("Scout: {goal}"), scout_prompt, cx);
    }

    fn start_worktree_race(&mut self, goal: String, cx: &mut Context<Self>) {
        let project = self.project;
        let Some(origin) = self.current_thread() else {
            return;
        };
        if origin.state.busy() {
            if let Some(t) = self.current_thread_mut() {
                t.blocks.push(Block::Notice(
                    "Wait for the current turn to finish before running /race.".to_string(),
                ));
                t.invalidate_transcript();
            }
            cx.notify();
            return;
        }
        let origin_thread_id = origin.id;
        let agent = origin.agent;
        let disabled_skills = origin.disabled_skills.clone();
        let picks = origin.current_picks();
        let Some(root) = resolve_active_roots(self.current_project().roots(), Some(&origin.worktrees))
            .into_iter()
            .next()
        else {
            if let Some(t) = self.current_thread_mut() {
                t.blocks.push(Block::Notice(
                    "Worktree race requires a project repository folder.".to_string(),
                ));
                t.invalidate_transcript();
            }
            cx.notify();
            return;
        };

        let race_id = format!("race-{}-{}", crate::model::now_ms(), self.next_thread + 1);
        cx.spawn(async move |this, cx| {
            let root_for_bg = root.clone();
            let res = cx
                .background_executor()
                .spawn(async move { crate::pipeline::create_race_worktrees(&root_for_bg, &race_id) })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.projects.get(project).is_none() {
                    return;
                }
                let (wt_a, wt_b) = match res {
                    Ok(pair) => pair,
                    Err(err) => {
                        if let Some(t) = s
                            .projects
                            .get_mut(project)
                            .and_then(|p| p.threads.iter_mut().find(|t| t.id == origin_thread_id))
                        {
                            t.blocks.push(Block::Notice(format!("Worktree race failed: {err}")));
                            t.invalidate_transcript();
                        }
                        cx.notify();
                        return;
                    }
                };

                let idx_a = s.prepare_fresh_thread(
                    project,
                    agent,
                    disabled_skills.clone(),
                    Some(picks.clone()),
                    false,
                    cx,
                );
                s.projects[project].threads[idx_a]
                    .worktrees
                    .insert(root.clone(), wt_a.clone());
                let thread_a_id = s.projects[project].threads[idx_a].id;

                let idx_b = s.prepare_fresh_thread(
                    project,
                    agent,
                    disabled_skills,
                    Some(picks),
                    false,
                    cx,
                );
                s.projects[project].threads[idx_b]
                    .worktrees
                    .insert(root.clone(), wt_b.clone());
                let thread_b_id = s.projects[project].threads[idx_b].id;

                if let Some(origin_mut) = s
                    .projects
                    .get_mut(project)
                    .and_then(|p| p.threads.iter_mut().find(|t| t.id == origin_thread_id))
                {
                    origin_mut.blocks.push(Block::Notice(format!(
                        "Started Worktree A/B Race for: {goal}"
                    )));
                    origin_mut.invalidate_transcript();
                }

                s.pending_race = Some(WorktreeRaceState {
                    project,
                    origin_thread_id,
                    root,
                    goal: goal.clone(),
                    thread_a_id,
                    thread_b_id,
                    wt_a,
                    wt_b,
                    done_a: false,
                    done_b: false,
                });

                let pos_a = s.projects[project]
                    .threads
                    .iter()
                    .position(|t| t.id == thread_a_id);
                let pos_b = s.projects[project]
                    .threads
                    .iter()
                    .position(|t| t.id == thread_b_id);
                if let Some(i) = pos_a {
                    s.send_prompt_on_thread(project, i, format!("Race A: {goal}"), goal.clone(), cx);
                }
                if let Some(i) = pos_b {
                    s.send_prompt_on_thread(project, i, format!("Race B: {goal}"), goal, cx);
                }
            });
        })
        .detach();
    }

    fn handle_pipeline_turn_done(&mut self, thread_id: usize, succeeded: bool, cx: &mut Context<Self>) {
        if let Some(original_goal) = self.pending_surgeon.remove(&thread_id)
            && succeeded
        {
            let loc = self.projects.iter().enumerate().find_map(|(p_idx, p)| {
                p.threads.iter().enumerate().find_map(|(t_idx, t)| {
                    if t.id == thread_id {
                        let reply = t
                            .blocks
                            .iter()
                            .rev()
                            .find_map(|b| match b {
                                Block::Text(s) if !s.trim().is_empty() => Some(s.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        Some((p_idx, t_idx, reply))
                    } else {
                        None
                    }
                })
            });
            if let Some((p_idx, t_idx, scout_reply)) = loc
                && !scout_reply.trim().is_empty()
            {
                let surgeon_prompt =
                    crate::pipeline::build_surgeon_prompt(&original_goal, &scout_reply);
                self.send_prompt_on_thread(
                    p_idx,
                    t_idx,
                    format!("Surgeon: {original_goal}"),
                    surgeon_prompt,
                    cx,
                );
            }
        }

        let race_ready = if let Some(race) = self.pending_race.as_mut() {
            if race.thread_a_id == thread_id {
                race.done_a = true;
            }
            if race.thread_b_id == thread_id {
                race.done_b = true;
            }
            race.done_a && race.done_b
        } else {
            false
        };
        if race_ready && let Some(race) = self.pending_race.take() {
            self.finish_worktree_race(race, cx);
        }
    }

    fn finish_worktree_race(&mut self, race: WorktreeRaceState, cx: &mut Context<Self>) {
        fn count_diff_lines(wt: &Path) -> usize {
            let tracked: usize = std::process::Command::new("git")
                .args(["diff", "--numstat", "HEAD"])
                .current_dir(wt)
                .output()
                .ok()
                .map(|out| {
                    String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .filter_map(|line| {
                            let mut parts = line.split_whitespace();
                            let adds = parts.next()?.parse::<usize>().ok()?;
                            let dels = parts.next()?.parse::<usize>().ok()?;
                            Some(adds + dels)
                        })
                        .sum()
                })
                .unwrap_or(0);
            let untracked: usize = std::process::Command::new("git")
                .args(["ls-files", "--others", "--exclude-standard"])
                .current_dir(wt)
                .output()
                .ok()
                .map(|out| {
                    String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .filter(|rel| !rel.is_empty())
                        .map(|rel| {
                            std::fs::read_to_string(wt.join(rel))
                                .map(|s| s.lines().count().max(1))
                                .unwrap_or(1)
                        })
                        .sum()
                })
                .unwrap_or(0);
            tracked + untracked
        }

        cx.spawn(async move |this, cx| {
            let notice = cx
                .background_executor()
                .spawn(async move {
                    let verify_a =
                        crate::shadow_verifier::verify_project_sync(&race.wt_a, &[], &[], None);
                    let verify_b =
                        crate::shadow_verifier::verify_project_sync(&race.wt_b, &[], &[], None);
                    let diff_a = count_diff_lines(&race.wt_a);
                    let diff_b = count_diff_lines(&race.wt_b);
                    let score_a = crate::pipeline::score_race_candidate(
                        "A",
                        race.wt_a.clone(),
                        &verify_a,
                        diff_a,
                    );
                    let score_b = crate::pipeline::score_race_candidate(
                        "B",
                        race.wt_b.clone(),
                        &verify_b,
                        diff_b,
                    );
                    let winner = crate::pipeline::pick_race_winner(&score_a, &score_b);
                    let notice = format!(
                        "Worktree Race finished for \"{}\": Winner is Candidate {} (passed: {}, errors: {}, diff lines: {}) at {}",
                        race.goal,
                        winner.label,
                        winner.passed,
                        winner.error_count,
                        winner.diff_lines,
                        winner.worktree.display()
                    );
                    crate::pipeline::cleanup_race_worktrees(&race.root, &race.wt_a, &race.wt_b);
                    notice
                })
                .await;

            let _ = this.update(cx, |s, cx| {
                if let Some(t) = s
                    .projects
                    .get_mut(race.project)
                    .and_then(|p| p.threads.iter_mut().find(|t| t.id == race.origin_thread_id))
                {
                    t.blocks.push(Block::Notice(notice));
                    t.invalidate_transcript();
                    s.save_soon(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ── Tabs and panels ─────────────────────────────────────────────────────

    /// Focus the tab showing `kind`, opening one beside the chat if needed.
    fn open(&mut self, kind: TabKind, cx: &mut Context<Self>) {
        if let TabKind::Terminal(cwd) = &kind
            && !self
                .terminals
                .contains_key(&TerminalKey::Folder(cwd.clone()))
        {
            let view = terminal::TerminalView::new(cwd.clone(), cx)
                .map_err(|e| SharedString::from(e.to_string()));
            if let Ok(view) = &view {
                self.attach_terminal_send_to_chat(view, cx);
            }
            self.terminals
                .insert(TerminalKey::Folder(cwd.clone()), view);
        }
        if let TabKind::TerminalSession { id, cwd } = &kind
            && !self
                .terminals
                .contains_key(&TerminalKey::Session(*id, cwd.clone()))
        {
            let view = terminal::TerminalView::new(cwd.clone(), cx)
                .map_err(|e| SharedString::from(e.to_string()));
            if let Ok(view) = &view {
                self.attach_terminal_send_to_chat(view, cx);
            }
            self.terminals
                .insert(TerminalKey::Session(*id, cwd.clone()), view);
        }
        if let TabKind::File(path) = &kind {
            if let Some(media) = media::kind(path) {
                // Kept so the tab counts as open, but never read as text.
                self.files.insert(path.clone(), Err("This file isn't text.".into()));
                self.open_media(path.clone(), media, cx);
            } else {
                self.files.insert(path.clone(), read_lines(path));
                self.file_scroll.entry(path.clone()).or_default();
                self.load_file_git(path.clone(), cx);
            }
        }
        // A diff's file goes to its server too, so its lines can be looked up.
        if let TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) = &kind {
            let path = path.clone();
            self.lsp_open(&path, cx);
        }
        self.active = match self.tabs.iter().position(|t| t.kind == kind) {
            Some(i) => i,
            None => {
                self.tabs.push(Tab { id: self.next_tab, kind, pinned: false });
                self.next_tab += 1;
                self.tabs.len() - 1
            }
        };
        self.refresh_git(cx);
        self.focus_terminal(cx);
        cx.notify();
    }
    /// Read an open file's gutter marks and blame off the main thread.
    pub(super) fn load_file_git(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let read = path.clone();
            let info = cx.background_executor().spawn(async move { crate::git::file_info(&read) }).await;
            let _ = this.update(cx, |s, cx| {
                // The tab may have closed meanwhile.
                if !s.files.contains_key(&path) {
                    return;
                }
                match info {
                    Some(info) => s.file_git.insert(path, Rc::new(info)),
                    None => s.file_git.remove(&path),
                };
                cx.notify();
            });
        })
        .detach();
    }
    /// Open `path` in a tab and, given 1-based `lines`, scroll them into view
    /// and light them up for a moment.
    pub(super) fn open_at(&mut self, path: PathBuf, lines: Option<(usize, usize)>, cx: &mut Context<Self>) {
        self.open(TabKind::File(path.clone()), cx);
        let Some((first, last)) = lines else { return };
        let Some(Ok(file)) = self.files.get(&path) else { return };
        let Some(end) = file.lines.len().checked_sub(1) else { return };
        let first = first.saturating_sub(1).min(end);
        let last = last.saturating_sub(1).clamp(first, end);
        if let Some(scroll) = self.file_scroll.get(&path) {
            scroll.scroll_to_item(first, ScrollStrategy::Center);
        }
        self.flash = Some(Flash { path, rows: first..=last, at: std::time::Instant::now() });
        cx.notify();
    }
    fn attach_terminal_send_to_chat(
        &self,
        view: &Entity<terminal::TerminalView>,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        view.update(cx, |tv, _| {
            tv.set_send_to_chat(move |captured, window, cx| {
                let _ = weak.update(cx, |s, cx| {
                    s.insert_terminal_capture_in_composer(&captured, window, cx);
                });
            });
        });
    }

    fn insert_terminal_capture_in_composer(
        &mut self,
        captured: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if captured.trim().is_empty() {
            return;
        }
        let chat_visible = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.kind == TabKind::Chat)
            || self.split_tab.as_ref() == Some(&TabKind::Chat);
        if !chat_visible {
            self.active = 0;
        }
        self.activate_pending_draft(window, cx);
        let block = mentions::code_block("", captured);
        self.composer.update(cx, |input, cx| {
            let existing = input.value().to_string();
            let updated = if existing.trim().is_empty() {
                format!("{block}\n")
            } else if existing.ends_with('\n') {
                format!("{existing}\n{block}\n")
            } else {
                format!("{existing}\n\n{block}\n")
            };
            input.set_value(updated, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn focus_terminal(&self, cx: &mut Context<Self>) {
        let key = match &self.tabs[self.active].kind {
            TabKind::Terminal(cwd) => Some(TerminalKey::Folder(cwd.clone())),
            TabKind::TerminalSession { id, cwd } => Some(TerminalKey::Session(*id, cwd.clone())),
            TabKind::LoginTerminal { id, .. } => Some(TerminalKey::Login(*id)),
            _ => None,
        };
        if let Some(key) = key
            && let Some(Ok(terminal)) = self.terminals.get(&key)
        {
            terminal.update(cx, |s, cx| {
                s.request_focus = true;
                cx.notify();
            });
        }
    }
    fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on_terminal = matches!(
            self.tabs.get(self.active).map(|t| &t.kind),
            Some(TabKind::Terminal(_) | TabKind::TerminalSession { .. } | TabKind::LoginTerminal { .. })
        );
        if on_terminal {
            let active = self.active;
            self.close(active, cx);
            if let Some(prev_id) = self.pre_terminal_tab.take()
                && let Some(idx) = self.tabs.iter().position(|t| t.id == prev_id)
            {
                self.active = idx;
            }
            if matches!(self.tabs.get(self.active).map(|t| &t.kind), Some(TabKind::Chat)) {
                self.composer.update(cx, |c, cx| c.focus(window, cx));
            }
            cx.notify();
        } else {
            self.pre_terminal_tab = self.tabs.get(self.active).map(|t| t.id);
            self.open_terminal(false, window, cx);
        }
    }

    /// Open a terminal: straight away in a single-folder project, otherwise
    /// asking which folder to start it in.
    fn open_terminal(&mut self, pointer_opened: bool, window: &mut Window, cx: &mut Context<Self>) {
        let roots = self.active_roots();
        if roots.len() < 2 {
            let cwd = roots.into_iter().next().unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into())));
            return self.open(TabKind::Terminal(cwd), cx);
        }
        let weak = cx.weak_entity();
        let build: popover::Builder = Rc::new(move |cx: &App| {
            let Some(w) = weak.upgrade() else { return Vec::new() };
            let s = w.read(cx);
            let mut entries = vec![crate::menu::Entry::Label("Open terminal in".into())];
            for root in s.active_roots() {
                let running = s
                    .terminals
                    .get(&TerminalKey::Folder(root.clone()))
                    .is_some_and(|t| t.is_ok());
                let mut item = crate::menu::Item::new(crate::model::folder_name(&root)).icon(gpui_component::IconName::Folder);
                if running {
                    item = item.detail("running");
                }
                let weak = weak.clone();
                entries.push(crate::menu::Entry::Item(item.on_click(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| s.open(TabKind::Terminal(root.clone()), cx));
                })));
            }
            entries
        });
        self.open_popover(
            pointer_opened,
            TERMINAL_BUTTON,
            Point::default(),
            Corner::TopRight,
            240.,
            None,
            build,
            window,
            cx,
        );
    }

    /// Spawn a new interactive terminal session tab in the active root (or ask
    /// which root in a multi-folder project), allowing multiple shells per folder.
    pub(super) fn new_terminal_session(&mut self, pointer_opened: bool, window: &mut Window, cx: &mut Context<Self>) {
        let roots = self.active_roots();
        if roots.len() < 2 {
            let cwd = roots
                .into_iter()
                .next()
                .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into())));
            let id = self.next_terminal_id;
            self.next_terminal_id += 1;
            return self.open(TabKind::TerminalSession { id, cwd }, cx);
        }
        let weak = cx.weak_entity();
        let build: popover::Builder = Rc::new(move |cx: &App| {
            let Some(w) = weak.upgrade() else { return Vec::new() };
            let s = w.read(cx);
            let mut entries = vec![crate::menu::Entry::Label("New terminal session in".into())];
            for root in s.active_roots() {
                let item = crate::menu::Item::new(crate::model::folder_name(&root))
                    .icon(gpui_component::IconName::Folder);
                let weak = weak.clone();
                entries.push(crate::menu::Entry::Item(item.on_click(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| {
                        let id = s.next_terminal_id;
                        s.next_terminal_id += 1;
                        s.open(TabKind::TerminalSession { id, cwd: root.clone() }, cx);
                    });
                })));
            }
            entries
        });
        self.open_popover(
            pointer_opened,
            TERMINAL_BUTTON,
            Point::default(),
            Corner::TopRight,
            240.,
            None,
            build,
            window,
            cx,
        );
    }

    /// Toggle a side-by-side split view in the center pane keeping Chat visible
    /// alongside a `File`, `Diff`, `GitDiff`, `Commits`, `Prototype`, or `Terminal` tab.
    pub(super) fn toggle_split_pane(&mut self, cx: &mut Context<Self>) {
        if self.split_tab.take().is_some() {
            cx.notify();
            return;
        }
        let active_kind = self.tabs.get(self.active).map(|t| t.kind.clone());
        match active_kind {
            Some(TabKind::Chat) => {
                if let Some(other) = self.tabs.iter().rev().find(|t| t.kind != TabKind::Chat) {
                    self.split_tab = Some(other.kind.clone());
                }
            }
            Some(_) => {
                self.split_tab = Some(TabKind::Chat);
            }
            None => {}
        }
        cx.notify();
    }

    /// Start a new thread with a dedicated git worktree checkout for isolation.
    pub(super) fn new_worktree_thread(&mut self, cx: &mut Context<Self>) {
        self.start_thread(cx);
        let Some(thread) = self.current_thread() else {
            return;
        };
        let thread_id = thread.id;
        let project_idx = self.project;
        let Some(root) = self.current_project().path.clone() else {
            return;
        };
        let parent = root.parent().unwrap_or(&root).to_path_buf();
        let wt_path = parent.join(format!("{}-wt-{thread_id}", crate::model::folder_name(&root)));
        let branch = format!("wt/thread-{thread_id}");
        let root_for_task = root.clone();
        let wt_for_task = wt_path.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    crate::git::operate(
                        &root_for_task,
                        crate::git::Operation::CreateWorktree {
                            path: wt_for_task,
                            branch,
                            new_branch: true,
                        },
                    )
                })
                .await;
            if res.is_ok() {
                let _ = this.update(cx, |s, cx| {
                    if let Some(project) = s.projects.get_mut(project_idx)
                        && let Some(thread) = project.threads.iter_mut().find(|t| t.id == thread_id)
                    {
                        thread.worktrees.insert(root, wt_path);
                    }
                    s.refresh_git(cx);
                    s.refresh_listings(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }
    /// Open a fresh, closable PTY that runs only this agent's structured login
    /// program. It deliberately never reuses a project's interactive shell.
    pub(super) fn open_agent_login(&mut self, agent: usize, cx: &mut Context<Self>) {
        let Some(spec) = self.settings.agents.get(agent).cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let path = cx
                .background_executor()
                .spawn(async { crate::agent::shell_path() })
                .await;
            let _ = this.update(cx, |s, cx| s.open_agent_login_with_path(spec, path, cx));
        })
        .detach();
    }

    fn open_agent_login_with_path(
        &mut self,
        spec: crate::settings::AgentSpec,
        path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let launch = spec.resolve_login_command(path.as_deref());
        let label = spec.name.clone();
        // Login should not inherit a project's working directory or its shell
        // state; the app's scratch folder is a neutral, writable home for it.
        let cwd = Settings::scratch();
        let id = self.next_login_terminal;
        self.next_login_terminal += 1;
        let view = launch
            .map_err(SharedString::from)
            .and_then(|(program, args)| {
                terminal::TerminalView::new_command(cwd.clone(), program, args, path, cx)
                    .map_err(|e| SharedString::from(e.to_string()))
            });
        self.terminals.insert(TerminalKey::Login(id), view);
        self.open(TabKind::LoginTerminal { id, cwd, label }, cx);
    }
    fn close(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.tabs.get(index).is_none_or(Tab::fixed) {
            return;
        }
        match &self.tabs[index].kind {
            TabKind::Terminal(cwd) => {
                self.terminals.remove(&TerminalKey::Folder(cwd.clone()));
            }
            TabKind::TerminalSession { id, cwd } => {
                self.terminals.remove(&TerminalKey::Session(*id, cwd.clone()));
            }
            TabKind::LoginTerminal { id, .. } => {
                self.terminals.remove(&TerminalKey::Login(*id));
                self.refresh_agent_auth();
            }
            _ => {}
        }
        let kind = self.tabs.remove(index).kind;
        if self.split_tab.as_ref() == Some(&kind) {
            self.split_tab = None;
        }
        if let TabKind::File(path) = &kind {
            self.files.remove(path);
            self.media.remove(path);
            self.file_scroll.remove(path);
            self.file_git.remove(path);
        }
        // Its server forgets the file once no tab shows it.
        if let TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) = &kind
            && !self.tabs.iter().any(|t| matches!(&t.kind, TabKind::File(p) | TabKind::Diff(p) | TabKind::GitDiff(p, _) if p == path))
        {
            self.lsp_close(path, cx);
        }
        if self.active >= index {
            self.active = self.active.saturating_sub(1);
        }
        cx.notify();
    }
    /// Close every tab but the one at `index` (and those that stay put), and show it.
    pub(super) fn close_others(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(keep) = self.tabs.get(index).map(|t| t.id) else { return };
        for i in (0..self.tabs.len()).rev() {
            if self.tabs[i].id != keep {
                self.close(i, cx);
            }
        }
        if let Some(i) = self.tabs.iter().position(|t| t.id == keep) {
            self.active = i;
        }
        self.focus_terminal(cx);
        cx.notify();
    }
    /// Pin or unpin the tab at `index`. Pinned tabs gather right after the chat,
    /// so cycling through tabs goes in the order they're shown.
    pub(super) fn toggle_pin(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.tabs.get(index).is_none_or(|t| t.kind == TabKind::Chat) {
            return;
        }
        let active = self.tabs.get(self.active).map(|t| t.id);
        let mut tab = self.tabs.remove(index);
        tab.pinned = !tab.pinned;
        // Pinning joins the end of the fixed run; unpinning leads the rest.
        let at = self.tabs.iter().take_while(|t| t.fixed()).count();
        self.tabs.insert(at, tab);
        if let Some(i) = active.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
            self.active = i;
        }
        cx.notify();
    }
    fn cycle(&mut self, step: isize, cx: &mut Context<Self>) {
        let n = self.tabs.len() as isize;
        self.active = (self.active as isize + step).rem_euclid(n) as usize;
        self.focus_terminal(cx);
        cx.notify();
    }
    fn show_side(&mut self, side: Side, cx: &mut Context<Self>) {
        // Picking the page that's already showing folds the panel away.
        let open = !(self.side_open && self.side == side);
        self.side = side;
        self.set_side_open(open, true, cx);
    }

    pub(super) fn set_threads_open(
        &mut self,
        open: bool,
        animate: bool,
        cx: &mut Context<Self>,
    ) {
        if self.threads_open == open {
            return;
        }
        if self.threads_open && self.threads_motion.is_none() {
            if let Some(w) = self.thread_panels.read(cx).sizes().first().copied() {
                self.threads_width = w.clamp(px(200.), px(400.));
            }
        }
        if open {
            self.rail_flyout = None;
            self.rail_flyout_hovered = false;
        }
        self.threads_open = open;
        self.threads_exit_generation = self.threads_exit_generation.wrapping_add(1);
        if animate && !crate::motion::reduced() {
            self.threads_exiting = !open;
            self.threads_motion = Some(self.next_motion_action());
            let generation = self.threads_exit_generation;
            let weak = cx.weak_entity();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(crate::motion::Surface::LeftPanel.duration(open) + Duration::from_millis(16))
                    .await;
                let _ = weak.update(cx, |s, cx| {
                    if s.threads_exit_generation == generation {
                        s.threads_exiting = false;
                        s.threads_motion = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        } else {
            self.threads_exiting = false;
            self.threads_motion = None;
        }
        cx.notify();
    }

    pub(super) fn set_side_open(
        &mut self,
        open: bool,
        animate: bool,
        cx: &mut Context<Self>,
    ) {
        if self.side_open == open {
            return;
        }
        if self.side_open && self.side_motion.is_none() {
            if let Some(w) = self.side_panels.read(cx).sizes().get(1).copied() {
                self.side_width = w.clamp(px(240.), px(480.));
            }
        }
        self.side_open = open;
        self.side_exit_generation = self.side_exit_generation.wrapping_add(1);
        if animate && !crate::motion::reduced() {
            self.side_exiting = !open;
            self.side_motion = Some(self.next_motion_action());
            let generation = self.side_exit_generation;
            let weak = cx.weak_entity();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(crate::motion::Surface::RightPanel.duration(open) + Duration::from_millis(16))
                    .await;
                let _ = weak.update(cx, |s, cx| {
                    if s.side_exit_generation == generation {
                        s.side_exiting = false;
                        s.side_motion = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        } else {
            self.side_exiting = false;
            self.side_motion = None;
        }
        cx.notify();
    }

    pub(super) fn scroll_transcript_smoothly(
        &mut self,
        target_y: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.smooth_scroll_generation = self.smooth_scroll_generation.wrapping_add(1);
        let offset = self.transcript.offset();
        if crate::motion::reduced() || (target_y - offset.y).abs() < px(2.) {
            self.transcript.set_offset(point(offset.x, target_y));
            cx.notify();
            return;
        }
        let start_y = offset.y;
        let generation = self.smooth_scroll_generation;
        let started = Instant::now();
        let duration = Duration::from_millis(240);
        Self::schedule_smooth_scroll_frame(
            cx.weak_entity(),
            generation,
            start_y,
            target_y,
            started,
            duration,
            window,
        );
    }

    fn schedule_smooth_scroll_frame(
        weak: WeakEntity<Self>,
        generation: u64,
        start_y: Pixels,
        target_y: Pixels,
        started: Instant,
        duration: Duration,
        window: &mut Window,
    ) {
        window.on_next_frame(move |window, cx| {
            let keep_going = weak.update(cx, |s, cx| {
                if s.smooth_scroll_generation != generation {
                    return false;
                }
                let t = (started.elapsed().as_secs_f32() / duration.as_secs_f32()).clamp(0., 1.);
                let eased = crate::motion::ease_out(t);
                let current_x = s.transcript.offset().x;
                s.transcript
                    .set_offset(point(current_x, start_y + (target_y - start_y) * eased));
                cx.notify();
                t < 1.
            });
            if matches!(keep_going, Ok(true)) {
                Self::schedule_smooth_scroll_frame(
                    weak,
                    generation,
                    start_y,
                    target_y,
                    started,
                    duration,
                    window,
                );
            }
        });
    }
    fn toggle_folder(&mut self, path: &Path, cx: &mut Context<Self>) {
        if !self.expanded.remove(path) {
            self.expanded.insert(path.to_path_buf());
            // Read again on every open, so new files show up.
            // A folder git ignores passes that on to what's inside.
            let ignored = path
                .parent()
                .and_then(|parent| self.listings.get(parent))
                .and_then(|entries| entries.iter().find(|e| e.path == path))
                .is_some_and(|e| e.ignored);
            self.listings.insert(path.to_path_buf(), list(path, ignored));
        }
        cx.notify();
    }

    /// Read the Files page's showing folders again: the project's roots and the
    /// Listen for visual-pin IPC messages from prototype/dev-preview WebViews
    /// and append them as formatted chips into the active composer.
    fn start_prototype_pin_listener(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<prototype::PinMessage>();
        self.prototypes.set_pin_sender(tx);
        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt;
            while let Some(pin) = rx.next().await {
                if this
                    .update_in(cx, |s, window, cx| {
                        s.append_visual_pin(&pin, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn append_visual_pin(
        &mut self,
        pin: &prototype::PinMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_pending_draft(window, cx);
        let chip = pin.format_chip();
        self.composer.update(cx, |input, cx| {
            let current = input.value().to_string();
            let next = if current.trim().is_empty() {
                format!("{chip} ")
            } else if current.ends_with(['\n', ' ']) {
                format!("{current}{chip} ")
            } else {
                format!("{current}\n{chip} ")
            };
            input.set_value(next, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// folders open beneath them, so files made, deleted or checked out show.
    pub(super) fn refresh_listings(&mut self, cx: &mut Context<Self>) {
        self.reload_changed_canvases(cx);
        let roots = self.active_roots();
        let showing: Vec<(PathBuf, bool)> = self
            .listings
            .keys()
            .filter(|dir| roots.contains(dir) || (self.expanded.contains(*dir) && roots.iter().any(|r| dir.starts_with(r))))
            .map(|dir| {
                // A folder git ignores passes that on to what's inside.
                let ignored = dir
                    .parent()
                    .and_then(|parent| self.listings.get(parent))
                    .and_then(|entries| entries.iter().find(|e| &e.path == dir))
                    .is_some_and(|e| e.ignored);
                (dir.clone(), ignored)
            })
            .collect();
        if showing.is_empty() {
            return;
        }
        self.listings_revision += 1;
        let revision = self.listings_revision;
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move { showing.into_iter().map(|(dir, ignored)| { let entries = list(&dir, ignored); (dir, entries) }).collect::<Vec<_>>() })
                .await;
            let _ = this.update(cx, |s, cx| {
                // A later read has started: it knows better.
                if s.listings_revision != revision {
                    return;
                }
                let mut changed = false;
                for (dir, entries) in read {
                    // A folder gone since lists as empty; its parent drops it.
                    if s.listings.get(&dir) != Some(&entries) {
                        s.listings.insert(dir, entries);
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ── Popovers (as in Gitflow) ────────────────────────────────────────────

    /// Open a menu at its trigger: below it, or above when `corner` is a bottom one.
    #[allow(clippy::too_many_arguments)]
    fn open_popover(
        &mut self,
        pointer_opened: bool,
        anchor: &'static str,
        fallback: Point<Pixels>,
        corner: Corner,
        width: f32,
        search: Option<&str>,
        build: popover::Builder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.popup_motion = pointer_opened.then(|| self.next_motion_action());
        let menu = cx.new(|cx| Menu::new(build, search, px(width), window, cx));
        menu.update(cx, |m, cx| m.focus(window, cx));
        cx.subscribe_in(&menu, window, |s, _, _: &DismissEvent, window, cx| {
            s.popup = None;
            s.dismissed = s.popup_anchor.take().map(|a| (a, Instant::now()));
            // Back to where the menu was opened from.
            if s.prefs_open {
                s.prefs_focus.focus(window);
            } else if s.renaming.is_some() || s.renaming_thread.is_some() || s.emoji_picker.is_some() {
                // The menu's Rename or Emoji item has just focused its own field.
            } else if s.dismissed.is_some_and(|(a, _)| a == lsp::LOCATIONS) {
                // Back to the code the list was opened from.
                s.focus.focus(window);
            } else {
                s.composer.update(cx, |c, cx| c.focus(window, cx));
            }
            cx.notify();
        })
        .detach();
        self.popup_anchor = Some(anchor);
        self.popup_corner = corner;
        self.popup_position = self
            .anchors
            .borrow()
            .get(anchor)
            .map(|b| match corner {
                Corner::TopLeft => b.bottom_left() + point(px(0.), px(4.)),
                Corner::TopRight => b.bottom_right() + point(px(0.), px(4.)),
                Corner::BottomLeft => b.origin - point(px(0.), px(4.)),
                Corner::BottomRight => b.top_right() - point(px(0.), px(4.)),
            })
            .unwrap_or(fallback);
        self.popup = Some(menu);
        cx.notify();
    }

    fn open_prototypes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project;
        let folders = self.prototype_roots();
        let mut canvases = Vec::new();
        for root in folders {
            canvases.extend(
                crate::canvas::list(&root)
                    .into_iter()
                    .map(|(slug, canvas)| {
                        let name = canvas
                            .map(|canvas| canvas.name)
                            .unwrap_or_else(|_| slug.clone());
                        (name, crate::canvas::canvases_dir(&root).join(slug))
                    }),
            );
        }

        let weak = cx.weak_entity();
        let build: popover::Builder = Rc::new(move |_| {
            if canvases.is_empty() {
                return vec![popover::Entry::Label(
                    "Ask the agent to prototype a flow for this project.".into(),
                )];
            }
            canvases
                .iter()
                .map(|(name, path)| {
                    let weak = weak.clone();
                    let path = path.clone();
                    popover::Entry::Item(popover::Item::new(name.clone()).on_click(move |_, cx| {
                        let path = path.clone();
                        let _ = weak.update(cx, |s, cx| {
                            if s.project == project {
                                s.open_prototype(path, cx);
                            }
                        });
                    }))
                })
                .collect()
        });
        let viewport = window.viewport_size();
        self.open_popover(
            false,
            "prototypes",
            point(viewport.width / 2. + px(160.), viewport.height - px(36.)),
            Corner::BottomRight,
            320.,
            None,
            build,
            window,
            cx,
        );
    }
}

/// Whether `ztk` shell compression is active for the configured agent at `agent_idx`.
pub(crate) fn ztk_active_in(settings: &Settings, status: &crate::ztk::ZtkStatus, agent_idx: usize) -> bool {
    if !status.installed() {
        return false;
    }
    let Some(spec) = settings.agents.get(agent_idx) else {
        return settings.ztk_compression;
    };
    if spec.uses_claude_adapter() {
        status.claude_hook || settings.ztk_compression
    } else if spec.uses_antigravity_adapter() {
        status.gemini_hook || settings.ztk_compression
    } else {
        settings.ztk_compression
    }
}

/// Instruction files agents conventionally read: the project's own, then the
/// ones in your home folder that Claude Code, Codex, and Gemini read for every project.
fn instruction_files(root: Option<&Path>) -> Vec<InstructionDoc> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let project = root.into_iter().flat_map(|r| {
        ["AGENTS.md", "CLAUDE.md", "CLAUDE.local.md", ".claude/CLAUDE.md", "GEMINI.md"]
            .map(|name| (r.join(name), "project"))
    });
    let global = home.into_iter().flat_map(|h| {
        [
            (h.join(".claude/CLAUDE.md"), "global · Claude"),
            (h.join(".codex/AGENTS.md"), "global · Codex"),
            (h.join(".gemini/GEMINI.md"), "global · Gemini"),
        ]
    });
    project
        .chain(global)
        .filter(|(path, _)| path.is_file())
        .map(|(path, scope)| {
            let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
            InstructionDoc {
                path,
                scope,
                bytes,
                est_tokens: crate::model::est_tokens_bytes(bytes),
            }
        })
        .collect()
}

/// Extract `name` and `description` from a `SKILL.md` YAML frontmatter block.
fn parse_skill_frontmatter(head: &str) -> (Option<String>, Option<String>) {
    let mut lines = head.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut in_desc = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if in_desc {
            if line.starts_with(' ') || line.starts_with('\t') {
                if let Some(d) = description.as_mut() {
                    if !trimmed.is_empty() {
                        if !d.is_empty() {
                            d.push(' ');
                        }
                        d.push_str(trimmed);
                    }
                }
                continue;
            }
            in_desc = false;
        }
        if let Some((key, raw_val)) = line.split_once(':') {
            let key = key.trim();
            let val = raw_val.trim().trim_matches(|c| c == '"' || c == '\'');
            match key {
                "name" if !val.is_empty() => name = Some(val.to_string()),
                "description" => {
                    if val == ">" || val == "|" || val == ">-" || val == "|-" || val.is_empty() {
                        description = Some(String::new());
                        in_desc = true;
                    } else {
                        description = Some(val.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    (name, description.filter(|d| !d.is_empty()))
}

/// Discover skills (`SKILL.md`) in project and global skill folders, deduplicated
/// by canonical file path so symlinked skills appear once.
fn discover_skills(root: Option<&Path>) -> Vec<SkillDoc> {
    let mut dirs: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(r) = root {
        for rel in [".agents/skills", ".claude/skills", ".codex/skills", ".gemini/skills"] {
            dirs.push((r.join(rel), "project"));
        }
    }
    if let Some(h) = std::env::var_os("HOME").map(PathBuf::from) {
        // Scan shared `.agents/skills` first so symlinks from `.claude/skills`
        // or `.codex/skills` deduplicate under the shared scope.
        dirs.push((h.join(".agents/skills"), "global · Agents"));
        dirs.push((h.join(".claude/skills"), "global · Claude"));
        dirs.push((h.join(".codex/skills"), "global · Codex"));
        dirs.push((h.join(".gemini/config/skills"), "global · Gemini"));
    }

    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut out = Vec::new();
    for (base, scope) in dirs {
        let Ok(entries) = std::fs::read_dir(&base) else { continue };
        for entry in entries.flatten() {
            let dir = entry.path();
            let skill_md = dir.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let canonical = std::fs::canonicalize(&skill_md).unwrap_or_else(|_| skill_md.clone());
            if !seen.insert(canonical.clone()) {
                continue;
            }
            let bytes = std::fs::metadata(&skill_md).map_or(0, |m| m.len());
            let head = std::fs::File::open(&skill_md)
                .ok()
                .and_then(|mut f| {
                    use std::io::Read;
                    let mut buf = vec![0u8; 4096];
                    let n = f.read(&mut buf).ok()?;
                    buf.truncate(n);
                    Some(String::from_utf8_lossy(&buf).into_owned())
                })
                .unwrap_or_default();
            let (fm_name, fm_desc) = parse_skill_frontmatter(&head);
            let folder_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("skill")
                .to_string();
            let name = fm_name.unwrap_or(folder_name);
            let description = fm_desc.unwrap_or_default();
            let fm_bytes = (name.len() + description.len() + 24) as u64;
            out.push(SkillDoc {
                name,
                description,
                path: canonical,
                dir,
                scope,
                frontmatter_tokens: crate::model::est_tokens_bytes(fm_bytes),
                body_tokens: crate::model::est_tokens_bytes(bytes),
            });
        }
    }
    out.sort_by(|a, b| b.frontmatter_tokens.cmp(&a.frontmatter_tokens).then_with(|| a.name.cmp(&b.name)));
    out
}

/// A folder's entries: folders first, then files, each by name.
/// A folder's entries, folders first. With `ignored`, the folder is itself
/// ignored, and so is everything in it.
fn list(dir: &Path, ignored: bool) -> Vec<Entry> {
    // What a gitignore-aware walk one level down keeps; the rest git ignores.
    // It reads every `.gitignore` from the repository's root down, the
    // repository's own excludes and the user's global ones.
    let kept: HashSet<PathBuf> = if ignored {
        HashSet::new()
    } else {
        ignore::WalkBuilder::new(dir).max_depth(Some(1)).hidden(false).build().flatten().map(|e| e.into_path()).collect()
    };
    let mut entries: Vec<Entry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            let dir = e.file_type().is_ok_and(|t| t.is_dir());
            (!SKIPPED.contains(&name.as_str())).then(|| Entry {
                // A folder git keeps can still hold only what it ignores.
                ignored: ignored || !kept.contains(&path) || (dir && holds_only_ignored(&path)),
                dir,
                path,
                name: name.into(),
            })
        })
        .collect();
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    entries
}

/// Whether a folder has something in it, but no file anywhere beneath it that
/// git doesn't ignore. The walk skips ignored folders, and stops at the first
/// file it keeps, so it stays short either way.
fn holds_only_ignored(dir: &Path) -> bool {
    let has_any = std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some());
    has_any
        && !ignore::WalkBuilder::new(dir)
            .hidden(false)
            .filter_entry(|e| !SKIPPED.contains(&e.file_name().to_string_lossy().as_ref()))
            .build()
            .flatten()
            .any(|e| e.file_type().is_some_and(|t| !t.is_dir()))
}

/// Rows of a file lit after a link jumped to them, fading out from `at`.
pub struct Flash {
    pub path: PathBuf,
    pub rows: std::ops::RangeInclusive<usize>,
    pub at: std::time::Instant,
}
impl Flash {
    const HOLD: f32 = 0.7;
    const FADE: f32 = 0.8;
    /// How lit the rows are now, from 1 down to 0.
    pub fn strength(&self) -> f32 {
        let t = self.at.elapsed().as_secs_f32();
        (1. - (t - Self::HOLD).max(0.) / Self::FADE).clamp(0., 1.)
    }
}

/// An open file: its lines and, where a grammar fits, their syntax colours.
pub struct FileView {
    /// The text as read, which language servers count positions in.
    pub text: String,
    pub lines: Vec<SharedString>,
    /// The longest line, which sets how far the view scrolls sideways.
    pub longest: usize,
    pub highlights: Option<syntax::Highlights>,
    /// The indent step in columns, and how many indent guides each line has.
    pub guides: (usize, Vec<u16>),
}

fn read_lines(path: &Path) -> Result<Rc<FileView>, SharedString> {
    let size = std::fs::metadata(path).map_err(|e| SharedString::from(e.to_string()))?.len();
    if size > MAX_FILE {
        return Err("This file is too large to show here.".into());
    }
    let text = std::fs::read_to_string(path).map_err(|_| SharedString::from("This file isn't text."))?;
    let lines = syntax::lines(&text);
    let highlights = syntax::language(&path.to_string_lossy()).and_then(|lang| syntax::highlight(lang, &lines));
    let longest = lines.iter().enumerate().max_by_key(|(_, l)| l.chars().count()).map_or(0, |(i, _)| i);
    let guides = syntax::indent_guides(&lines);
    Ok(Rc::new(FileView { text, lines, longest, highlights, guides }))
}

impl Workspace {
    /// The field a project's new name is typed in, floating by the project.
    fn rename_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        ui::col()
            .id("rename-project")
            .occlude()
            .w(px(240.))
            .p_2()
            .gap_1()
            .map(|s| colors.frosted(s, colors.popover_bg(), px(colors.corner(10.))))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(colors.corner(10.)))
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|s, _, window, cx| s.finish_rename(false, window, cx)))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    s.finish_rename(false, window, cx);
                }
            }))
            .child(ui::label(colors, "Rename project").px_1())
            .child(gpui_component::Sizable::small(gpui_component::input::Input::new(&self.rename_input)))
            .child(ui::label(colors, "↵ to save · esc to cancel").px_1().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)))
            .into_any_element()
    }

    fn emoji_picker_view(&self, proj_idx: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = crate::theme::palette(cx);
        let current = self.projects.get(proj_idx).map(|p| p.emoji.as_str()).unwrap_or("");
        let mut grid = ui::col().gap(px(4.));
        let mut choices: Vec<&'static str> = vec!["💬"];
        choices.extend_from_slice(crate::model::PROJECT_EMOJIS);
        for (row_idx, chunk) in choices.chunks(6).enumerate() {
            let mut r = ui::row().gap(px(4.));
            for (col_idx, &emoji) in chunk.iter().enumerate() {
                let selected = current == emoji;
                let emoji_str = emoji.to_string();
                r = r.child(
                    div()
                        .id(("emoji-choice", row_idx * 10 + col_idx))
                        .size(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(colors.corner(7.)))
                        .cursor_pointer()
                        .text_size(px(16.))
                        .when(selected, |s| {
                            s.bg(rgb(colors.selected))
                                .border_1()
                                .border_color(rgb(colors.blue))
                        })
                        .when(!selected, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                        .on_click(cx.listener(move |s, _, window, cx| {
                            s.set_project_emoji(proj_idx, emoji_str.clone(), window, cx);
                        }))
                        .child(emoji),
                );
            }
            grid = grid.child(r);
        }

        ui::col()
            .id("emoji-picker")
            .occlude()
            .w(px(236.))
            .p_2()
            .gap(px(6.))
            .map(|s| colors.frosted(s, colors.popover_bg(), px(colors.corner(10.))))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(colors.corner(10.)))
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|s, _, window, cx| s.close_emoji_picker(window, cx)))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    s.close_emoji_picker(window, cx);
                }
            }))
            .child(
                ui::label(colors, "Project emoji · shared by all threads")
                    .px_1()
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(colors.quiet)),
            )
            .child(grid)
            .child(gpui_component::Sizable::small(gpui_component::input::Input::new(&self.emoji_input)))
            .child(
                ui::label(colors, "Pick one or press ↵ · esc to close")
                    .px_1()
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(colors.quiet)),
            )
            .into_any_element()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_component::resizable::{h_resizable, resizable_panel};
        // Seed the footer once per configured Gemini agent. The request installs
        // its cache entry synchronously, so redraws share the same lookup.
        if self.current_agent_is_antigravity() && self.antigravity_snapshot().is_none() {
            self.refresh_antigravity_usage(cx);
        }

        // With nothing focused, keys would stop at the window root; the workspace takes them instead.
        if window.focused(cx).is_none() {
            self.focus.focus(window);
        }
        // An edit left behind on another thread would hold its queue forever.
        if let Some((thread, id, _)) = &self.queue_edit
            && self.current_thread().is_none_or(|t| t.id != *thread)
        {
            let (thread, id) = (*thread, *id);
            self.queue_edit = None;
            if let Some(t) = self.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == thread) {
                t.finish_edit_queued(id, None);
            }
        }
        self.activate_pending_draft(window, cx);
        self.reconcile_visible_thread_seen(cx);
        self.prepare_ask_inputs(window, cx);
        if std::mem::take(&mut self.focus_ask) {
            // Not while a message is being typed: the card can wait for a click or Tab.
            let typing = self.composer.read(cx).focus_handle(cx).is_focused(window) && !self.composer.read(cx).value().trim().is_empty();
            if !typing && let Some((thread, ask)) = self.waiting_ask().map(|(t, a)| (t, a.id)) {
                self.ask_cursor = Some((thread, ask, 0, 0));
                self.ask_cursor_start(window, cx);
            }
        }
        if std::mem::take(&mut self.restore_project_inputs) {
            let (commit, search) = self.project_inputs.remove(&self.project).unwrap_or_default();
            self.commit_message.update(cx, |s, cx| s.set_value(commit, window, cx));
            self.thread_search.update(cx, |s, cx| s.set_value(search, window, cx));
        }
        if let Some(message) = self.restore_commit_message.take() {
            if self.commit_message.read(cx).value().trim().is_empty() {
                self.commit_message.update(cx, |s, cx| s.set_value(message, window, cx));
            }
        }
        if let Some(committed) = self.clear_commit_message.take() {
            if self.commit_message.read(cx).value().as_ref() == committed {
                self.commit_message.update(cx, |s, cx| s.set_value("", window, cx));
            }
        }
        // Instruction files and skills are looked for once per project.
        let root = self.current_project().path.clone();
        if !self.instructions.contains_key(&root) {
            self.instructions.insert(root.clone(), instruction_files(root.as_deref()));
        }
        if !self.skills.contains_key(&root) {
            self.skills.insert(root.clone(), discover_skills(root.as_deref()));
        }
        // The Files page lists the project root as soon as it is first shown.
        if let Some(root) = self.current_project().path.clone()
            && !self.listings.contains_key(&root)
        {
            self.listings.insert(root.clone(), list(&root, false));
        }
        let colors = palette(cx);
        let show_tabs = self.tabs.len() > 1
            || !matches!(self.tabs.first().map(|tab| &tab.kind), Some(TabKind::Chat));
        if !show_tabs {
            let animate = !crate::motion::reduced() && !cfg!(test);
            self.tab_motion
                .borrow_mut()
                .sync(Vec::new(), animate, Instant::now());
        }
        let show_tabs = show_tabs || self.tab_motion.borrow().is_moving();
        let active_kind = &self.tabs[self.active].kind;
        let split_view = self.split_tab.as_ref().and_then(|split_kind| {
            let compatible = *split_kind != *active_kind
                && (*active_kind == TabKind::Chat || *split_kind == TabKind::Chat);
            if !compatible {
                return None;
            }
            let split_id = self
                .tabs
                .iter()
                .find(|t| &t.kind == split_kind)
                .map_or(0, |t| t.id);
            Some((split_kind.clone(), split_id))
        });
        let main_pane = match split_view {
            Some((split_kind, split_id)) => {
                use gpui_component::resizable::{h_resizable, resizable_panel};
                let left = self.content(window, cx);
                let right = self.content_for(&split_kind, split_id, window, cx);
                h_resizable("center-split")
                    .with_state(&self.center_split_panels)
                    .child(resizable_panel().size_range(px(280.)..Pixels::MAX).child(left))
                    .child(
                        resizable_panel()
                            .size_range(px(280.)..Pixels::MAX)
                            .child(div().size_full().border_l_1().border_color(rgb(colors.row_border)).child(right)),
                    )
                    .into_any_element()
            }
            None => self.content(window, cx),
        };
        let center = ui::col()
            .size_full()
            .min_w_0()
            .bg(colors.pane_bg())
            .overflow_hidden()
            .when(show_tabs, |s| s.child(self.tabs_view(window, cx)))
            .child(div().flex_1().min_h_0().child(main_pane));
        self.observe_prototype_visibility(cx);
        let body = if self.side_motion.is_some() && !crate::motion::reduced() {
            ui::row()
                .size_full()
                .min_w_0()
                .child(div().flex_1().min_w_0().h_full().child(center))
                .child(
                    crate::motion::slide_width(
                        "workspace-side-panel",
                        self.side_open,
                        crate::motion::PanelEdge::Right,
                        self.side_width,
                        crate::motion::Surface::RightPanel,
                        self.side_view(cx),
                    )
                    .started_at(
                        self.side_motion
                            .map_or_else(Instant::now, MotionAction::started_at),
                    ),
                )
                .into_any_element()
        } else if self.side_open {
            h_resizable("side-panels")
                .with_state(&self.side_panels)
                .child(resizable_panel().size_range(px(420.)..Pixels::MAX).child(center))
                .child(
                    resizable_panel()
                        .size(self.side_width)
                        .size_range(px(240.)..px(480.))
                        .child(self.side_view(cx)),
                )
                .into_any_element()
        } else {
            center.into_any_element()
        };
        let content = if self.dashboard_open() {
            self.dashboard_view(cx).into_any_element()
        } else {
            body
        };
        let main = if self.threads_motion.is_some() && !crate::motion::reduced() {
            let expanded_view = self.threads_view(cx);
            let collapsed_view = self.rail(cx);
            ui::row()
                .size_full()
                .min_w_0()
                .child(
                    crate::motion::sidebar_reveal(
                        "workspace-thread-panel",
                        self.threads_open,
                        self.threads_width,
                        px(ui::RAIL),
                        crate::motion::Surface::LeftPanel,
                        expanded_view,
                        collapsed_view,
                    )
                    .started_at(
                        self.threads_motion
                            .map_or_else(Instant::now, MotionAction::started_at),
                    ),
                )
                .child(div().flex_1().min_w_0().h_full().child(content))
                .into_any_element()
        } else if self.threads_open {
            h_resizable("thread-panels")
                .with_state(&self.thread_panels)
                .child(
                    resizable_panel()
                        .size(self.threads_width)
                        .size_range(px(220.)..px(420.))
                        .child(self.threads_view(cx)),
                )
                .child(
                    resizable_panel()
                        .size_range(px(480.)..Pixels::MAX)
                        .child(content),
                )
                .into_any_element()
        } else {
            ui::row()
                .size_full()
                .min_w_0()
                .child(self.rail(cx))
                .child(div().flex_1().min_w_0().h_full().child(content))
                .into_any_element()
        };
        let rebuilding = self.is_rebuilding();
        ui::col()
            .relative()
            .size_full()
            .bg(colors.window_bg())
            .text_color(rgb(colors.text))
            .font_family(crate::theme::ui_font())
            .text_size(px(crate::theme::ui_size()))
            .track_focus(&self.focus)
            .when(rebuilding, |root| {
                root.capture_key_down(|_, _, cx| cx.stop_propagation())
            })
            .when(!rebuilding, |root| {
                root
                    .on_action(cx.listener(Self::new_thread))
            .on_action(cx.listener(Self::add_project))
            .on_action(cx.listener(|s, _: &OpenLauncher, w, cx| s.open_launcher(w, cx)))
            .on_action(cx.listener(|s, _: &OpenQuickComposer, w, cx| s.toggle_quick_composer(w, cx)))
            .on_action(cx.listener(|s, _: &OpenThemePicker, w, cx| s.open_theme_picker(w, cx)))
            .on_action(cx.listener(|s, _: &CloseLauncher, w, cx| s.close_launcher(w, cx)))
            .on_action(cx.listener(|s, _: &LauncherUp, w, cx| s.launcher_step(-1, w, cx)))
            .on_action(cx.listener(|s, _: &LauncherDown, w, cx| s.launcher_step(1, w, cx)))
            .on_action(cx.listener(|s, _: &LauncherPick, w, cx| s.launcher_pick(None, w, cx)))
            .on_action(cx.listener(|s, _: &OpenPrototypes, w, cx| s.open_prototypes(w, cx)))
            .on_action(cx.listener(|s, _: &ToggleSnow, _, cx| s.toggle_snow(cx)))
            .on_action(cx.listener(|s, _: &ToggleShootingStars, _, cx| s.toggle_shooting_stars(cx)))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::steer_now))
            .on_action(cx.listener(|s, _: &SaveQueuedEdit, window, cx| s.finish_queued_edit(true, window, cx)))
            .on_action(cx.listener(|s, _: &CancelQueuedEdit, window, cx| s.finish_queued_edit(false, window, cx)))
            .on_action(cx.listener(|s, _: &SmartNewline, window, cx| {
                s.apply_composer_command(points::Command::SmartNewline, window, cx)
            }))
            .on_action(cx.listener(|s, _: &NumberLines, window, cx| {
                s.apply_composer_command(points::Command::NumberLines, window, cx)
            }))
            .on_action(cx.listener(|s, _: &OutdentList, window, cx| {
                s.try_apply_composer_command(points::Command::Outdent, window, cx);
            }))
            .on_action(cx.listener(|s, _: &MovePointUp, window, cx| {
                s.apply_composer_command(points::Command::MoveUp, window, cx)
            }))
            .on_action(cx.listener(|s, _: &MovePointDown, window, cx| {
                s.apply_composer_command(points::Command::MoveDown, window, cx)
            }))
            .on_action(cx.listener(|s, _: &SelectComposerVisualUp, window, cx| {
                s.select_composer_visual_row(false, window, cx)
            }))
            .on_action(cx.listener(|s, _: &SelectComposerVisualDown, window, cx| {
                s.select_composer_visual_row(true, window, cx)
            }))
            .on_action(cx.listener(Self::add_to_chat))
            .on_action(cx.listener(|s, _: &ToggleThreads, _, cx| {
                s.set_threads_open(!s.threads_open, true, cx);
            }))
            .on_action(cx.listener(|s, _: &ToggleSide, _, cx| {
                s.set_side_open(!s.side_open, true, cx);
            }))
            .on_action(cx.listener(|s, _: &CloseTab, _, cx| s.close(s.active, cx)))
            .on_action(cx.listener(|s, _: &NextTab, _, cx| s.cycle(1, cx)))
            .on_action(cx.listener(|s, _: &PreviousTab, _, cx| s.cycle(-1, cx)))
            .on_action(cx.listener(|s, _: &ShowContext, _, cx| s.show_side(Side::Context, cx)))
            .on_action(cx.listener(|s, _: &ShowChanges, _, cx| s.show_side(Side::Changes, cx)))
            .on_action(cx.listener(|s, _: &ShowFiles, _, cx| s.show_side(Side::Files, cx)))
            .on_action(cx.listener(|s, _: &ShowBudget, _, cx| s.show_side(Side::Budget, cx)))
            .on_action(cx.listener(|s, _: &ShowSkills, _, cx| s.show_side(Side::Skills, cx)))
            .on_action(cx.listener(|s, _: &ShowCompanions, _, cx| s.show_side(Side::Companions, cx)))
            .on_action(
                cx.listener(|s, _: &OpenTerminal, window, cx| s.open_terminal(false, window, cx)),
            )
            .on_action(
                cx.listener(|s, _: &ToggleTerminal, window, cx| s.toggle_terminal(window, cx)),
            )
            .on_action(cx.listener(|s, _: &ToggleSplitPane, _, cx| s.toggle_split_pane(cx)))
            .on_action(
                cx.listener(|s, _: &NewTerminalSession, window, cx| s.new_terminal_session(false, window, cx)),
            )
            .on_action(cx.listener(|s, _: &NewWorktreeThread, _, cx| s.new_worktree_thread(cx)))
            .on_action(cx.listener(|s, _: &ToggleWorkMode, _, cx| s.toggle_work_mode(cx)))
            .on_action(cx.listener(|s, _: &ToggleMonospaceUi, _, cx| {
                let next = !s.settings.monospace_ui;
                s.set_monospace_ui(next, cx);
            }))
            .on_action(cx.listener(|s, _: &RevertTurn, window, cx| {
                if let Some(turn_block) = s
                    .current_thread()
                    .and_then(|t| t.blocks.iter().rposition(|b| matches!(b, Block::User(_))))
                {
                    s.revert_to_turn(turn_block, window, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &ForkTurn, window, cx| {
                if let Some(turn_block) = s
                    .current_thread()
                    .and_then(|t| t.blocks.iter().rposition(|b| matches!(b, Block::User(_))))
                {
                    s.fork_from_turn(turn_block, window, cx);
                }
            }))
            .on_action(cx.listener(Self::open_prefs))
            .on_action(cx.listener(|s, _: &GoToDefinition, window, cx| s.go_to_definition(window, cx)))
            .on_action(cx.listener(|s, _: &FindReferences, window, cx| s.find_references(window, cx)))
            .on_action(cx.listener(|s, _: &GoBack, _, cx| s.go_back(cx)))
            .on_action(cx.listener(|s, _: &GoForward, _, cx| s.go_forward(cx)))
            .on_action(cx.listener(|s, _: &AskUp, window, cx| s.ask_step(false, window, cx)))
            .on_action(cx.listener(|s, _: &AskDown, window, cx| s.ask_step(true, window, cx)))
            .on_action(cx.listener(|s, _: &AskNext, window, cx| s.ask_jump(true, window, cx)))
            .on_action(cx.listener(|s, _: &AskPrevious, window, cx| s.ask_jump(false, window, cx)))
            .on_action(cx.listener(|s, _: &AskPick, window, cx| s.ask_pick(window, cx)))
            .on_action(cx.listener(|s, _: &AskSubmit, window, cx| s.ask_finish(false, window, cx)))
            .on_action(cx.listener(|s, _: &AskSkip, window, cx| s.ask_finish(true, window, cx)))
            .on_action(cx.listener(|s, _: &FindInThread, window, cx| s.open_thread_find(window, cx)))
            .on_action(cx.listener(|s, _: &FindNext, _, cx| s.thread_find_step(true, cx)))
            .on_action(cx.listener(|s, _: &FindPrevious, _, cx| s.thread_find_step(false, cx)))
            .on_action(cx.listener(|s, _: &CloseFind, window, cx| s.close_thread_find(window, cx)))
            .on_action(cx.listener(|s, _: &FindInFiles, window, cx| s.open_file_find(window, cx)))
            .on_action(cx.listener(|s, _: &CloseFileFind, window, cx| s.close_file_find(window, cx)))
            .on_action(cx.listener(|s, _: &OpenFound, _, cx| s.open_found(cx)))
            .on_action(cx.listener(|s, _: &FoundUp, _, cx| s.file_find_step(-1, cx)))
            .on_action(cx.listener(|s, _: &FoundDown, _, cx| s.file_find_step(1, cx)))
            .on_action(cx.listener(|s, _: &OpenDevServers, _, cx| s.open_dev_servers(cx)))
            .on_action(cx.listener(|s, _: &StartAllDevServers, _, cx| s.start_all_dev_roots(cx)))
            .on_action(cx.listener(|s, _: &StopAllDevServers, _, cx| s.stop_all_dev_roots(cx)))
            .on_action(cx.listener(|s, _: &PurgeDeadContext, _, cx| s.purge_dead_context(cx)))
            .on_action(cx.listener(|s, _: &RunShadowVerifier, _, cx| s.run_shadow_verifier(cx)))
            .on_action(cx.listener(|s, _: &RunScoutToSurgeon, window, cx| {
                let goal = s.composer.read(cx).value().trim().to_string();
                if !goal.is_empty() {
                    s.clear_composer_after_command(window, cx);
                    s.start_scout_to_surgeon(goal, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &StartWorktreeRace, window, cx| {
                let goal = s.composer.read(cx).value().trim().to_string();
                if !goal.is_empty() {
                    s.clear_composer_after_command(window, cx);
                    s.start_worktree_race(goal, cx);
                }
            }))
            // Letting go of ⌘ takes the link away from the word under the pointer.
            .on_modifiers_changed(cx.listener(|s, e: &ModifiersChangedEvent, _, cx| s.lsp_modifiers(e.modifiers.platform, cx)))
            // Escape interrupts the agent, as the transcript says it will.
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                let key = e.keystroke.key.as_str();
                // ⌘ C copies the transcript's selection once a click there took focus from the composer.
                if key == "c" && e.keystroke.modifiers.platform && s.focus.is_focused(window) {
                    // What's selected in a hover card comes first: it was selected last.
                    let card = s.servers.card_selection.borrow().text().filter(|_| s.servers.hover.is_some());
                    if let Some(text) = card.or_else(|| s.code_text_selected()).or_else(|| s.selection.borrow().text()) {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    return;
                }
                // Typing or pasting with nothing else taking keys starts the message in the composer.
                let m = e.keystroke.modifiers;
                let typing_here = s.focus.is_focused(window) && matches!(s.tabs[s.active].kind, TabKind::Chat);
                if typing_here && key == "v" && m.platform && !(m.control || m.alt || m.function || m.shift) {
                    cx.stop_propagation();
                    s.composer.update(cx, |c, cx| c.focus(window, cx));
                    // The composer's own paste, so it behaves as if it had been focused.
                    window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
                    return;
                }
                // Quick keyboard approval while a permission card is waiting on the active thread.
                if typing_here
                    && s.popup.is_none()
                    && !s.launcher.open
                    && !s.prefs_open
                    && !(m.platform || m.control || m.alt || m.function)
                    && s.current_thread()
                        .is_some_and(|t| t.first_pending_permission().is_some())
                {
                    match key {
                        "enter" | "y" => {
                            cx.stop_propagation();
                            s.answer_first_permission(true, cx);
                            return;
                        }
                        "n" => {
                            cx.stop_propagation();
                            s.answer_first_permission(false, cx);
                            return;
                        }
                        "a" => {
                            cx.stop_propagation();
                            s.allow_all_for_thread(cx);
                            return;
                        }
                        _ => {}
                    }
                }
                if typing_here
                    && !(m.platform || m.control || m.function)
                    && let Some(text) = e.keystroke.key_char.as_ref().filter(|t| !t.chars().any(char::is_control))
                {
                    let text = text.clone();
                    cx.stop_propagation();
                    s.composer.update(cx, |c, cx| {
                        c.focus(window, cx);
                        c.insert(text, window, cx);
                    });
                    return;
                }
                if key != "escape" {
                    return;
                }
                if s.preview_image.is_some() {
                    s.preview_image = None;
                    cx.notify();
                } else if s.rail_flyout.is_some() {
                    s.rail_flyout = None;
                    s.rail_flyout_hovered = false;
                    cx.notify();
                } else if s.servers.hover.as_ref().is_some_and(|h| h.text.is_some()) {
                    s.close_card(cx);
                } else if s.remote.open {
                    s.close_remote(cx);
                } else if s.dev_servers_open {
                    s.close_dev_servers(cx);
                } else if s.effort_open {
                    s.close_effort(cx);
                } else if s.usage_open() {
                    s.close_usage(cx);
                } else if s.dashboard_open() {
                    s.close_dashboard(cx);
                } else if s.line_selection.is_some() {
                    s.line_selection = None;
                    cx.notify();
                } else if !s.code_text.borrow().is_empty() {
                    s.code_text.borrow_mut().clear();
                    cx.notify();
                } else if s.symbol.is_some() {
                    s.symbol = None;
                    cx.notify();
                } else if !s.selection.borrow().is_empty() {
                    s.selection.borrow_mut().clear();
                    cx.notify();
                } else if s.popup.is_none()
                    && s.current_thread().is_some_and(|t| t.state.busy())
                {
                    s.stop(cx);
                } else if s.popup.is_none()
                    && s.current_thread()
                        .is_some_and(|t| t.first_pending_permission().is_some())
                {
                    s.answer_first_permission(false, cx);
                } else if s.popup.is_none()
                    && let Some(tid) = s
                        .current_thread()
                        .map(|t| t.id)
                        .filter(|tid| s.running_shells.values().any(|sh| sh.thread_id == *tid))
                {
                    s.cancel_running_shells_for_thread(tid, cx);
                } else if s.popup.is_none()
                    && s.composer.read(cx).focus_handle(cx).is_focused(window)
                    && composer_keys::is_shell_input(&s.composer.read(cx).value())
                {
                    s.composer.update(cx, |input, cx| input.set_value("", window, cx));
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            })
            .child(self.title(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(div().flex_1().min_w_0().child(main)),
            )
            .child(self.status(window, cx))
            .when(self.launcher.open, |root| {
                root.child(deferred(self.launcher_view(window, cx)).with_priority(4))
            })
            .when(self.prefs_open || self.prefs_exiting, |root| {
                root.child(self.preferences_view(cx))
            })
            .when_some(self.image_lightbox_view(cx), |root, view| {
                root.child(view)
            })
            .when(self.remote.open, |root| {
                let at = self
                    .anchors
                    .borrow()
                    .get(remote::ANCHOR)
                    .map(|bounds| point(bounds.left(), bounds.top() - px(6.)));
                root.child(
                    deferred(
                        anchored()
                            .anchor(Corner::BottomLeft)
                            .position(at.unwrap_or_default())
                            .snap_to_window_with_margin(px(8.))
                            .child(self.remote_view(cx)),
                    )
                    .with_priority(2),
                )
            })
            .when(self.dev_servers_open, |root| {
                let at = self
                    .anchors
                    .borrow()
                    .get(dev_servers::DEV_SERVERS)
                    .map(|bounds| point(bounds.left(), bounds.top() - px(6.)));
                root.child(
                    deferred(
                        anchored()
                            .anchor(Corner::BottomLeft)
                            .position(at.unwrap_or_default())
                            .snap_to_window_with_margin(px(8.))
                            .child(self.dev_servers_view(cx)),
                    )
                    .with_priority(2),
                )
            })
            .when_some(
                self.effort_open.then(|| self.effort_view(cx)).flatten(),
                |root, view| {
                    let at = self.effort_anchor.or_else(|| {
                        self.anchors
                            .borrow()
                            .get("effort")
                            .map(|b| b.top_right() - point(px(0.), px(6.)))
                    });
                    let motion = self.effort_motion;
                    let surface =
                        if motion.is_some_and(MotionAction::active) && !crate::motion::reduced() {
                            crate::motion::Surface::popover(Corner::BottomRight)
                        } else {
                            crate::motion::Surface::Instant
                        };
                    root.child(
                        deferred(
                            anchored()
                                .anchor(Corner::BottomRight)
                                .position(at.unwrap_or_default())
                                .snap_to_window_with_margin(px(8.))
                                .child(
                                    crate::motion::entrance(
                                        SharedString::from(format!(
                                            "effort-entrance-{}",
                                            motion.map_or(0, MotionAction::id)
                                        )),
                                        true,
                                        surface,
                                        view,
                                    )
                                    .started_at(
                                        motion.map_or_else(Instant::now, MotionAction::started_at),
                                    ),
                                ),
                        )
                        .with_priority(2),
                    )
                },
            )
            .when_some(
                self.usage_open().then(|| self.usage_view(cx)).flatten(),
                |root, view| {
                    let at = self
                        .anchors
                        .borrow()
                        .get("usage")
                        .map(|b| b.top_right() - point(px(0.), px(6.)));
                    let motion = self.usage_motion;
                    let surface =
                        if motion.is_some_and(MotionAction::active) && !crate::motion::reduced() {
                            crate::motion::Surface::popover(Corner::BottomRight)
                        } else {
                            crate::motion::Surface::Instant
                        };
                    root.child(
                        deferred(
                            anchored()
                                .anchor(Corner::BottomRight)
                                .position(at.unwrap_or_default())
                                .snap_to_window_with_margin(px(8.))
                                .child(
                                    crate::motion::entrance(
                                        SharedString::from(format!(
                                            "usage-entrance-{}",
                                            motion.map_or(0, MotionAction::id)
                                        )),
                                        true,
                                        surface,
                                        view,
                                    )
                                    .started_at(
                                        motion.map_or_else(Instant::now, MotionAction::started_at),
                                    ),
                                ),
                        )
                        .with_priority(2),
                    )
                },
            )
            .when_some(
                self.renaming.is_some().then(|| self.rename_view(cx)),
                |root, view| {
                    root.child(
                        deferred(
                            anchored()
                                .anchor(Corner::TopLeft)
                                .position(self.rename_position)
                                .snap_to_window_with_margin(px(8.))
                                .child(view),
                        )
                        .with_priority(3),
                    )
                },
            )
            .when_some(
                self.emoji_picker.map(|(proj_idx, pos)| (pos, self.emoji_picker_view(proj_idx, cx))),
                |root, (pos, view)| {
                    root.child(
                        deferred(
                            anchored()
                                .anchor(Corner::TopLeft)
                                .position(pos)
                                .snap_to_window_with_margin(px(8.))
                                .child(view),
                        )
                        .with_priority(3),
                    )
                },
            )
            .when_some(self.rail_flyout_view(cx), |root, (pos, card)| {
                root.child(
                    deferred(
                        anchored()
                            .anchor(Corner::TopLeft)
                            .position(pos)
                            .snap_to_window_with_margin(px(8.))
                            .child(card),
                    )
                    .with_priority(3),
                )
            })
            .when_some(self.lsp_overlay(cx), |root, overlay| root.child(overlay))
            .when_some(self.mission_overlay(cx), |root, card| root.child(card))
            .when_some(self.toast_stack_view(cx), |root, stack| root.child(stack))
            .when_some(self.popup.clone(), |root, menu| {
                let motion_id = self.popup_motion;
                let surface =
                    if motion_id.is_some_and(MotionAction::active) && !crate::motion::reduced() {
                        crate::motion::Surface::popover(self.popup_corner)
                    } else {
                        crate::motion::Surface::Instant
                    };
                root.child(
                    deferred(
                        anchored()
                            .anchor(self.popup_corner)
                            .position(self.popup_position)
                            .snap_to_window_with_margin(px(8.))
                            .child(
                                crate::motion::entrance(
                                    SharedString::from(format!(
                                        "menu-entrance-{}",
                                        motion_id.map_or(0, MotionAction::id)
                                    )),
                                    true,
                                    surface,
                                    menu,
                                )
                                .started_at(
                                    motion_id.map_or_else(Instant::now, MotionAction::started_at),
                                ),
                            ),
                    )
                    .with_priority(2),
                )
            })
            .when(rebuilding, |root| {
                root.child(deferred(self.rebuild_overlay(cx)).with_priority(10))
            })
            .children(gpui_component::Root::render_notification_layer(window, cx))
    }
}

#[cfg(test)]
mod listing_tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the built-in one.
    use super::list;
    use std::path::Path;

    fn ignored(entries: &[super::Entry], name: &str) -> bool {
        entries.iter().find(|e| e.name.as_ref() == name).unwrap_or_else(|| panic!("{name} isn't listed")).ignored
    }

    #[test]
    fn marks_what_git_ignores() {
        let dir = std::env::temp_dir().join(format!("chat-ignored-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (path, text) in [
            (".gitignore", "build/\n*.log\n"),
            ("main.rs", ""),
            ("debug.log", ""),
            ("build/out.txt", ""),
            ("nested/.gitignore", "secret.txt\n"),
            ("nested/secret.txt", ""),
            ("nested/kept.txt", ""),
            ("cache/.gitignore", "*\n"),
            ("cache/blob.bin", ""),
            ("logs/today.log", ""),
        ] {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&dir).output().unwrap().status.success());
        git(&["init", "-q"]);

        let top = list(&dir, false);
        assert!(!ignored(&top, "main.rs") && !ignored(&top, ".gitignore") && !ignored(&top, "nested"));
        assert!(ignored(&top, "debug.log") && ignored(&top, "build"));
        // Folders git keeps, but whose every file it ignores, fade too.
        assert!(ignored(&top, "cache") && ignored(&top, "logs"));
        // Nested rules count in their own folder.
        let nested = list(&dir.join("nested"), false);
        assert!(ignored(&nested, "secret.txt") && !ignored(&nested, "kept.txt"));
        // Inside an ignored folder, everything is.
        assert!(ignored(&list(&dir.join("build"), true), "out.txt"));
        // Outside a repository nothing is ignored.
        let loose = std::env::temp_dir().join(format!("chat-loose-{}", std::process::id()));
        std::fs::create_dir_all(&loose).unwrap();
        std::fs::write(loose.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(loose.join("x.log"), "").unwrap();
        assert!(!ignored(&list(Path::new(&loose), false), "x.log"));
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&loose).unwrap();
    }

    #[test]
    fn resolve_active_roots_prefers_worktrees_over_project_roots() {
        use super::resolve_active_roots;
        use std::collections::BTreeMap;
        use std::path::PathBuf;
        let a = PathBuf::from("/tmp/repo-a");
        let b = PathBuf::from("/tmp/repo-b");
        let wt_a = PathBuf::from("/tmp/repo-a-wt-1");
        let mut worktrees = BTreeMap::new();
        worktrees.insert(a.clone(), wt_a.clone());

        assert_eq!(resolve_active_roots(vec![a.clone(), b.clone()], None), vec![a.clone(), b.clone()]);
        assert_eq!(
            resolve_active_roots(vec![a, b.clone()], Some(&worktrees)),
            vec![wt_a, b]
        );
    }

    #[test]
    fn terminal_key_sessions_remain_distinct_per_id_and_folder() {
        use super::TerminalKey;
        use std::collections::HashSet;
        use std::path::PathBuf;
        let cwd = PathBuf::from("/tmp/repo");
        let mut set = HashSet::new();
        set.insert(TerminalKey::Folder(cwd.clone()));
        set.insert(TerminalKey::Session(1, cwd.clone()));
        set.insert(TerminalKey::Session(2, cwd));
        assert_eq!(set.len(), 3);
    }

    #[test]
    fn take_matching_handoff_seed_preserves_seed_for_other_threads() {
        use super::take_matching_handoff_seed;
        let mut slot = Some((42, "Summary from thread 41".to_string()));

        assert_eq!(take_matching_handoff_seed(&mut slot, 99), None);
        assert_eq!(
            slot,
            Some((42, "Summary from thread 41".to_string())),
            "submitting on another thread must not discard the queued handoff seed"
        );

        assert_eq!(
            take_matching_handoff_seed(&mut slot, 42),
            Some("Summary from thread 41".to_string())
        );
        assert_eq!(slot, None);
    }

    #[test]
    fn apply_thread_picks_updates_pending_and_live_settings() {
        use crate::agent::{Choice, Role, Setting};
        use crate::model::Thread;

        let picks = vec![
            ("model".to_string(), "opus".to_string()),
            ("effort".to_string(), "high".to_string()),
        ];

        let mut cold = Thread::new(1, 0);
        super::Workspace::apply_thread_picks(&mut cold, picks.clone());
        assert_eq!(cold.current_picks(), picks);

        let mut warm = Thread::new(2, 0);
        warm.settings = vec![
            Setting {
                id: "model".into(),
                name: "Model".into(),
                role: Role::Model,
                current: "sonnet".into(),
                choices: vec![
                    Choice { id: "sonnet".into(), name: "Sonnet".into(), detail: None },
                    Choice { id: "opus".into(), name: "Opus".into(), detail: None },
                ],
            },
            Setting {
                id: "effort".into(),
                name: "Effort".into(),
                role: Role::Effort,
                current: "medium".into(),
                choices: vec![
                    Choice { id: "medium".into(), name: "Medium".into(), detail: None },
                    Choice { id: "high".into(), name: "High".into(), detail: None },
                ],
            },
        ];
        super::Workspace::apply_thread_picks(&mut warm, picks.clone());
        assert_eq!(warm.current_picks(), picks);
    }

    #[test]
    fn prune_file_mentions_caps_to_32_most_recent() {
        use super::{FileMention, MAX_FILE_MENTION_HISTORY, prune_file_mentions};

        let mut mentions: Vec<FileMention> = (0..45)
            .map(|i| FileMention {
                token: format!("tok-{i}"),
                label: format!("file-{i}.rs"),
                sent: format!("@src/file-{i}.rs"),
                reference: format!("src/file-{i}.rs"),
                icon: "file".into(),
            })
            .collect();

        prune_file_mentions(&mut mentions);
        assert_eq!(mentions.len(), MAX_FILE_MENTION_HISTORY);
        assert_eq!(mentions.first().unwrap().token, "tok-13");
        assert_eq!(mentions.last().unwrap().token, "tok-44");
    }

    #[test]
    fn sync_thread_work_mode_tracks_plan_and_restores_build_choice() {
        use crate::agent::{Choice, Command, Role, Setting};
        use crate::model::{Session, Thread, WorkMode};

        let mut thread = Thread::new(1, 0);
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        thread.session = Some(Session {
            generation: 1,
            commands: tx,
            _driver: gpui::Task::ready(()),
            _listener: gpui::Task::ready(()),
        });
        thread.settings = vec![Setting {
            id: "mode".into(),
            name: "Mode".into(),
            role: Role::Mode,
            current: "code".into(),
            choices: vec![
                Choice { id: "code".into(), name: "Code".into(), detail: None },
                Choice { id: "plan".into(), name: "Plan".into(), detail: None },
            ],
        }];

        thread.work_mode = WorkMode::Plan;
        super::Workspace::sync_thread_work_mode(&mut thread);
        assert_eq!(thread.build_mode_choice.as_deref(), Some("code"));
        assert_eq!(thread.settings[0].current, "plan");

        thread.work_mode = WorkMode::Build;
        super::Workspace::sync_thread_work_mode(&mut thread);
        assert_eq!(thread.settings[0].current, "code");
        assert!(thread.build_mode_choice.is_none());

        let mut seen = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            seen.push(cmd);
        }
        assert!(matches!(seen[0], Command::SetPlanMode(true)));
        assert!(matches!(
            seen[1],
            Command::Set { ref setting, ref choice } if setting == "mode" && choice == "plan"
        ));
        assert!(matches!(seen[2], Command::SetPlanMode(false)));
        assert!(matches!(
            seen[3],
            Command::Set { ref setting, ref choice } if setting == "mode" && choice == "code"
        ));
    }

    #[test]
    fn format_unconsumed_shell_outputs_formats_xml_frame() {
        use crate::model::{Block, ShellExecution, Thread};

        let mut thread = Thread::new(1, 0);
        thread.blocks.push(Block::Shell(ShellExecution {
            id: 1,
            command: "cargo test --lib".into(),
            cwd: std::path::PathBuf::from("/tmp"),
            output: "ok\n".into(),
            exit_code: Some(0),
            running: false,
            attached_to_agent: true,
            consumed: false,
            at: 100,
        }));
        thread.blocks.push(Block::Shell(ShellExecution {
            id: 2,
            command: "ignored".into(),
            cwd: std::path::PathBuf::from("/tmp"),
            output: "old".into(),
            exit_code: Some(1),
            running: false,
            attached_to_agent: true,
            consumed: true,
            at: 200,
        }));
        let formatted = super::Workspace::format_unconsumed_shell_outputs(&thread);
        assert_eq!(
            formatted,
            "<shell_output command=\"cargo test --lib\" exit_code=\"0\">\nok\n</shell_output>"
        );
        thread.mark_shell_outputs_consumed();
        assert!(super::Workspace::format_unconsumed_shell_outputs(&thread).is_empty());
    }

    #[test]
    fn attach_pending_thread_context_preserves_and_consumes_atomically() {
        use crate::model::{Block, ShellExecution, Thread};

        let mut thread = Thread::new(1, 0);
        thread.pending_fork_context = Some("fork summary".into());
        thread.blocks.push(Block::Shell(ShellExecution {
            id: 1,
            command: "git status".into(),
            cwd: std::path::PathBuf::from("/tmp"),
            output: "clean\n".into(),
            exit_code: Some(0),
            running: false,
            attached_to_agent: true,
            consumed: false,
            at: 100,
        }));

        let combined = super::Workspace::attach_pending_thread_context(&mut thread, "fix bug".into());
        assert!(combined.contains("fork summary"));
        assert!(combined.contains("<shell_output command=\"git status\" exit_code=\"0\">\nclean\n</shell_output>"));
        assert!(combined.ends_with("fix bug"));
        assert!(thread.pending_fork_context.is_none());
        assert!(thread.unconsumed_shell_outputs().is_empty());
    }

    #[test]
    fn run_bounded_shell_command_cancels_compound_process_group_quickly() {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        };
        use std::time::{Duration, Instant};

        let child_slot: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_trigger = cancelled.clone();
        let slot_trigger = child_slot.clone();

        std::thread::spawn(move || {
            for _ in 0..40 {
                if slot_trigger.lock().unwrap().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            cancel_trigger.store(true, Ordering::Relaxed);
        });

        let started = Instant::now();
        let (output, exit_code) = super::run_bounded_shell_command(
            "sleep 30; echo should-not-run",
            std::path::Path::new("/tmp"),
            &child_slot,
            &cancelled,
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(exit_code.is_none());
        assert!(output.contains("[stopped]"));
        assert!(!output.contains("should-not-run"));
    }
}

fn run_bounded_shell_command(
    cmd: &str,
    cwd: &std::path::Path,
    child_slot: &std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>>,
    cancelled: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> (String, Option<i32>) {
    const CAP: usize = 64 * 1024;
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    let mut cmd_builder = std::process::Command::new("sh");
    cmd_builder
        .arg("-lc")
        .arg(cmd)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd_builder.process_group(0);
    }
    let spawned = cmd_builder.spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(err) => return (format!("Failed to start command: {err}"), None),
    };
    let stdout_rx = child.stdout.take().map(|r| spawn_pipe_reader(r, CAP));
    let stderr_rx = child.stderr.take().map(|r| spawn_pipe_reader(r, CAP));
    if let Ok(mut guard) = child_slot.lock() {
        *guard = Some(child);
    }

    let started = std::time::Instant::now();
    let mut exit_status = None;
    let mut timed_out = false;
    loop {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(mut guard) = child_slot.lock()
                && let Some(c) = guard.as_mut()
            {
                Workspace::kill_process_and_group(c);
                let _ = c.wait();
            }
            break;
        }
        if let Ok(mut guard) = child_slot.lock()
            && let Some(c) = guard.as_mut()
            && let Ok(Some(status)) = c.try_wait()
        {
            exit_status = Some(status);
            break;
        }
        if started.elapsed() >= TIMEOUT {
            timed_out = true;
            if let Ok(mut guard) = child_slot.lock()
                && let Some(c) = guard.as_mut()
            {
                Workspace::kill_process_and_group(c);
                let _ = c.wait();
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    if let Ok(mut guard) = child_slot.lock() {
        *guard = None;
    }

    let wait_timeout = std::time::Duration::from_millis(if timed_out
        || cancelled.load(std::sync::atomic::Ordering::Relaxed)
    {
        250
    } else {
        2000
    });
    let (out_bytes, out_trunc) = stdout_rx
        .and_then(|rx| rx.recv_timeout(wait_timeout).ok())
        .unwrap_or_default();
    let (err_bytes, err_trunc) = stderr_rx
        .and_then(|rx| rx.recv_timeout(wait_timeout).ok())
        .unwrap_or_default();

    let mut combined = String::from_utf8_lossy(&out_bytes).into_owned();
    let err_str = String::from_utf8_lossy(&err_bytes);
    if !err_str.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&err_str);
    }
    let mut truncated = out_trunc || err_trunc;
    if combined.len() > CAP {
        let mut end = CAP;
        while !combined.is_char_boundary(end) {
            end -= 1;
        }
        combined.truncate(end);
        truncated = true;
    }
    if truncated {
        combined.push_str("\n… (output truncated)");
    }
    if timed_out {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("[command timed out after 30s]");
    } else if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("[stopped]");
    }
    let exit_code = if timed_out || cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        None
    } else {
        exit_status.and_then(|s| s.code())
    };
    (combined, exit_code)
}

fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    mut reader: R,
    cap: usize,
) -> std::sync::mpsc::Receiver<(Vec<u8>, bool)> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut truncated = false;
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() < cap {
                        let take = (cap - buf.len()).min(n);
                        buf.extend_from_slice(&chunk[..take]);
                        if take < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
            }
        }
        let _ = tx.send((buf, truncated));
    });
    rx
}

const MAX_FILE_MENTION_HISTORY: usize = 32;

/// Retain at most the 32 most recent `FileMention` entries so long threads do
/// not accumulate unbounded stale metadata across turns.
fn prune_file_mentions(mentions: &mut Vec<FileMention>) {
    if mentions.len() > MAX_FILE_MENTION_HISTORY {
        let excess = mentions.len() - MAX_FILE_MENTION_HISTORY;
        mentions.drain(..excess);
    }
}

/// Whether two paths refer to the same folder, even across symlinks or spellings.
pub(super) fn same_folder(a: &Path, b: &Path) -> bool {
    a == b
        || std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(b).ok())
            .is_some_and(|(ca, cb)| ca == cb)
}

fn resolve_active_roots(
    roots: Vec<PathBuf>,
    worktrees: Option<&std::collections::BTreeMap<PathBuf, PathBuf>>,
) -> Vec<PathBuf> {
    let Some(worktrees) = worktrees.filter(|w| !w.is_empty()) else {
        return roots;
    };
    roots
        .into_iter()
        .map(|root| worktrees.get(&root).cloned().unwrap_or(root))
        .collect()
}

/// Consume a pending handoff seed only when the target thread matches `thread_id`.
fn take_matching_handoff_seed(
    slot: &mut Option<(usize, String)>,
    thread_id: usize,
) -> Option<String> {
    if slot.as_ref().is_some_and(|(id, _)| *id == thread_id) {
        slot.take().map(|(_, digest)| digest)
    } else {
        None
    }
}

/// How many choices a question offers the cursor; none for a typed answer.
fn choice_count(kind: &agent::QuestionKind) -> usize {
    choice_values(kind).len()
}

/// The values of a question's choices, in the order they're drawn.
fn choice_values(kind: &agent::QuestionKind) -> Vec<String> {
    match kind {
        agent::QuestionKind::Single(c) | agent::QuestionKind::Multi(c) => c.iter().map(|c| c.value.clone()).collect(),
        agent::QuestionKind::Yes => vec!["true".into(), "false".into()],
        _ => Vec::new(),
    }
}
