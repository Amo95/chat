//! What survives a restart, stored as JSON in Application Support: the projects on
//! the rail and the agents that can be started. No credentials live here; each
//! agent uses whatever sign-in its own CLI already holds.
pub use crate::agent::AgentSpec;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// What sending another message does while the agent is still working.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FollowUpMode {
    /// Hold the message until the current turn finishes.
    Queue,
    /// Deliver the message to the running turn immediately.
    #[default]
    Steer,
}

/// What orders the thread list, newest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadSort {
    /// The latest message sent or turn finished.
    #[default]
    LastActive,
    /// The first message sent.
    Created,
}

/// How a turn's thinking and tool calls show in the transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityMode {
    /// Never shown; edits that open a diff still are.
    Hidden,
    /// Shown while the turn runs, then folded into one line at its end.
    #[default]
    Summary,
    /// Always shown in place.
    Visible,
}

/// Whether Chat follows macOS appearance or pins light or dark mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearanceMode {
    #[default]
    System,
    Light,
    Dark,
}

impl AppearanceMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

/// The dark palette used when Chat is in dark mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreset {
    /// Chat's default: the soft, high-contrast Dracula palette.
    #[default]
    DraculaSoft,
    #[serde(alias = "opencode")]
    OpenCode,
    Ink,
    CatppuccinMocha,
    TokyoNight,
    GruvboxDark,
    RosePine,
    FlexokiDark,
    OneDark,
    Midnight,
    Nord,
    Kanagawa,
    Aurora,
    Dusk,
    Cosmos,
    Ember,
}

impl gpui::Global for ThemePreset {}

impl ThemePreset {
    pub const ALL: [Self; 16] = [
        Self::DraculaSoft,
        Self::OpenCode,
        Self::Ink,
        Self::CatppuccinMocha,
        Self::TokyoNight,
        Self::GruvboxDark,
        Self::RosePine,
        Self::FlexokiDark,
        Self::OneDark,
        Self::Midnight,
        Self::Nord,
        Self::Kanagawa,
        Self::Aurora,
        Self::Dusk,
        Self::Cosmos,
        Self::Ember,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::DraculaSoft => "Dracula Soft",
            Self::OpenCode => "OpenCode",
            Self::Ink => "Ink",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::TokyoNight => "Tokyo Night",
            Self::GruvboxDark => "Gruvbox Dark",
            Self::RosePine => "Rosé Pine",
            Self::FlexokiDark => "Flexoki Dark",
            Self::OneDark => "One Dark",
            Self::Midnight => "Midnight",
            Self::Nord => "Nord",
            Self::Kanagawa => "Kanagawa",
            Self::Aurora => "Aurora",
            Self::Dusk => "Dusk",
            Self::Cosmos => "Cosmos",
            Self::Ember => "Ember",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::DraculaSoft => "Soft violet",
            Self::OpenCode => "Warm near-black",
            Self::Ink => "Forest charcoal",
            Self::CatppuccinMocha => "Soothing pastel",
            Self::TokyoNight => "Blue slate",
            Self::GruvboxDark => "Warm retro",
            Self::RosePine => "Muted plum",
            Self::FlexokiDark => "Deep ink",
            Self::OneDark => "Classic slate",
            Self::Midnight => "Pure neutral",
            Self::Nord => "Arctic frost",
            Self::Kanagawa => "Sumi ink",
            Self::Aurora => "Emerald gradient",
            Self::Dusk => "Violet gradient",
            Self::Cosmos => "Starlight gradient",
            Self::Ember => "Warm gradient",
        }
    }
}

/// The light palette used when Chat is in light mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LightThemePreset {
    /// Chat's default neutral light palette.
    #[default]
    CrispLight,
    Paper,
    CatppuccinLatte,
    GruvboxLight,
    TokyoNightDay,
    RosePineDawn,
    FlexokiLight,
    OneLight,
    NordLight,
    MorningMist,
    Apricot,
    Matcha,
}

impl LightThemePreset {
    pub const ALL: [Self; 12] = [
        Self::CrispLight,
        Self::Paper,
        Self::CatppuccinLatte,
        Self::GruvboxLight,
        Self::TokyoNightDay,
        Self::RosePineDawn,
        Self::FlexokiLight,
        Self::OneLight,
        Self::NordLight,
        Self::MorningMist,
        Self::Apricot,
        Self::Matcha,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::CrispLight => "Crisp Light",
            Self::Paper => "Paper",
            Self::CatppuccinLatte => "Catppuccin Latte",
            Self::GruvboxLight => "Gruvbox Light",
            Self::TokyoNightDay => "Tokyo Night Day",
            Self::RosePineDawn => "Rosé Pine Dawn",
            Self::FlexokiLight => "Flexoki Light",
            Self::OneLight => "One Light",
            Self::NordLight => "Nord Light",
            Self::MorningMist => "Morning Mist",
            Self::Apricot => "Apricot",
            Self::Matcha => "Matcha",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::CrispLight => "Clean neutral",
            Self::Paper => "Warm stone",
            Self::CatppuccinLatte => "Soft cream",
            Self::GruvboxLight => "Warm parchment",
            Self::TokyoNightDay => "Cool silver",
            Self::RosePineDawn => "Rosy ivory",
            Self::FlexokiLight => "Book paper",
            Self::OneLight => "Classic light",
            Self::NordLight => "Snowy slate",
            Self::MorningMist => "Sky gradient",
            Self::Apricot => "Warm gradient",
            Self::Matcha => "Sage gradient",
        }
    }
}

/// Which kind of thread event raised an alert, matching OpenCode's three channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    /// A turn completed cleanly.
    Done,
    /// The agent is blocked waiting on permission approval or a question.
    Attention,
    /// A turn failed or the agent disconnected mid-turn.
    Error,
}

impl NotificationKind {
    #[cfg(test)]
    pub const ALL: [Self; 3] = [Self::Done, Self::Attention, Self::Error];

    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Done => "Done",
            Self::Attention => "Needs you",
            Self::Error => "Failed",
        }
    }

    pub const fn default_sound(self) -> NotificationSound {
        match self {
            Self::Done => NotificationSound::Bloom,
            Self::Attention => NotificationSound::Pulse,
            Self::Error => NotificationSound::Ember,
        }
    }
}

/// Audio cue played for a notification category (`None` mutes that category's audio).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationSound {
    None,
    #[default]
    Bloom,
    Chime,
    Marimba,
    Drop,
    Chord,
    Pulse,
    Tap,
    Ember,
    Sonar,
    Glass,
    Ping,
    Basso,
    Hero,
    Pop,
    Tink,
    Purr,
    Sosumi,
    Submarine,
    Bottle,
    Funk,
    Morse,
}

impl NotificationSound {
    pub const STUDIO: [Self; 9] = [
        Self::Bloom,
        Self::Chime,
        Self::Marimba,
        Self::Drop,
        Self::Chord,
        Self::Pulse,
        Self::Tap,
        Self::Ember,
        Self::Sonar,
    ];

    pub const SYSTEM: [Self; 12] = [
        Self::Glass,
        Self::Ping,
        Self::Basso,
        Self::Hero,
        Self::Pop,
        Self::Tink,
        Self::Purr,
        Self::Sosumi,
        Self::Submarine,
        Self::Bottle,
        Self::Funk,
        Self::Morse,
    ];

    pub const ALL: [Self; 22] = [
        Self::None,
        Self::Bloom,
        Self::Chime,
        Self::Marimba,
        Self::Drop,
        Self::Chord,
        Self::Pulse,
        Self::Tap,
        Self::Ember,
        Self::Sonar,
        Self::Glass,
        Self::Ping,
        Self::Basso,
        Self::Hero,
        Self::Pop,
        Self::Tink,
        Self::Purr,
        Self::Sosumi,
        Self::Submarine,
        Self::Bottle,
        Self::Funk,
        Self::Morse,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "Muted",
            Self::Bloom => "Bloom",
            Self::Chime => "Chime",
            Self::Marimba => "Marimba",
            Self::Drop => "Drop",
            Self::Chord => "Chord",
            Self::Pulse => "Pulse",
            Self::Tap => "Tap",
            Self::Ember => "Ember",
            Self::Sonar => "Sonar",
            Self::Glass => "Glass",
            Self::Ping => "Ping",
            Self::Basso => "Basso",
            Self::Hero => "Hero",
            Self::Pop => "Pop",
            Self::Tink => "Tink",
            Self::Purr => "Purr",
            Self::Sosumi => "Sosumi",
            Self::Submarine => "Submarine",
            Self::Bottle => "Bottle",
            Self::Funk => "Funk",
            Self::Morse => "Morse",
        }
    }

    /// Embedded 48kHz stereo WAV audio for built-in studio chimes.
    pub const fn embedded_wav(self) -> Option<&'static [u8]> {
        match self {
            Self::Bloom => Some(include_bytes!("../assets/sounds/bloom.wav")),
            Self::Chime => Some(include_bytes!("../assets/sounds/chime.wav")),
            Self::Marimba => Some(include_bytes!("../assets/sounds/marimba.wav")),
            Self::Drop => Some(include_bytes!("../assets/sounds/drop.wav")),
            Self::Chord => Some(include_bytes!("../assets/sounds/chord.wav")),
            Self::Pulse => Some(include_bytes!("../assets/sounds/pulse.wav")),
            Self::Tap => Some(include_bytes!("../assets/sounds/tap.wav")),
            Self::Ember => Some(include_bytes!("../assets/sounds/ember.wav")),
            Self::Sonar => Some(include_bytes!("../assets/sounds/sonar.wav")),
            _ => None,
        }
    }

    /// Name recognized by macOS `+[NSSound soundNamed:]` under `/System/Library/Sounds`.
    pub const fn system_name(self) -> Option<&'static str> {
        match self {
            Self::Glass => Some("Glass"),
            Self::Ping => Some("Ping"),
            Self::Basso => Some("Basso"),
            Self::Hero => Some("Hero"),
            Self::Pop => Some("Pop"),
            Self::Tink => Some("Tink"),
            Self::Purr => Some("Purr"),
            Self::Sosumi => Some("Sosumi"),
            Self::Submarine => Some("Submarine"),
            Self::Bottle => Some("Bottle"),
            Self::Funk => Some("Funk"),
            Self::Morse => Some("Morse"),
            _ => None,
        }
    }
}

/// Preset skill filter profiles that trim a project's catalog to relevant skills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillProfile {
    All,
    Minimal,
    Frontend,
    Rust,
    Review,
}

impl SkillProfile {
    pub const ALL: [SkillProfile; 5] = [
        Self::All,
        Self::Frontend,
        Self::Rust,
        Self::Review,
        Self::Minimal,
    ];

    pub const fn label(&self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Minimal => "Minimal",
            Self::Frontend => "Frontend",
            Self::Rust => "Rust",
            Self::Review => "Review",
        }
    }

    pub fn matches(&self, skill_name: &str, description: &str) -> bool {
        if *self == Self::All {
            return true;
        }
        let name = skill_name.to_ascii_lowercase();
        if matches!(name.as_str(), "codebase-indexer" | "codebase_indexer") {
            return true;
        }
        if *self == Self::Minimal {
            return has_any_token(
                &name,
                &[],
                &["ztk", "security", "debug", "plan", "test", "git", "compact", "pstack"],
            );
        }
        let desc = description.to_ascii_lowercase();
        match self {
            Self::All | Self::Minimal => unreachable!(),
            Self::Frontend => {
                let exact = ["ui", "uikit", "uis", "css", "scss", "emil", "ztk"];
                let prefixes = [
                    "design",
                    "redesign",
                    "frontend",
                    "animat",
                    "thumb",
                    "revisit",
                    "mobbin",
                    "minimalist",
                    "impeccable",
                    "browser",
                    "ztk",
                ];
                let phrases = ["front-end", "css"];
                matches_text(&name, &exact, &prefixes, &phrases)
                    || matches_text(&desc, &exact, &prefixes, &phrases)
            }
            Self::Rust => {
                let exact = ["ztk"];
                let prefixes = [
                    "rust",
                    "cargo",
                    "gpui",
                    "debug",
                    "security",
                    "ztk",
                    "cloudflare",
                    "wrangler",
                ];
                let has_perf = |text: &str| {
                    text.split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|tok| tok.starts_with("perf") && !tok.starts_with("perfect"))
                };
                matches_text(&name, &exact, &prefixes, &[])
                    || matches_text(&desc, &exact, &prefixes, &[])
                    || has_perf(&name)
                    || has_perf(&desc)
            }
            Self::Review => {
                let prefixes = ["review", "security", "debug", "audit", "test", "ztk"];
                let phrases = ["thumb-first"];
                matches_text(&name, &[], &prefixes, &phrases)
                    || matches_text(&desc, &[], &prefixes, &phrases)
            }
        }
    }
}

fn has_any_token(lower: &str, exact: &[&str], prefixes: &[&str]) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .any(|tok| exact.contains(&tok) || prefixes.iter().any(|p| tok.starts_with(p)))
}

fn matches_text(lower: &str, exact: &[&str], prefixes: &[&str], phrases: &[&str]) -> bool {
    phrases.iter().any(|p| lower.contains(p)) || has_any_token(lower, exact, prefixes)
}

/// A project on the rail: its main folder (where agents run and threads are
/// filed), the name it goes by, and any further folders it spans.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "SavedEntry")]
pub struct ProjectEntry {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
}

/// Earlier settings listed projects as bare paths.
#[derive(Deserialize)]
#[serde(untagged)]
enum SavedEntry {
    Path(PathBuf),
    Full {
        path: PathBuf,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        folders: Vec<PathBuf>,
        #[serde(default)]
        emoji: Option<String>,
    },
}
impl From<SavedEntry> for ProjectEntry {
    fn from(saved: SavedEntry) -> Self {
        match saved {
            SavedEntry::Path(path) => Self { path, name: None, folders: Vec::new(), emoji: None },
            SavedEntry::Full { path, name, folders, emoji } => Self { path, name, folders, emoji },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub projects: Vec<ProjectEntry>,
    /// Custom emoji for the top-level Chats project; unset uses the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chats_emoji: Option<String>,
    /// Folder projects deliberately removed from the sidebar. They are kept
    /// only to restore their display name and additional roots if re-added.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_projects: Vec<ProjectEntry>,
    /// Any command that speaks ACP on stdio can be listed here.
    pub agents: Vec<AgentSpec>,
    /// The agent new threads start with: the last one picked.
    pub agent: usize,
    /// Interface and code fonts by family name; unset means the default.
    pub ui_font: Option<String>,
    pub mono_font: Option<String>,
    /// Base sizes for interface copy and monospace content; unset means the default.
    pub ui_font_size: Option<f32>,
    pub mono_font_size: Option<f32>,
    /// Whether Chat follows macOS appearance or pins light or dark mode.
    #[serde(default)]
    pub appearance_mode: AppearanceMode,
    /// The palette to use for dark appearance.
    #[serde(default)]
    pub theme_preset: ThemePreset,
    /// The palette to use for light appearance.
    #[serde(default)]
    pub light_theme_preset: LightThemePreset,
    /// Render workspace UI labels with the monospace font instead of the UI sans font.
    #[serde(default)]
    pub monospace_ui: bool,
    /// How messages sent during a running turn are delivered.
    pub follow_up_mode: FollowUpMode,
    /// How thinking and tool calls show in the transcript.
    pub activity: ActivityMode,
    /// What orders the thread list.
    pub thread_sort: ThreadSort,
    /// Master switch for notifications and notification chimes; unset means enabled.
    pub notifications: Option<bool>,
    /// Notify when an agent finishes a turn (`Done`); unset means enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_done: Option<bool>,
    /// Notify when an agent needs permission or asks a question (`Attention`); unset means enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_attention: Option<bool>,
    /// Notify when a turn fails (`Error`); unset means enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_errors: Option<bool>,
    /// Sound cue when a turn finishes; unset means `Glass`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_done: Option<NotificationSound>,
    /// Sound cue when a thread needs permission or clarification; unset means `Ping`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_attention: Option<NotificationSound>,
    /// Sound cue when a turn fails; unset means `Basso`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_errors: Option<NotificationSound>,
    /// Whether event chimes still play when the thread is already open and focused; unset means enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_when_focused: Option<bool>,
    /// Columns per tab stop in code views; unset means the default (4).
    pub tab_width: Option<usize>,
    /// Whether code views draw indent guides; unset means they do.
    pub indent_guides: Option<bool>,
    /// The commit box's height, once dragged; unset means it grows with its text.
    pub commit_box_height: Option<f32>,
    /// Whether missions (tiny games from the status bar) are offered; unset means disabled.
    pub missions: Option<bool>,
    /// Whether ambient snowfall is shown in the chat pane; unset means disabled.
    pub snow: Option<bool>,
    /// Whether ambient shooting stars are shown in the chat pane; unset means disabled.
    pub shooting_stars: Option<bool>,
    /// Whether dark mode paints translucent glass over a blurred desktop; unset means enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glass: Option<bool>,
    /// Whether an image's change shows before above after rather than beside it.
    pub image_diff_stacked: bool,
    /// Language servers beside or instead of the defaults, matched by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub language_servers: Vec<crate::lsp::ServerSpec>,
    /// Per-project-root dev server run configurations (role, command, custom port).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub run_configs: std::collections::BTreeMap<PathBuf, crate::dev_server::ProjectRunConfig>,
    /// Compress noisy agent shell output via `ztk` (hooks for Claude/Gemini,
    /// concise session guidance for Codex, and live savings telemetry); enabled by default.
    #[serde(default = "default_true")]
    pub ztk_compression: bool,
    /// Attach the local Revisit UI & Animation Library stdio MCP server and
    /// session rule to Claude Code and Codex threads (Antigravity loads its own).
    #[serde(default)]
    pub revisit_ui: bool,
    /// Authorize Claude Code, Codex, and Antigravity threads in Chat to run `git add`,
    /// `git commit`, `git push`, and `gh pr` commands when explicitly asked by
    /// the user, overriding global `AGENTS.md` / `CLAUDE.md` / `GEMINI.md` bans; unset means disabled.
    pub allow_git_push_pr: Option<bool>,
    /// Folder prefixes where git push, PR creation, and `feature-this` / `FT`
    /// flows are always allowed. Unset defaults to `~/Documents/personal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_pr_allowed_paths: Option<Vec<String>>,
    /// Folder prefixes where git operations remain manual copy-paste commands
    /// even if `allow_git_push_pr` is enabled. Unset defaults to `~/Documents/work/codebases`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_pr_manual_paths: Option<Vec<String>>,
    /// Evaluate projects locally with the native Rust codebase indexer and inject
    /// compact session guidance when `.codebase-indexer/docs/` exists; unset means enabled.
    pub codebase_indexer: Option<bool>,
    /// Automatically approve non-mutating read-only tool requests (Read, Search, Think);
    /// unset means enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_approve_read_only: Option<bool>,
    /// Automatically hand off to a fresh thread with a compact digest when
    /// context usage reaches `auto_handoff_tokens` or 75% of the window; unset means enabled.
    pub auto_handoff: Option<bool>,
    /// Token cap for the context kill switch / auto-handoff; unset means 500,000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_handoff_tokens: Option<u64>,
    /// Optional override path to Revisit's `ui_mcp.py` script.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revisit_ui_script: Option<PathBuf>,
    /// Canonical `SKILL.md` paths disabled for threads created in each project.
    /// Existing threads keep their own snapshot, so changing this only affects
    /// future work. Keeping this map separate from `projects` means removing a
    /// project and adding it again does not forget its choices.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_disabled_skills: BTreeMap<PathBuf, Vec<PathBuf>>,
    /// MCP server IDs disabled for threads created in each project.
    /// Keeping this map separate from `projects` means removing a project and
    /// adding it again does not forget its choices.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_disabled_mcps: BTreeMap<PathBuf, Vec<String>>,
    /// The setting choices (id, value) last made for each agent, by agent
    /// name, so a thread handed to an agent opens on the model, effort, and
    /// mode the user last picked for it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_picks: BTreeMap<String, Vec<(String, String)>>,
    /// Route MCP servers through a single opt-in meta-tool proxy to save tool-schema tokens.
    #[serde(default)]
    pub mcp_proxy: bool,
    /// Summarize or spill oversized tool outputs to disk instead of flooding context.
    #[serde(default = "default_true")]
    pub spill_firewall: bool,
    /// Pre-inject mentioned symbols, diagnostics, and diffs before a turn starts.
    #[serde(default = "default_true")]
    pub surgical_preflight: bool,
    /// Run zero-token post-edit verification checks automatically.
    #[serde(default = "default_true")]
    pub shadow_verifier: bool,
    /// Per-project MCP server names disabled for threads in that project.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub disabled_mcp_servers: BTreeMap<PathBuf, Vec<String>>,
}

fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            chats_emoji: None,
            removed_projects: Vec::new(),
            agents: Vec::new(),
            agent: 0,
            ui_font: None,
            mono_font: None,
            ui_font_size: None,
            mono_font_size: None,
            appearance_mode: AppearanceMode::default(),
            theme_preset: ThemePreset::default(),
            light_theme_preset: LightThemePreset::default(),
            monospace_ui: false,
            follow_up_mode: FollowUpMode::default(),
            activity: ActivityMode::default(),
            thread_sort: ThreadSort::default(),
            notifications: None,
            notify_done: None,
            notify_attention: None,
            notify_errors: None,
            sound_done: None,
            sound_attention: None,
            sound_errors: None,
            sound_when_focused: None,
            tab_width: None,
            indent_guides: None,
            commit_box_height: None,
            missions: None,
            snow: None,
            shooting_stars: None,
            glass: None,
            image_diff_stacked: false,
            language_servers: Vec::new(),
            run_configs: std::collections::BTreeMap::new(),
            ztk_compression: true,
            revisit_ui: false,
            allow_git_push_pr: None,
            git_pr_allowed_paths: None,
            git_pr_manual_paths: None,
            codebase_indexer: None,
            auto_approve_read_only: None,
            auto_handoff: None,
            auto_handoff_tokens: None,
            revisit_ui_script: None,
            project_disabled_skills: BTreeMap::new(),
            project_disabled_mcps: BTreeMap::new(),
            agent_picks: BTreeMap::new(),
            mcp_proxy: false,
            spill_firewall: true,
            surgical_preflight: true,
            shadow_verifier: true,
            disabled_mcp_servers: BTreeMap::new(),
        }
    }
}

/// The commit box can't be dragged shorter than this.
pub const COMMIT_BOX_MIN: f32 = 96.;
/// Default token cap for the context kill switch and auto-handoff. Smaller
/// windows still hand off at 75% of `window_size`, while 1.0M-window models
/// use up to 500K tokens before compacting into a fresh thread.
pub const DEFAULT_AUTO_HANDOFF_TOKENS: u64 = 500_000;

/// Where settings live; `CHAT_CONFIG_DIR` overrides it, for trying things out.
pub fn dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CHAT_CONFIG_DIR") {
        return Some(dir.into());
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Chat")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config")).join("chat")
    })
}

impl Settings {
    /// Whether the active resolved theme is the OpenCode dark preset.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_opencode_theme(&self, dark: bool) -> bool {
        dark && self.theme_preset == ThemePreset::OpenCode
    }

    /// Master notification switch.
    pub fn notifications_enabled(&self) -> bool {
        self.notifications != Some(false)
    }

    /// Whether a specific notification category is active (respecting the master switch).
    pub fn notification_category_enabled(&self, kind: NotificationKind) -> bool {
        self.notifications_enabled() && self.category_flag(kind)
    }

    /// The stored per-category toggle independent of the master switch.
    pub fn category_flag(&self, kind: NotificationKind) -> bool {
        match kind {
            NotificationKind::Done => self.notify_done != Some(false),
            NotificationKind::Attention => self.notify_attention != Some(false),
            NotificationKind::Error => self.notify_errors != Some(false),
        }
    }

    pub fn set_category_flag(&mut self, kind: NotificationKind, on: bool) {
        let stored = (!on).then_some(false);
        match kind {
            NotificationKind::Done => self.notify_done = stored,
            NotificationKind::Attention => self.notify_attention = stored,
            NotificationKind::Error => self.notify_errors = stored,
        }
    }

    /// Configured sound cue for `kind`, falling back to the category's default chime.
    pub fn sound_for(&self, kind: NotificationKind) -> NotificationSound {
        match kind {
            NotificationKind::Done => self.sound_done.unwrap_or_else(|| kind.default_sound()),
            NotificationKind::Attention => {
                self.sound_attention.unwrap_or_else(|| kind.default_sound())
            }
            NotificationKind::Error => self.sound_errors.unwrap_or_else(|| kind.default_sound()),
        }
    }

    pub fn set_sound_for(&mut self, kind: NotificationKind, sound: NotificationSound) {
        let stored = (sound != kind.default_sound()).then_some(sound);
        match kind {
            NotificationKind::Done => self.sound_done = stored,
            NotificationKind::Attention => self.sound_attention = stored,
            NotificationKind::Error => self.sound_errors = stored,
        }
    }

    /// Whether chimes play even when the active thread is already visible on screen.
    pub fn sound_when_focused_enabled(&self) -> bool {
        self.sound_when_focused != Some(false)
    }

    /// Whether the native Rust codebase indexer and session guidance are enabled.
    pub fn codebase_indexer_enabled(&self) -> bool {
        self.codebase_indexer != Some(false)
    }

    /// Whether the turn-boundary context kill switch / auto-handoff is enabled.
    pub fn auto_handoff_enabled(&self) -> bool {
        self.auto_handoff != Some(false)
    }

    /// Configured token cap for the context kill switch / auto-handoff.
    pub fn effective_auto_handoff_tokens(&self) -> u64 {
        self.auto_handoff_tokens
            .unwrap_or(DEFAULT_AUTO_HANDOFF_TOKENS)
            .clamp(50_000, 1_000_000)
    }

    pub fn auto_approve_read_only_enabled(&self) -> bool {
        self.auto_approve_read_only.unwrap_or(true)
    }

    /// Effective token threshold for `window_size`: the lesser of `token_cap`
    /// and 75% of `window_size` (or `token_cap` when `window_size == 0`).
    /// With the 500K default cap, 200K windows hand off at 150K while 1.0M
    /// windows scale up to 500K; an explicit user cap is honored up to 75%
    /// of `window_size`.
    pub fn context_handoff_limit(token_cap: u64, window_size: u64) -> u64 {
        if window_size > 0 {
            token_cap.min((window_size.saturating_mul(3)) / 4).max(1)
        } else {
            token_cap.max(1)
        }
    }

    /// Effective handoff threshold for `window_size`: scales naturally at
    /// `(window_size * 3 / 4).min(500_000)` when `auto_handoff_tokens` is
    /// `None`, or honors an explicit `Some(cap)` via `cap.min(window_size * 3 / 4)`.
    pub fn context_handoff_limit_for(&self, window_size: u64) -> u64 {
        match self.auto_handoff_tokens {
            Some(cap) => Self::context_handoff_limit(cap.clamp(50_000, 1_000_000), window_size),
            None => Self::context_handoff_limit(DEFAULT_AUTO_HANDOFF_TOKENS, window_size),
        }
    }

    /// Whether the Revisit UI MCP integration is enabled globally.
    pub fn revisit_ui_enabled(&self) -> bool {
        self.revisit_ui
    }

    /// Default folder prefixes where git push, PR creation, and `feature-this` / `FT`
    /// flows are enabled automatically.
    pub const DEFAULT_GIT_PR_ALLOWED: &'static [&'static str] = &["~/Documents/personal"];
    /// Default folder prefixes where git operations stay manual copy-paste commands.
    pub const DEFAULT_GIT_PR_MANUAL: &'static [&'static str] = &["~/Documents/work/codebases"];

    pub fn effective_git_pr_allowed_paths(&self) -> Vec<String> {
        self.git_pr_allowed_paths
            .clone()
            .unwrap_or_else(|| Self::DEFAULT_GIT_PR_ALLOWED.iter().map(|s| (*s).to_string()).collect())
    }

    pub fn effective_git_pr_manual_paths(&self) -> Vec<String> {
        self.git_pr_manual_paths
            .clone()
            .unwrap_or_else(|| Self::DEFAULT_GIT_PR_MANUAL.iter().map(|s| (*s).to_string()).collect())
    }

    /// Whether threads opened in `project` are authorized to run `git add`,
    /// `git commit`, `git push`, `gh pr`, and `feature-this` / `FT` flows.
    /// Manual folder rules override allowed folder rules and the global toggle.
    pub fn allow_git_push_pr_for_project(&self, project: Option<&Path>) -> bool {
        let Some(project) = project else {
            return self.allow_git_push_pr == Some(true);
        };
        let canonical = canonical_path(project);
        let manual = self.effective_git_pr_manual_paths();
        if manual.iter().any(|p| path_matches_prefix(&canonical, project, p)) {
            return false;
        }
        let allowed = self.effective_git_pr_allowed_paths();
        if allowed.iter().any(|p| path_matches_prefix(&canonical, project, p)) {
            return true;
        }
        self.allow_git_push_pr == Some(true)
    }

    /// Whether `mcp_id` is enabled for `project` (defaults to `true` when unset or no project).
    pub fn is_mcp_enabled_for(&self, project: Option<&Path>, mcp_id: &str) -> bool {
        let Some(project) = project else {
            return true;
        };
        let key = canonical_path(project);
        self.project_disabled_mcps
            .get(&key)
            .map_or(true, |mcps| !mcps.iter().any(|id| id == mcp_id))
    }

    /// Enable or disable an MCP server ID for threads in `project`.
    pub fn set_mcp_enabled_for(&mut self, project: &Path, mcp_id: &str, enabled: bool) {
        let project = canonical_path(project);
        if enabled {
            if let Some(mcps) = self.project_disabled_mcps.get_mut(&project) {
                mcps.retain(|id| id != mcp_id);
                if mcps.is_empty() {
                    self.project_disabled_mcps.remove(&project);
                }
            }
        } else {
            let mcps = self.project_disabled_mcps.entry(project).or_default();
            if !mcps.iter().any(|id| id == mcp_id) {
                mcps.push(mcp_id.to_string());
                mcps.sort();
            }
        }
    }

    /// The canonical disabled-skill paths for `project`, in stable order.
    pub fn disabled_skills_for(&self, project: &Path) -> Vec<PathBuf> {
        let key = canonical_path(project);
        self.project_disabled_skills
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    /// Set one future-thread skill exclusion, normalizing both keys and values.
    pub fn set_skill_disabled(&mut self, project: &Path, skill: &Path, disabled: bool) {
        let project = canonical_path(project);
        let skill = canonical_path(skill);
        let skills = self
            .project_disabled_skills
            .entry(project.clone())
            .or_default();
        if disabled {
            if !skills.contains(&skill) {
                skills.push(skill);
                skills.sort();
            }
        } else {
            skills.retain(|path| path != &skill);
            if skills.is_empty() {
                self.project_disabled_skills.remove(&project);
            }
        }
    }

    /// Apply a preset skill profile to `project`, disabling every skill in
    /// `available_skills` that does not match `profile`, and return the count
    /// of enabled skills.
    pub fn apply_skill_profile(
        &mut self,
        project: &Path,
        available_skills: &[(PathBuf, String, String)],
        profile: SkillProfile,
    ) -> usize {
        let project = canonical_path(project);
        if profile == SkillProfile::All {
            self.project_disabled_skills.remove(&project);
            return available_skills.len();
        }
        let mut disabled = Vec::new();
        let mut enabled = 0;
        for (path, name, description) in available_skills {
            if profile.matches(name, description) {
                enabled += 1;
            } else {
                disabled.push(canonical_path(path));
            }
        }
        disabled.sort();
        disabled.dedup();
        if disabled.is_empty() {
            self.project_disabled_skills.remove(&project);
        } else {
            self.project_disabled_skills.insert(project, disabled);
        }
        enabled
    }

    pub fn load() -> Self {
        let mut settings = dir()
            .and_then(|d| std::fs::read(d.join("settings.json")).ok())
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default();
        if settings.agents.is_empty() {
            settings.agents = AgentSpec::defaults();
        }
        settings.agent = settings.agent.min(settings.agents.len() - 1);
        settings.ui_font_size = settings.ui_font_size.filter(|size| size.is_finite() && (11.0..=16.0).contains(size));
        settings.mono_font_size = settings.mono_font_size.filter(|size| size.is_finite() && (10.0..=16.0).contains(size));
        settings.tab_width = settings.tab_width.filter(|width| (1..=8).contains(width));
        settings.commit_box_height = settings.commit_box_height.filter(|h| h.is_finite() && *h >= COMMIT_BOX_MIN);
        settings.auto_handoff_tokens = settings
            .auto_handoff_tokens
            .filter(|tokens| (50_000..=1_000_000).contains(tokens));
        settings
    }
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
    /// Where threads that belong to no project run.
    pub fn scratch() -> PathBuf {
        let dir = dir().unwrap_or_else(std::env::temp_dir).join("scratch");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }
}

fn canonical_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    if raw == "~"
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home);
    }
    PathBuf::from(raw)
}

fn path_matches_prefix(canonical: &Path, raw_project: &Path, prefix: &str) -> bool {
    let expanded = expand_tilde(prefix.trim());
    if expanded.as_os_str().is_empty() {
        return false;
    }
    let canonical_prefix = canonical_path(&expanded);
    canonical.starts_with(&canonical_prefix) || raw_project.starts_with(&expanded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_default_to_steer_mode() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.follow_up_mode, FollowUpMode::Steer);
    }

    #[test]
    fn activity_defaults_to_summary_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.activity, ActivityMode::Summary);
        let settings = Settings { activity: ActivityMode::Hidden, ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.activity, ActivityMode::Hidden);
    }

    #[test]
    fn old_settings_default_to_dracula_soft() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.appearance_mode, AppearanceMode::System);
        assert_eq!(settings.theme_preset, ThemePreset::DraculaSoft);
        assert_eq!(settings.light_theme_preset, LightThemePreset::CrispLight);
    }

    #[test]
    fn theme_preset_round_trips() {
        let settings = Settings {
            appearance_mode: AppearanceMode::Light,
            theme_preset: ThemePreset::CatppuccinMocha,
            light_theme_preset: LightThemePreset::Paper,
            ..Default::default()
        };
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.appearance_mode, AppearanceMode::Light);
        assert_eq!(restored.theme_preset, ThemePreset::CatppuccinMocha);
        assert_eq!(restored.light_theme_preset, LightThemePreset::Paper);
    }

    #[test]
    fn projects_read_bare_paths_and_full_entries() {
        let settings: Settings =
            serde_json::from_str(r#"{"projects": ["/a", {"path": "/b", "name": "Bee", "folders": ["/c"]}]}"#).unwrap();
        assert_eq!(settings.projects[0], ProjectEntry { path: "/a".into(), name: None, folders: vec![], emoji: None });
        assert_eq!(settings.projects[1].name.as_deref(), Some("Bee"));
        assert_eq!(settings.projects[1].folders, [PathBuf::from("/c")]);
        let again: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(again.projects, settings.projects);
    }

    #[test]
    fn project_emoji_round_trips() {
        let settings: Settings = serde_json::from_str(
            r#"{"chats_emoji": "🧠", "projects": [{"path": "/a", "emoji": "🦊"}]}"#,
        )
        .unwrap();
        assert_eq!(settings.chats_emoji.as_deref(), Some("🧠"));
        assert_eq!(settings.projects[0].emoji.as_deref(), Some("🦊"));
        let again: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(again.chats_emoji, settings.chats_emoji);
        assert_eq!(again.projects, settings.projects);
    }

    #[test]
    fn project_skill_defaults_round_trip_without_requiring_a_project_entry() {
        let project = PathBuf::from("/project");
        let skill = PathBuf::from("/shared/example/SKILL.md");
        let mut settings = Settings::default();
        settings.set_skill_disabled(&project, &skill, true);
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.disabled_skills_for(&project), [skill]);
        assert!(
            restored.projects.is_empty(),
            "removing and re-adding a project keeps its independent skill defaults"
        );
    }

    #[test]
    fn follow_up_mode_round_trips() {
        let settings = Settings { follow_up_mode: FollowUpMode::Queue, ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.follow_up_mode, FollowUpMode::Queue);
    }

    #[test]
    fn typography_sizes_are_optional_and_round_trip() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.ui_font_size, None);
        assert_eq!(old.mono_font_size, None);

        let settings = Settings { ui_font_size: Some(15.), mono_font_size: Some(14.), ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.ui_font_size, Some(15.));
        assert_eq!(restored.mono_font_size, Some(14.));
    }

    #[test]
    fn indentation_is_optional_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.tab_width, None);
        assert_eq!(old.indent_guides, None);

        let settings = Settings { tab_width: Some(2), indent_guides: Some(false), ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.tab_width, Some(2));
        assert_eq!(restored.indent_guides, Some(false));
    }

    #[test]
    fn skill_profiles_filter_and_update_project_disabled_skills() {
        let project = PathBuf::from("/project");
        let ui_skill = PathBuf::from("/skills/revisit-ui/SKILL.md");
        let design_skill = PathBuf::from("/skills/make-interfaces-feel-better/SKILL.md");
        let rust_skill = PathBuf::from("/skills/gpui-perf/SKILL.md");
        let worker_skill = PathBuf::from("/skills/wrangler/SKILL.md");
        let review_skill = PathBuf::from("/skills/security-review/SKILL.md");
        let audit_skill = PathBuf::from("/skills/thumb-first/SKILL.md");
        let ztk_skill = PathBuf::from("/skills/ztk/SKILL.md");
        let git_skill = PathBuf::from("/skills/git-workflow/SKILL.md");
        let java_skill = PathBuf::from("/skills/java-coding-standards/SKILL.md");

        let catalog = vec![
            (
                ui_skill.clone(),
                "revisit-ui".into(),
                "Consult the personal Revisit UI library".into(),
            ),
            (
                design_skill.clone(),
                "make-interfaces-feel-better".into(),
                "Design engineering principles and animations for interfaces".into(),
            ),
            (
                rust_skill.clone(),
                "gpui-perf".into(),
                "Build and profile GPUI Rust components without trust gaps".into(),
            ),
            (
                worker_skill.clone(),
                "wrangler".into(),
                "Cloudflare Workers CLI".into(),
            ),
            (
                review_skill.clone(),
                "security-review".into(),
                "Security checklist for auth and untrusted inputs".into(),
            ),
            (
                audit_skill.clone(),
                "thumb-first".into(),
                "Mobile UX review and design audit".into(),
            ),
            (
                ztk_skill.clone(),
                "ztk".into(),
                "Inspect shell token compression savings".into(),
            ),
            (
                git_skill.clone(),
                "git-workflow".into(),
                "Preview diff and branch helpers".into(),
            ),
            (
                java_skill.clone(),
                "java-coding-standards".into(),
                "Spring Boot coding standards".into(),
            ),
        ];

        let mut settings = Settings::default();

        // Frontend: matches UI, design/animation, thumb-first, ztk; excludes gpui-perf ("build" != "ui"), wrangler, security-review, git-workflow, java.
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::Frontend);
        assert_eq!(enabled, 4);
        assert_eq!(
            settings.disabled_skills_for(&project),
            vec![
                git_skill.clone(),
                rust_skill.clone(),
                java_skill.clone(),
                review_skill.clone(),
                worker_skill.clone(),
            ]
        );

        // Rust: matches gpui-perf, wrangler, security-review, ztk; excludes frontend/audit/git/java (even though security-review mentions "untrusted" and gpui-perf doesn't match Frontend).
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::Rust);
        assert_eq!(enabled, 4);
        let disabled = settings.disabled_skills_for(&project);
        assert!(!disabled.contains(&rust_skill));
        assert!(!disabled.contains(&worker_skill));
        assert!(!disabled.contains(&review_skill));
        assert!(!disabled.contains(&ztk_skill));
        assert!(disabled.contains(&ui_skill));
        assert!(disabled.contains(&java_skill));

        // Review: matches security-review, thumb-first, ztk; excludes git-workflow even though description says "Preview".
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::Review);
        assert_eq!(enabled, 3);
        let disabled = settings.disabled_skills_for(&project);
        assert!(!disabled.contains(&review_skill));
        assert!(!disabled.contains(&audit_skill));
        assert!(!disabled.contains(&ztk_skill));
        assert!(disabled.contains(&git_skill));
        assert!(disabled.contains(&rust_skill));

        // Minimal: matches only core universal skill names (security-review, ztk, git-workflow).
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::Minimal);
        assert_eq!(enabled, 3);
        let disabled = settings.disabled_skills_for(&project);
        assert!(!disabled.contains(&review_skill));
        assert!(!disabled.contains(&ztk_skill));
        assert!(!disabled.contains(&git_skill));
        assert!(disabled.contains(&ui_skill));
        assert!(disabled.contains(&design_skill));
        assert!(disabled.contains(&rust_skill));
        assert!(disabled.contains(&audit_skill));

        // All: enables everything and removes the project entry from project_disabled_skills.
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::All);
        assert_eq!(enabled, catalog.len());
        assert!(settings.disabled_skills_for(&project).is_empty());
        assert!(!settings.project_disabled_skills.contains_key(&project));

        // When every available skill matches a non-All profile, the map entry is also removed.
        let minimal_only = vec![(ztk_skill.clone(), "ztk".into(), "".into())];
        settings.set_skill_disabled(&project, &java_skill, true);
        let enabled = settings.apply_skill_profile(&project, &minimal_only, SkillProfile::Minimal);
        assert_eq!(enabled, 1);
        assert!(!settings.project_disabled_skills.contains_key(&project));
    }

    #[test]
    fn codebase_indexer_defaults_to_enabled_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.codebase_indexer, None);
        assert!(old.codebase_indexer_enabled());
        assert!(Settings::default().codebase_indexer_enabled());

        let disabled = Settings {
            codebase_indexer: Some(false),
            ..Default::default()
        };
        assert!(!disabled.codebase_indexer_enabled());
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&disabled).unwrap()).unwrap();
        assert_eq!(restored.codebase_indexer, Some(false));
        assert!(!restored.codebase_indexer_enabled());
    }

    #[test]
    fn ztk_compression_defaults_to_enabled_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.ztk_compression);
        assert!(Settings::default().ztk_compression);

        let disabled = Settings {
            ztk_compression: false,
            ..Default::default()
        };
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&disabled).unwrap()).unwrap();
        assert!(!restored.ztk_compression);
    }

    #[test]
    fn auto_handoff_defaults_to_enabled_and_scales_with_window() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.auto_handoff_enabled());
        assert_eq!(old.effective_auto_handoff_tokens(), DEFAULT_AUTO_HANDOFF_TOKENS);
        assert_eq!(old.context_handoff_limit_for(1_048_576), 500_000);
        assert_eq!(old.context_handoff_limit_for(1_000_000), 500_000);
        assert_eq!(old.context_handoff_limit_for(258_000), 193_500);
        assert_eq!(old.context_handoff_limit_for(200_000), 150_000);
        assert_eq!(old.context_handoff_limit_for(0), 500_000);
        assert_eq!(Settings::context_handoff_limit(DEFAULT_AUTO_HANDOFF_TOKENS, 1_048_576), 500_000);
        assert_eq!(Settings::context_handoff_limit(DEFAULT_AUTO_HANDOFF_TOKENS, 258_000), 193_500);
        assert_eq!(Settings::context_handoff_limit(DEFAULT_AUTO_HANDOFF_TOKENS, 200_000), 150_000);
        assert_eq!(Settings::context_handoff_limit(DEFAULT_AUTO_HANDOFF_TOKENS, 0), 500_000);
        assert_eq!(Settings::context_handoff_limit(250_000, 1_000_000), 250_000);

        let explicit_low = Settings {
            auto_handoff_tokens: Some(200_000),
            ..Default::default()
        };
        assert_eq!(explicit_low.context_handoff_limit_for(1_000_000), 200_000);
        assert_eq!(explicit_low.context_handoff_limit_for(200_000), 150_000);

        let explicit_high = Settings {
            auto_handoff_tokens: Some(750_000),
            ..Default::default()
        };
        assert_eq!(explicit_high.context_handoff_limit_for(1_000_000), 750_000);

        let disabled = Settings {
            auto_handoff: Some(false),
            auto_handoff_tokens: Some(180_000),
            ..Default::default()
        };
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&disabled).unwrap()).unwrap();
        assert!(!restored.auto_handoff_enabled());
        assert_eq!(restored.effective_auto_handoff_tokens(), 180_000);
        assert_eq!(restored.context_handoff_limit_for(1_000_000), 180_000);
    }

    #[test]
    fn skill_profiles_keep_codebase_indexer() {
        let desc = "Maintains .codebase-indexer/docs/ index files for repositories.";
        for profile in SkillProfile::ALL {
            assert!(
                profile.matches("codebase-indexer", desc),
                "{profile:?} should keep codebase-indexer"
            );
        }
        assert!(
            !SkillProfile::Minimal.matches("unrelated-skill", "codebase-indexer"),
            "Minimal should still gate by skill name"
        );
    }

    #[test]
    fn notification_categories_and_sounds_default_and_round_trip() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.notifications_enabled());
        for kind in NotificationKind::ALL {
            assert!(old.notification_category_enabled(kind));
            assert!(old.category_flag(kind));
            assert_eq!(old.sound_for(kind), kind.default_sound());
        }
        assert!(old.sound_when_focused_enabled());

        let mut custom = Settings::default();
        custom.set_category_flag(NotificationKind::Done, false);
        custom.set_sound_for(NotificationKind::Attention, NotificationSound::Sosumi);
        custom.set_sound_for(NotificationKind::Error, NotificationSound::None);
        custom.sound_when_focused = Some(false);

        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&custom).unwrap()).unwrap();
        assert!(!restored.notification_category_enabled(NotificationKind::Done));
        assert!(restored.notification_category_enabled(NotificationKind::Attention));
        assert!(restored.notification_category_enabled(NotificationKind::Error));
        assert_eq!(restored.sound_for(NotificationKind::Done), NotificationSound::Bloom);
        assert_eq!(restored.sound_for(NotificationKind::Attention), NotificationSound::Sosumi);
        assert_eq!(restored.sound_for(NotificationKind::Error), NotificationSound::None);
        assert!(!restored.sound_when_focused_enabled());

        let mut muted_master = restored.clone();
        muted_master.notifications = Some(false);
        for kind in NotificationKind::ALL {
            assert!(!muted_master.notification_category_enabled(kind));
        }
        assert!(muted_master.category_flag(NotificationKind::Attention));
    }

    #[test]
    fn project_mcp_gating_defaults_round_trips_and_skips_empty_serialization() {
        let project_a = PathBuf::from("/project-a");
        let project_b = PathBuf::from("/project-b");
        let mut settings = Settings::default();

        assert!(settings.is_mcp_enabled_for(None, "revisit-ui"));
        assert!(settings.is_mcp_enabled_for(Some(&project_a), "revisit-ui"));

        let empty_json = serde_json::to_string(&settings).unwrap();
        assert!(!empty_json.contains("project_disabled_mcps"));

        settings.set_mcp_enabled_for(&project_a, "revisit-ui", false);
        settings.set_mcp_enabled_for(&project_a, "revisit-ui", false);
        assert!(!settings.is_mcp_enabled_for(Some(&project_a), "revisit-ui"));
        assert!(settings.is_mcp_enabled_for(Some(&project_b), "revisit-ui"));
        assert!(settings.is_mcp_enabled_for(None, "revisit-ui"));
        assert_eq!(
            settings.project_disabled_mcps.get(&project_a),
            Some(&vec!["revisit-ui".to_string()])
        );

        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert!(!restored.is_mcp_enabled_for(Some(&project_a), "revisit-ui"));
        assert!(restored.is_mcp_enabled_for(Some(&project_b), "revisit-ui"));

        settings.set_mcp_enabled_for(&project_a, "revisit-ui", true);
        assert!(settings.is_mcp_enabled_for(Some(&project_a), "revisit-ui"));
        assert!(settings.project_disabled_mcps.is_empty());

        let cleared_json = serde_json::to_string(&settings).unwrap();
        assert!(!cleared_json.contains("project_disabled_mcps"));
    }

    #[test]
    fn git_pr_folder_rules_respect_personal_and_work_codebases() {
        let mut settings = Settings::default();
        let home = std::env::var("HOME").unwrap_or_else(|_| "/Users/TT".to_string());
        let personal = PathBuf::from(&home).join("Documents/personal/forks/chat");
        let work = PathBuf::from(&home).join("Documents/work/codebases/events-management");
        let other = PathBuf::from("/tmp/other-project");

        assert!(settings.allow_git_push_pr_for_project(Some(&personal)));
        assert!(!settings.allow_git_push_pr_for_project(Some(&work)));
        assert!(!settings.allow_git_push_pr_for_project(Some(&other)));

        // Even with global allow_git_push_pr enabled, work/codebases remains manual-only.
        settings.allow_git_push_pr = Some(true);
        assert!(settings.allow_git_push_pr_for_project(Some(&personal)));
        assert!(!settings.allow_git_push_pr_for_project(Some(&work)));
        assert!(settings.allow_git_push_pr_for_project(Some(&other)));
    }

    #[test]
    fn opencode_preset_and_monospace_ui_preserve_defaults_and_deserialize_aliases() {
        let legacy: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.theme_preset, ThemePreset::DraculaSoft);
        assert_eq!(legacy.light_theme_preset, LightThemePreset::CrispLight);
        assert!(!legacy.monospace_ui);
        assert!(!legacy.is_opencode_theme(true));
        assert!(!legacy.is_opencode_theme(false));

        let serialized = serde_json::to_string(&ThemePreset::OpenCode).unwrap();
        assert_eq!(serialized, "\"open_code\"");

        let from_snake: ThemePreset = serde_json::from_str("\"open_code\"").unwrap();
        let from_alias: ThemePreset = serde_json::from_str("\"opencode\"").unwrap();
        assert_eq!(from_snake, ThemePreset::OpenCode);
        assert_eq!(from_alias, ThemePreset::OpenCode);

        let enabled: Settings =
            serde_json::from_str(r#"{"theme_preset":"opencode","monospace_ui":true}"#).unwrap();
        assert_eq!(enabled.theme_preset, ThemePreset::OpenCode);
        assert!(enabled.monospace_ui);
        assert!(enabled.is_opencode_theme(true));
        assert!(!enabled.is_opencode_theme(false));
        assert_eq!(ThemePreset::OpenCode.label(), "OpenCode");
        assert_eq!(ThemePreset::OpenCode.subtitle(), "Warm near-black");
        assert_eq!(ThemePreset::ALL.len(), 16);
    }

    #[test]
    fn token_efficiency_settings_defaults_and_round_trip_with_missing_fields() {
        let from_empty: Settings = serde_json::from_str("{}").unwrap();
        assert!(!from_empty.mcp_proxy);
        assert!(from_empty.spill_firewall);
        assert!(from_empty.surgical_preflight);
        assert!(from_empty.shadow_verifier);
        assert!(from_empty.disabled_mcp_servers.is_empty());

        let defaults = Settings::default();
        assert!(!defaults.mcp_proxy);
        assert!(defaults.spill_firewall);
        assert!(defaults.surgical_preflight);
        assert!(defaults.shadow_verifier);
        assert!(defaults.disabled_mcp_servers.is_empty());

        let mut custom = Settings {
            mcp_proxy: true,
            spill_firewall: false,
            surgical_preflight: false,
            shadow_verifier: false,
            ..Default::default()
        };
        custom
            .disabled_mcp_servers
            .insert(PathBuf::from("/repo"), vec!["noisy-mcp".to_string()]);

        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&custom).unwrap()).unwrap();
        assert!(restored.mcp_proxy);
        assert!(!restored.spill_firewall);
        assert!(!restored.surgical_preflight);
        assert!(!restored.shadow_verifier);
        assert_eq!(
            restored.disabled_mcp_servers.get(&PathBuf::from("/repo")),
            Some(&vec!["noisy-mcp".to_string()])
        );
    }
}
