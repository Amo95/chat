//! Shared frame helpers: focus areas, shortcut hints, glyph lookups, and
//! context menu builders.
use super::*;
use crate::icons::Glyph;
use gpui_component::{Icon, IconName};

/// Active UI focus region used to render context-aware footer keybind hints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusArea {
    Launcher,
    Preferences,
    PermissionPrompt,
    AskPrompt,
    CommandMenu,
    MentionMenu,
    ShellComposer,
    Composer,
    Terminal,
    DiffOrFileTab,
    GitPanel,
    Sidebar,
    Transcript,
}

pub(super) fn permission_shortcut_hints(composer_focused: bool) -> &'static str {
    if composer_focused {
        "Enter Allow · Click Allow/Deny · Esc Interrupt"
    } else {
        "Y Allow · A Allow all · N Deny · Esc Interrupt"
    }
}

/// Single-line quiet keybind hint string for the given focus area and thread state.
pub(super) fn shortcut_hints(
    area: FocusArea,
    work_mode: crate::model::WorkMode,
    running: bool,
    can_steer: bool,
) -> &'static str {
    use crate::model::WorkMode;
    match area {
        FocusArea::Launcher => "↑↓ Select · Tab Filter · Enter Open · Esc Close",
        FocusArea::Preferences => "Type Search · Esc Close",
        FocusArea::PermissionPrompt => "Y Allow · A Allow all · N Deny · Esc Interrupt",
        FocusArea::AskPrompt => "Tab Next · Enter Submit · Esc Skip",
        FocusArea::CommandMenu | FocusArea::MentionMenu => {
            "↑↓ Navigate · Tab/Enter Select · Esc Close"
        }
        FocusArea::ShellComposer => "Enter Run command · Esc Clear · Tab Mode",
        FocusArea::Composer => {
            if running {
                if can_steer {
                    "Enter Queue · ⌘Enter Steer · Esc Interrupt · Tab Mode"
                } else {
                    "Enter Queue · ⌘Enter Interrupt & Send · Esc Interrupt · Tab Mode"
                }
            } else {
                match work_mode {
                    WorkMode::Build => {
                        "Enter Send · Shift+Enter Newline · Tab Plan · / Commands · @ Files · ! Shell"
                    }
                    WorkMode::Plan => {
                        "Enter Send (Plan) · Shift+Enter Newline · Tab Build · / Commands · @ Files · ! Shell"
                    }
                }
            }
        }
        FocusArea::Terminal => "Type Shell · ⌘V Paste · ⌃` Hide",
        FocusArea::DiffOrFileTab => "↑↓ Scroll · + Attach selection · ⌘W Close",
        FocusArea::GitPanel => "Click Diff · Space Stage · ⌘Enter Commit",
        FocusArea::Sidebar => "↑↓ Select · ⌘N New thread · Backspace Delete",
        FocusArea::Transcript => "⌘C Copy · Hover Revert/Fork · ⌘L Composer",
    }
}

pub fn tab_glyph(kind: &TabKind) -> Icon {
    match kind {
        TabKind::Chat => Glyph::Message.into(),
        TabKind::File(_) => Glyph::FileCode.into(),
        TabKind::Diff(_) | TabKind::GitDiff(..) => Glyph::FileDiff.into(),
        TabKind::Commits(_) => Glyph::Graph.into(),
        TabKind::Terminal(_) | TabKind::TerminalSession { .. } => Glyph::Terminal.into(),
        TabKind::ServerLog(..) => Glyph::Zap.into(),
        TabKind::DevServerLog(_) => Glyph::Terminal.into(),
        TabKind::LoginTerminal { .. } => Glyph::Terminal.into(),
        TabKind::Prototype(_) => Glyph::Columns.into(),
    }
}

/// An agent's mark: Claude's or OpenAI's for theirs, a robot for anything else.
pub fn agent_glyph(spec: Option<&crate::settings::AgentSpec>) -> Icon {
    match spec.and_then(|s| s.brand()) {
        Some(glyph) => glyph.into(),
        None => IconName::Bot.into(),
    }
}

/// A thread's state as a small leading mark.

impl Workspace {
    pub(super) fn agent_glyph(&self, agent: usize) -> Icon {
        agent_glyph(self.settings.agents.get(agent))
    }
    /// What a right-click on a project offers.
    pub(super) fn file_menu(&mut self, path: PathBuf, dir: bool, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let editors = self.editors.clone();
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let mut entries = vec![open_with_item(&editors, &path, dir)];
            entries.push(reveal_item(&editors, &path));
            if !dir {
                entries.extend(link_entries(&weak, &path, None, position));
            }
            entries
        });
        self.open_popover(
            true,
            "file-menu",
            position,
            Corner::TopLeft,
            200.,
            None,
            build,
            window,
            cx,
        );
    }

    /// The right-click menu on a diff — a row that opens one, or its tab.
    pub(super) fn diff_menu(&mut self, path: PathBuf, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let editors = self.editors.clone();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let open = weak.clone();
            let target = path.clone();
            let mut entries = vec![crate::menu::Entry::Item(
                crate::menu::Item::new("View file").icon(Glyph::FileCode).disabled(!path.is_file()).on_click(move |_, cx| {
                    let _ = open.update(cx, |s, cx| s.open(TabKind::File(target.clone()), cx));
                }),
            )];
            if path.is_file() {
                entries.push(open_with_item(&editors, &path, false));
                entries.extend(link_entries(&weak, &path, None, position));
            }
            entries
        });
        self.open_popover(
            true,
            "diff-menu",
            position,
            Corner::TopLeft,
            180.,
            None,
            build,
            window,
            cx,
        );
    }

    /// A tab's right-click menu. The tab is found by id when an item is picked,
    /// as its place in the strip may have changed since the menu opened.
    pub(super) fn code_menu(&mut self, path: PathBuf, lines: (usize, usize), position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let mut entries = link_entries(&weak, &path, Some(lines), position);
            if entries.is_empty() {
                entries.push(crate::menu::Entry::Item(crate::menu::Item::new("Not in a Git repository").disabled(true)));
            }
            entries
        });
        self.open_popover(
            true,
            "code-menu",
            position,
            Corner::TopLeft,
            200.,
            None,
            build,
            window,
            cx,
        );
    }

    /// Copy a link to `path` on its remote, saying how it went by the pointer.
    fn copy_link(&mut self, path: &Path, lines: Option<(usize, usize)>, permalink: bool, point: Point<Pixels>, cx: &mut Context<Self>) {
        match crate::git::remote_link(path, lines, permalink) {
            Ok(url) => {
                cx.write_to_clipboard(ClipboardItem::new_string(url));
                self.notice(if permalink { "Permalink copied" } else { "Link copied" }, point, cx);
            }
            Err(why) => self.notice(why, point, cx),
        }
    }

    /// Right-click context menu for a sidebar thread row.
    pub(super) fn active_focus_area(&self, window: &Window, cx: &App) -> FocusArea {
        if self.launcher.open {
            return FocusArea::Launcher;
        }
        if self.prefs_open {
            return FocusArea::Preferences;
        }
        if let Some(thread) = self.current_thread()
            && thread.awaiting_user()
        {
            if thread.first_pending_permission().is_some() {
                return FocusArea::PermissionPrompt;
            }
            if thread
                .blocks
                .iter()
                .any(|b| matches!(b, Block::Ask(a) if a.outcome.is_none()))
            {
                return FocusArea::AskPrompt;
            }
        }
        if self.is_command_menu_open(window, cx) {
            return FocusArea::CommandMenu;
        }
        if self.is_mention_menu_open(window, cx) {
            return FocusArea::MentionMenu;
        }
        if self.composer.read(cx).focus_handle(cx).is_focused(window) {
            return if super::composer_keys::is_shell_input(&self.composer.read(cx).value()) {
                FocusArea::ShellComposer
            } else {
                FocusArea::Composer
            };
        }
        if self.commit_message.read(cx).focus_handle(cx).is_focused(window) {
            return FocusArea::GitPanel;
        }
        if self.threads_open
            && (self.thread_search.read(cx).focus_handle(cx).is_focused(window)
                || self.rename_input.read(cx).focus_handle(cx).is_focused(window)
                || self.thread_rename_input.read(cx).focus_handle(cx).is_focused(window)
                || self.emoji_input.read(cx).focus_handle(cx).is_focused(window))
        {
            return FocusArea::Sidebar;
        }
        let active_kind = self.tabs.get(self.active).map(|t| &t.kind);
        if self.thread_find.read(cx).focus_handle(cx).is_focused(window) {
            return FocusArea::Transcript;
        }
        if self.file_find.read(cx).focus_handle(cx).is_focused(window)
            || self.history_search.read(cx).focus_handle(cx).is_focused(window)
        {
            return FocusArea::DiffOrFileTab;
        }
        if matches!(
            active_kind,
            Some(
                TabKind::Terminal(_)
                    | TabKind::TerminalSession { .. }
                    | TabKind::LoginTerminal { .. }
            )
        ) && !self.focus.is_focused(window)
        {
            return FocusArea::Terminal;
        }
        if matches!(
            active_kind,
            Some(
                TabKind::File(_)
                    | TabKind::Diff(_)
                    | TabKind::GitDiff(..)
                    | TabKind::Commits(_)
            )
        ) {
            return FocusArea::DiffOrFileTab;
        }
        if self.side_open && self.side == Side::Changes && !self.focus.is_focused(window) {
            return FocusArea::GitPanel;
        }
        FocusArea::Transcript
    }

}

/// The apps `path` can be opened in, then Reveal in Finder.
pub(super) fn open_with_entries(editors: &crate::editors::Editors, path: &Path, dir: bool) -> Vec<crate::menu::Entry> {
    let mut entries = editor_entries(editors, path, dir);
    entries.push(crate::menu::Entry::Separator);
    entries.push(reveal_item(editors, path));
    entries
}

/// The apps `path` can be opened in, each with its icon. A folder is offered
/// only to editors that open folders; HTML documents also offer web browsers.
fn editor_entries(editors: &crate::editors::Editors, path: &Path, dir: bool) -> Vec<crate::menu::Entry> {
    use crate::menu::{Entry, Item};
    let app_item = |editor: &crate::editors::Editor| {
        let (app, target) = (editor.app.clone(), path.to_path_buf());
        let item = Item::new(editor.name.clone())
            .on_click(move |_, _| crate::editors::open(&app, &target));
        Entry::Item(match &editor.icon {
            Some(png) => item.image(png.clone()),
            None => item.icon(IconName::ExternalLink),
        })
    };

    let mut entries = Vec::new();
    if !dir && crate::editors::is_html(path) {
        entries.push(Entry::Label("Browsers".into()));
        if editors.browsers.is_empty() {
            let target = path.to_path_buf();
            entries.push(Entry::Item(
                Item::new("Default Browser")
                    .icon(IconName::Globe)
                    .on_click(move |_, _| crate::editors::open_default(&target)),
            ));
        } else {
            entries.extend(editors.browsers.iter().map(app_item));
        }
        entries.push(Entry::Separator);
        entries.push(Entry::Label("Editors".into()));
    }

    let code_entries: Vec<Entry> = editors
        .list
        .iter()
        .filter(|e| !dir || e.folders)
        .map(app_item)
        .collect();
    if code_entries.is_empty() {
        entries.push(Entry::Item(Item::new("No editors found").disabled(true)));
    } else {
        entries.extend(code_entries);
    }
    entries
}

/// "Open with", its apps in a submenu.
pub(super) fn open_with_item(editors: &Rc<crate::editors::Editors>, path: &Path, dir: bool) -> crate::menu::Entry {
    let (editors, path) = (editors.clone(), path.to_path_buf());
    let sub: crate::menu::Builder = Rc::new(move |_: &App| editor_entries(&editors, &path, dir));
    crate::menu::Entry::Item(crate::menu::Item::new("Open with").icon(IconName::ExternalLink).submenu(sub))
}

/// "Copy link" (to the branch HEAD tracks) and "Copy permalink" (to HEAD's
/// commit), for a file in a Git repository; nothing otherwise.
pub(super) fn link_entries(weak: &WeakEntity<Workspace>, path: &Path, lines: Option<(usize, usize)>, point: Point<Pixels>) -> Vec<crate::menu::Entry> {
    if !path.ancestors().skip(1).any(|dir| dir.join(".git").exists()) {
        return Vec::new();
    }
    let item = |label: &'static str, permalink: bool| {
        let (weak, path) = (weak.clone(), path.to_path_buf());
        crate::menu::Entry::Item(crate::menu::Item::new(label).icon(IconName::ExternalLink).on_click(move |_, cx| {
            let _ = weak.update(cx, |s, cx| s.copy_link(&path, lines, permalink, point, cx));
        }))
    };
    let (link, permalink) = match lines {
        Some((a, b)) if a == b => ("Copy link to line", "Copy permalink to line"),
        Some(_) => ("Copy link to lines", "Copy permalink to lines"),
        None => ("Copy link", "Copy permalink"),
    };
    vec![crate::menu::Entry::Separator, item(link, false), item(permalink, true)]
}

pub(super) fn reveal_item(editors: &crate::editors::Editors, path: &Path) -> crate::menu::Entry {
    let target = path.to_path_buf();
    let item = crate::menu::Item::new("Reveal in Finder").on_click(move |_, cx| cx.reveal_path(&target));
    crate::menu::Entry::Item(match &editors.finder {
        Some(png) => item.image(png.clone()),
        None => item.icon(IconName::FolderOpen),
    })
}
