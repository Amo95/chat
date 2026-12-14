//! The ⌘ K panel: one box to jump to a tab, a thread or a project, or to run
//! any of the app's commands. With nothing typed it offers the open tabs, the
//! threads touched last and every command; typing ranks them all together.
use super::{ui::*, *};
use crate::{
    icons::Glyph,
    pstack::PStackPhase,
    settings::{AppearanceMode, LightThemePreset, ThemePreset},
};
use gpui_component::{
    Icon, IconName,
    input::{Input, InputState},
    kbd::Kbd,
    scroll::ScrollableElement,
};

/// Rows the panel lists at most once something is typed.
const SHOWN: usize = 40;
/// Threads offered with nothing typed.
const RECENT_THREADS: usize = 6;

/// Category filter pills for the Spotlight CommandMenu.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum LauncherCategory {
    #[default]
    All,
    Threads,
    Files,
    Actions,
    Git,
}

impl LauncherCategory {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Threads,
        Self::Files,
        Self::Actions,
        Self::Git,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Threads => "Threads",
            Self::Files => "Files",
            Self::Actions => "Actions",
            Self::Git => "Git",
        }
    }

    pub fn cycle(self, step: isize) -> Self {
        let idx = Self::ALL.iter().position(|c| *c == self).unwrap_or(0) as isize;
        let next = (idx + step).rem_euclid(Self::ALL.len() as isize) as usize;
        Self::ALL[next]
    }
}

/// Filter pills for the Color Theme picker.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum ThemeFilter {
    #[default]
    All,
    Light,
    Dark,
}

impl ThemeFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    pub fn cycle(self, step: isize) -> Self {
        let idx = Self::ALL.iter().position(|f| *f == self).unwrap_or(0) as isize;
        let next = (idx + step).rem_euclid(Self::ALL.len() as isize) as usize;
        Self::ALL[next]
    }
}

/// What the ⌘K panel is currently showing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum LauncherMode {
    #[default]
    Normal,
    Themes,
}

pub(super) struct Launcher {
    pub input: Entity<InputState>,
    restore_focus: Option<FocusHandle>,
    pub open: bool,
    pub mode: LauncherMode,
    pub category: LauncherCategory,
    pub theme_filter: ThemeFilter,
    pub selected: usize,
    pub scroll: ScrollHandle,
    theme_restore: Option<(AppearanceMode, ThemePreset, LightThemePreset, bool)>,
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search tabs, threads, files and commands…")
        });
        cx.subscribe(&input, |s, _, e: &gpui_component::input::InputEvent, cx| {
            if let gpui_component::input::InputEvent::Change = e {
                s.launcher.selected = 0;
                s.launcher.scroll.scroll_to_item(0);
                cx.notify();
            }
        })
        .detach();
        Self {
            input,
            restore_focus: None,
            open: false,
            mode: LauncherMode::Normal,
            category: LauncherCategory::All,
            theme_filter: ThemeFilter::All,
            selected: 0,
            scroll: ScrollHandle::new(),
            theme_restore: None,
        }
    }
}

enum Target {
    Command(Box<dyn Action>),
    /// Run a built-in P-Stack workflow phase prompt in the active thread.
    PStack(PStackPhase),
    /// Start a fresh thread seeded with a compact digest of the current thread.
    CompactAndContinue,
    /// Have the current agent write a handoff note, then continue in a fresh thread.
    HandoffWithNote,
    /// Start a fresh thread to generate initial `.codebase-indexer/docs/` files.
    IndexCodebase,
    /// Start a fresh thread to incrementally update `.codebase-indexer/docs/`.
    UpdateCodebaseIndex,
    UpdateCodebaseIndexInCurrentSession,
    /// A tab of the current project, by its id.
    Tab(usize),
    /// A thread by its project's index and its own id.
    Thread(usize, usize),
    Project(usize),
    /// Open a project file in a tab.
    File(PathBuf),
    /// Open a Git diff for a changed file.
    GitDiff(PathBuf, bool),
    /// Open the native commit graph for a repository root.
    Commits(PathBuf),
    /// Flip immediately between Light and Dark mode.
    ToggleLightDark,
    /// Open the Color Theme picker (⌘K ⌘T).
    OpenThemePicker,
    /// Set appearance mode (System, Light, or Dark).
    SetAppearanceMode(AppearanceMode),
    /// Switch to a specific dark theme preset.
    SetDarkTheme(ThemePreset),
    /// Switch to a specific light theme preset.
    SetLightTheme(LightThemePreset),
}

struct Item {
    icon: Icon,
    name: String,
    detail: String,
    target: Target,
    /// The heading it's listed under while nothing is typed.
    section: &'static str,
}

fn action_commands() -> Vec<(&'static str, Icon, Box<dyn Action>)> {
    vec![
        ("New Thread", Glyph::Compose.into(), Box::new(NewThread)),
        ("Quick Composer", Glyph::Compose.into(), Box::new(OpenQuickComposer)),
        (
            "New Thread in Worktree",
            Glyph::Graph.into(),
            Box::new(NewWorktreeThread),
        ),
        (
            "Open Terminal",
            Glyph::Terminal.into(),
            Box::new(OpenTerminal),
        ),
        (
            "New Terminal",
            Glyph::Terminal.into(),
            Box::new(NewTerminalSession),
        ),
        (
            "Toggle Split Pane",
            Glyph::Columns.into(),
            Box::new(ToggleSplitPane),
        ),
        ("Go to File", IconName::Search.into(), Box::new(FindInFiles)),
        (
            "Find in Thread",
            IconName::Search.into(),
            Box::new(FindInThread),
        ),
        (
            "Add Project",
            Glyph::FolderPlus.into(),
            Box::new(AddProject),
        ),
        ("Show Context", Glyph::Gauge.into(), Box::new(ShowContext)),
        ("Purge Dead Context", Glyph::Gauge.into(), Box::new(PurgeDeadContext)),
        (
            "Run Shadow Verifier",
            IconName::CircleCheck.into(),
            Box::new(RunShadowVerifier),
        ),
        (
            "Scout-to-Surgeon (from composer)",
            Glyph::Zap.into(),
            Box::new(RunScoutToSurgeon),
        ),
        (
            "Worktree A/B Race (from composer)",
            Glyph::Graph.into(),
            Box::new(StartWorktreeRace),
        ),
        (
            "Show Changes",
            Glyph::FileDiff.into(),
            Box::new(ShowChanges),
        ),
        ("Show Files", Glyph::Files.into(), Box::new(ShowFiles)),
        ("Show Companion Repos", Glyph::Link.into(), Box::new(ShowCompanions)),
        ("Dev Servers: Open", Glyph::Play.into(), Box::new(OpenDevServers)),
        ("Dev Servers: Start All", Glyph::Play.into(), Box::new(StartAllDevServers)),
        ("Dev Servers: Stop All", Glyph::Stop.into(), Box::new(StopAllDevServers)),
        (
            "Toggle Threads Sidebar",
            IconName::PanelLeft.into(),
            Box::new(ToggleThreads),
        ),
        (
            "Toggle Side Panel",
            IconName::PanelRight.into(),
            Box::new(ToggleSide),
        ),
        ("Next Tab", IconName::ChevronRight.into(), Box::new(NextTab)),
        (
            "Previous Tab",
            IconName::ChevronLeft.into(),
            Box::new(PreviousTab),
        ),
        ("Go Back", IconName::ArrowLeft.into(), Box::new(GoBack)),
        (
            "Go Forward",
            IconName::ArrowRight.into(),
            Box::new(GoForward),
        ),
        (
            "Preferences",
            IconName::Settings.into(),
            Box::new(OpenPreferences),
        ),
        (
            "Switch Build / Plan mode",
            Glyph::Brain.into(),
            Box::new(ToggleWorkMode),
        ),
        (
            "Toggle Monospace-First UI",
            Glyph::FileType.into(),
            Box::new(ToggleMonospaceUi),
        ),
        (
            "Prototypes",
            Glyph::Sparkle.into(),
            Box::new(OpenPrototypes),
        ),
        (
            "Toggle Snow",
            Glyph::Sparkle.into(),
            Box::new(ToggleSnow),
        ),
        (
            "Toggle Shooting Stars",
            Glyph::Sparkle.into(),
            Box::new(ToggleShootingStars),
        ),
    ]
}

fn pstack_icon(phase: PStackPhase) -> Icon {
    match phase {
        PStackPhase::Plan => Glyph::Brain.into(),
        PStackPhase::Patch => Glyph::Pencil.into(),
        PStackPhase::Prove => Glyph::ShieldCheck.into(),
        PStackPhase::Polish => Glyph::Sparkle.into(),
    }
}

/// The app's commands as the panel names them.
fn commands() -> Vec<Item> {
    let mut actions = action_commands().into_iter().map(|(name, icon, action)| Item {
        icon,
        name: name.into(),
        detail: String::new(),
        target: Target::Command(action),
        section: "Commands",
    });
    let mut items = Vec::new();
    if let Some(new_thread) = actions.next() {
        items.push(new_thread);
    }
    items.push(Item {
        icon: IconName::Palette.into(),
        name: "Color Theme".into(),
        detail: "Choose a light or dark theme".into(),
        target: Target::OpenThemePicker,
        section: "Commands",
    });
    items.push(Item {
        icon: IconName::Palette.into(),
        name: "Toggle Light / Dark Mode".into(),
        detail: "Flip between your Light and Dark themes".into(),
        target: Target::ToggleLightDark,
        section: "Commands",
    });
    items.push(Item {
        icon: Glyph::Archive.into(),
        name: "Compact & Continue".into(),
        detail: "Start a fresh thread with a compact digest of the current thread".into(),
        target: Target::CompactAndContinue,
        section: "Commands",
    });
    items.push(Item {
        icon: Glyph::Pencil.into(),
        name: "Hand off with a Note".into(),
        detail: "Have the current agent write a handoff note and continue in a fresh thread".into(),
        target: Target::HandoffWithNote,
        section: "Commands",
    });
    items.push(Item {
        icon: Glyph::FileCode.into(),
        name: "Index Codebase".into(),
        detail: "Generate lean codebase index docs for the current project".into(),
        target: Target::IndexCodebase,
        section: "Commands",
    });
    items.push(Item {
        icon: Glyph::RotateCcw.into(),
        name: "Update Codebase Index".into(),
        detail: "Incrementally update codebase index docs in a new thread".into(),
        target: Target::UpdateCodebaseIndex,
        section: "Commands",
    });
    items.push(Item {
        icon: Glyph::RotateCcw.into(),
        name: "Update Codebase Index (Current Session)".into(),
        detail: "Incrementally update codebase index docs in the active thread".into(),
        target: Target::UpdateCodebaseIndexInCurrentSession,
        section: "Commands",
    });
    for phase in PStackPhase::ALL {
        items.push(Item {
            icon: pstack_icon(phase),
            name: phase.title().into(),
            detail: phase.subtitle().into(),
            target: Target::PStack(phase),
            section: "Commands",
        });
    }
    items.extend(actions);
    items
}

/// How well `query` (lowercase, no spaces) fits `text`: its characters in
/// order, scoring runs, word starts and a match at the very start.
fn score(query: &[char], text: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut score = 0;
    let mut last: Option<usize> = None;
    let mut from = 0;
    for q in query {
        let i = from + text[from..].iter().position(|c| c == q)?;
        if last.is_some_and(|l| i == l + 1) {
            score += 8;
        }
        if i == 0 || !text[i - 1].is_alphanumeric() {
            score += 10;
        }
        last = Some(i);
        from = i + 1;
    }
    if text
        .iter()
        .collect::<String>()
        .starts_with(&query.iter().collect::<String>())
    {
        score += 30;
    }
    Some(score - text.len() as i32 / 8)
}

impl Workspace {
    pub(super) fn open_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.launcher.open && self.launcher.mode == LauncherMode::Normal {
            return self.close_launcher(window, cx);
        }
        if !self.launcher.open {
            self.launcher.restore_focus = window.focused(cx);
        }
        self.launcher.theme_restore = None;
        self.launcher.open = true;
        self.launcher.mode = LauncherMode::Normal;
        self.launcher.category = LauncherCategory::All;
        self.launcher.selected = 0;
        self.launcher.scroll.scroll_to_item(0);
        self.ensure_mention_index(cx);
        self.launcher.input.update(cx, |s, cx| {
            s.set_placeholder("Search tabs, threads, files and commands…", window, cx);
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn open_theme_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.launcher.open {
            self.launcher.restore_focus = window.focused(cx);
        }
        if self.launcher.theme_restore.is_none() {
            self.launcher.theme_restore = Some((
                self.settings.appearance_mode,
                self.settings.theme_preset,
                self.settings.light_theme_preset,
                palette(cx).dark,
            ));
        }
        self.launcher.open = true;
        self.launcher.mode = LauncherMode::Themes;
        self.launcher.theme_filter = ThemeFilter::All;
        self.launcher.input.update(cx, |s, cx| {
            s.set_placeholder("Select Color Theme", window, cx);
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        let colors = palette(cx);
        let items = self.theme_picker_items(colors);
        let active = items
            .iter()
            .position(|item| match item.target {
                Target::SetLightTheme(p) => !colors.dark && self.settings.light_theme_preset == p,
                Target::SetDarkTheme(p) => colors.dark && self.settings.theme_preset == p,
                _ => false,
            })
            .unwrap_or(0);
        self.launcher.selected = active;
        self.launcher.scroll.scroll_to_item(active);
        cx.notify();
    }

    pub(super) fn close_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((mode, dark, light, _)) = self.launcher.theme_restore.take() {
            self.settings.appearance_mode = mode;
            self.settings.theme_preset = dark;
            self.settings.light_theme_preset = light;
            self.apply_theme(window, cx);
        }
        self.launcher.open = false;
        self.launcher.mode = LauncherMode::Normal;
        self.launcher.input.update(cx, |s, cx| {
            s.set_placeholder("Search tabs, threads, files and commands…", window, cx);
        });
        if let Some(focus) = self.launcher.restore_focus.take() {
            focus.focus(window);
        } else {
            self.focus.focus(window);
        }
        cx.notify();
    }

    pub(super) fn set_launcher_category(
        &mut self,
        category: LauncherCategory,
        cx: &mut Context<Self>,
    ) {
        if self.launcher.category == category {
            return;
        }
        self.launcher.category = category;
        self.launcher.selected = 0;
        self.launcher.scroll.scroll_to_item(0);
        if category == LauncherCategory::Files {
            self.ensure_mention_index(cx);
        }
        cx.notify();
    }

    pub(super) fn set_theme_filter(&mut self, filter: ThemeFilter, cx: &mut Context<Self>) {
        if self.launcher.theme_filter == filter {
            return;
        }
        self.launcher.theme_filter = filter;
        self.launcher.selected = 0;
        self.launcher.scroll.scroll_to_item(0);
        cx.notify();
    }

    fn thread_launcher_items(&self, query_empty: bool, limit: Option<usize>) -> Vec<Item> {
        let many_projects = self.projects.len() > 1;
        let mut threads: Vec<(Option<i64>, usize, &Thread)> = self
            .projects
            .iter()
            .enumerate()
            .flat_map(|(p, project)| project.threads.iter().map(move |t| (t.last_active(), p, t)))
            .filter(|(_, p, t)| {
                self.project_visible(*p)
                    && !t.is_blank()
                    && !(*p == self.project
                        && self
                            .current_thread()
                            .is_some_and(|current| current.id == t.id))
            })
            .collect();
        threads.sort_by(|a, b| b.0.cmp(&a.0));
        if query_empty
            && let Some(cap) = limit
        {
            threads.truncate(cap);
        }
        threads
            .into_iter()
            .map(|(_, p, t)| {
                let detail = if many_projects {
                    self.projects[p].name.clone()
                } else {
                    String::new()
                };
                let icon = chrome::agent_glyph(self.settings.agents.get(t.agent));
                Item {
                    icon,
                    name: t.title.to_string(),
                    detail,
                    target: Target::Thread(p, t.id),
                    section: "Recent threads",
                }
            })
            .collect()
    }

    fn git_launcher_items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        if let Some(snapshot) = self.git_snapshot() {
            for entry in &snapshot.entries {
                let staged = entry.index != b' ' && entry.index != b'?';
                let status = entry.status(staged);
                let status_label = match status {
                    b'?' => "Untracked",
                    b'A' => "Added",
                    b'D' => "Deleted",
                    b'U' => "Conflict",
                    b'R' | b'C' => "Renamed",
                    _ if staged => "Staged",
                    _ => "Modified",
                };
                let name = entry
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                let detail = format!("{status_label} · {}", entry.path.display());
                items.push(Item {
                    icon: Glyph::FileDiff.into(),
                    name,
                    detail,
                    target: Target::GitDiff(snapshot.root.join(&entry.path), staged),
                    section: "Git changes",
                });
            }
            items.push(Item {
                icon: Glyph::Graph.into(),
                name: "View Commit Graph".into(),
                detail: snapshot.branch.clone(),
                target: Target::Commits(snapshot.root.clone()),
                section: "Git actions",
            });
        }
        items.push(Item {
            icon: Glyph::Branch.into(),
            name: "Show Changes".into(),
            detail: "Open Git changes panel".into(),
            target: Target::Command(Box::new(ShowChanges)),
            section: "Git actions",
        });
        items
    }

    fn theme_launcher_items(&self, colors: Palette) -> Vec<Item> {
        let mut items = Vec::new();
        for mode in AppearanceMode::ALL {
            let icon: Icon = match mode {
                AppearanceMode::System => Glyph::Monitor.into(),
                AppearanceMode::Light => IconName::Sun.into(),
                AppearanceMode::Dark => IconName::Moon.into(),
            };
            let detail = if self.settings.appearance_mode == mode {
                "Appearance · Active".to_string()
            } else {
                match mode {
                    AppearanceMode::System => "Appearance · Follow macOS".to_string(),
                    AppearanceMode::Light => format!("Appearance · {}", self.settings.light_theme_preset.label()),
                    AppearanceMode::Dark => format!("Appearance · {}", self.settings.theme_preset.label()),
                }
            };
            items.push(Item {
                icon,
                name: format!("Appearance: {}", mode.label()),
                detail,
                target: Target::SetAppearanceMode(mode),
                section: "Themes",
            });
        }
        for preset in LightThemePreset::ALL {
            let active = self.settings.light_theme_preset == preset && !colors.dark;
            let detail = if active {
                format!("Light · {} · Active", preset.subtitle())
            } else {
                format!("Light · {}", preset.subtitle())
            };
            items.push(Item {
                icon: IconName::Sun.into(),
                name: format!("Theme: {}", preset.label()),
                detail,
                target: Target::SetLightTheme(preset),
                section: "Themes",
            });
        }
        for preset in ThemePreset::ALL {
            let active = self.settings.theme_preset == preset && colors.dark;
            let detail = if active {
                format!("Dark · {} · Active", preset.subtitle())
            } else {
                format!("Dark · {}", preset.subtitle())
            };
            items.push(Item {
                icon: IconName::Moon.into(),
                name: format!("Theme: {}", preset.label()),
                detail,
                target: Target::SetDarkTheme(preset),
                section: "Themes",
            });
        }
        items
    }

    fn theme_picker_items(&self, colors: Palette) -> Vec<Item> {
        let (saved_dark, saved_light, saved_is_dark) = match self.launcher.theme_restore {
            Some((_, dark, light, was_dark)) => (dark, light, was_dark),
            None => (
                self.settings.theme_preset,
                self.settings.light_theme_preset,
                colors.dark,
            ),
        };
        let mut items = Vec::with_capacity(LightThemePreset::ALL.len() + ThemePreset::ALL.len());
        if matches!(self.launcher.theme_filter, ThemeFilter::All | ThemeFilter::Light) {
            for preset in LightThemePreset::ALL {
                let active = saved_light == preset && !saved_is_dark;
                items.push(Item {
                    icon: IconName::Sun.into(),
                    name: preset.label().to_string(),
                    detail: if active {
                        format!("{} · Current", preset.subtitle())
                    } else {
                        preset.subtitle().to_string()
                    },
                    target: Target::SetLightTheme(preset),
                    section: "Light Themes",
                });
            }
        }
        if matches!(self.launcher.theme_filter, ThemeFilter::All | ThemeFilter::Dark) {
            for preset in ThemePreset::ALL {
                let active = saved_dark == preset && saved_is_dark;
                items.push(Item {
                    icon: IconName::Moon.into(),
                    name: preset.label().to_string(),
                    detail: if active {
                        format!("{} · Current", preset.subtitle())
                    } else {
                        preset.subtitle().to_string()
                    },
                    target: Target::SetDarkTheme(preset),
                    section: "Dark Themes",
                });
            }
        }
        items
    }

    /// Everything the panel offers for what's typed, best first.
    fn launcher_items(&self, cx: &App) -> Vec<Item> {
        let colors = palette(cx);
        let raw_query = self.launcher.input.read(cx).value();
        let query: Vec<char> = raw_query
            .to_lowercase()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if self.launcher.mode == LauncherMode::Themes {
            let items = self.theme_picker_items(colors);
            if query.is_empty() {
                return items;
            }
            let mut light = Vec::new();
            let mut dark = Vec::new();
            for item in items {
                if let Some(s) = score(&query, &item.name) {
                    if matches!(item.target, Target::SetLightTheme(_)) {
                        light.push((s, item));
                    } else {
                        dark.push((s, item));
                    }
                }
            }
            light.sort_by(|a, b| b.0.cmp(&a.0));
            dark.sort_by(|a, b| b.0.cmp(&a.0));
            return light
                .into_iter()
                .chain(dark)
                .map(|(_, item)| item)
                .collect();
        }
        let mut items = match self.launcher.category {
            LauncherCategory::Files => {
                return self
                    .file_matches(&raw_query, SHOWN)
                    .into_iter()
                    .map(|c| {
                        let (glyph, _) = super::file_kind::file_kind(&c.path);
                        Item {
                            icon: Icon::empty().path(glyph),
                            name: c.label.clone(),
                            detail: c.detail.clone(),
                            target: Target::File(c.path.clone()),
                            section: "Files",
                        }
                    })
                    .collect();
            }
            LauncherCategory::Threads => self.thread_launcher_items(query.is_empty(), Some(SHOWN)),
            LauncherCategory::Actions => {
                let mut all = commands();
                all.extend(self.theme_launcher_items(colors));
                all
            }
            LauncherCategory::Git => self.git_launcher_items(),
            LauncherCategory::All => {
                let mut all = Vec::new();
                for t in self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| *i != self.active && t.kind != TabKind::Chat)
                    .map(|(_, t)| t)
                {
                    let (name, detail) = self.tab_name(&t.kind);
                    all.push(Item {
                        icon: chrome::tab_glyph(&t.kind),
                        name,
                        detail,
                        target: Target::Tab(t.id),
                        section: "Open tabs",
                    });
                }
                all.extend(self.thread_launcher_items(query.is_empty(), Some(RECENT_THREADS)));
                all.extend(commands());
                if !query.is_empty() {
                    all.extend(self.theme_launcher_items(colors));
                    for (i, project) in self
                        .projects
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != self.project && self.project_visible(*i))
                    {
                        all.push(Item {
                            icon: IconName::Folder.into(),
                            name: project.name.clone(),
                            detail: "Project".into(),
                            target: Target::Project(i),
                            section: "Projects",
                        });
                    }
                }
                all
            }
        };
        if !query.is_empty() {
            let mut ranked: Vec<(i32, Item)> = items
                .into_iter()
                .filter_map(|item| score(&query, &item.name).map(|s| (s, item)))
                .collect();
            // Stable: on a tie, the order above (tabs, threads, commands) holds.
            ranked.sort_by(|a, b| b.0.cmp(&a.0));
            items = ranked
                .into_iter()
                .take(SHOWN)
                .map(|(_, item)| item)
                .collect();
        }
        items
    }

    fn preview_theme_target(
        &mut self,
        target: &Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match *target {
            Target::SetLightTheme(preset) => {
                if self.settings.light_theme_preset == preset && !palette(cx).dark {
                    return;
                }
                self.settings.light_theme_preset = preset;
                self.settings.appearance_mode = AppearanceMode::Light;
                self.apply_theme(window, cx);
            }
            Target::SetDarkTheme(preset) => {
                if self.settings.theme_preset == preset && palette(cx).dark {
                    return;
                }
                self.settings.theme_preset = preset;
                self.settings.appearance_mode = AppearanceMode::Dark;
                self.apply_theme(window, cx);
            }
            _ => {}
        }
    }

    fn preview_theme_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.launcher.mode != LauncherMode::Themes {
            return;
        }
        let items = self.launcher_items(cx);
        let Some(item) = items.get(index) else {
            return;
        };
        self.launcher.selected = index;
        self.preview_theme_target(&item.target, window, cx);
        cx.notify();
    }

    pub(super) fn launcher_step(
        &mut self,
        step: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.launcher_items(cx);
        let n = items.len();
        if n == 0 {
            return;
        }
        self.launcher.selected =
            (self.launcher.selected as isize + step).rem_euclid(n as isize) as usize;
        self.launcher.scroll.scroll_to_item(self.launcher.selected);
        if self.launcher.mode == LauncherMode::Themes
            && let Some(item) = items.get(self.launcher.selected)
        {
            self.preview_theme_target(&item.target, window, cx);
        }
        cx.notify();
    }

    pub(super) fn launcher_pick(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut items = self.launcher_items(cx);
        let index = index.unwrap_or(self.launcher.selected);
        if index >= items.len() {
            return;
        }
        let item = items.swap_remove(index);
        if matches!(item.target, Target::OpenThemePicker) {
            self.open_theme_picker(window, cx);
            return;
        }
        self.launcher.theme_restore = None;
        self.close_launcher(window, cx);
        match item.target {
            Target::Command(action) => window.dispatch_action(action, cx),
            Target::PStack(phase) => self.start_pstack_phase(phase, window, cx),
            Target::CompactAndContinue => self.compact_and_continue(window, cx),
            Target::HandoffWithNote => self.request_fresh_handoff(true, window, cx),
            Target::IndexCodebase => self.index_codebase(window, cx),
            Target::UpdateCodebaseIndex => self.update_codebase_index(window, cx),
            Target::UpdateCodebaseIndexInCurrentSession => {
                self.update_codebase_index_in_current_session(window, cx);
            }
            Target::Tab(id) => {
                if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                    self.active = i;
                    self.focus_terminal(cx);
                }
            }
            Target::Thread(project, id) => {
                self.select_project(project, cx);
                if let Some(i) = self
                    .current_project()
                    .threads
                    .iter()
                    .position(|t| t.id == id)
                {
                    self.select_thread(i, cx);
                }
            }
            Target::Project(project) => self.select_project(project, cx),
            Target::File(path) => self.open(TabKind::File(path), cx),
            Target::GitDiff(path, staged) => self.open(TabKind::GitDiff(path, staged), cx),
            Target::Commits(root) => self.open(TabKind::Commits(root), cx),
            Target::ToggleLightDark => self.toggle_light_dark(window, cx),
            Target::OpenThemePicker => self.open_theme_picker(window, cx),
            Target::SetAppearanceMode(mode) => self.set_appearance_mode(mode, window, cx),
            Target::SetDarkTheme(preset) => self.set_theme_preset(preset, true, window, cx),
            Target::SetLightTheme(preset) => self.set_light_theme_preset(preset, true, window, cx),
        }
        cx.notify();
    }

    pub(super) fn launcher_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let theme_mode = self.launcher.mode == LauncherMode::Themes;
        let items = self.launcher_items(cx);
        let typed = !self.launcher.input.read(cx).value().trim().is_empty();
        let selected = self.launcher.selected.min(items.len().saturating_sub(1));
        let small = px(crate::theme::scaled_ui(11.));
        let active_pill_bg = if colors.dark {
            colors.selected
        } else {
            colors.background
        };
        let mut list = col()
            .id("launcher-items")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.launcher.scroll)
            .py_1();
        let mut section = "";
        for (i, item) in items.iter().enumerate() {
            let heading = if theme_mode && item.section != section {
                section = item.section;
                let (sec_icon, sec_count) = if item.section == "Light Themes" {
                    (IconName::Sun, items.iter().filter(|it| it.section == "Light Themes").count())
                } else {
                    (IconName::Moon, items.iter().filter(|it| it.section == "Dark Themes").count())
                };
                Some(
                    row()
                        .mx_2()
                        .px_2()
                        .pt(px(if i == 0 { 4. } else { 10. }))
                        .pb(px(4.))
                        .gap(px(6.))
                        .items_center()
                        .when(i > 0, |s| {
                            s.mt(px(6.))
                                .border_t_1()
                                .border_color(rgb(colors.border))
                        })
                        .child(
                            icon(sec_icon)
                                .size(px(12.))
                                .text_color(rgb(colors.muted)),
                        )
                        .child(
                            div()
                                .text_size(small)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.muted))
                                .child(item.section),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h(px(1.))
                                .bg(rgb(colors.row_border)),
                        )
                        .child(
                            div()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .text_color(rgb(colors.quiet))
                                .child(sec_count.to_string()),
                        ),
                )
            } else if !theme_mode && !typed && item.section != section {
                section = item.section;
                Some(
                    label(colors, item.section)
                        .px_3()
                        .pt(px(if i == 0 { 2. } else { 8. }))
                        .pb_1()
                        .text_size(small)
                        .text_color(rgb(colors.quiet)),
                )
            } else {
                None
            };
            let shortcut = match &item.target {
                Target::Command(action) => Kbd::binding_for_action(action.as_ref(), None, window),
                _ => None,
            };
            let chord_hint = matches!(item.target, Target::OpenThemePicker).then(|| {
                div()
                    .flex_shrink_0()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(colors.corner(4.)))
                    .bg(rgb(colors.background))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(10.5)))
                    .text_color(rgb(colors.muted))
                    .child("⌘K ⌘T")
            });
            let row = row()
                .id(("launcher-item", i))
                .h(px(30.))
                .mx_1()
                .px_2()
                .gap(px(8.))
                .rounded(px(colors.corner(6.)))
                .cursor_pointer()
                .when(i == selected, |s| s.bg(rgb(colors.selected)))
                .when(i != selected, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                .child(icon(item.icon.clone()).flex_shrink_0().text_color(rgb(colors.muted)))
                .child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .overflow_hidden()
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w_full()
                                .truncate()
                                .text_size(px(crate::theme::scaled_ui(13.)))
                                .text_color(rgb(colors.text))
                                .child(item.name.clone()),
                        )
                        .when(!item.detail.is_empty(), |s| {
                            s.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(crate::theme::scaled_ui(11.5)))
                                    .text_color(rgb(colors.quiet))
                                    .child(item.detail.clone()),
                            )
                        }),
                )
                .when_some(shortcut, |s, kbd| {
                    s.child(
                        div()
                            .flex_shrink_0()
                            .font_family(crate::theme::mono())
                            .child(kbd),
                    )
                })
                .children(chord_hint)
                .when(theme_mode, |s| {
                    s.on_hover(cx.listener(move |s, hovered: &bool, window, cx| {
                        if *hovered {
                            s.preview_theme_at(i, window, cx);
                        }
                    }))
                })
                .on_click(
                    cx.listener(move |s, _, window, cx| s.launcher_pick(Some(i), window, cx)),
                );
            list = list.child(col().children(heading).child(row));
        }
        if items.is_empty() {
            let empty_msg = if self.launcher.category == LauncherCategory::Files
                && self.mention_indexing
            {
                "Indexing project files…"
            } else {
                "Nothing matches."
            };
            list = list.child(
                label(colors, empty_msg)
                    .px_3()
                    .py_2()
                    .text_color(rgb(colors.muted)),
            );
        }
        let mut filter_bar = row()
            .flex_shrink_0()
            .px_3()
            .py(px(6.))
            .gap(px(4.))
            .items_center()
            .border_b_1()
            .border_color(rgb(colors.row_border));
        if theme_mode {
            for (i, filter) in ThemeFilter::ALL.into_iter().enumerate() {
                let active = self.launcher.theme_filter == filter;
                let pill_icon = match filter {
                    ThemeFilter::All => None,
                    ThemeFilter::Light => Some(IconName::Sun),
                    ThemeFilter::Dark => Some(IconName::Moon),
                };
                let pill = row()
                    .id(("launcher-theme-filter", i))
                    .debug_selector(move || {
                        format!("launcher-theme-filter-{}", filter.label().to_lowercase())
                    })
                    .h(px(22.))
                    .px(px(8.))
                    .gap(px(5.))
                    .items_center()
                    .rounded(px(colors.corner(6.)))
                    .cursor_pointer()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .when(active, |s| {
                        s.bg(rgb(active_pill_bg))
                            .border_1()
                            .border_color(rgb(colors.border))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                            .shadow_xs()
                    })
                    .when(!active, |s| {
                        s.text_color(rgb(colors.muted))
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    })
                    .when_some(pill_icon, |s, ic| {
                        s.child(icon(ic).size(px(11.5)))
                    })
                    .child(filter.label())
                    .on_click(cx.listener(move |s, _, _, cx| s.set_theme_filter(filter, cx)));
                filter_bar = filter_bar.child(pill);
            }
        } else {
            for (i, cat) in LauncherCategory::ALL.into_iter().enumerate() {
                let active = self.launcher.category == cat;
                let pill = row()
                    .id(("launcher-cat", i))
                    .debug_selector(move || format!("launcher-cat-{}", cat.label().to_lowercase()))
                    .h(px(22.))
                    .px(px(8.))
                    .items_center()
                    .rounded(px(colors.corner(6.)))
                    .cursor_pointer()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .when(active, |s| {
                        s.bg(rgb(active_pill_bg))
                            .border_1()
                            .border_color(rgb(colors.border))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                            .shadow_xs()
                    })
                    .when(!active, |s| {
                        s.text_color(rgb(colors.muted))
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    })
                    .child(cat.label())
                    .on_click(cx.listener(move |s, _, _, cx| s.set_launcher_category(cat, cx)));
                filter_bar = filter_bar.child(pill);
            }
        }
        let footer = if theme_mode {
            row()
                .flex_shrink_0()
                .h(px(28.))
                .px_3()
                .gap(px(12.))
                .items_center()
                .border_t_1()
                .border_color(rgb(colors.row_border))
                .bg(rgb(colors.panel))
                .child(legend_chip(colors, "↑↓", "Preview"))
                .child(legend_chip(colors, "Tab", "Filter"))
                .child(legend_chip(colors, "↵", "Apply"))
                .child(legend_chip(colors, "Esc", "Cancel"))
        } else {
            row()
                .flex_shrink_0()
                .h(px(28.))
                .px_3()
                .gap(px(12.))
                .items_center()
                .border_t_1()
                .border_color(rgb(colors.row_border))
                .bg(rgb(colors.panel))
                .child(legend_chip(colors, "↑↓", "Select"))
                .child(legend_chip(colors, "Tab", "Filter"))
                .child(legend_chip(colors, "↵", "Open"))
                .child(legend_chip(colors, "Esc", "Close"))
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(72.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, window, cx| s.close_launcher(window, cx)),
            )
            .child(
                col()
                    .id("launcher")
                    .key_context("Launcher")
                    .w(px(560.))
                    .max_h(px(460.))
                    .map(|s| colors.frosted(s, colors.popover_bg(), px(colors.corner(10.))))
                    .border_1()
                    .border_color(rgb(colors.popover_border))
                    .rounded(px(colors.corner(10.)))
                    .shadow_lg()
                    .overflow_hidden()
                    .debug_selector(|| "launcher".into())
                    .capture_key_down(cx.listener(|s, e: &KeyDownEvent, _, cx| {
                        let key = e.keystroke.key.as_str();
                        if key == "tab" {
                            let step = if e.keystroke.modifiers.shift { -1 } else { 1 };
                            if s.launcher.mode == LauncherMode::Themes {
                                s.set_theme_filter(s.launcher.theme_filter.cycle(step), cx);
                            } else {
                                s.set_launcher_category(s.launcher.category.cycle(step), cx);
                            }
                            cx.stop_propagation();
                        } else if (key == "left" || key == "right")
                            && s.launcher.input.read(cx).value().is_empty()
                            && !e.keystroke.modifiers.platform
                            && !e.keystroke.modifiers.control
                            && !e.keystroke.modifiers.alt
                        {
                            let step = if key == "left" { -1 } else { 1 };
                            if s.launcher.mode == LauncherMode::Themes {
                                s.set_theme_filter(s.launcher.theme_filter.cycle(step), cx);
                            } else {
                                s.set_launcher_category(s.launcher.category.cycle(step), cx);
                            }
                            cx.stop_propagation();
                        }
                    }))
                    // Clicks inside stay inside.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        row()
                            .flex_shrink_0()
                            .h(px(40.))
                            .px_3()
                            .border_b_1()
                            .border_color(rgb(colors.border))
                            .child(
                                Input::new(&self.launcher.input)
                                    .flex_1()
                                    .appearance(false)
                                    .prefix(icon(if theme_mode {
                                        IconName::Palette
                                    } else {
                                        IconName::Search
                                    })
                                    .text_color(rgb(colors.muted))),
                            ),
                    )
                    .child(filter_bar)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(list)
                            .vertical_scrollbar(&self.launcher.scroll),
                    )
                    .child(footer),
            )
            .into_any_element()
    }
}

fn legend_chip(colors: Palette, keys: &'static str, label_text: &'static str) -> Div {
    row()
        .gap(px(4.))
        .items_center()
        .child(
            div()
                .px(px(4.))
                .py(px(1.))
                .rounded(px(colors.corner(4.)))
                .bg(rgb(colors.background))
                .border_1()
                .border_color(rgb(colors.row_border))
                .font_family(crate::theme::mono())
                .text_size(px(crate::theme::scaled_ui(10.5)))
                .text_color(rgb(colors.muted))
                .child(keys),
        )
        .child(
            div()
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(colors.quiet))
                .child(label_text),
        )
}

#[cfg(test)]
mod tests {
    use super::score;

    fn q(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn matches_characters_in_order() {
        assert!(score(&q("ot"), "Open Terminal").is_some());
        assert!(score(&q("oterm"), "Open Terminal").is_some());
        assert!(score(&q("to"), "Open Terminal").is_none());
    }

    #[test]
    fn prefers_word_starts_and_prefixes() {
        let term = score(&q("term"), "Open Terminal").unwrap();
        let scattered = score(&q("term"), "Toggle Threads Sidebar").unwrap_or(i32::MIN);
        assert!(term > scattered);
        assert!(
            score(&q("new"), "New Thread").unwrap()
                > score(&q("new"), "Go to File: renew").unwrap_or(i32::MIN)
        );
    }

    #[test]
    fn includes_pstack_and_compact_commands() {
        let items = super::commands();
        for phase in crate::pstack::PStackPhase::ALL {
            let item = items
                .iter()
                .find(|item| matches!(item.target, super::Target::PStack(p) if p == phase))
                .unwrap_or_else(|| panic!("missing launcher item for {phase:?}"));
            assert_eq!(item.name, phase.title());
            assert_eq!(item.detail, phase.subtitle());
            assert_eq!(item.section, "Commands");
        }

        let compact = items
            .iter()
            .find(|item| matches!(item.target, super::Target::CompactAndContinue))
            .expect("missing Compact & Continue launcher item");
        assert_eq!(compact.name, "Compact & Continue");
        assert_eq!(
            compact.detail,
            "Start a fresh thread with a compact digest of the current thread"
        );
        assert_eq!(compact.section, "Commands");

        let note = items
            .iter()
            .find(|item| matches!(item.target, super::Target::HandoffWithNote))
            .expect("missing Hand off with a Note launcher item");
        assert_eq!(note.name, "Hand off with a Note");
        assert_eq!(note.section, "Commands");
    }

    #[test]
    fn ranks_pstack_and_compact_queries() {
        assert!(score(&q("pstack"), "P-Stack: Plan").is_some());
        assert!(score(&q("plan"), "P-Stack: Plan").is_some());
        assert!(score(&q("patch"), "P-Stack: Patch").is_some());
        assert!(score(&q("prove"), "P-Stack: Prove").is_some());
        assert!(score(&q("polish"), "P-Stack: Polish").is_some());
        assert!(score(&q("compact"), "Compact & Continue").is_some());
        assert!(score(&q("prototypes"), "P-Stack: Prove").is_none());
        assert!(score(&q("prototypes"), "Compact & Continue").is_none());
    }

    #[test]
    fn includes_and_ranks_codebase_index_commands() {
        let items = super::commands();
        let index = items
            .iter()
            .find(|item| matches!(item.target, super::Target::IndexCodebase))
            .expect("missing Index Codebase launcher item");
        assert_eq!(index.name, "Index Codebase");
        assert!(!index.detail.is_empty());
        assert_eq!(index.section, "Commands");

        let update = items
            .iter()
            .find(|item| matches!(item.target, super::Target::UpdateCodebaseIndex))
            .expect("missing Update Codebase Index launcher item");
        assert_eq!(update.name, "Update Codebase Index");
        assert!(!update.detail.is_empty());
        assert_eq!(update.section, "Commands");

        let index_q: Vec<char> = "index".chars().collect();
        let index_score = score(&index_q, &index.name).unwrap();
        let update_for_index_score = score(&index_q, &update.name).unwrap();
        assert!(index_score > update_for_index_score);

        let update_q: Vec<char> = "update index"
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(score(&update_q, &update.name).is_some());
        assert!(score(&update_q, &index.name).is_none());
    }

    #[test]
    fn category_pills_cycle_and_wrap() {
        use super::LauncherCategory;

        assert_eq!(LauncherCategory::default(), LauncherCategory::All);
        assert_eq!(
            LauncherCategory::ALL.map(LauncherCategory::label),
            ["All", "Threads", "Files", "Actions", "Git"]
        );
        assert_eq!(LauncherCategory::All.cycle(1), LauncherCategory::Threads);
        assert_eq!(LauncherCategory::Git.cycle(1), LauncherCategory::All);
        assert_eq!(LauncherCategory::All.cycle(-1), LauncherCategory::Git);
    }

    #[test]
    fn includes_opencode_mode_and_theme_entries() {
        let items = super::commands();
        assert!(items.iter().any(|item| item.name == "Switch Build / Plan mode"));
        assert!(items.iter().any(|item| item.name == "Toggle Monospace-First UI"));
        assert!(
            crate::settings::ThemePreset::ALL
                .iter()
                .any(|preset| *preset == crate::settings::ThemePreset::OpenCode && preset.label() == "OpenCode")
        );
    }
}
