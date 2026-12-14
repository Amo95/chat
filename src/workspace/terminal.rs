//! PTY I/O and VT state live off the UI thread; GPUI paints only the visible grid.
use super::{ui::*, *};
use crate::icons::Glyph;
use gpui_component::tooltip::Tooltip;
use alacritty_terminal::{
    event::{Event as TerminalEvent, EventListener, Notify, WindowSize},
    event_loop::{EventLoop, Msg, Notifier},
    grid::{Dimensions, Scroll},
    index::{Column, Direction, Line, Point as CellPoint},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{
        Config, Term, TermMode,
        cell::Flags,
        search::{Match, RegexIter, RegexSearch},
    },
    tty,
    vte::ansi::{Color, CursorShape, NamedColor},
};
use futures::channel::mpsc::{UnboundedSender, unbounded};
use std::{collections::HashMap, sync::Arc};

const HEIGHT: f32 = 20.;
/// Maximum non-empty lines captured from terminal output when nothing is selected.
const MAX_CHAT_CAPTURE_LINES: usize = 80;
/// Maximum byte length of captured terminal text sent to the chat composer.
const MAX_CHAT_CAPTURE_BYTES: usize = 4000;
/// What reads as a URL in plain output; programs can also mark links themselves (OSC 8).
const URL: &str = r#"(https?://|file://|mailto:|ftp://|ssh://|git://)[^\u{0000}-\u{001F}\u{007F}-\u{009F}<>"\s{}\^`]+"#;
actions!(terminal, [SendTab, SendBackTab]);

pub fn init_terminal_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", SendTab, Some("Terminal")),
        KeyBinding::new("shift-tab", SendBackTab, Some("Terminal")),
    ]);
}

#[derive(Clone)]
struct Listener(UnboundedSender<TerminalEvent>);
impl EventListener for Listener {
    fn send_event(&self, event: TerminalEvent) {
        let _ = self.0.unbounded_send(event);
    }
}
#[derive(Clone, Copy, PartialEq)]
struct GridSize {
    rows: usize,
    cols: usize,
}
impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}
impl GridSize {
    fn window(self, width: f32) -> WindowSize {
        WindowSize {
            num_lines: self.rows as u16,
            num_cols: self.cols as u16,
            cell_width: width as u16,
            cell_height: HEIGHT as u16,
        }
    }
}

pub(super) struct TerminalView {
    focus: FocusHandle,
    term: Arc<FairMutex<Term<Listener>>>,
    notifier: Notifier,
    bounds: Bounds<Pixels>,
    cell_width: f32,
    size: GridSize,
    exited: bool,
    selecting: bool,
    /// The scrollbar's thumb is held, this far below its top.
    bar_drag: Option<f32>,
    /// The pointer is over the scrollbar.
    bar_hover: bool,
    marked: String,
    url_search: Option<RegexSearch>,
    /// Where the pointer last was over the grid, to look again when ⌘ goes down.
    pointer: Option<Point<Pixels>>,
    /// The link under the pointer while ⌘ is held: its cells and where it goes.
    link: Option<(Match, String)>,
    pub(super) request_focus: bool,
    on_send_to_chat: Option<Rc<dyn Fn(String, &mut Window, &mut App)>>,
    _events: Task<()>,
}
impl Drop for TerminalView {
    fn drop(&mut self) {
        let _ = self.notifier.0.send(Msg::Shutdown);
    }
}
impl TerminalView {
    pub fn new(cwd: PathBuf, cx: &mut App) -> anyhow::Result<Entity<Self>> {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        Self::spawn(cwd, shell, vec!["-l".into()], None, cx)
    }

    /// Start one command directly in a fresh PTY. Unlike writing text into a
    /// shell, this preserves program and argument boundaries exactly.
    pub fn new_command(
        cwd: PathBuf,
        program: String,
        args: Vec<String>,
        path: Option<String>,
        cx: &mut App,
    ) -> anyhow::Result<Entity<Self>> {
        Self::spawn(cwd, program, args, path, cx)
    }

    fn spawn(
        cwd: PathBuf,
        program: String,
        args: Vec<String>,
        path: Option<String>,
        cx: &mut App,
    ) -> anyhow::Result<Entity<Self>> {
        let (tx, mut rx) = unbounded();
        let listener = Listener(tx);
        let size = GridSize { rows: 24, cols: 80 };
        let term = Arc::new(FairMutex::new(Term::new(
            Config {
                scrolling_history: 10_000,
                ..Config::default()
            },
            &size,
            listener.clone(),
        )));
        let options = pty_options(cwd, program, args, path);
        let pty = tty::new(&options, size.window(8.), 0)?;
        let io = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let notifier = Notifier(io.channel());
        io.spawn();
        Ok(cx.new(move |cx: &mut Context<Self>| {
            let events = cx.spawn(async move |this, cx| {
                while let Some(event) = rx.next().await {
                    if this
                        .update(cx, |s, cx| {
                            match event {
                                TerminalEvent::PtyWrite(text) => {
                                    s.notifier.notify(text.into_bytes())
                                }
                                TerminalEvent::TextAreaSizeRequest(format) => s
                                    .notifier
                                    .notify(format(s.size.window(s.cell_width)).into_bytes()),
                                TerminalEvent::ColorRequest(index, format) => {
                                    let value = ansi_color(
                                        match index {
                                            256 => Color::Named(NamedColor::Foreground),
                                            257 => Color::Named(NamedColor::Background),
                                            258 => Color::Named(NamedColor::Foreground),
                                            _ => Color::Indexed(index.min(255) as u8),
                                        },
                                        palette(cx),
                                    );
                                    s.notifier.notify(
                                        format(alacritty_terminal::vte::ansi::Rgb {
                                            r: (value >> 16) as u8,
                                            g: (value >> 8) as u8,
                                            b: value as u8,
                                        })
                                        .into_bytes(),
                                    );
                                }
                                TerminalEvent::Exit | TerminalEvent::ChildExit(_) => {
                                    s.exited = true
                                }
                                _ => {}
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
            Self {
                focus: cx.focus_handle(),
                term,
                notifier,
                bounds: Bounds::default(),
                cell_width: 8.,
                size,
                exited: false,
                selecting: false,
                bar_drag: None,
                bar_hover: false,
                marked: String::new(),
                url_search: RegexSearch::new(URL).ok(),
                pointer: None,
                link: None,
                request_focus: true,
                on_send_to_chat: None,
                _events: events,
            }
        }))
    }

    /// Register a handler invoked when the user clicks "Send to chat".
    pub(super) fn set_send_to_chat(&mut self, cb: impl Fn(String, &mut Window, &mut App) + 'static) {
        self.on_send_to_chat = Some(Rc::new(cb));
    }

    /// Capture the current terminal selection or recent non-empty output lines,
    /// bounded to at most 4000 UTF-8 bytes.
    pub(super) fn capture_for_chat(&self) -> Option<String> {
        let term = self.term.lock();
        capture_term_text(&term)
    }
    /// How far up from the bottom it's scrolled, and how much history there is.
    #[cfg(test)]
    pub(super) fn scroll_state(&self) -> (usize, usize) {
        let term = self.term.lock();
        (term.grid().display_offset(), term.grid().history_size())
    }

    #[cfg(test)]
    pub(super) fn has_selection(&self) -> bool {
        self.term.lock().selection.is_some()
    }

    #[cfg(test)]
    pub(super) fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.input(text.as_bytes().to_vec(), cx);
    }

    fn input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if self.exited {
            return;
        }
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Bottom);
        term.selection = None;
        drop(term);
        self.notifier.notify(bytes);
        cx.notify();
    }
    fn cell(&self, position: Point<Pixels>) -> CellPoint {
        CellPoint::new(
            Line(
                ((f32::from(position.y - self.bounds.origin.y) / HEIGHT).floor() as i32)
                    .clamp(0, self.size.rows as i32 - 1)
                    - self.term.lock().grid().display_offset() as i32,
            ),
            Column(
                ((f32::from(position.x - self.bounds.origin.x) / self.cell_width)
                    .floor()
                    .max(0.) as usize)
                    .min(self.size.cols - 1),
            ),
        )
    }
    /// The link at `point`: one the program marked (OSC 8), or else a URL in the text.
    fn link_at(&mut self, point: CellPoint) -> Option<(Match, String)> {
        let term = self.term.lock();
        let grid = term.grid();
        if let Some(link) = grid[point].hyperlink() {
            // Its extent is the run of cells, on this row, carrying the same link.
            let row = &grid[point.line];
            let same = |c: usize| row[Column(c)].hyperlink().as_ref() == Some(&link);
            let mut start = point.column.0;
            while start > 0 && same(start - 1) {
                start -= 1;
            }
            let mut end = point.column.0;
            while end + 1 < grid.columns() && same(end + 1) {
                end += 1;
            }
            let span = CellPoint::new(point.line, Column(start))..=CellPoint::new(point.line, Column(end));
            return Some((span, link.uri().to_string()));
        }
        let regex = self.url_search.as_mut()?;
        let (start, end) = (term.line_search_left(point), term.line_search_right(point));
        let found = RegexIter::new(start, end, Direction::Right, &term, regex).find(|m| m.contains(&point))?;
        let text = term.bounds_to_string(*found.start(), *found.end());
        let url = trim_url(&text);
        // Trimmed characters are all narrow, one cell each.
        let cut = text.chars().count() - url.chars().count();
        let last = found.end().sub(&*term, alacritty_terminal::index::Boundary::Grid, cut);
        (point <= last).then(|| (*found.start()..=last, url.to_string()))
    }
    /// Track the link under the pointer while ⌘ is held, to underline it.
    fn hover_link(&mut self, held: bool, cx: &mut Context<Self>) {
        let link = match self.pointer {
            Some(position) if held && self.bounds.contains(&position) => self.link_at(self.cell(position)),
            _ => None,
        };
        if link.as_ref().map(|l| &l.0) != self.link.as_ref().map(|l| &l.0) {
            self.link = link;
            cx.notify();
        }
    }
    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.modifiers.platform {
            match key.key.as_str() {
                "c" => {
                    if let Some(text) = self.term.lock().selection_to_string() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
                        self.input(paste(&text, bracketed).into_bytes(), cx);
                    }
                }
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        // Let workspace-level terminal toggle shortcuts bubble out of the PTY.
        if key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.shift
            && !key.modifiers.platform
            && matches!(key.key.as_str(), "j" | "`")
        {
            return;
        }
        // Let the IME finish composition before interpreting terminal control keys.
        if !self.marked.is_empty() && !key.modifiers.control && !key.modifiers.alt {
            return;
        }
        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = key_bytes(key, app_cursor) {
            self.input(bytes, cx);
            cx.stop_propagation();
        }
    }
}

fn pty_options(
    cwd: PathBuf,
    program: String,
    args: Vec<String>,
    path: Option<String>,
) -> tty::Options {
    let mut env = HashMap::from([
        ("TERM".into(), "xterm-256color".into()),
        ("COLORTERM".into(), "truecolor".into()),
    ]);
    if let Some(path) = path {
        env.insert("PATH".into(), path);
    }
    tty::Options {
        shell: Some(tty::Shell::new(program, args)),
        working_directory: Some(cwd),
        drain_on_exit: true,
        env,
        ..Default::default()
    }
}

fn paste(text: &str, bracketed: bool) -> String {
    if bracketed {
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r")
    }
}
fn key_bytes(key: &Keystroke, app: bool) -> Option<Vec<u8>> {
    let modifiers = key.modifiers;
    let suffix = match key.key.as_str() {
        "up" => Some("A"),
        "down" => Some("B"),
        "right" => Some("C"),
        "left" => Some("D"),
        "home" => Some("H"),
        "end" => Some("F"),
        _ => None,
    };
    let mut text = if let Some(suffix) = suffix {
        let modifier = 1
            + u8::from(modifiers.shift)
            + 2 * u8::from(modifiers.alt)
            + 4 * u8::from(modifiers.control);
        if modifier > 1 {
            format!("\x1b[1;{modifier}{suffix}")
        } else {
            format!("\x1b{}{suffix}", if app { "O" } else { "[" })
        }
    } else {
        match key.key.as_str() {
            "enter" => "\r".into(),
            "backspace" => "\x7f".into(),
            "escape" => "\x1b".into(),
            "tab" if modifiers.shift => "\x1b[Z".into(),
            "tab" => "\t".into(),
            "delete" => "\x1b[3~".into(),
            "pageup" => "\x1b[5~".into(),
            "pagedown" => "\x1b[6~".into(),
            "f1" => "\x1bOP".into(),
            "f2" => "\x1bOQ".into(),
            "f3" => "\x1bOR".into(),
            "f4" => "\x1bOS".into(),
            "f5" => "\x1b[15~".into(),
            "f6" => "\x1b[17~".into(),
            "f7" => "\x1b[18~".into(),
            "f8" => "\x1b[19~".into(),
            "f9" => "\x1b[20~".into(),
            "f10" => "\x1b[21~".into(),
            "f11" => "\x1b[23~".into(),
            "f12" => "\x1b[24~".into(),
            _ if modifiers.control => {
                let c = if key.key == "space" {
                    b' '
                } else if key.key.len() == 1 {
                    key.key.as_bytes()[0]
                } else {
                    return None;
                };
                if c == b' ' {
                    "\0".into()
                } else if (b'@'..=b'_').contains(&c.to_ascii_uppercase()) {
                    ((c.to_ascii_uppercase() & 0x1f) as char).to_string()
                } else {
                    return None;
                }
            }
            _ if modifiers.alt => key.key_char.clone()?,
            // Ordinary text belongs to the platform input handler. macOS also supplies
            // key_char for Enter and Tab, so match those control keys above first.
            _ => return None,
        }
    };
    if modifiers.alt && suffix.is_none() {
        text.insert(0, '\x1b');
    }
    Some(text.into_bytes())
}
const ANSI_DARK: [u32; 16] = [
    0x1d2028, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf, 0x5c6370,
    0xff7a85, 0xb2df92, 0xffd68a, 0x80c7ff, 0xe29bfa, 0x76dbe8, 0xffffff,
];
const ANSI_LIGHT: [u32; 16] = [
    0x383a42, 0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xa0a1a7, 0x696c77,
    0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xfafafa,
];
fn ansi_color(color: Color, colors: Palette) -> u32 {
    let ansi = if colors.dark { ANSI_DARK } else { ANSI_LIGHT };
    match color {
        Color::Spec(c) => ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32,
        Color::Named(NamedColor::Foreground | NamedColor::BrightForeground) => colors.code,
        Color::Named(NamedColor::Background) => colors.background,
        Color::Named(NamedColor::Cursor) => colors.blue,
        Color::Named(NamedColor::DimForeground) => colors.muted,
        Color::Named(c) => {
            let i = c as usize;
            ansi[if i >= NamedColor::DimBlack as usize {
                i - NamedColor::DimBlack as usize
            } else {
                i
            }
            .min(15)]
        }
        Color::Indexed(i @ 0..=15) => ansi[i as usize],
        Color::Indexed(i @ 16..=231) => {
            let n = i as u32 - 16;
            let v = |n| if n == 0 { 0 } else { 55 + n * 40 };
            (v(n / 36) << 16) | (v(n / 6 % 6) << 8) | v(n % 6)
        }
        Color::Indexed(i) => {
            let v = 8 + (i as u32 - 232) * 10;
            v * 0x010101
        }
    }
}
/// Width of the scrollbar's track, at the terminal's right edge.
const BAR: f32 = 10.;
/// The thumb never gets shorter than this, however long the history.
const MIN_THUMB: f32 = 24.;

/// Where the scrollbar's thumb sits in a track `track` pixels tall: its top and
/// height, for `history` lines above a screen of `rows`, scrolled `offset`
/// lines up from the bottom. No history, no thumb.
fn thumb(track: f32, rows: usize, history: usize, offset: usize) -> Option<(f32, f32)> {
    if history == 0 || track <= 0. {
        return None;
    }
    let total = (history + rows) as f32;
    let height = (track * rows as f32 / total).max(MIN_THUMB).min(track);
    let top = (track - height) * (history - offset.min(history)) as f32 / history as f32;
    Some((top, height))
}

/// How far up from the bottom to scroll for the thumb's top to be at `top`.
fn offset_for(top: f32, track: f32, height: f32, history: usize) -> usize {
    let room = (track - height).max(1.);
    history - ((top / room).clamp(0., 1.) * history as f32).round() as usize
}

impl TerminalView {
    /// Scroll to `offset` lines up from the bottom.
    fn scroll_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        let delta = offset as i32 - term.grid().display_offset() as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
            drop(term);
            cx.notify();
        }
    }

    /// The scrollbar: a thumb sized to how much of the history shows, dragged
    /// to scroll, or the track pressed to jump there. Full-screen programs
    /// (an editor, a pager) have no history to show, so no bar.
    fn scrollbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let theme = gpui_component::ActiveTheme::theme(&**cx);
        let (thumb_color, thumb_hover) = (theme.scrollbar_thumb, theme.scrollbar_thumb_hover);
        let bar = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| {
                let geometry = move |s: &TerminalView| {
                    let term = s.term.lock();
                    if term.mode().contains(TermMode::ALT_SCREEN) {
                        return None;
                    }
                    let grid = term.grid();
                    let history = grid.history_size();
                    let (top, height) = thumb(f32::from(bounds.size.height), grid.screen_lines(), history, grid.display_offset())?;
                    Some((top, height, history))
                };
                let (drawn, lit) = {
                    let s = entity.read(cx);
                    (geometry(s), s.bar_drag.is_some() || s.bar_hover)
                };
                if let Some((top, height, _)) = drawn {
                    let width = if lit { 5. } else { 3. };
                    let right_inset = if lit { 2.5 } else { 3. };
                    let thumb = Bounds::new(
                        point(bounds.right() - px(right_inset + width), bounds.top() + px(top)),
                        size(px(width), px(height)),
                    );
                    window.paint_quad(fill(thumb, if lit { thumb_hover } else { thumb_color }).corner_radii(px(width / 2.)));
                }

                let (e1, h1) = (entity.clone(), hitbox.clone());
                window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || e.button != MouseButton::Left || !h1.is_hovered(window) {
                        return;
                    }
                    // Over the bar, a press is the bar's, not the start of a selection.
                    cx.stop_propagation();
                    e1.update(cx, |s, cx| {
                        let Some((top, height, history)) = geometry(s) else { return };
                        let y = f32::from(e.position.y - bounds.top());
                        let grab = if (top..top + height).contains(&y) {
                            y - top
                        } else {
                            // Off the thumb: centre it there, and hold it.
                            s.scroll_to(offset_for(y - height / 2., f32::from(bounds.size.height), height, history), cx);
                            height / 2.
                        };
                        s.bar_drag = Some(grab);
                        cx.notify();
                    });
                });
                let (e2, h2) = (entity.clone(), hitbox.clone());
                window.on_mouse_event(move |e: &MouseMoveEvent, _, window, cx| {
                    let hovered = h2.is_hovered(window);
                    e2.update(cx, |s, cx| {
                        if s.bar_hover != hovered {
                            s.bar_hover = hovered;
                            cx.notify();
                        }
                        let Some(grab) = s.bar_drag else { return };
                        if e.pressed_button != Some(MouseButton::Left) {
                            s.bar_drag = None;
                            cx.notify();
                            return;
                        }
                        let Some((_, height, history)) = geometry(s) else { return };
                        let top = f32::from(e.position.y - bounds.top()) - grab;
                        s.scroll_to(offset_for(top, f32::from(bounds.size.height), height, history), cx);
                    });
                });
                let e3 = entity.clone();
                window.on_mouse_event(move |e: &MouseUpEvent, _, _, cx| {
                    if e.button == MouseButton::Left {
                        e3.update(cx, |s, cx| {
                            if s.bar_drag.take().is_some() {
                                cx.notify();
                            }
                        });
                    }
                });
            },
        )
        .size_full();
        div().absolute().top_0().bottom_0().right_0().w(px(BAR)).debug_selector(|| "terminal-bar".into()).child(bar)
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.request_focus {
            self.focus.focus(window);
            self.request_focus = false;
        }
        let colors = palette(cx);
        let entity = cx.entity();
        let painter = entity.clone();
        let focus = self.focus.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(colors.background))
            .text_color(rgb(colors.code))
            .when(self.on_send_to_chat.is_some(), |view| {
                let has_selection = self
                    .term
                    .lock()
                    .selection_to_string()
                    .is_some_and(|s| !s.trim().is_empty());
                let hint = if has_selection { "Selection" } else { "Last 80 lines" };
                let tip = if has_selection {
                    "Insert selected terminal text into chat composer"
                } else {
                    "Insert recent terminal output into chat composer (up to 80 lines)"
                };
                view.child(
                    row()
                        .h(px(28.))
                        .flex_shrink_0()
                        .px_3()
                        .gap(px(8.))
                        .justify_between()
                        .items_center()
                        .border_b_1()
                        .border_color(rgb(colors.row_border))
                        .bg(rgb(colors.chrome))
                        .child(
                            row()
                                .gap(px(6.))
                                .items_center()
                                .min_w_0()
                                .child(icon(Glyph::Terminal).size(px(12.5)).text_color(rgb(colors.muted)))
                                .child(
                                    div()
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .text_color(rgb(colors.muted))
                                        .truncate()
                                        .child(hint),
                                ),
                        )
                        .child(
                            row()
                                .id("terminal-send-to-chat")
                                .debug_selector(|| "terminal-send-to-chat".into())
                                .h(px(20.))
                                .px(px(7.))
                                .gap(px(4.))
                                .flex_shrink_0()
                                .items_center()
                                .rounded(px(5.))
                                .cursor_pointer()
                                .bg(rgb(colors.panel))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text))
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                                .on_click(cx.listener(|s, _, window, cx| {
                                    let Some(cb) = s.on_send_to_chat.clone() else { return };
                                    if let Some(captured) = s.capture_for_chat() {
                                        cb(captured, window, cx);
                                    }
                                }))
                                .child(icon(Glyph::Message).size(px(11.)).text_color(rgb(colors.muted)))
                                .child("Send to chat"),
                        ),
                )
            })
            .when(self.exited, |view| {
                view.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.muted))
                        .child("Shell exited · close this tab to start again"),
                )
            })
            .child(
                div()
                    .id("terminal-grid")
                    .key_context("Terminal")
                    .relative()
                    .p_3()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .track_focus(&self.focus)
                    // These actions take precedence over Root's focus traversal.
                    .on_action(cx.listener(|s, _: &SendTab, _, cx| s.input(vec![b'\t'], cx)))
                    .on_action(
                        cx.listener(|s, _: &SendBackTab, _, cx| s.input(b"\x1b[Z".to_vec(), cx)),
                    )
                    .on_key_down(cx.listener(Self::key))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, e: &MouseDownEvent, window, cx| {
                            s.focus.focus(window);
                            let point = s.cell(e.position);
                            // ⌘-click opens a link rather than starting a selection.
                            if e.modifiers.platform {
                                if let Some((_, url)) = s.link_at(point) {
                                    cx.open_url(&url);
                                    return;
                                }
                            }
                            let ty = if e.click_count >= 3 {
                                SelectionType::Lines
                            } else if e.click_count == 2 {
                                SelectionType::Semantic
                            } else {
                                SelectionType::Simple
                            };
                            s.term.lock().selection =
                                Some(Selection::new(ty, point, Direction::Left));
                            s.selecting = true;
                            cx.notify();
                        }),
                    )
                    .on_modifiers_changed(cx.listener(|s, e: &ModifiersChangedEvent, _, cx| {
                        s.hover_link(e.modifiers.platform, cx)
                    }))
                    .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                        s.pointer = Some(e.position);
                        s.hover_link(e.modifiers.platform && e.pressed_button.is_none(), cx);
                        if s.selecting && e.pressed_button == Some(MouseButton::Left) {
                            let point = s.cell(e.position);
                            if let Some(selection) = &mut s.term.lock().selection {
                                selection.update(point, Direction::Right);
                            }
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|s, _, _, _| s.selecting = false),
                    )
                    .on_hover(cx.listener(|s, hovered: &bool, _, cx| {
                        if !hovered {
                            s.pointer = None;
                            s.hover_link(false, cx);
                        }
                    }))
                    .when(self.link.is_some(), |s| s.cursor_pointer())
                    .on_scroll_wheel(cx.listener(|s, e: &ScrollWheelEvent, _, cx| {
                        let delta = match e.delta {
                            ScrollDelta::Lines(p) => p.y,
                            ScrollDelta::Pixels(p) => f32::from(p.y) / HEIGHT,
                        };
                        if s.term.lock().mode().contains(TermMode::ALT_SCREEN) {
                            let key = if delta > 0. { b"\x1bOA" } else { b"\x1bOB" };
                            s.input(key.repeat(delta.abs().ceil().min(20.) as usize), cx);
                        } else {
                            s.term
                                .lock()
                                .scroll_display(Scroll::Delta(delta.round() as i32));
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }))
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let font = font(mono());
                                let width = window
                                    .text_system()
                                    .advance(
                                        window.text_system().resolve_font(&font),
                                        px(crate::theme::mono_size()),
                                        'm',
                                    )
                                    .map(|s| f32::from(s.width))
                                    .unwrap_or(8.);
                                entity.update(cx, |s, _| {
                                    s.bounds = bounds;
                                    s.cell_width = width;
                                    let size = GridSize {
                                        rows: (f32::from(bounds.size.height) / HEIGHT)
                                            .floor()
                                            .max(1.)
                                            as usize,
                                        cols: (f32::from(bounds.size.width) / width).floor().max(2.)
                                            as usize,
                                    };
                                    if size != s.size {
                                        s.size = size;
                                        s.term.lock().resize(size);
                                        let _ = s.notifier.0.send(Msg::Resize(size.window(width)));
                                    }
                                });
                            },
                            move |bounds, _, window, cx| {
                                window.handle_input(
                                    &focus,
                                    ElementInputHandler::new(bounds, painter.clone()),
                                    cx,
                                );
                                painter.update(cx, |s, cx| {
                                    let term = s.term.lock();
                                    let content = term.renderable_content();
                                    for cell in content.display_iter {
                                        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                                            continue;
                                        }
                                        let row = cell.point.line.0 + content.display_offset as i32;
                                        if row < 0 || row >= s.size.rows as i32 {
                                            continue;
                                        }
                                        let origin = bounds.origin
                                            + point(
                                                px(cell.point.column.0 as f32 * s.cell_width),
                                                px(row as f32 * HEIGHT),
                                            );
                                        let selected = content
                                            .selection
                                            .is_some_and(|r| r.contains(cell.point));
                                        let cursor = content.cursor.point == cell.point
                                            && content.cursor.shape != CursorShape::Hidden
                                            && content.display_offset == 0
                                            && focus.is_focused(window)
                                            && !s.exited;
                                        let mut fg = ansi_color(cell.fg, colors);
                                        let mut bg = ansi_color(cell.bg, colors);
                                        if cell.flags.contains(Flags::INVERSE) {
                                            std::mem::swap(&mut fg, &mut bg);
                                        }
                                        if selected {
                                            bg = colors.selected;
                                        }
                                        if cursor {
                                            bg = colors.code;
                                            fg = colors.background;
                                        }
                                        let wide = cell.flags.contains(Flags::WIDE_CHAR);
                                        window.paint_quad(fill(
                                            Bounds::new(
                                                origin,
                                                size(
                                                    px(s.cell_width * if wide { 2. } else { 1. }),
                                                    px(HEIGHT),
                                                ),
                                            ),
                                            rgb(bg),
                                        ));
                                        if cell
                                            .flags
                                            .intersects(Flags::WIDE_CHAR_SPACER | Flags::HIDDEN)
                                        {
                                            continue;
                                        }
                                        let mut text = cell.c.to_string();
                                        if let Some(chars) = cell.zerowidth() {
                                            text.extend(chars);
                                        }
                                        let mut font = font(mono());
                                        if cell.flags.contains(Flags::BOLD) {
                                            font.weight = FontWeight::BOLD;
                                        }
                                        if cell.flags.contains(Flags::ITALIC) {
                                            font.style = FontStyle::Italic;
                                        }
                                        let run = TextRun {
                                            len: text.len(),
                                            font,
                                            color: rgb(fg).into(),
                                            background_color: None,
                                            underline: (cell.flags.intersects(Flags::ALL_UNDERLINES)
                                                || s.link.as_ref().is_some_and(|(span, _)| span.contains(&cell.point)))
                                                .then_some(UnderlineStyle {
                                                    thickness: px(1.),
                                                    color: Some(rgb(fg).into()),
                                                    wavy: false,
                                                }),
                                            strikethrough: None,
                                        };
                                        let line = window.text_system().shape_line(
                                            text.into(),
                                            px(crate::theme::mono_size()),
                                            &[run],
                                            None,
                                        );
                                        let _ = line.paint(origin, px(HEIGHT), window, cx);
                                    }
                                    if !s.marked.is_empty() && focus.is_focused(window) {
                                        let cursor = content.cursor.point;
                                        let origin = bounds.origin
                                            + point(
                                                px(cursor.column.0 as f32 * s.cell_width),
                                                px(cursor.line.0 as f32 * HEIGHT),
                                            );
                                        let run = TextRun {
                                            len: s.marked.len(),
                                            font: font(mono()),
                                            color: rgb(colors.code).into(),
                                            background_color: Some(rgb(colors.selected).into()),
                                            underline: Some(UnderlineStyle {
                                                thickness: px(1.),
                                                color: None,
                                                wavy: false,
                                            }),
                                            strikethrough: None,
                                        };
                                        let line = window.text_system().shape_line(
                                            s.marked.clone().into(),
                                            px(crate::theme::mono_size()),
                                            &[run],
                                            None,
                                        );
                                        let _ = line.paint(origin, px(HEIGHT), window, cx);
                                    }
                                });
                            },
                        )
                        .size_full(),
                    )
                    .child(self.scrollbar(cx)),
            )
    }
}

/// Extract the active selection or up to `MAX_CHAT_CAPTURE_LINES` recent
/// non-empty lines from `term`, bounded to `MAX_CHAT_CAPTURE_BYTES` safely.
fn capture_term_text<T>(term: &Term<T>) -> Option<String> {
    if let Some(sel) = term.selection_to_string() {
        let trimmed = sel.trim_matches('\n');
        if !trimmed.trim().is_empty() {
            return Some(truncate_head_utf8(trimmed, MAX_CHAT_CAPTURE_BYTES));
        }
    }
    let top = term.topmost_line();
    let bottom = term.bottommost_line();
    if bottom < top {
        return None;
    }
    let start_line = Line(bottom.0.saturating_sub(500).max(top.0));
    let raw = term.bounds_to_string(
        CellPoint::new(start_line, Column(0)),
        CellPoint::new(bottom, term.last_column()),
    );
    let non_empty: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    if non_empty.is_empty() {
        return None;
    }
    let start = non_empty.len().saturating_sub(MAX_CHAT_CAPTURE_LINES);
    let joined = non_empty[start..].join("\n");
    Some(truncate_tail_utf8(&joined, MAX_CHAT_CAPTURE_BYTES))
}

fn truncate_head_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn truncate_tail_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    if let Some(nl) = text[start..].find('\n') {
        let after_nl = start + nl + 1;
        if after_nl < text.len() {
            start = after_nl;
        }
    }
    text[start..].to_string()
}

/// A URL without the punctuation that usually ends the sentence around it,
/// nor a closing bracket it doesn't open.
fn trim_url(text: &str) -> &str {
    let mut url = text;
    loop {
        let Some(last) = url.chars().last() else { return url };
        let unopened = |open, close| last == close && url.matches(open).count() < url.matches(close).count();
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"') || unopened('(', ')') || unopened('[', ']') {
            url = &url[..url.len() - 1];
        } else {
            return url;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{event::VoidListener, vte::ansi::Processor};

    #[::core::prelude::v1::test]
    fn the_thumb_shows_how_much_history_is_on_screen() {
        // No history: no bar.
        assert_eq!(thumb(500., 50, 0, 0), None);
        // A screen of 50 over 150 lines in all: a third of the track, at the bottom.
        let (top, height) = thumb(600., 50, 100, 0).unwrap();
        assert_eq!((top, height), (400., 200.));
        // Scrolled all the way up: at the top.
        assert_eq!(thumb(600., 50, 100, 100).unwrap().0, 0.);
        // Long histories keep a thumb big enough to grab.
        assert_eq!(thumb(600., 50, 100_000, 0).unwrap().1, MIN_THUMB);
    }

    #[::core::prelude::v1::test]
    fn urls_drop_the_punctuation_around_them() {
        assert_eq!(trim_url("https://example.com."), "https://example.com");
        assert_eq!(trim_url("https://example.com/a),"), "https://example.com/a");
        assert_eq!(trim_url("https://en.wikipedia.org/wiki/Rust_(language)"), "https://en.wikipedia.org/wiki/Rust_(language)");
        assert_eq!(trim_url("http://localhost:3000/"), "http://localhost:3000/");
    }

    #[::core::prelude::v1::test]
    fn dragging_the_thumb_maps_back_to_lines() {
        let (track, height, history) = (600., 200., 100);
        assert_eq!(offset_for(400., track, height, history), 0);
        assert_eq!(offset_for(0., track, height, history), 100);
        assert_eq!(offset_for(200., track, height, history), 50);
        // Past either end, it stops there.
        assert_eq!(offset_for(-50., track, height, history), 100);
        assert_eq!(offset_for(900., track, height, history), 0);
        // And back: where a thumb is drawn is where it scrolls to.
        for offset in [0, 13, 50, 99, 100] {
            let (top, h) = thumb(track, 50, history, offset).unwrap();
            assert_eq!(offset_for(top, track, h, history), offset);
        }
    }

    #[::core::prelude::v1::test]
    fn terminal_keys_follow_application_cursor_mode() {
        let key = |s| Keystroke::parse(s).unwrap();
        assert_eq!(key_bytes(&key("up"), false).unwrap(), b"\x1b[A");
        assert_eq!(key_bytes(&key("up"), true).unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(&key("ctrl-c"), false).unwrap(), b"\x03");
        assert_eq!(key_bytes(&key("ctrl-space"), false).unwrap(), b"\0");
        assert_eq!(key_bytes(&key("ctrl-left"), true).unwrap(), b"\x1b[1;5D");
        assert_eq!(key_bytes(&key("shift-tab"), false).unwrap(), b"\x1b[Z");
    }

    #[::core::prelude::v1::test]
    fn macos_control_keys_with_text_still_reach_the_pty() {
        let mut enter = Keystroke::parse("enter").unwrap();
        enter.key_char = Some("\n".into());
        assert_eq!(key_bytes(&enter, false).unwrap(), b"\r");
        let mut tab = Keystroke::parse("tab").unwrap();
        tab.key_char = Some("\t".into());
        assert_eq!(key_bytes(&tab, false).unwrap(), b"\t");
        let mut text = Keystroke::parse("a").unwrap();
        text.key_char = Some("a".into());
        assert_eq!(key_bytes(&text, false), None);
    }

    #[::core::prelude::v1::test]
    fn paste_preserves_bracketed_content_and_normalizes_plain_newlines() {
        assert_eq!(paste("one\r\ntwo\n", false), "one\rtwo\r");
        assert_eq!(
            paste("one\ntwo\x1b[201~", true),
            "\x1b[200~one\ntwo[201~\x1b[201~"
        );
    }

    #[::core::prelude::v1::test]
    fn vt_grid_handles_color_unicode_alternate_screen_and_resize() {
        let mut term = Term::new(
            Config::default(),
            &GridSize { rows: 4, cols: 20 },
            VoidListener,
        );
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, "\x1b[31mred\x1b[0m 界e\u{301}".as_bytes());
        assert_eq!(
            term.grid()[Line(0)][Column(0)].fg,
            Color::Named(NamedColor::Red)
        );
        assert!(
            term.grid()[Line(0)][Column(4)]
                .flags
                .contains(Flags::WIDE_CHAR)
        );
        parser.advance(&mut term, b"\x1b[?1049hTUI");
        assert!(term.mode().contains(TermMode::ALT_SCREEN));
        parser.advance(&mut term, b"\x1b[?1049l");
        assert_eq!(term.grid()[Line(0)][Column(0)].c, 'r');
        term.resize(GridSize { rows: 6, cols: 40 });
        assert_eq!(term.columns(), 40);
        assert_eq!(term.screen_lines(), 6);
    }

    #[::core::prelude::v1::test]
    fn pty_runs_a_real_shell_in_the_requested_directory() {
        let (tx, _rx) = unbounded();
        let listener = Listener(tx);
        let size = GridSize {
            rows: 10,
            cols: 100,
        };
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &size,
            listener.clone(),
        )));
        let options = tty::Options {
            shell: Some(tty::Shell::new(
                "/bin/sh".into(),
                vec![
                    "-c".into(),
                    r#"read -r command; eval "$command"; test -t 0 && test -t 1 && printf 'PTY_OK '; pwd; stty size"#.into(),
                ],
            )),
            working_directory: Some(PathBuf::from("/private/tmp")),
            drain_on_exit: true,
            ..Default::default()
        };
        let pty = tty::new(&options, size.window(8.), 0).expect("allocate PTY");
        let io = EventLoop::new(term.clone(), listener, pty, true, false).unwrap();
        let sender = io.channel();
        let thread = io.spawn();
        let mut enter = Keystroke::parse("enter").unwrap();
        enter.key_char = Some("\n".into());
        let mut command = b"printf '%s%s' ENTER _OK".to_vec();
        command.extend(key_bytes(&enter, false).unwrap());
        sender.send(Msg::Input(command.into())).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut output;
        loop {
            output = term
                .lock()
                .renderable_content()
                .display_iter
                .map(|c| c.c)
                .collect::<String>();
            if output.contains("ENTER_OK")
                && output.contains("PTY_OK /private/tmp")
                && output.contains("10 100")
            {
                break;
            }
            if Instant::now() >= deadline {
                let _ = sender.send(Msg::Shutdown);
                panic!("PTY output missing: {output:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = sender.send(Msg::Shutdown);
        thread.join().unwrap();
    }

    #[::core::prelude::v1::test]
    fn pty_runs_a_structured_login_command_without_shell_input() {
        let (tx, _rx) = unbounded();
        let listener = Listener(tx);
        let size = GridSize {
            rows: 10,
            cols: 100,
        };
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &size,
            listener.clone(),
        )));
        let options = pty_options(
            PathBuf::from("/private/tmp"),
            "/usr/bin/printf".into(),
            vec!["LOGIN_OK:%s".into(), "argument with spaces".into()],
            Some("/usr/bin".into()),
        );
        assert_eq!(
            options.env.get("PATH").map(String::as_str),
            Some("/usr/bin")
        );
        let pty = tty::new(&options, size.window(8.), 0).expect("allocate PTY");
        let io = EventLoop::new(term.clone(), listener, pty, true, false).unwrap();
        let sender = io.channel();
        let thread = io.spawn();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let output = term
                .lock()
                .renderable_content()
                .display_iter
                .map(|cell| cell.c)
                .collect::<String>();
            if output.contains("LOGIN_OK:argument with spaces") {
                break;
            }
            if Instant::now() >= deadline {
                let _ = sender.send(Msg::Shutdown);
                panic!("structured program output missing: {output:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = sender.send(Msg::Shutdown);
        thread.join().unwrap();
    }

    #[::core::prelude::v1::test]
    fn capture_term_text_prefers_selection_and_limits_lines_and_bytes() {
        let mut term = Term::new(
            Config {
                scrolling_history: 500,
                ..Config::default()
            },
            &GridSize { rows: 10, cols: 120 },
            VoidListener,
        );
        let mut parser: Processor = Processor::new();
        assert_eq!(capture_term_text(&term), None);

        for i in 1..=120 {
            parser.advance(&mut term, format!("line {i:03}\r\n\r\n").as_bytes());
        }
        let captured = capture_term_text(&term).expect("recent output captured");
        let lines: Vec<&str> = captured.lines().collect();
        assert_eq!(lines.len(), MAX_CHAT_CAPTURE_LINES);
        assert_eq!(lines.first().copied(), Some("line 041"));
        assert_eq!(lines.last().copied(), Some("line 120"));

        // Selection overrides recent-lines fallback.
        let target_line = (0..10)
            .map(Line)
            .find(|&l| term.grid()[l][Column(0)].c == 'l')
            .expect("visible line starting with 'l'");
        term.selection = Some(Selection::new(
            SelectionType::Lines,
            CellPoint::new(target_line, Column(0)),
            Direction::Left,
        ));
        if let Some(sel) = &mut term.selection {
            sel.update(CellPoint::new(target_line, Column(5)), Direction::Right);
        }
        let selected = capture_term_text(&term).expect("selection captured");
        assert!(selected.starts_with("line ") && selected.lines().count() == 1);
    }

    #[::core::prelude::v1::test]
    fn utf8_truncation_stays_within_byte_limit_on_multibyte_chars() {
        let emoji_line = "🦀".repeat(1200); // 4800 bytes
        let head = truncate_head_utf8(&emoji_line, MAX_CHAT_CAPTURE_BYTES);
        assert!(head.len() <= MAX_CHAT_CAPTURE_BYTES);
        assert_eq!(head.chars().count(), 1000);

        let tail = truncate_tail_utf8(&emoji_line, MAX_CHAT_CAPTURE_BYTES);
        assert!(tail.len() <= MAX_CHAT_CAPTURE_BYTES);
        assert_eq!(tail.chars().count(), 1000);

        let mixed = format!("{}\n{}\n{}", "🦀".repeat(600), "middle line", "🎉".repeat(600));
        let bounded = truncate_tail_utf8(&mixed, MAX_CHAT_CAPTURE_BYTES);
        assert!(bounded.len() <= MAX_CHAT_CAPTURE_BYTES);
        assert!(bounded.starts_with("middle line\n") || bounded.starts_with('🎉'));
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        actual: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let utf16: Vec<_> = self.marked.encode_utf16().collect();
        let range = range.start.min(utf16.len())..range.end.min(utf16.len());
        *actual = Some(range.clone());
        Some(String::from_utf16_lossy(&utf16[range]))
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.marked.encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }
    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked.clear();
        self.input(text.as_bytes().to_vec(), cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = text.into();
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cursor = self.term.lock().grid().cursor.point;
        Some(Bounds::new(
            self.bounds.origin
                + point(
                    px(cursor.column.0 as f32 * self.cell_width),
                    px(cursor.line.0 as f32 * HEIGHT),
                ),
            size(px(self.cell_width), px(HEIGHT)),
        ))
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}
